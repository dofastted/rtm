//! Background sampler thread. Publishes an immutable [`Snapshot`] for the UI on every tick.
//!
//! Efficiency rules this module follows:
//! * the process list is one system call per tick and is *always* kept warm, so opening the
//!   Processes page never has anything to load;
//! * per-process details (path, description, owner) are looked up once, cached, and resolved in
//!   small time-boxed slices so that no tick ever stalls;
//! * sources nobody can see (window hidden, other tab) are skipped or sampled less often;
//! * slow counters (PDH) live on their own thread (`slow.rs`);
//! * every sample is timed, and the timings are part of the snapshot.

use crate::model::{
    AppHistory, AppWindow, Proc, ProcKind, ProcStatus, Service, Snapshot, StartupInfo, Timings,
    UserSession,
};
use crate::settings::{Tab, data_dir};
use crate::slow::SlowCounters;
use crate::sys::{self, etw, perf, process, startup, users, windows};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Time allowed for detail lookups inside a regular sample.
const INLINE_DETAIL_BUDGET: Duration = Duration::from_millis(8);
/// Time per follow-up slice while a backlog of new processes is being resolved.
const DETAIL_SLICE: Duration = Duration::from_millis(20);
/// The UI is considered hidden when it has not drawn a frame for this long.
const UI_STALE_MS: u64 = 2500;

#[derive(Default)]
struct Control {
    interval_ms: u64,
    paused: bool,
    refresh_now: bool,
    refresh_lists: bool,
    reload_startup: bool,
    clear_history: bool,
    quit: bool,
}

pub struct Shared {
    snapshot: Mutex<Arc<Snapshot>>,
    control: Mutex<Control>,
    wake: Condvar,
    started: Instant,
    ui_heartbeat_ms: AtomicU64,
    active_tab: AtomicU8,
    gpu_enabled: AtomicBool,
    /// The tray meter is showing, so GPU counters are wanted even while the window is hidden.
    tray_active: AtomicBool,
    done: AtomicBool,
}

/// What the UI currently needs.
#[derive(Clone, Copy)]
pub struct Demand {
    pub visible: bool,
    pub tab: Tab,
    pub gpu: bool,
    pub tray: bool,
}

impl Demand {
    pub fn everything() -> Self {
        Demand {
            visible: true,
            tab: Tab::Processes,
            gpu: true,
            tray: false,
        }
    }
}

fn tab_from(v: u8) -> Tab {
    match v {
        1 => Tab::Performance,
        2 => Tab::AppHistory,
        3 => Tab::Startup,
        4 => Tab::Users,
        5 => Tab::Details,
        6 => Tab::Services,
        7 => Tab::Settings,
        _ => Tab::Processes,
    }
}

fn tab_to(t: Tab) -> u8 {
    match t {
        Tab::Processes => 0,
        Tab::Performance => 1,
        Tab::AppHistory => 2,
        Tab::Startup => 3,
        Tab::Users => 4,
        Tab::Details => 5,
        Tab::Services => 6,
        Tab::Settings => 7,
    }
}

