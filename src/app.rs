//! Application shell: window, navigation rail with live vitals, header, dialogs, and the
//! execution of everything the pages ask for.

use crate::collector::{self, Shared};
use crate::graphics;
use crate::i18n::{tr, trf};
use crate::model::{ProcKind, Snapshot};
use crate::settings::{FontWeight, Settings, Tab, TaskbarStyle, UpdateSpeed};
use crate::sys::{self, process, services, shell, startup, users};
use crate::taskbar;
use crate::tray::{self, TrayCommand};
use crate::ui::performance::{self, Vital};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self, menu_icon, nav_icon, paint_sparkline, strong};
use crate::ui::{
    Action, Env, details, history, icons::IconCache, processes, settings_page,
    startup as startup_page, users as users_page,
};
use crate::updater::{self, CheckOutcome, ReleaseInfo};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Key, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const RAIL_WIDE: f32 = 208.0;
const RAIL_NARROW: f32 = 52.0;

struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

enum Dialog {
    RunTask {
        command: String,
        admin: bool,
        error: Option<String>,
        focus: bool,
    },
    ConfirmEnd {
        pids: Vec<(u32, String)>,
        tree: bool,
        /// A Windows system process is involved: warn in the strongest terms.
        critical: bool,
    },
    Shortcuts,
    Affinity {
        pid: u32,
        name: String,
        mask: u64,
        system: u64,
    },
    SendMessage {
        session: u32,
        user: String,
        title: String,
        text: String,
    },
    ConfirmSignOff {
        session: u32,
        user: String,
    },
}

/// Work a dialog button asks for, run once the dialog has been closed.
type AfterDialog = Box<dyn FnOnce(&mut App)>;

enum UpdateEvent {
    Checked(Result<CheckOutcome, String>),
    Progress { downloaded: u64, total: u64 },
    Downloaded(Result<PathBuf, String>),
}

enum UpdatePhase {
    Idle,
    Checking,
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        downloaded: u64,
        total: u64,
    },
    Ready {
        info: ReleaseInfo,
        path: PathBuf,
        error: Option<String>,
    },
}

pub struct App {
    shared: Arc<Shared>,
    snap: Arc<Snapshot>,
    sampler_thread: Option<std::thread::JoinHandle<()>>,
    settings: Settings,
    /// Last non-paused update speed, restored when resuming from Paused.
    last_active_speed: UpdateSpeed,
    /// Temporarily freeze displayed snapshots while holding Ctrl.
    ctrl_frozen: bool,
    tab: Tab,
    search: String,
    focus_search: bool,
    move_search_cursor_end: bool,
    icons: IconCache,
    elevated: bool,
    toasts: Vec<Toast>,
    dialog: Option<Dialog>,
    jobs_tx: Sender<Result<String, String>>,
    jobs_rx: Receiver<Result<String, String>>,
    update_tx: Sender<UpdateEvent>,
    update_rx: Receiver<UpdateEvent>,
    update_phase: UpdatePhase,
    update_cancel: Arc<AtomicBool>,
    update_modal: bool,
    vitals: (u64, Vec<Vital>),
    frames: u64,
    frames_at: (Instant, u64, f32),

    procs: processes::State,
    perf: performance::State,
    history: history::State,
    startup: startup_page::State,
    users: users_page::State,
    details: details::State,
    services: crate::ui::services::State,
    settings_page: settings_page::State,

    tray_rx: Receiver<TrayCommand>,
    /// Started with `--tray`: hide the window as soon as it exists.
    start_hidden: bool,
    /// A real exit was requested (as opposed to closing the window to the tray).
    quitting: bool,
    /// The welcome card was dealt with in an earlier session, so a single reminder to use
    /// this as the Task Manager may be shown (never in the session that showed the card).
    remind_takeover: bool,
    /// Fonts for Chinese / Japanese / Korean text are loaded the first time such text shows up.
    cjk_loaded: u8,
    cjk_checked: u64,
    loaded_font: (String, FontWeight, String, Option<FontWeight>),
}

/// Start-up overrides from the command line.
#[derive(Default)]
pub struct Options {
    /// `--page=<name>`: open on this page instead of the default start page.
    pub page: Option<Tab>,
    /// `--theme=light|dark`
    pub theme: Option<crate::settings::ThemePref>,
    /// `--tray`: start hidden behind the tray icon (used by "Start with Windows").
    pub start_hidden: bool,
    /// `--software`: start using software rendering (WARP) instead of GPU acceleration.
    pub software_rendering: bool,
}

