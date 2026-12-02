//! Rust Task Manager - a replacement for the Windows Task Manager.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
compile_error!(
    "Rust Task Manager only builds for Windows targets (for example x86_64-pc-windows-msvc)."
);

mod app;
mod collector;
mod graphics;
mod i18n;
mod i18n_table;
mod install;
mod model;
mod settings;
mod slow;
mod sys;
mod taskbar;
mod tray;
mod ui;
mod updater;

use crate::i18n::trf;

/// If something goes wrong, leave a note behind instead of vanishing silently:
/// `%APPDATA%\RustTaskManager\crash.log` plus a message box.
fn install_crash_log() {
    std::panic::set_hook(Box::new(|info| {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let path = settings::data_dir().join("crash.log");
        let text = trf(
            "Rust Task Manager {0} stopped because of an internal error.\n\n{1}\n",
            &[&(env!("CARGO_PKG_VERSION")), &info],
        );
        let _ = std::fs::write(&path, &text);
        let shown = sys::util::wide(&trf(
            "{0}\nThis was saved to {1}",
            &[&text, &path.display()],
        ));
        let title = sys::util::wide(sys::shell::WINDOW_TITLE);
        unsafe {
            MessageBoxW(
                None,
                sys::util::pcwstr(&shown),
                sys::util::pcwstr(&title),
                MB_OK | MB_ICONERROR,
            );
        }
    }));
}

fn main() {
    install_crash_log();
    // Setup, messages and the window all speak the language chosen in Settings.
    i18n::set_language(settings::Settings::load().language);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--dump") {
        dump();
        return;
    }
    if args.iter().any(|a| a == "--install") {
        std::process::exit(install::install(&args));
    }
    if args.iter().any(|a| a == "--uninstall") {
        std::process::exit(install::uninstall(&args));
    }
    // `--taskmgr=use|restore`: started elevated by the window of a normal user to change the
    // one registry value that decides what Ctrl+Shift+Esc opens. Nothing else happens here.
    if let Some(mode) = args.iter().find_map(|a| a.strip_prefix("--taskmgr=")) {
        let done = match mode {
            "use" => sys::shell::set_replace_task_manager(true),
            "restore" => sys::shell::set_replace_task_manager(false),
            _ => Err(String::new()),
        };
        std::process::exit(if done.is_ok() { 0 } else { 1 });
    }
    // When registered as the Task Manager replacement, Windows passes the path of
    // taskmgr.exe (and its arguments) on our command line; those are simply ignored.
    let elevated_restart = args
        .iter()
        .any(|a| a == "--elevated-restart" || a == "--after-setup");
    if !sys::shell::acquire_single_instance(elevated_restart) {
        return;
    }
    let mut opts = app::Options {
        start_hidden: args.iter().any(|a| a == "--tray"),
        software_rendering: args.iter().any(|a| a == "--software"),
        ..Default::default()
    };
    for a in &args {
        if let Some(page) = a.strip_prefix("--page=") {
            opts.page = settings::Tab::PAGES
                .iter()
                .chain(std::iter::once(&settings::Tab::Settings))
                .copied()
                .find(|t| {
                    t.title()
                        .replace(' ', "")
                        .eq_ignore_ascii_case(&page.replace(['-', ' '], ""))
                });
        } else if let Some(theme) = a.strip_prefix("--theme=") {
            opts.theme = match theme.to_ascii_lowercase().as_str() {
                "light" => Some(settings::ThemePref::Light),
                "dark" => Some(settings::ThemePref::Dark),
                _ => None,
            };
        }
    }
    app::run(opts);
}