impl Shared {
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut Control)) {
        if let Ok(mut c) = self.control.lock() {
            f(&mut c);
        }
        self.wake.notify_all();
    }

    /// Called by the UI once per frame: tells the sampler that the window is visible and which
    /// page is shown, so that only what can be seen is sampled.
    pub fn ui_frame(&self, tab: Tab) {
        let now = self.started.elapsed().as_millis() as u64;
        let prev = self.ui_heartbeat_ms.swap(now, Ordering::Relaxed);
        let prev_tab = self.active_tab.swap(tab_to(tab), Ordering::Relaxed);
        if now.saturating_sub(prev) > UI_STALE_MS {
            // Window became visible again: bring everything up to date right away.
            self.refresh_now();
        } else if prev_tab != tab_to(tab) {
            // New page: refresh only that page's lists; process/CPU deltas keep their cadence.
            self.update(|c| c.refresh_lists = true);
        }
    }

    fn demand(&self) -> Demand {
        let now = self.started.elapsed().as_millis() as u64;
        let last = self.ui_heartbeat_ms.load(Ordering::Relaxed);
        Demand {
            visible: now.saturating_sub(last) <= UI_STALE_MS,
            tab: tab_from(self.active_tab.load(Ordering::Relaxed)),
            gpu: self.gpu_enabled.load(Ordering::Relaxed),
            tray: self.tray_active.load(Ordering::Relaxed),
        }
    }

    pub fn set_speed(&self, interval_ms: u64, paused: bool) {
        self.update(|c| {
            c.interval_ms = interval_ms;
            c.paused = paused;
        });
    }
    pub fn set_gpu_enabled(&self, on: bool) {
        self.gpu_enabled.store(on, Ordering::Relaxed);
    }
    pub fn set_tray_active(&self, on: bool) {
        self.tray_active.store(on, Ordering::Relaxed);
    }
    /// Wait until the sampler thread has saved its state and stopped.
    pub fn wait_done(&self, timeout: Duration) {
        let start = Instant::now();
        while !self.done.load(Ordering::Relaxed) && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn refresh_now(&self) {
        self.update(|c| c.refresh_now = true);
    }
    pub fn refresh_lists(&self) {
        self.update(|c| c.refresh_lists = true);
    }
    pub fn reload_startup(&self) {
        self.update(|c| {
            c.reload_startup = true;
            c.refresh_lists = true;
        });
    }
    pub fn clear_history(&self) {
        self.update(|c| {
            c.clear_history = true;
            c.refresh_lists = true;
        });
    }
    pub fn quit(&self) {
        self.update(|c| c.quit = true);
    }
}

fn history_path() -> std::path::PathBuf {
    data_dir().join("app_history.json")
}

fn load_history() -> AppHistory {
    let mut h: AppHistory = std::fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if h.since_unix == 0 {
        h.since_unix = sys::util::unix_now();
    }
    h
}

fn save_history(h: &AppHistory) {
    if let Ok(json) = serde_json::to_string(h) {
        let _ = std::fs::write(history_path(), json);
    }
}

/// Start the sampler. `on_update` is called after every published snapshot (to repaint the UI).
pub fn spawn(
    interval_ms: u64,
    paused: bool,
    gpu: bool,
    on_update: impl Fn() + Send + 'static,
) -> (Arc<Shared>, std::thread::JoinHandle<()>) {
    let shared = Arc::new(Shared {
        snapshot: Mutex::new(Arc::new(Snapshot::default())),
        control: Mutex::new(Control {
            interval_ms,
            paused,
            ..Default::default()
        }),
        wake: Condvar::new(),
        started: Instant::now(),
        ui_heartbeat_ms: AtomicU64::new(0),
        active_tab: AtomicU8::new(0),
        gpu_enabled: AtomicBool::new(gpu),
        tray_active: AtomicBool::new(false),
        done: AtomicBool::new(false),
    });
    let s = shared.clone();
    let handle = std::thread::Builder::new()
        .name("sampler".into())
        .spawn(move || run(s, on_update))
        .expect("could not start the sampler thread");
    (shared, handle)
}

const SYSTEM_NAMES: &[&str] = &[
    "system",
    "system idle process",
    "registry",
    "memory compression",
    "secure system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "svchost.exe",
    "fontdrvhost.exe",
    "dwm.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "spoolsv.exe",
    "audiodg.exe",
    "conhost.exe",
    "dllhost.exe",
    "runtimebroker.exe",
    "searchindexer.exe",
    "wudfhost.exe",
    "dashost.exe",
    "wmiprvse.exe",
    "vmmem",
    "ntoskrnl.exe",
];