pub fn run(opts: Options) {
    unsafe {
        use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
        // Never let "no disk in drive" style system dialogs pop up from our queries.
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }
    let settings = Settings::load();
    let start_tab = opts.page.unwrap_or(settings.default_tab);
    let theme_override = opts.theme;
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon64.rgba").to_vec(),
        width: 64,
        height: 64,
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(shell::WINDOW_TITLE)
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([700.0, 440.0])
        .with_icon(icon);
    // A hidden start: the windowing library always shows the window after its first frame, so
    // it is created far off-screen and hidden (and moved back) on the second frame.
    let start_hidden = opts.start_hidden;
    if start_hidden {
        viewport = viewport.with_position([-32000.0, -32000.0]);
    }
    if settings.always_on_top {
        viewport = viewport.with_always_on_top();
    }
    let gfx_request = graphics::GraphicsRequest {
        hardware_acceleration: settings.hardware_acceleration,
        force_software: opts.software_rendering,
    };
    let result = graphics::run_with_fallback(
        shell::WINDOW_TITLE,
        viewport,
        !start_hidden,
        gfx_request,
        move |cc| {
            Box::new(App::new(
                cc,
                settings.clone(),
                start_tab,
                theme_override,
                start_hidden,
            ))
        },
    );
    if let Err(failure) = result {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let detail = trf(
            "{0}\n\nDiagnostics saved to {1}",
            &[&failure.summary, &failure.log_path.display()],
        );
        let text = sys::util::wide(&trf(
            "Rust Task Manager could not start its window.\n\n{0}",
            &[&detail],
        ));
        let title = sys::util::wide(shell::WINDOW_TITLE);
        unsafe {
            MessageBoxW(
                None,
                sys::util::pcwstr(&text),
                sys::util::pcwstr(&title),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        settings: Settings,
        start_tab: Tab,
        theme_override: Option<crate::settings::ThemePref>,
        start_hidden: bool,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        // A Chinese or Japanese interface needs its font from the first frame; an English one
        // loads it only when such text turns up in a process or window name.
        let ui_scripts = if crate::i18n::lang() == crate::i18n::Lang::En {
            0
        } else {
            theme::SCRIPT_HAN_KANA
        };
        theme::install_fonts(ctx, ui_scripts, &settings);
        theme::apply(ctx, theme_override.unwrap_or(settings.theme));

        // The tray and a second instance need our window handle to show / hide the window.
        // Also install the Win32 mixed-DPI `WM_DPICHANGED` fix on the root window.
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = cc.window_handle()
                && let RawWindowHandle::Win32(w) = handle.as_raw()
            {
                let hwnd = w.hwnd.get();
                shell::set_main_hwnd(hwnd);
                let max_tex_side = cc
                    .wgpu_render_state
                    .as_ref()
                    .map(|rs| rs.device.limits().max_texture_dimension_2d)
                    .unwrap_or(8192);
                sys::windows::install_dpi_fix(hwnd, max_tex_side);
            }
        }

        let repaint = ctx.clone();
        let (shared, handle) = collector::spawn(
            settings.update_speed.interval_ms(),
            settings.update_speed == UpdateSpeed::Paused,
            settings.monitor_gpu,
            move || {
                // No frames while the window is hidden or minimized: only the taskbar status bar
                // needs the new sample then.
                if tray::window_wants_frames() {
                    repaint.request_repaint();
                }
                taskbar::notify_update();
            },
        );
        let (tray_tx, tray_rx) = channel();
        let meter_active = settings.taskbar != TaskbarStyle::Off && settings.meter_metrics.any();
        shared.set_tray_active(meter_active);
        let repaint = ctx.clone();
        tray::spawn(shared.clone(), tray_tx.clone(), move || {
            repaint.request_repaint()
        });
        let repaint = ctx.clone();
        taskbar::spawn(shared.clone(), &settings, tray_tx, move || {
            repaint.request_repaint()
        });
        let (jobs_tx, jobs_rx) = channel();
        let (update_tx, update_rx) = channel();
        let loaded_font = (
            settings.font_family.clone(),
            settings.font_weight,
            settings.bold_font_family.clone(),
            settings.bold_font_weight,
        );
        let snap = shared.snapshot();
        let last_active_speed = if settings.update_speed == UpdateSpeed::Paused {
            UpdateSpeed::Normal
        } else {
            settings.update_speed
        };
        let procs = processes::State::new(&settings.process_columns);
        let details = details::State::new(&settings.details_columns);
        let remind_takeover = settings.welcome_seen;
        Self {
            shared,
            snap,
            sampler_thread: Some(handle),
            last_active_speed,
            ctrl_frozen: false,
            tab: start_tab,
            search: String::new(),
            focus_search: false,
            move_search_cursor_end: false,
            icons: IconCache::new(ctx),
            elevated: process::is_elevated(),
            toasts: Vec::new(),
            dialog: None,
            jobs_tx,
            jobs_rx,
            update_tx,
            update_rx,
            update_phase: UpdatePhase::Idle,
            update_cancel: Arc::new(AtomicBool::new(false)),
            update_modal: false,
            vitals: (0, Vec::new()),
            frames: 0,
            frames_at: (Instant::now(), 0, 0.0),
            procs,
            perf: Default::default(),
            history: Default::default(),
            startup: Default::default(),
            users: Default::default(),
            details,
            services: Default::default(),
            settings_page: Default::default(),
            tray_rx,
            start_hidden,
            quitting: false,
            remind_takeover,
            cjk_loaded: ui_scripts,
            cjk_checked: 0,
            loaded_font,
            settings,
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            until: Instant::now() + Duration::from_secs(if error { 8 } else { 4 }),
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    /// Ctrl+Shift+Esc was just given to us (`true`) or back to Windows Task Manager.
    fn takeover_changed(&mut self, ours: bool) {
        self.toast(
            if ours {
                tr("Ctrl+Shift+Esc now opens Rust Task Manager.")
            } else {
                tr("Windows Task Manager has been restored.")
            },
            false,
        );
    }

    fn report(&mut self, what: &str, result: Result<(), String>) {
        if let Err(e) = result {
            let hint = if !self.elevated && (e.contains("denied") || e.contains("Access")) {
                tr(" Restarting as administrator may help.")
            } else {
                ""
            };
            self.toast(format!("{what}: {e}{hint}"), true);
        }
    }

    /// Run something slow (service control, memory dumps) off the UI thread.
    fn job(
        &self,
        ctx: &egui::Context,
        f: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        let tx = self.jobs_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn start_update_check(&mut self, ctx: &egui::Context) {
        if matches!(
            self.update_phase,
            UpdatePhase::Checking | UpdatePhase::Downloading { .. }
        ) {
            return;
        }
        self.update_phase = UpdatePhase::Checking;
        let tx = self.update_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(UpdateEvent::Checked(updater::check_latest()));
            ctx.request_repaint();
        });
    }

    fn start_update_download(&mut self, ctx: &egui::Context, info: ReleaseInfo) {
        let total = info.asset_size;
        let cancel = Arc::new(AtomicBool::new(false));
        self.update_cancel = cancel.clone();
        self.update_phase = UpdatePhase::Downloading {
            info: info.clone(),
            downloaded: 0,
            total,
        };
        self.update_modal = true;

        let tx = self.update_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut last_sent = Instant::now() - Duration::from_secs(1);
            let res = updater::download_installer(&info, cancel, |downloaded, total| {
                if last_sent.elapsed() >= Duration::from_millis(80)
                    || (total > 0 && downloaded >= total)
                {
                    last_sent = Instant::now();
                    let _ = tx.send(UpdateEvent::Progress { downloaded, total });
                    ctx.request_repaint();
                }
            });
            let _ = tx.send(UpdateEvent::Downloaded(res));
            ctx.request_repaint();
        });
    }

    fn launch_update_installer(&mut self, ctx: &egui::Context, path: &Path) {
        match shell::execute(&path.to_string_lossy(), "", Some("runas"), 0) {
            Ok(()) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                if let UpdatePhase::Ready { error, .. } = &mut self.update_phase {
                    *error = Some(e.clone());
                }
                self.update_modal = true;
                self.toast(trf("Could not start the installer: {0}", &[&e]), true);
            }
        }
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.update_rx.try_recv() {
            match ev {
                UpdateEvent::Checked(Ok(CheckOutcome::UpToDate { latest })) => {
                    self.update_phase = UpdatePhase::Idle;
                    self.toast(
                        trf(
                            "Already on the latest version ({0}).",
                            &[&format!("v{latest}")],
                        ),
                        false,
                    );
                }
                UpdateEvent::Checked(Ok(CheckOutcome::Available(info))) => {
                    // Found a newer release on GitHub: start downloading immediately.
                    self.start_update_download(ctx, info);
                }
                UpdateEvent::Checked(Err(e)) => {
                    self.update_phase = UpdatePhase::Idle;
                    self.toast(trf("Could not check for updates: {0}", &[&e]), true);
                }
                UpdateEvent::Progress { downloaded, total } => {
                    if let UpdatePhase::Downloading {
                        downloaded: d,
                        total: t,
                        ..
                    } = &mut self.update_phase
                    {
                        *d = downloaded;
                        if total > 0 {
                            *t = total;
                        }
                    }
                }
                UpdateEvent::Downloaded(Ok(path)) => {
                    let info = match std::mem::replace(&mut self.update_phase, UpdatePhase::Idle) {
                        UpdatePhase::Downloading { info, .. }
                        | UpdatePhase::Available(info)
                        | UpdatePhase::Ready { info, .. } => info,
                        _ => continue,
                    };
                    self.update_phase = UpdatePhase::Ready {
                        info,
                        path: path.clone(),
                        error: None,
                    };
                    self.launch_update_installer(ctx, &path);
                }
                UpdateEvent::Downloaded(Err(e)) => {
                    let prev_info =
                        match std::mem::replace(&mut self.update_phase, UpdatePhase::Idle) {
                            UpdatePhase::Downloading { info, .. } => Some(info),
                            _ => None,
                        };
                    if let Some(info) = prev_info {
                        self.update_phase = UpdatePhase::Available(info);
                    }
                    self.update_modal = false;
                    if e == "cancelled" {
                        self.toast(tr("Update download cancelled."), false);
                    } else {
                        self.toast(trf("Could not download the update: {0}", &[&e]), true);
                    }
                }
            }
        }
    }

    fn apply_window_level(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            if self.settings.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            },
        ));
    }

    fn apply_update_speed(&mut self) {
        if self.settings.update_speed != UpdateSpeed::Paused {
            self.last_active_speed = self.settings.update_speed;
        }
        self.shared.set_speed(
            self.settings.update_speed.interval_ms(),
            self.settings.update_speed == UpdateSpeed::Paused,
        );
    }

    fn apply_settings(&mut self, ctx: &egui::Context) {
        let language_before = crate::i18n::lang();
        crate::i18n::set_language(self.settings.language);
        let lang_changed = crate::i18n::lang() != language_before;
        let font_changed = self.loaded_font.0 != self.settings.font_family
            || self.loaded_font.1 != self.settings.font_weight
            || self.loaded_font.2 != self.settings.bold_font_family
            || self.loaded_font.3 != self.settings.bold_font_weight;
        if lang_changed {
            if crate::i18n::lang() != crate::i18n::Lang::En {
                self.cjk_loaded |= theme::SCRIPT_HAN_KANA;
            }
            // Text that was put together for the previous language.
            self.vitals.0 = u64::MAX;
            self.procs.invalidate();
        }
        if lang_changed || font_changed {
            theme::install_fonts(ctx, self.cjk_loaded, &self.settings);
            self.loaded_font = (
                self.settings.font_family.clone(),
                self.settings.font_weight,
                self.settings.bold_font_family.clone(),
                self.settings.bold_font_weight,
            );
        }
        theme::apply(ctx, self.settings.theme);
        self.apply_update_speed();
        self.shared.set_gpu_enabled(self.settings.monitor_gpu);
        let meter_active =
            self.settings.taskbar != TaskbarStyle::Off && self.settings.meter_metrics.any();
        self.shared.set_tray_active(meter_active);
        taskbar::set_config(&self.settings);
        self.apply_window_level(ctx);
        self.settings.save();
    }

    // -----------------------------------------------------------------------------------------
    // Actions
    // -----------------------------------------------------------------------------------------

    fn end_processes(&mut self, snap: &Snapshot, pids: &[(u32, String)], tree: bool) {
        let mut failed: Vec<String> = Vec::new();
        for (pid, name) in pids {
            let r = if tree {
                process::terminate_tree(*pid, &snap.procs)
            } else {
                process::terminate(*pid)
            };
            if let Err(e) = r {
                failed.push(format!("{name} ({pid}): {e}"));
            }
        }
        if !failed.is_empty() {
            let hint = if self.elevated {
                ""
            } else {
                tr(" Restarting as administrator may help.")
            };
            self.toast(
                trf("Could not end {0}.{1}", &[&(failed.join("; ")), &hint]),
                true,
            );
        }
        self.shared.refresh_now();
    }

    fn perform(&mut self, ctx: &egui::Context, snap: &Snapshot, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::EndProcesses {
                    pids,
                    tree,
                    confirm,
                } => {
                    // Ending a Windows system process can take the whole session down: always ask.
                    let critical = pids.iter().any(|(pid, _)| {
                        *pid <= 4
                            || snap
                                .procs
                                .iter()
                                .any(|p| p.pid == *pid && p.kind == ProcKind::Windows)
                    });
                    if confirm || critical {
                        self.dialog = Some(Dialog::ConfirmEnd {
                            pids,
                            tree,
                            critical,
                        });
                    } else {
                        self.end_processes(snap, &pids, tree);
                    }
                }
                Action::SetPriority(pid, pr) => {
                    let r = process::set_priority(pid, pr);
                    self.report(tr("Could not change the priority"), r);
                    self.shared.refresh_now();
                }
                Action::AffinityDialog(pid, name) => match process::get_affinity(pid) {
                    Ok(a) => {
                        self.dialog = Some(Dialog::Affinity {
                            pid,
                            name,
                            mask: a.process,
                            system: a.system,
                        })
                    }
                    Err(e) => self.report(tr("Could not read the processor affinity"), Err(e)),
                },
                Action::Efficiency { pids, on } => {
                    for (pid, name) in pids {
                        let r = process::set_efficiency(pid, on);
                        self.report(
                            &trf("Could not change efficiency mode for {0}", &[&name]),
                            r,
                        );
                    }
                    self.shared.refresh_now();
                }
                Action::Suspend(pid) => {
                    let r = process::suspend(pid);
                    self.report(tr("Could not suspend the process"), r);
                    self.shared.refresh_now();
                }
                Action::Resume(pid) => {
                    let r = process::resume(pid);
                    self.report(tr("Could not resume the process"), r);
                    self.shared.refresh_now();
                }
                Action::Dump(pid, name) => {
                    self.toast(trf("Writing a memory dump of {0}\u{2026}", &[&name]), false);
                    self.job(ctx, move || {
                        process::create_dump(pid, &name)
                            .map(|path| trf("Memory dump written to {0}", &[&path]))
                            .map_err(|e| {
                                trf("Could not write the memory dump of {0}: {1}", &[&name, &e])
                            })
                    });
                }
                Action::SwitchTo(hwnd) => sys::windows::switch_to(hwnd),
                Action::OpenLocation(path) => {
                    let r = shell::open_file_location(&path);
                    self.report(tr("Could not open the file location"), r);
                }
                Action::Properties(path) => {
                    let r = shell::show_properties(&path);
                    self.report(tr("Could not show the properties"), r);
                }
                Action::SearchOnline(q) => {
                    let r = shell::search_online(&q);
                    self.report(tr("Could not open the browser"), r);
                }
                Action::Copy(text) => ctx.copy_text(text),
                Action::GoToDetails(key) => {
                    self.tab = Tab::Details;
                    self.search.clear();
                    self.details.selected = Some(key);
                    self.details.reveal = true;
                }
                Action::GoToServices(pid) => {
                    self.tab = Tab::Services;
                    self.search.clear();
                    self.services.selected = snap
                        .services
                        .iter()
                        .find(|s| s.pid == pid)
                        .map(|s| s.name.clone());
                    self.services.reveal = true;
                }
                Action::ServiceStart(name) => self.job(ctx, move || {
                    services::start(&name)
                        .map(|_| trf("Started {0}", &[&name]))
                        .map_err(|e| trf("Could not start {0}: {1}", &[&name, &e]))
                }),
                Action::ServiceStop(name) => self.job(ctx, move || {
                    services::stop(&name)
                        .map(|_| trf("Stopped {0}", &[&name]))
                        .map_err(|e| trf("Could not stop {0}: {1}", &[&name, &e]))
                }),
                Action::ServiceRestart(name) => self.job(ctx, move || {
                    services::restart(&name)
                        .map(|_| trf("Restarted {0}", &[&name]))
                        .map_err(|e| trf("Could not restart {0}: {1}", &[&name, &e]))
                }),
                Action::OpenServicesConsole => {
                    let r = shell::run_task("services.msc", false);
                    self.report(tr("Could not open Services"), r);
                }
                Action::StartupSet(item, enabled) => {
                    if !item.key.is_empty() {
                        match startup::set_enabled(&item, enabled) {
                            Ok(()) => {}
                            Err(e) if item.source.needs_admin() && !self.elevated => self.toast(
                                trf("{0} starts for all users, so changing it needs administrator rights ({1}).", &[&item.name, &e]),
                                true,
                            ),
                            Err(e) => self.toast(trf("Could not change {0}: {1}", &[&item.name, &e]), true),
                        }
                    }
                    self.shared.reload_startup();
                }
                Action::Disconnect(session) => {
                    let r = users::disconnect(session);
                    self.report(tr("Could not disconnect the session"), r);
                    self.shared.refresh_lists();
                }
                Action::SignOff(session, user) => {
                    self.dialog = Some(Dialog::ConfirmSignOff { session, user })
                }
                Action::SendMessageDialog(session, user) => {
                    self.dialog = Some(Dialog::SendMessage {
                        session,
                        user,
                        title: String::new(),
                        text: String::new(),
                    })
                }
                Action::RunTaskDialog => {
                    self.dialog = Some(Dialog::RunTask {
                        command: String::new(),
                        admin: false,
                        error: None,
                        focus: true,
                    })
                }
                Action::ShowPerformance(sel) => {
                    self.tab = Tab::Performance;
                    self.perf.sel = sel;
                }
                Action::ClearHistory => self.shared.clear_history(),
                Action::SettingsChanged => self.apply_settings(ctx),
                Action::ReplaceTaskManager(on) => {
                    let result = if self.elevated {
                        shell::set_replace_task_manager(on).map(|()| self.takeover_changed(on))
                    } else {
                        // The one registry value involved needs administrator rights. A short
                        // elevated helper changes it (Windows asks for permission), so this
                        // window does not have to be restarted as administrator.
                        std::env::current_exe()
                            .map_err(|e| e.to_string())
                            .and_then(|exe| {
                                let mode = if on {
                                    "--taskmgr=use"
                                } else {
                                    "--taskmgr=restore"
                                };
                                shell::execute(&exe.to_string_lossy(), mode, Some("runas"), 0)
                            })
                            .map(|()| self.settings_page.expect(on))
                    };
                    if let Err(e) = result {
                        self.toast(
                            trf("Could not change the Task Manager registration: {0}", &[&e]),
                            true,
                        );
                    }
                    self.settings_page.invalidate();
                }
                Action::RestartElevated => match shell::restart_elevated() {
                    Ok(()) => {
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(e) => {
                        self.toast(trf("Could not restart as administrator: {0}", &[&e]), true)
                    }
                },
                Action::RefreshNow => self.shared.refresh_now(),
                Action::ClearFilter => self.search.clear(),
                Action::ShowShortcuts => self.dialog = Some(Dialog::Shortcuts),
                Action::DismissWelcome => {
                    self.settings.welcome_seen = true;
                    self.settings.save();
                }
                Action::ShowWelcome => {
                    self.settings.welcome_seen = false;
                    self.settings.save();
                    self.tab = Tab::Processes;
                }
                Action::DismissTakeoverPrompt => {
                    self.settings.takeover_prompt_dismissed = true;
                    self.settings.save();
                }
                Action::SetAutostart(on) => {
                    let r = shell::set_autostart(on);
                    self.report(tr("Could not change \"Start with Windows\""), r);
                    self.settings_page.invalidate();
                }
                Action::Install => {
                    // Setup runs as its own elevated process and starts the installed copy.
                    match std::env::current_exe()
                        .map_err(|e| e.to_string())
                        .and_then(|exe| {
                            shell::execute(&exe.to_string_lossy(), "--install", Some("runas"), 0)
                        }) {
                        Ok(()) => {
                            self.quitting = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => self.toast(trf("Setup was not started: {0}", &[&e]), true),
                    }
                }
                Action::Uninstall => {
                    let exe = crate::install::installed_exe();
                    match shell::execute(&exe.to_string_lossy(), "--uninstall", Some("runas"), 0) {
                        Ok(()) => {
                            self.quitting = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => self.toast(trf("Uninstall was not started: {0}", &[&e]), true),
                    }
                }
                Action::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Action::EndTaskForce(pids) => {
                    if !pids.is_empty() {
                        let elevated = self.elevated;
                        let shared = self.shared.clone();
                        self.job(ctx, move || {
                            let mut failed: Vec<String> = Vec::new();
                            for (pid, name) in pids {
                                if let Err(e) = process::terminate(pid) {
                                    failed.push(format!("{name} ({pid}): {e}"));
                                }
                            }
                            shared.refresh_now();
                            if failed.is_empty() {
                                Ok(String::new())
                            } else {
                                let hint = if elevated {
                                    ""
                                } else {
                                    tr(" Restarting as administrator may help.")
                                };
                                Err(trf("Could not end {0}.{1}", &[&failed.join("; "), &hint]))
                            }
                        });
                    }
                }
                Action::RestartExplorer => {
                    let shared = self.shared.clone();
                    self.job(ctx, move || {
                        let r = shell::restart_explorer();
                        shared.refresh_now();
                        r.map(|()| tr("Explorer restarted").to_string())
                            .map_err(|e| trf("Could not restart Explorer: {0}", &[&e]))
                    });
                }
                Action::ExportCsv {
                    default_name,
                    content,
                } => {
                    self.job(ctx, move || {
                        match shell::save_csv_file(&default_name, &content) {
                            Ok(Some(path)) => Ok(trf("Exported to {0}", &[&path.display()])),
                            Ok(None) => Ok(String::new()),
                            Err(e) => Err(trf("Could not export CSV: {0}", &[&e])),
                        }
                    });
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Chrome
    // -----------------------------------------------------------------------------------------

    fn nav_rail(&mut self, ui: &mut Ui, pal: &Palette, snap: &Snapshot, actions: &mut Vec<Action>) {
        let wide = !self.settings.nav_collapsed;
        let width = ui.available_width();
        ui.spacing_mut().item_spacing.y = 2.0;

        // Collapse toggle
        let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), pal.hover);
        }
        menu_icon(
            ui.painter(),
            Rect::from_min_size(rect.min, vec2(36.0, 36.0)),
            pal.text_dim,
        );
        if resp
            .on_hover_text(if wide {
                tr("Collapse navigation")
            } else {
                tr("Expand navigation")
            })
            .clicked()
        {
            self.settings.nav_collapsed = wide;
            self.settings.save();
        }
        ui.add_space(4.0);

        let item = |ui: &mut Ui, tab: Tab, current: &mut Tab| {
            let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
            let selected = *current == tab;
            if selected {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(6), pal.selected);
                let bar = Rect::from_min_size(pos2(rect.left(), rect.top() + 9.0), vec2(3.0, 18.0));
                ui.painter()
                    .rect_filled(bar, CornerRadius::same(2), pal.accent);
            } else if resp.hovered() {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(6), pal.hover);
            }
            let color = if selected { pal.text } else { pal.text_dim };
            nav_icon(
                ui.painter(),
                Rect::from_min_size(rect.min, vec2(36.0, 36.0)),
                tab,
                if selected { pal.accent } else { color },
            );
            if wide {
                ui.painter().text(
                    pos2(rect.left() + 44.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    tr(tab.title()),
                    FontId::proportional(13.5),
                    if selected { pal.text } else { color },
                );
            }
            let resp = if wide {
                resp
            } else {
                resp.on_hover_text(tr(tab.title()))
            };
            if resp.clicked() {
                *current = tab;
            }
        };
        for tab in Tab::PAGES {
            item(ui, tab, &mut self.tab);
        }

        // Bottom-up: settings, then the vitals strip above it.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            item(ui, Tab::Settings, &mut self.tab);
            ui.add_space(4.0);

            if self.vitals.0 != snap.seq {
                self.vitals = (snap.seq, performance::vitals(snap));
            }
            for v in self.vitals.1.iter().rev() {
                let color = pal.resource(v.resource);
                if wide {
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
                    if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(6), pal.hover);
                    }
                    let p = ui.painter();
                    p.text(
                        pos2(rect.left() + 10.0, rect.top() + 4.0),
                        Align2::LEFT_TOP,
                        v.label,
                        FontId::proportional(12.0),
                        pal.text_dim,
                    );
                    p.text(
                        pos2(rect.right() - 10.0, rect.top() + 3.0),
                        Align2::RIGHT_TOP,
                        &v.value,
                        FontId::new(12.5, theme::semibold()),
                        pal.text,
                    );
                    let spark = Rect::from_min_max(
                        pos2(rect.left() + 10.0, rect.top() + 21.0),
                        pos2(rect.right() - 10.0, rect.bottom() - 4.0),
                    );
                    paint_sparkline(p, spark, &v.hist, v.max, color, pal);
                    if resp
                        .on_hover_text(trf("{0}: {1} (open in Performance)", &[&v.label, &v.value]))
                        .clicked()
                    {
                        actions.push(Action::ShowPerformance(v.sel));
                    }
                } else {
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
                    paint_sparkline(
                        ui.painter(),
                        rect.shrink2(vec2(6.0, 3.0)),
                        &v.hist,
                        v.max,
                        color,
                        pal,
                    );
                    if resp
                        .on_hover_text(format!("{}: {}", v.label, v.value))
                        .clicked()
                    {
                        actions.push(Action::ShowPerformance(v.sel));
                    }
                }
            }
        });
    }

    fn pin_button(&mut self, ui: &mut Ui, pal: &Palette) {
        let pinned = self.settings.always_on_top;
        let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 26.0), Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, pinned, tr("Always on top"))
        });
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let (fill, stroke, fg) = if pinned {
                let fill = pal.accent.gamma_multiply(if pal.dark {
                    if resp.hovered() { 0.34 } else { 0.25 }
                } else if resp.hovered() {
                    0.22
                } else {
                    0.14
                });
                (fill, pal.accent, pal.accent)
            } else if resp.hovered() {
                (pal.hover, pal.axis, pal.text)
            } else {
                (pal.surface_alt, pal.border, pal.text_dim)
            };
            p.rect_filled(rect, CornerRadius::same(5), fill);
            p.rect_stroke(
                rect,
                CornerRadius::same(5),
                Stroke::new(1.0, stroke),
                StrokeKind::Inside,
            );
            paint_pin_icon(p, rect, fg, pinned);
            if resp.has_focus() {
                p.rect_stroke(
                    rect.expand(1.5),
                    CornerRadius::same(6),
                    Stroke::new(1.0, pal.accent),
                    StrokeKind::Outside,
                );
            }
        }
        if resp.on_hover_text(tr("Always on top")).clicked() {
            self.settings.always_on_top = !self.settings.always_on_top;
            let ctx = ui.ctx().clone();
            self.apply_window_level(&ctx);
            self.settings.save();
        }
    }

    fn status_bar(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        snap: &Snapshot,
        actions: &mut Vec<Action>,
    ) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let dim = |t: String| RichText::new(t).color(pal.text_dim).size(12.0);
            ui.label(dim(trf("{0} processes", &[&(snap.perf.cpu.processes.max(snap.procs.len() as u32))])));
            ui.label(dim(format!("CPU {:.0}%", snap.perf.cpu.usage)));
            ui.label(dim(trf("Memory {0}%", &[&format!("{:.0}", snap.perf.mem.used_pct())])));
            ui.label(dim(trf("Refresh cost {0} ms", &[&format!("{:.1}", snap.timings.avg_ms)])))
                .on_hover_text(tr("Average time one refresh of all data takes. Details are on the Settings page."));

            let paused = self.settings.update_speed == UpdateSpeed::Paused;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                // Compact Pause / Resume toggle button.
                let tip = if paused {
                    tr("Resume updates")
                } else {
                    tr("Pause updates")
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 20.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
                if ui.is_rect_visible(rect) {
                    let p = ui.painter();
                    if paused {
                        let fill = pal.serious.gamma_multiply(if pal.dark {
                            if resp.hovered() { 0.30 } else { 0.20 }
                        } else if resp.hovered() {
                            0.22
                        } else {
                            0.14
                        });
                        p.rect_filled(rect, CornerRadius::same(4), fill);
                    } else if resp.hovered() {
                        p.rect_filled(rect, CornerRadius::same(4), pal.hover);
                    }
                    let fg = if paused {
                        pal.serious
                    } else if resp.hovered() {
                        pal.text
                    } else {
                        pal.text_dim
                    };
                    let c = rect.center();
                    if paused {
                        p.add(Shape::convex_polygon(
                            vec![
                                pos2(c.x - 3.0, c.y - 4.5),
                                pos2(c.x + 4.5, c.y),
                                pos2(c.x - 3.0, c.y + 4.5),
                            ],
                            fg,
                            Stroke::NONE,
                        ));
                    } else {
                        p.rect_filled(
                            Rect::from_center_size(pos2(c.x - 2.4, c.y), vec2(2.2, 8.8)),
                            CornerRadius::same(1),
                            fg,
                        );
                        p.rect_filled(
                            Rect::from_center_size(pos2(c.x + 2.4, c.y), vec2(2.2, 8.8)),
                            CornerRadius::same(1),
                            fg,
                        );
                    }
                }
                if resp.on_hover_text(tip).clicked() {
                    if paused {
                        self.settings.update_speed = self.last_active_speed;
                        self.apply_update_speed();
                        self.shared.refresh_now();
                    } else {
                        self.last_active_speed = self.settings.update_speed;
                        self.settings.update_speed = UpdateSpeed::Paused;
                        self.apply_update_speed();
                    }
                    self.settings.save();
                }

                // Clickable update speed selector menu.
                let speed_text = tr(self.settings.update_speed.label());
                let galley = ui.painter().layout_no_wrap(
                    speed_text.to_string(),
                    FontId::proportional(12.0),
                    Color32::PLACEHOLDER,
                );
                let pad_x = 6.0;
                let arrow_w = 10.0;
                let w = (pad_x * 2.0 + galley.size().x + arrow_w).ceil();
                let (srect, sresp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
                if ui.is_rect_visible(srect) {
                    let p = ui.painter();
                    if sresp.hovered() {
                        p.rect_filled(srect, CornerRadius::same(4), pal.hover);
                    }
                    let fg = if paused {
                        pal.serious
                    } else if sresp.hovered() {
                        pal.text
                    } else {
                        pal.text_dim
                    };
                    p.galley(
                        pos2(srect.left() + pad_x, srect.center().y - galley.size().y * 0.5),
                        galley,
                        fg,
                    );
                    let ax = srect.right() - pad_x - 3.0;
                    let ay = srect.center().y;
                    p.add(Shape::line(
                        vec![
                            pos2(ax - 2.8, ay - 1.2),
                            pos2(ax, ay + 1.8),
                            pos2(ax + 2.8, ay - 1.2),
                        ],
                        Stroke::new(1.3, fg),
                    ));
                }
                let sresp = sresp.on_hover_text(tr("Update speed"));
                egui::Popup::menu(&sresp).show(|ui| {
                    for speed in UpdateSpeed::ALL {
                        let selected = self.settings.update_speed == speed;
                        if ui.selectable_label(selected, tr(speed.label())).clicked() {
                            let was_paused = self.settings.update_speed == UpdateSpeed::Paused;
                            self.settings.update_speed = speed;
                            self.apply_update_speed();
                            if was_paused && speed != UpdateSpeed::Paused {
                                self.shared.refresh_now();
                            }
                            self.settings.save();
                            ui.close();
                        }
                    }
                });

                if paused && ui.small_button(tr("Refresh now")).clicked() {
                    actions.push(Action::RefreshNow);
                }
            });

            if self.ctrl_frozen {
                status_pill(ui, pal, tr("Frozen (Ctrl)"), pal.accent, true);
            }
            if (self.tab == Tab::Processes && self.procs.is_sort_paused())
                || (self.tab == Tab::Details && self.details.is_sort_paused())
            {
                status_pill(ui, pal, tr("Sort paused"), pal.text_dim, false);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                self.update_badge(ui, pal);
                if self.elevated {
                    ui.label(dim(tr("Administrator").to_string()));
                } else if ui
                    .add(egui::Button::new(RichText::new(tr("Restart as administrator")).size(12.0)).frame(false))
                    .on_hover_text(tr("Needed for per-process network use, ending protected processes and changing services."))
                    .clicked()
                {
                    actions.push(Action::RestartElevated);
                }
            });
        });
    }

    /// Compact version & GitHub update indicator pinned at the bottom-right corner.
    fn update_badge(&mut self, ui: &mut Ui, pal: &Palette) {
        let ctx = ui.ctx().clone();
        let (label, color, dot, tip) = match &self.update_phase {
            UpdatePhase::Idle => (
                format!("v{}", env!("CARGO_PKG_VERSION")),
                pal.text_dim,
                false,
                tr("Check GitHub for updates").to_string(),
            ),
            UpdatePhase::Checking => (
                tr("Checking for updates\u{2026}").to_string(),
                pal.accent,
                false,
                tr("Check GitHub for updates").to_string(),
            ),
            UpdatePhase::Available(info) => (
                trf("Update v{0}", &[&info.version]),
                pal.accent,
                true,
                tr("New version available on GitHub. Click to download and install.").to_string(),
            ),
            UpdatePhase::Downloading {
                downloaded, total, ..
            } => {
                let text = if *total > 0 {
                    let pct = ((*downloaded as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                    trf("Downloading {0}%", &[&format!("{pct:.0}")])
                } else {
                    tr("Downloading\u{2026}").to_string()
                };
                (
                    text,
                    pal.accent,
                    true,
                    tr("New version available on GitHub. Click to download and install.")
                        .to_string(),
                )
            }
            UpdatePhase::Ready { info, .. } => (
                trf("Install v{0}", &[&info.version]),
                pal.accent,
                true,
                trf(
                    "Download complete. Ready to install {0}.",
                    &[&format!("v{}", info.version)],
                ),
            ),
        };

        let galley = ui
            .painter()
            .layout_no_wrap(label, FontId::proportional(12.0), color);
        let pad_x = 6.0;
        let dot_w = if dot { 10.0 } else { 0.0 };
        let w = (pad_x * 2.0 + dot_w + galley.size().x).ceil();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(rect, CornerRadius::same(4), pal.hover);
            }
            let mut tx = rect.left() + pad_x;
            if dot {
                p.circle_filled(pos2(tx + 3.0, rect.center().y), 3.0, pal.accent);
                tx += dot_w;
            }
            p.galley(
                pos2(tx, rect.center().y - galley.size().y * 0.5),
                galley,
                color,
            );
        }
        if resp.on_hover_text(tip).clicked() {
            match &self.update_phase {
                UpdatePhase::Idle => self.start_update_check(&ctx),
                UpdatePhase::Checking => {}
                UpdatePhase::Available(info) => {
                    let info = info.clone();
                    self.start_update_download(&ctx, info);
                }
                UpdatePhase::Downloading { .. } => {
                    self.update_modal = true;
                }
                UpdatePhase::Ready { path, .. } => {
                    let path = path.clone();
                    self.launch_update_installer(&ctx, &path);
                }
            }
        }
    }

    fn show_update_modal(&mut self, ctx: &egui::Context, pal: &Palette) {
        if !self.update_modal {
            return;
        }
        let mut close_modal = false;
        let mut cancel_download = false;
        let mut retry_install: Option<PathBuf> = None;
        let mut open_url: Option<String> = None;

        let modal = egui::Modal::new(egui::Id::unique("rtm-update-modal")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(strong(tr("Updating Rust Task Manager"), 17.0));
            ui.add_space(4.0);
            match &self.update_phase {
                UpdatePhase::Downloading {
                    info,
                    downloaded,
                    total,
                } => {
                    ui.label(
                        RichText::new(format!(
                            "v{} \u{2192} {}",
                            env!("CARGO_PKG_VERSION"),
                            info.tag
                        ))
                        .color(pal.accent)
                        .size(13.5),
                    );
                    ui.add_space(4.0);
                    let prog_text = if *total > 0 {
                        trf(
                            "Downloading {0} ({1} / {2})\u{2026}",
                            &[
                                &info.asset_name,
                                &widgets::fmt_bytes(*downloaded),
                                &widgets::fmt_bytes(*total),
                            ],
                        )
                    } else {
                        tr("Downloading\u{2026}").to_string()
                    };
                    ui.label(prog_text);
                    ui.add_space(4.0);
                    let frac = if *total > 0 {
                        (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                    if !info.notes.is_empty() {
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .max_height(140.0)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&info.notes).size(12.0).color(pal.text_dim),
                                    )
                                    .wrap(),
                                );
                            });
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button(tr("Hide")).clicked() {
                            close_modal = true;
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            cancel_download = true;
                        }
                        if ui.button(tr("Open on GitHub")).clicked() {
                            open_url = Some(info.html_url.clone());
                        }
                    });
                }
                UpdatePhase::Ready { info, path, error } => {
                    ui.label(trf(
                        "Download complete. Ready to install {0}.",
                        &[&info.tag],
                    ));
                    if let Some(e) = error {
                        ui.add_space(4.0);
                        ui.colored_label(pal.critical, e.as_str());
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if widgets::primary_button(ui, pal, tr("Install now")).clicked() {
                            retry_install = Some(path.clone());
                        }
                        if ui.button(tr("Open on GitHub")).clicked() {
                            open_url = Some(info.html_url.clone());
                        }
                        if ui.button(tr("Close")).clicked() {
                            close_modal = true;
                        }
                    });
                }
                _ => {
                    close_modal = true;
                }
            }
        });
        if modal.should_close() || close_modal {
            self.update_modal = false;
        }
        if cancel_download {
            self.update_cancel.store(true, Ordering::Relaxed);
        }
        if let Some(url) = open_url {
            let _ = shell::open_url(&url);
        }
        if let Some(path) = retry_install {
            self.launch_update_installer(ctx, &path);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, pal: &Palette, snap: &Snapshot) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut after: Option<AfterDialog> = None;
        let logical = snap.perf.cpu.logical;

        let modal = egui::Modal::new(egui::Id::unique("rtm-dialog")).show(ctx, |ui| {
            ui.set_width(if matches!(dialog, Dialog::Shortcuts) {
                500.0
            } else {
                430.0
            });
            match dialog {
                Dialog::RunTask { command, admin, error, focus } => {
                    ui.label(strong(tr("Run new task"), 17.0));
                    ui.add_space(4.0);
                    ui.label(tr("Type the name of a program, folder, document or Internet resource to open."));
                    ui.add_space(4.0);
                    let mut run = false;
                    ui.horizontal(|ui| {
                        ui.label(tr("Open:"));
                        let edit = ui.add(egui::TextEdit::singleline(command).desired_width(290.0));
                        if *focus {
                            edit.request_focus();
                            *focus = false;
                        }
                        if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            run = true;
                        }
                        if ui.button(tr("Browse\u{2026}")).clicked()
                            && let Some(path) = shell::browse_for_program() {
                                *command = if path.contains(' ') { format!("\"{path}\"") } else { path };
                            }
                    });
                    ui.checkbox(admin, tr("Create this task with administrative privileges"));
                    if let Some(e) = error {
                        ui.colored_label(pal.critical, e.as_str());
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!command.trim().is_empty(), egui::Button::new(tr("Run"))).clicked() {
                            run = true;
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            close = true;
                        }
                    });
                    if run && !command.trim().is_empty() {
                        match shell::run_task(command, *admin) {
                            Ok(()) => close = true,
                            Err(e) => *error = Some(e),
                        }
                    }
                }
                Dialog::ConfirmEnd { pids, tree, critical } => {
                    let what = if pids.len() == 1 { pids[0].1.clone() } else { trf("{0} processes", &[&pids.len()]) };
                    if *critical {
                        ui.label(strong(trf("End {0}? It is part of Windows.", &[&what]), 17.0));
                        ui.add_space(4.0);
                        ui.label(
                            tr("Ending a Windows system process can freeze or restart this PC straight away. \
                             Unsaved work in every open app would be lost."),
                        );
                    } else {
                        ui.label(strong(if *tree { trf("End the process tree of {0}?", &[&what]) } else { trf("End {0}?", &[&what]) }, 17.0));
                        ui.add_space(4.0);
                        ui.label(if *tree {
                            tr("This process and every process it started will be closed. Unsaved data will be lost.")
                        } else {
                            tr("Unsaved data in this program will be lost.")
                        });
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        // The safe choice comes first.
                        if ui.button(tr("Cancel")).clicked() {
                            close = true;
                        }
                        let label = if *critical { tr("End it anyway") } else if *tree { tr("End process tree") } else { tr("End process") };
                        if ui.button(label).clicked() {
                            let (pids, tree) = (pids.clone(), *tree);
                            let snap = snap.clone();
                            after = Some(Box::new(move |app: &mut App| app.end_processes(&snap, &pids, tree)));
                            close = true;
                        }
                    });
                }
                Dialog::Shortcuts => {
                    ui.label(strong(tr("Keyboard shortcuts"), 17.0));
                    ui.add_space(6.0);
                    egui::Grid::new("shortcuts").num_columns(2).spacing([28.0, 6.0]).show(ui, |ui| {
                        for (keys, what) in [
                            ("Ctrl+1 \u{2026} Ctrl+7", tr("Open a page (Processes \u{2026} Services)")),
                            ("Ctrl+Tab / Ctrl+Shift+Tab", tr("Next / previous page")),
                            ("Ctrl+F, /", tr("Filter list (or type directly on Processes)")),
                            ("Esc", tr("Clear the filter")),
                            ("Ctrl", tr("Hold to freeze updates")),
                            ("Delete", tr("End the selected task")),
                            ("Shift+Delete", tr("End selected task without confirmation")),
                            ("Ctrl+C / Ctrl+Shift+C", tr("Copy selected name / full details")),
                            ("Ctrl+N", tr("Run new task")),
                            ("F5", tr("Refresh now")),
                            ("F1", tr("Show this list")),
                            ("Ctrl+Q", tr("Quit completely (also leaves the tray)")),
                            (tr("Right-click a row"), tr("Everything you can do with it")),
                            (tr("Hover a name"), tr("What the program is and where it lives")),
                        ] {
                            ui.label(strong(keys, 13.0));
                            ui.label(what);
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                    if ui.button(tr("Close")).clicked() {
                        close = true;
                    }
                }
                Dialog::Affinity { pid, name, mask, system } => {
                    ui.label(strong(tr("Processor affinity"), 17.0));
                    ui.label(trf("Which processors may {0} ({1}) run on?", &[&name, &pid]));
                    ui.add_space(4.0);
                    let all = *mask & *system == *system;
                    let mut all_box = all;
                    if ui.checkbox(&mut all_box, tr("All processors")).changed() {
                        *mask = if all_box { *system } else { *system & system.wrapping_neg() };
                    }
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        egui::Grid::new("affinity").num_columns(4).spacing([18.0, 4.0]).show(ui, |ui| {
                            let mut shown = 0;
                            for cpu in 0..logical.min(64) {
                                let bit = 1u64 << cpu;
                                if *system & bit == 0 {
                                    continue;
                                }
                                let mut on = *mask & bit != 0;
                                if ui.checkbox(&mut on, format!("CPU {cpu}")).changed() {
                                    if on {
                                        *mask |= bit;
                                    } else {
                                        *mask &= !bit;
                                    }
                                }
                                shown += 1;
                                if shown % 4 == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(*mask != 0, egui::Button::new("OK")).clicked() {
                            let (pid, mask) = (*pid, *mask);
                            after = Some(Box::new(move |app: &mut App| {
                                let r = process::set_affinity(pid, mask);
                                app.report(tr("Could not set the processor affinity"), r);
                            }));
                            close = true;
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::SendMessage { session, user, title, text } => {
                    ui.label(strong(trf("Send a message to {0}", &[&user]), 17.0));
                    ui.add_space(4.0);
                    ui.label(tr("Message title"));
                    ui.add(egui::TextEdit::singleline(title).desired_width(f32::INFINITY));
                    ui.label(tr("Message"));
                    ui.add(egui::TextEdit::multiline(text).desired_rows(4).desired_width(f32::INFINITY));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!text.trim().is_empty(), egui::Button::new(tr("Send"))).clicked() {
                            let (session, title, text) = (*session, title.clone(), text.clone());
                            after = Some(Box::new(move |app: &mut App| {
                                let r = users::send_message(session, if title.is_empty() { tr("Message") } else { &title }, &text);
                                app.report(tr("Could not send the message"), r);
                            }));
                            close = true;
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::ConfirmSignOff { session, user } => {
                    ui.label(strong(trf("Sign off {0}?", &[&user]), 17.0));
                    ui.add_space(4.0);
                    ui.label(tr("All of this user's programs will be closed. Unsaved data will be lost."));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(tr("Sign off")).clicked() {
                            let session = *session;
                            after = Some(Box::new(move |app: &mut App| {
                                let r = users::sign_off(session);
                                app.report(tr("Could not sign off the user"), r);
                                app.shared.refresh_lists();
                            }));
                            close = true;
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        if modal.should_close() {
            close = true;
        }
        if close {
            self.dialog = None;
        }
        if let Some(f) = after {
            f(self);
        }
    }

    fn show_toasts(&mut self, ctx: &egui::Context, pal: &Palette) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -40.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, t) in self.toasts.iter().enumerate() {
                    let frame = egui::Frame::new()
                        .fill(pal.surface_alt)
                        .stroke(Stroke::new(
                            1.0,
                            if t.error { pal.critical } else { pal.border },
                        ))
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(12, 8));
                    let resp = frame
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            ui.horizontal_wrapped(|ui| {
                                if t.error {
                                    ui.label(strong(tr("Error"), 13.0).color(pal.critical));
                                }
                                ui.label(&t.text);
                            });
                        })
                        .response;
                    if resp
                        .interact(Sense::click())
                        .on_hover_text(tr("Click to dismiss"))
                        .clicked()
                    {
                        dismiss = Some(i);
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
        if let Some(next) = self.toasts.iter().map(|t| t.until).min() {
            ctx.request_repaint_after(
                next.saturating_duration_since(now) + Duration::from_millis(30),
            );
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.window_fill().to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let pal = Palette::of(&ctx);

        // Frame rate read-out for the Settings page: the UI should only draw when data or input arrives.
        self.frames += 1;
        let since = self.frames_at.0.elapsed().as_secs_f32();
        if since >= 5.0 {
            self.frames_at = (
                Instant::now(),
                self.frames,
                (self.frames - self.frames_at.1) as f32 / since,
            );
        }
        crate::ui::settings_page::FRAMES_PER_SEC.store(
            (self.frames_at.2 * 10.0) as u32,
            std::sync::atomic::Ordering::Relaxed,
        );

        // Tell the sampler we are visible and which page is showing, then take the latest data.
        // While Ctrl is held (outside text inputs and modals), freeze the displayed snapshot and
        // swap in the latest sample as soon as Ctrl is released.
        self.shared.ui_frame(self.tab);
        let typing = ctx.text_edit_focused();
        let no_modal = self.dialog.is_none() && !self.update_modal;
        self.ctrl_frozen =
            ctx.input(|i| i.modifiers.ctrl && !i.modifiers.alt) && !typing && no_modal;
        if !self.ctrl_frozen || self.snap.seq == 0 {
            self.snap = self.shared.snapshot();
        }
        let snap = self.snap.clone();
        widgets::SAMPLE_INTERVAL_MS.store(
            self.settings.update_speed.interval_ms(),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.icons.poll(&ctx);
        self.poll_updates(&ctx);
        while let Ok(result) = self.jobs_rx.try_recv() {
            match result {
                Ok(msg) if !msg.is_empty() => self.toast(msg, false),
                Ok(_) => {}
                Err(msg) => self.toast(msg, true),
            }
            self.shared.refresh_lists();
        }

        let mut actions: Vec<Action> = Vec::new();

        if self.start_hidden {
            if self.frames >= 2 {
                self.start_hidden = false;
                tray::park_hidden();
            } else {
                ctx.request_repaint();
            }
        }

        // Closing the window keeps the program running behind its tray/taskbar meter.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.settings.close_to_tray
            && (tray::is_active() || taskbar::is_active())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            tray::hide_main_window();
            if !self.settings.tray_hint_shown && tray::is_active() {
                self.settings.tray_hint_shown = true;
                self.settings.save();
                tray::balloon(
                    tr("Still running here"),
                    tr(
                        "Rust Task Manager keeps its meter in the taskbar corner. Click it to reopen, right-click to exit.",
                    ),
                );
            }
        }
        while let Ok(cmd) = self.tray_rx.try_recv() {
            match cmd {
                TrayCommand::Open(Some(tab)) => self.tab = tab,
                TrayCommand::Open(None) => {}
                TrayCommand::RunTask => actions.push(Action::RunTaskDialog),
                TrayCommand::SettingsUpdated => {
                    let disk = Settings::load();
                    self.settings.taskbar = disk.taskbar;
                    self.settings.meter_metrics = disk.meter_metrics;
                    self.settings.taskbar_dock = disk.taskbar_dock;
                    self.settings.taskbar_offset_x = disk.taskbar_offset_x;
                    let meter_active = self.settings.taskbar != TaskbarStyle::Off
                        && self.settings.meter_metrics.any();
                    self.shared.set_tray_active(meter_active);
                }
            }
        }
        // A change handed to the elevated helper: report it once Windows shows it.
        if self.settings_page.is_expecting() {
            match self.settings_page.poll_expected() {
                Some(Ok(ours)) => self.takeover_changed(ours),
                Some(Err(())) => {
                    self.toast(tr("The Task Manager registration was not changed."), true)
                }
                None => ctx.request_repaint_after(Duration::from_millis(500)),
            }
        }
        // Chinese, Japanese or Korean text on screen for the first time: load a font for it.
        if self.cjk_checked != snap.seq
            && self.cjk_loaded != (theme::SCRIPT_HAN_KANA | theme::SCRIPT_HANGUL)
        {
            self.cjk_checked = snap.seq;
            let needed = theme::scripts_needed(&snap);
            if needed & !self.cjk_loaded != 0 {
                self.cjk_loaded |= needed;
                theme::install_fonts(&ctx, self.cjk_loaded, &self.settings);
            }
        }

        let (
            page_key,
            ctrl_tab,
            ctrl_tab_rev,
            ctrl_n,
            ctrl_q,
            f1,
            ctrl_f,
            f5,
            del,
            shift_del,
            esc,
            slash_key,
            copy_name,
            copy_details,
            typed_text,
        ) = ctx.input(|i| {
            let page = [
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
            ]
            .iter()
            .position(|k| i.modifiers.command && i.key_pressed(*k));
            let tab_pressed = i.modifiers.command && !i.modifiers.alt && i.key_pressed(Key::Tab);
            let no_mods = !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command;
            let del = no_mods && !i.modifiers.shift && i.key_pressed(Key::Delete);
            // On Windows, `egui-winit` translates Shift+Delete (`is_cut_command`) into
            // `Event::Cut` and returns without emitting `Event::Key(Key::Delete)`.
            let shift_del = no_mods
                && i.modifiers.shift
                && (i.key_pressed(Key::Delete)
                    || i.events.iter().any(|e| matches!(e, egui::Event::Cut)));
            let slash = (no_mods && !i.modifiers.shift && i.key_pressed(Key::Slash))
                || (no_mods
                    && i.events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Text(t) if t == "/")));
            let copy_details = i.modifiers.command
                && i.modifiers.shift
                && !i.modifiers.alt
                && i.key_pressed(Key::C);
            let copy_name = !copy_details
                && (i.events.iter().any(|e| matches!(e, egui::Event::Copy))
                    || (i.modifiers.command
                        && !i.modifiers.shift
                        && !i.modifiers.alt
                        && i.key_pressed(Key::C)));
            let mut typed = String::new();
            if no_mods && !slash {
                for ev in &i.events {
                    if let egui::Event::Text(text) = ev
                        && !text.is_empty()
                        && text != "/"
                        && text.chars().all(|c| !c.is_control() && !c.is_whitespace())
                    {
                        typed.push_str(text);
                    }
                }
            }
            (
                page,
                tab_pressed && !i.modifiers.shift,
                tab_pressed && i.modifiers.shift,
                i.modifiers.command && i.key_pressed(Key::N),
                i.modifiers.command && i.key_pressed(Key::Q),
                i.key_pressed(Key::F1),
                i.modifiers.command && i.key_pressed(Key::F),
                i.key_pressed(Key::F5),
                del,
                shift_del,
                i.key_pressed(Key::Escape),
                slash,
                copy_name,
                copy_details,
                typed,
            )
        });
        if no_modal {
            if let Some(i) = page_key {
                self.tab = Tab::PAGES[i];
            } else if ctrl_tab {
                let pages = Tab::PAGES;
                self.tab = match pages.iter().position(|&t| t == self.tab) {
                    Some(idx) => pages[(idx + 1) % pages.len()],
                    None => pages[0],
                };
            } else if ctrl_tab_rev {
                let pages = Tab::PAGES;
                self.tab = match pages.iter().position(|&t| t == self.tab) {
                    Some(idx) => pages[(idx + pages.len() - 1) % pages.len()],
                    None => pages[pages.len() - 1],
                };
            }
            if ctrl_n {
                actions.push(Action::RunTaskDialog);
            }
            if f1 {
                actions.push(Action::ShowShortcuts);
            }
        }
        if ctrl_q {
            actions.push(Action::Quit);
        }
        if ctrl_f && no_modal {
            self.focus_search = true;
        }
        if f5 {
            actions.push(Action::RefreshNow);
        }
        if esc && no_modal && !self.search.is_empty() {
            self.search.clear();
        }
        let filterable = matches!(
            self.tab,
            Tab::Processes | Tab::AppHistory | Tab::Startup | Tab::Details | Tab::Services
        );
        let popup_open = egui::Popup::is_any_open(&ctx);
        if slash_key && filterable && no_modal && !typing && !popup_open {
            self.focus_search = true;
        } else if !typed_text.is_empty()
            && self.tab == Tab::Processes
            && no_modal
            && !typing
            && !popup_open
        {
            self.search.push_str(&typed_text);
            self.focus_search = true;
            self.move_search_cursor_end = true;
        }

        // Navigation rail ---------------------------------------------------------------------
        let rail = if self.settings.nav_collapsed {
            RAIL_NARROW
        } else {
            RAIL_WIDE
        };
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(rail)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.window)
                    .inner_margin(egui::Margin::same(8)),
            )
            .show(ui, |ui| self.nav_rail(ui, &pal, &snap, &mut actions));

        egui::Panel::bottom("status")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.window)
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 4,
                        bottom: 5,
                    }),
            )
            .show(ui, |ui| self.status_bar(ui, &pal, &snap, &mut actions));

        // Header: page title, filter box, page commands ----------------------------------------
        let search_lower = self.search.trim().to_lowercase();
        egui::Panel::top("header")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.surface)
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 12,
                        top: 10,
                        bottom: 8,
                    }),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(strong(tr(self.tab.title()), 20.0).color(pal.text));
                    ui.add_space(14.0);
                    if filterable {
                        let mut out = egui::TextEdit::singleline(&mut self.search)
                            .hint_text(tr("Filter by name, publisher or PID"))
                            .desired_width(250.0)
                            .show(ui);
                        if self.focus_search {
                            if self.move_search_cursor_end {
                                let end = egui::text::CCursor::new(self.search.chars().count());
                                out.state
                                    .cursor
                                    .set_char_range(Some(egui::text::CCursorRange::one(end)));
                                out.state.store(&ctx, out.response.id);
                            }
                            out.response.request_focus();
                        }
                    }
                    self.focus_search = false;
                    self.move_search_cursor_end = false;
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.pin_button(ui, &pal);
                        let mut env = Env {
                            snap: &snap,
                            pal,
                            icons: &mut self.icons,
                            settings: &mut self.settings,
                            actions: &mut actions,
                            search: &search_lower,
                            elevated: self.elevated,
                        };
                        match self.tab {
                            Tab::Processes => self.procs.toolbar(ui, &mut env),
                            Tab::Performance => {
                                if ui.button(tr("Run new task")).clicked() {
                                    env.actions.push(Action::RunTaskDialog);
                                }
                            }
                            Tab::AppHistory => self.history.toolbar(ui, &mut env),
                            Tab::Startup => self.startup.toolbar(ui, &mut env),
                            Tab::Users => self.users.toolbar(ui, &mut env),
                            Tab::Details => self.details.toolbar(ui, &mut env),
                            Tab::Services => self.services.toolbar(ui, &mut env),
                            Tab::Settings => {}
                        }
                    });
                });
            });

        // Page ---------------------------------------------------------------------------------
        let margin = if self.tab == Tab::Performance {
            egui::Margin::ZERO
        } else {
            egui::Margin {
                left: 10,
                right: 6,
                top: 0,
                bottom: 4,
            }
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal.surface).inner_margin(margin))
            .show(ui, |ui| {
                let mut env = Env {
                    snap: &snap,
                    pal,
                    icons: &mut self.icons,
                    settings: &mut self.settings,
                    actions: &mut actions,
                    search: if filterable { &search_lower } else { "" },
                    elevated: self.elevated,
                };
                if snap.seq == 0 {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(tr("Reading system information\u{2026}"))
                                .color(pal.text_dim),
                        )
                    });
                    return;
                }
                if !env.settings.welcome_seen {
                    if self.tab == Tab::Processes {
                        self.settings_page.welcome_card(ui, &pal, env.actions);
                    }
                } else if self.remind_takeover
                    && !env.settings.takeover_prompt_dismissed
                    && self.tab != Tab::Settings
                {
                    // Same inset as the page below it.
                    let side = if self.tab == Tab::Performance { 16 } else { 6 };
                    let inset = egui::Margin {
                        left: side,
                        right: 10,
                        top: 2,
                        bottom: 8,
                    };
                    self.settings_page.reminder(ui, &pal, env.actions, inset);
                }
                match self.tab {
                    Tab::Processes => {
                        if !typing && no_modal {
                            if shift_del {
                                self.procs.end_selected_force(&mut env);
                            } else if del {
                                self.procs.end_selected(&mut env);
                            }
                            if copy_details {
                                if let Some(text) = self.procs.selected_copy_details(&env) {
                                    env.actions.push(Action::Copy(text));
                                }
                            } else if copy_name
                                && let Some(text) = self.procs.selected_copy_name(&env)
                            {
                                env.actions.push(Action::Copy(text));
                            }
                        }
                        self.procs.show(ui, &mut env)
                    }
                    Tab::Performance => self.perf.show(ui, &mut env),
                    Tab::AppHistory => self.history.show(ui, &mut env),
                    Tab::Startup => self.startup.show(ui, &mut env),
                    Tab::Users => self.users.show(ui, &mut env),
                    Tab::Details => {
                        if !typing && no_modal {
                            if shift_del {
                                self.details.end_selected_force(&mut env);
                            } else if del {
                                self.details.end_selected(&mut env);
                            }
                            if copy_details {
                                if let Some(text) = self.details.selected_copy_details(&env) {
                                    env.actions.push(Action::Copy(text));
                                }
                            } else if copy_name
                                && let Some(text) = self.details.selected_copy_name(&env)
                            {
                                env.actions.push(Action::Copy(text));
                            }
                        }
                        self.details.show(ui, &mut env)
                    }
                    Tab::Services => self.services.show(ui, &mut env),
                    Tab::Settings => {
                        ui.add_space(0.0);
                        egui::Frame::new()
                            .inner_margin(egui::Margin {
                                left: 8,
                                right: 8,
                                top: 0,
                                bottom: 0,
                            })
                            .show(ui, |ui| {
                                self.settings_page.show(ui, &mut env);
                            });
                    }
                }
            });

        {
            let mut env = Env {
                snap: &snap,
                pal,
                icons: &mut self.icons,
                settings: &mut self.settings,
                actions: &mut actions,
                search: "",
                elevated: self.elevated,
            };
            self.details.columns_window(&ctx, &mut env);
        }
        self.dialogs(&ctx, &pal, &snap);
        self.show_update_modal(&ctx, &pal);
        self.show_toasts(&ctx, &pal);
        self.perform(&ctx, &snap, actions);
    }

    fn on_exit(&mut self) {
        taskbar::shutdown();
        tray::shutdown();
        self.settings.save();
        self.shared.quit();
        if let Some(h) = self.sampler_thread.take() {
            let _ = h.join();
        }
    }
}