/// `rtm --dump`: print one sample as text (diagnostics, no window).
fn dump() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let t0 = std::time::Instant::now();
    let mut sampler = collector::Sampler::new(1000);
    let demand = collector::Demand::everything();
    let first = sampler.sample(demand, true);
    println!(
        "First sample ready after {:.1} ms ({} processes, {} awaiting details)",
        t0.elapsed().as_secs_f64() * 1000.0,
        first.procs.len(),
        first.timings.pending_details
    );
    let mut snap = first;
    let mut slices = 0;
    while sampler.pending_details() > 0 {
        if let Some(next) = sampler.refine(&snap) {
            snap = next;
        }
        slices += 1;
    }
    println!(
        "All process details resolved after {:.1} ms ({slices} slices)",
        t0.elapsed().as_secs_f64() * 1000.0
    );
    sampler.reload_startup();
    std::thread::sleep(std::time::Duration::from_millis(1000));
    sampler.sample(demand, false);
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let s = sampler.sample(demand, true);
    println!("Steady-state sample: {:.2} ms total", s.timings.total_ms);
    for (name, ms) in &s.timings.parts {
        println!("   {name:<28} {ms:>8.3} ms");
    }
    let mb = |b: u64| b as f64 / 1048576.0;

    println!(
        "Rust Task Manager {} - elevated: {}",
        env!("CARGO_PKG_VERSION"),
        sys::process::is_elevated()
    );
    let c = &s.perf.cpu;
    println!(
        "CPU: {} | {:.1}% (kernel {:.1}%) | {:.2} GHz (base {:.2}) | sockets {} cores {} logical {} | virt {:?}",
        c.name,
        c.usage,
        c.kernel,
        c.speed_mhz / 1000.0,
        c.base_mhz / 1000.0,
        c.sockets,
        c.cores,
        c.logical,
        c.virtualization
    );
    println!(
        "     caches L1 {} KB, L2 {} KB, L3 {} KB | processes {} threads {} handles {} | up {} s",
        c.l1_bytes / 1024,
        c.l2_bytes / 1024,
        c.l3_bytes / 1024,
        c.processes,
        c.threads,
        c.handles,
        c.uptime_secs
    );
    println!(
        "     per core: {:?}",
        c.per_core
            .iter()
            .map(|v| v.round() as i32)
            .collect::<Vec<_>>()
    );
    let m = &s.perf.mem;
    println!(
        "Memory: {:.0}/{:.0} MB in use ({:.0}%), committed {:.0}/{:.0} MB, cached {:.0} MB, paged {:.0} MB, non-paged {:.0} MB, lists {:?}",
        mb(m.in_use()),
        mb(m.total),
        m.used_pct(),
        mb(m.committed),
        mb(m.commit_limit),
        mb(m.cached),
        mb(m.paged_pool),
        mb(m.nonpaged_pool),
        m.lists
    );
    println!(
        "        speed {} MHz, slots {}/{}, form '{}', hw reserved {:.0} MB",
        m.speed_mhz,
        m.slots_used,
        m.slots_total,
        m.form_factor,
        mb(m.hw_reserved)
    );
    for d in &s.perf.disks {
        println!(
            "{}: '{}' {} | {:.1} GB | active {:.0}% | R {:.0} KB/s W {:.0} KB/s | {:.1} ms | perf={} sys={} page={}",
            d.title(),
            d.model,
            d.kind,
            d.capacity as f64 / 1e9,
            d.active_pct,
            d.read_bps / 1024.0,
            d.write_bps / 1024.0,
            d.response_ms,
            d.has_perf,
            d.system_disk,
            d.page_file
        );
    }
    for n in &s.perf.nets {
        println!(
            "Net {} [{}] '{}' | S {:.1} Kbps R {:.1} Kbps | v4 {:?} v6 {:?} | link {} Mbps",
            n.alias,
            n.kind,
            n.adapter,
            n.send_bps / 1000.0,
            n.recv_bps / 1000.0,
            n.ipv4,
            n.ipv6,
            n.link_bps / 1_000_000
        );
    }
    for g in &s.perf.gpus {
        println!(
            "GPU {}: {} | {:.0}% | dedicated {:.0}/{:.0} MB shared {:.0}/{:.0} MB | driver {} {} | counters={} engines={:?}",
            g.index,
            g.name,
            g.usage,
            mb(g.dedicated_used),
            mb(g.dedicated_total),
            mb(g.shared_used),
            mb(g.shared_total),
            g.driver_version,
            g.driver_date,
            g.has_counters,
            g.engines
                .iter()
                .map(|e| (&e.name, e.usage))
                .collect::<Vec<_>>()
        );
    }
    println!(
        "Users: {:?}",
        s.users
            .iter()
            .map(|u| (&u.user, u.session_id, u.active))
            .collect::<Vec<_>>()
    );
    println!(
        "Services: {} (running {})",
        s.services.len(),
        s.services
            .iter()
            .filter(|x| x.state == model::ServiceState::Running)
            .count()
    );
    for sv in s.services.iter().take(5) {
        println!(
            "   {} | {} | {:?} | pid {} | group '{}' | {}",
            sv.name, sv.display, sv.state, sv.pid, sv.group, sv.start_type
        );
    }
    println!(
        "Startup items: {} (BIOS time {:?})",
        s.startup.items.len(),
        s.startup.bios_time_ms
    );
    for it in s.startup.items.iter().take(8) {
        println!(
            "   {} | {} | enabled={} | {} | {}",
            it.name,
            it.publisher,
            it.enabled,
            it.source.label(),
            it.command
        );
    }
    println!("Net tracing: {}", s.net_tracing);
    sampler.shutdown();
    println!("Processes: {}", s.procs.len());
    let mut procs: Vec<&model::Proc> = s.procs.iter().collect();
    procs.sort_by_key(|p| std::cmp::Reverse(p.mem));
    println!(
        "{:>6} {:>6} {:<28} {:>6} {:>9} {:>4} {:>5} {:<10} {:<12} {:<5} {:<12} Description / windows",
        "PID", "PPID", "Name", "CPU%", "Mem MB", "Thr", "Hnd", "Kind", "User", "Arch", "Priority"
    );
    for p in procs.iter().take(40) {
        println!(
            "{:>6} {:>6} {:<28} {:>6.1} {:>9.1} {:>4} {:>5} {:<10} {:<12} {:<5} {:<12} {} {:?}",
            p.pid,
            p.ppid,
            p.name,
            p.cpu,
            mb(p.mem),
            p.threads,
            p.handles,
            format!("{:?}", p.kind),
            p.user,
            p.arch.label(),
            p.priority.label(),
            p.description,
            p.windows
                .iter()
                .map(|w| w.title.to_string())
                .collect::<Vec<_>>()
        );
    }
}