/// Classify like Task Manager: Apps / Background processes / Windows processes.
fn classify(procs: &mut [Proc], windir: &str) {
    let app_exes: HashSet<(u32, String)> = procs
        .iter()
        .filter(|p| !p.windows.is_empty() && !p.exe.is_empty())
        .map(|p| (p.session, p.exe.to_ascii_lowercase()))
        .collect();
    for p in procs.iter_mut() {
        let name_l = p.name.to_ascii_lowercase();
        let exe_l = p.exe.to_ascii_lowercase();
        let in_windir = exe_l.starts_with(windir);
        let known_system = SYSTEM_NAMES.contains(&name_l.as_str());
        p.kind = if !p.windows.is_empty()
            || (!exe_l.is_empty() && app_exes.contains(&(p.session, exe_l.clone())))
        {
            ProcKind::App
        } else if p.pid <= 4
            || (known_system && (in_windir || exe_l.is_empty()))
            || (p.session == 0 && in_windir)
        {
            ProcKind::Windows
        } else {
            ProcKind::Background
        };
    }
}

/// Owns all samplers. Also used directly by `rtm --dump`.
pub struct Sampler {
    procs: process::ProcessSampler,
    cpu: perf::CpuSampler,
    mem: perf::MemSampler,
    disks: sys::disk::DiskSampler,
    nets: sys::net::NetSampler,
    services: sys::services::ServiceSampler,
    meta: sys::fileinfo::FileMetaCache,
    slow: Arc<SlowCounters>,
    net_trace: Option<etw::NetTrace>,
    elevated: bool,
    last: Option<Instant>,
    windir: String,
    seq: u64,
    ticks: u64,
    avg_ms: f32,
    windows: HashMap<u32, Vec<AppWindow>>,
    startup: Arc<StartupInfo>,
    history: AppHistory,
    history_shared: Arc<AppHistory>,
    service_list: Arc<Vec<Service>>,
    user_list: Arc<Vec<UserSession>>,
}

impl Sampler {
    pub fn new(interval_ms: u64) -> Self {
        let elevated = process::is_elevated();
        if elevated {
            process::enable_privilege("SeDebugPrivilege");
            process::enable_privilege("SeProfileSingleProcessPrivilege");
        }
        let logical = perf::logical_cpu_count();
        let history = load_history();
        Self {
            procs: process::ProcessSampler::new(logical),
            cpu: perf::CpuSampler::new(),
            mem: perf::MemSampler::new(),
            disks: sys::disk::DiskSampler::new(),
            nets: sys::net::NetSampler::new(),
            services: Default::default(),
            meta: Default::default(),
            slow: SlowCounters::spawn(interval_ms),
            net_trace: None,
            elevated,
            last: None,
            windir: std::env::var("SystemRoot")
                .unwrap_or_else(|_| "C:\\Windows".into())
                .to_ascii_lowercase(),
            seq: 0,
            ticks: 0,
            avg_ms: 0.0,
            windows: HashMap::new(),
            startup: Arc::new(StartupInfo::default()),
            history_shared: Arc::new(history.clone()),
            history,
            service_list: Arc::new(Vec::new()),
            user_list: Arc::new(Vec::new()),
        }
    }

    pub fn pending_details(&self) -> usize {
        self.procs.pending()
    }

    pub fn set_interval(&self, interval_ms: u64) {
        self.slow.interval_ms.store(interval_ms, Ordering::Relaxed);
    }

    pub fn reload_startup(&mut self) {
        self.startup = Arc::new(startup::load(&mut self.meta));
    }

    pub fn clear_history(&mut self) {
        self.history = AppHistory {
            since_unix: sys::util::unix_now(),
            apps: HashMap::new(),
        };
        self.history_shared = Arc::new(self.history.clone());
        save_history(&self.history);
    }

    pub fn save(&self) {
        save_history(&self.history);
    }

    pub fn shutdown(&mut self) {
        self.save();
        self.slow.quit();
        self.net_trace = None;
        etw::shutdown();
    }