/// Compact pill indicator for transient status bar states (Ctrl freeze, hover sort pause).
fn status_pill(ui: &mut Ui, pal: &Palette, text: &str, color: Color32, accent: bool) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(11.5), color);
    let pad_x = 7.0;
    let w = (pad_x * 2.0 + galley.size().x).ceil();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let (fill, stroke) = if accent {
            (
                color.gamma_multiply(if pal.dark { 0.24 } else { 0.14 }),
                color.gamma_multiply(0.60),
            )
        } else {
            (pal.hover, pal.border)
        };
        p.rect_filled(rect, CornerRadius::same(9), fill);
        p.rect_stroke(
            rect,
            CornerRadius::same(9),
            Stroke::new(1.0, stroke),
            StrokeKind::Inside,
        );
        p.galley(
            pos2(rect.left() + pad_x, rect.center().y - galley.size().y * 0.5),
            galley,
            color,
        );
    }
}

/// Crisp vector thumbtack glyph for the top-bar "Always on top" toggle.
fn paint_pin_icon(painter: &egui::Painter, rect: Rect, color: Color32, pinned: bool) {
    let c = rect.center();
    if pinned {
        painter.rect_filled(
            Rect::from_min_max(pos2(c.x - 3.5, c.y - 6.0), pos2(c.x + 3.5, c.y - 4.5)),
            CornerRadius::same(1),
            color,
        );
        painter.rect_filled(
            Rect::from_min_max(pos2(c.x - 2.3, c.y - 4.8), pos2(c.x + 2.3, c.y - 0.3)),
            CornerRadius::ZERO,
            color,
        );
        painter.rect_filled(
            Rect::from_min_max(pos2(c.x - 4.5, c.y - 0.5), pos2(c.x + 4.5, c.y + 1.3)),
            CornerRadius::same(1),
            color,
        );
        painter.line_segment(
            [pos2(c.x, c.y + 1.2), pos2(c.x, c.y + 6.3)],
            Stroke::new(1.6, color),
        );
    } else {
        let k = std::f32::consts::FRAC_1_SQRT_2;
        let pt = |x: f32, y: f32| pos2(c.x + (x - y) * k, c.y + (x + y) * k);
        let s = Stroke::new(1.4, color);
        painter.line_segment([pt(-3.4, -5.8), pt(3.4, -5.8)], s);
        painter.line_segment([pt(-2.2, -5.8), pt(-2.2, -0.4)], s);
        painter.line_segment([pt(2.2, -5.8), pt(2.2, -0.4)], s);
        painter.line_segment([pt(-4.4, 0.4), pt(4.4, 0.4)], s);
        painter.line_segment([pt(-2.2, -0.4), pt(-4.4, 0.4)], s);
        painter.line_segment([pt(2.2, -0.4), pt(4.4, 0.4)], s);
        painter.line_segment([pt(0.0, 0.4), pt(0.0, 6.2)], s);
    }
}