    /// Refresh the slow-changing lists for the visible page (services, users, history, startup).
    fn refresh_lists(&mut self, demand: Demand, force: bool) -> Vec<(&'static str, f32)> {
        let mut parts = Vec::new();
        let mut timed =
            |name: &'static str, t: Instant| parts.push((name, t.elapsed().as_secs_f32() * 1000.0));

        // Services are needed for the Services page and for naming service hosts.
        let services_due = match demand.tab {
            Tab::Services => self.ticks.is_multiple_of(2),
            _ => self.ticks % 10 == 1,
        };
        if force || (demand.visible && services_due) || self.service_list.is_empty() {
            let t = Instant::now();
            self.service_list = Arc::new(self.services.list());
            timed("Services", t);
        }
        let users_due = match demand.tab {
            Tab::Users => true,
            _ => self.ticks % 10 == 1,
        };
        if force || (demand.visible && users_due) {
            let t = Instant::now();
            self.user_list = Arc::new(users::list());
            timed("Users", t);
        }
        if (force || demand.visible) && demand.tab == Tab::AppHistory {
            self.history_shared = Arc::new(self.history.clone());
        }
        if demand.tab == Tab::Startup && !self.startup.loaded {
            let t = Instant::now();
            self.reload_startup();
            timed("Startup apps", t);
        }
        parts
    }

    /// One regular sample.
    pub fn sample(&mut self, demand: Demand, force_lists: bool) -> Snapshot {
        let t_total = Instant::now();
        let mut parts: Vec<(&'static str, f32)> = Vec::with_capacity(12);
        let ms = |t: Instant| t.elapsed().as_secs_f32() * 1000.0;

        let now = Instant::now();
        let elapsed = self
            .last
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.last = Some(now);
        self.ticks += 1;
        self.seq += 1;

        // 1. The process list: always, it is cheap and keeps every page warm.
        let t = Instant::now();
        let mut procs = self.procs.sample();
        parts.push(("Process list", ms(t)));

        // 2. Details of new processes, within a small budget.
        if self.procs.pending() > 0 {
            let t = Instant::now();
            self.procs.resolve_pending(INLINE_DETAIL_BUDGET);
            self.procs.apply_resolved(&mut procs);
            parts.push(("Process details", ms(t)));
        }

        // 3. Things only a visible window needs.
        if demand.visible {
            let t = Instant::now();
            self.windows = windows::app_windows();
            parts.push(("App windows", ms(t)));
        }
        let want_slow = demand.visible || demand.tray;
        self.slow.active.store(want_slow, Ordering::Relaxed);
        self.slow
            .gpu_active
            .store(want_slow && demand.gpu, Ordering::Relaxed);
        let slow = self.slow.latest();
        if demand.gpu && slow.cost_ms > 0.0 {
            parts.push(("GPU counters (own thread)", slow.cost_ms));
        }

        // Per-process network tracing needs administrator rights; started after the first sample
        // so that it never delays the first paint.
        if self.elevated && self.ticks == 2 && self.net_trace.is_none() {
            let t = Instant::now();
            self.net_trace = etw::NetTrace::start();
            parts.push(("Start network trace", ms(t)));
        }
        let net = self.net_trace.as_ref().map(|t| t.take());

        parts.extend(self.refresh_lists(demand, force_lists || self.ticks == 1));

        let t = Instant::now();
        let mut svc_by_pid: HashMap<u32, Vec<Arc<str>>> = HashMap::new();
        for s in self.service_list.iter() {
            if s.pid != 0 {
                svc_by_pid.entry(s.pid).or_default().push(s.name.clone());
            }
        }
        let mut compressed = 0u64;
        for p in &mut procs {
            if let Some(w) = self.windows.get(&p.pid) {
                if p.status == ProcStatus::Running && w.iter().any(|x| x.hung) {
                    p.status = ProcStatus::NotResponding;
                }
                p.windows = w.clone();
            }
            if demand.gpu
                && let Some(g) = slow.proc_gpu.get(&p.pid)
            {
                p.gpu = g.usage;
                p.gpu_split = g.usage_split.clone();
                p.gpu_engine = g.engine.clone();
                p.gpu_mem = g.dedicated;
                p.gpu_mem_split = g.dedicated_split.clone();
                p.gpu_mask = g.mask;
                p.gpu_device = g.device.clone();
            }
            if let Some(map) = &net {
                let (sent, recv) = map.get(&p.pid).copied().unwrap_or((0, 0));
                if elapsed > 0.0 {
                    p.net_send_bps = Some(sent as f64 / elapsed);
                    p.net_recv_bps = Some(recv as f64 / elapsed);
                } else {
                    p.net_send_bps = Some(0.0);
                    p.net_recv_bps = Some(0.0);
                }
                p.delta_net = sent + recv;
            }
            if let Some(names) = svc_by_pid.remove(&p.pid) {
                p.services = names;
            }
            if &*p.name == "Memory Compression" || &*p.name == "MemCompression" {
                compressed = p.working_set;
            }
        }
        classify(&mut procs, &self.windir);

        // App history: accumulate what happened since the previous sample.
        for p in &procs {
            if p.pid == 0
                || (p.delta_cpu_ms == 0
                    && p.delta_read == 0
                    && p.delta_write == 0
                    && p.delta_net == 0)
            {
                continue;
            }
            let e = match self.history.apps.get_mut(p.display_name()) {
                Some(e) => e,
                None => self
                    .history
                    .apps
                    .entry(p.display_name().to_string())
                    .or_default(),
            };
            e.cpu_ms += p.delta_cpu_ms;
            e.disk_read += p.delta_read;
            e.disk_write += p.delta_write;
            e.net_bytes += p.delta_net;
            if e.exe.is_empty() && !p.exe.is_empty() {
                e.exe = p.exe.to_string();
            }
        }
        if self.ticks.is_multiple_of(120) {
            save_history(&self.history);
        }
        parts.push(("Merge + classify", ms(t)));

        // 4. System-wide counters: all cheap, sampled every tick so the graphs have no gaps.
        let t = Instant::now();
        let cpu = self.cpu.sample(
            slow.cpu_speed_pct,
            slow.cpu_utility_pct,
            slow.cpu_privileged_pct,
        );
        let mem = self.mem.sample(compressed);
        parts.push(("CPU + memory", ms(t)));
        let t = Instant::now();
        let disks = self.disks.sample();
        parts.push(("Disks", ms(t)));
        let t = Instant::now();
        let nets = self.nets.sample();
        parts.push(("Network adapters", ms(t)));

        let total_ms = ms(t_total);
        // The first samples include one-off start-up work; the average describes the steady state.
        if self.ticks > 3 {
            self.avg_ms = if self.avg_ms == 0.0 {
                total_ms
            } else {
                self.avg_ms * 0.9 + total_ms * 0.1
            };
        } else if self.ticks == 3 {
            self.avg_ms = 0.0;
        } else {
            self.avg_ms = total_ms;
        }

        Snapshot {
            seq: self.seq,
            procs,
            perf: crate::model::Perf {
                cpu,
                mem,
                disks,
                nets,
                gpus: slow.gpus.clone(),
            },
            services: self.service_list.clone(),
            users: self.user_list.clone(),
            startup: self.startup.clone(),
            history: self.history_shared.clone(),
            timings: Timings {
                total_ms,
                avg_ms: self.avg_ms,
                parts,
                pending_details: self.procs.pending(),
            },
            net_tracing: self.net_trace.is_some(),
        }
    }

    /// Resolve another slice of pending process details and fold them into `snap`.
    pub fn refine(&mut self, snap: &Snapshot) -> Option<Snapshot> {
        self.procs.resolve_pending(DETAIL_SLICE);
        let mut procs = snap.procs.clone();
        if !self.procs.apply_resolved(&mut procs) {
            return None;
        }
        classify(&mut procs, &self.windir);
        self.seq += 1;
        let mut next = Snapshot {
            seq: self.seq,
            procs,
            ..snap.clone()
        };
        next.timings.pending_details = self.procs.pending();
        Some(next)
    }

    /// Re-publish the previous sample with fresh lists for the page that was just opened.
    pub fn relist(&mut self, snap: &Snapshot, demand: Demand) -> Snapshot {
        self.refresh_lists(demand, true);
        self.seq += 1;
        Snapshot {
            seq: self.seq,
            services: self.service_list.clone(),
            users: self.user_list.clone(),
            startup: self.startup.clone(),
            history: self.history_shared.clone(),
            ..snap.clone()
        }
    }
}

fn run(shared: Arc<Shared>, on_update: impl Fn()) {
    let publish = |snap: &Arc<Snapshot>| {
        if let Ok(mut s) = shared.snapshot.lock() {
            *s = snap.clone();
        }
        on_update();
    };

    let interval0 = shared.control.lock().map(|c| c.interval_ms).unwrap_or(1000);
    let mut sampler = Sampler::new(interval0);
    let mut last: Option<Arc<Snapshot>> = None;

    loop {
        let started = Instant::now();
        let (interval, paused, refresh, relist, reload_startup, clear_history, quit) = {
            let mut c = shared.control.lock().unwrap();
            let v = (
                c.interval_ms.max(100),
                c.paused,
                c.refresh_now,
                c.refresh_lists,
                c.reload_startup,
                c.clear_history,
                c.quit,
            );
            c.refresh_now = false;
            c.refresh_lists = false;
            c.reload_startup = false;
            c.clear_history = false;
            v
        };
        if quit {
            break;
        }
        sampler.set_interval(interval);
        if reload_startup {
            sampler.reload_startup();
        }
        if clear_history {
            sampler.clear_history();
        }
        let demand = shared.demand();

        if !paused || refresh || last.is_none() {
            let mut snap = Arc::new(sampler.sample(demand, refresh || relist));
            publish(&snap);
            // A backlog of new processes (typically only right after start-up) is resolved in
            // short slices with pauses in between, publishing as details arrive.
            while sampler.pending_details() > 0
                && started.elapsed() < Duration::from_millis(interval)
            {
                if shared.control.lock().map(|c| c.quit).unwrap_or(true) {
                    break;
                }
                if let Some(next) = sampler.refine(&snap) {
                    snap = Arc::new(next);
                    publish(&snap);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            last = Some(snap);
        } else if (relist || reload_startup || clear_history)
            && let Some(prev) = &last
        {
            let snap = Arc::new(sampler.relist(prev, demand));
            publish(&snap);
            last = Some(snap);
        }

        // Sleep until the next tick, or until the UI asks for something.
        let mut guard = shared.control.lock().unwrap();
        let mut deadline = started + Duration::from_millis(guard.interval_ms.max(100));
        loop {
            if guard.refresh_now
                || guard.refresh_lists
                || guard.quit
                || guard.reload_startup
                || guard.clear_history
                || (paused && !guard.paused)
            {
                break;
            }
            deadline = started + Duration::from_millis(guard.interval_ms.max(100));
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (g, _) = shared.wake.wait_timeout(guard, deadline - now).unwrap();
            guard = g;
        }
        // A list refresh between ticks must not shorten the sampling interval.
        let resumed = paused && !guard.paused;
        if !guard.refresh_now && !guard.quit && !resumed && Instant::now() < deadline {
            let relist_only = guard.refresh_lists || guard.reload_startup || guard.clear_history;
            if relist_only {
                let reload = std::mem::take(&mut guard.reload_startup);
                let clear = std::mem::take(&mut guard.clear_history);
                guard.refresh_lists = false;
                drop(guard);
                if reload {
                    sampler.reload_startup();
                }
                if clear {
                    sampler.clear_history();
                }
                if let Some(prev) = &last {
                    let snap = Arc::new(sampler.relist(prev, shared.demand()));
                    publish(&snap);
                    last = Some(snap);
                }
                // Finish the current interval.
                let mut guard = shared.control.lock().unwrap();
                loop {
                    if guard.refresh_now || guard.quit || (paused && !guard.paused) {
                        break;
                    }
                    let deadline = started + Duration::from_millis(guard.interval_ms.max(100));
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (g, _) = shared.wake.wait_timeout(guard, deadline - now).unwrap();
                    guard = g;
                }
            }
        }
    }
    sampler.shutdown();
    shared.done.store(true, Ordering::Relaxed);
}
