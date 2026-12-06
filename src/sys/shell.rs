//! Shell integration: launching programs, Explorer, properties, dialogs, elevation.

use super::nt::{
    self, STATUS_INFO_LENGTH_MISMATCH, SYSTEM_PROCESS_INFORMATION, SystemProcessInformation,
};
use super::reg::Key;
use super::util::{Handle, err_msg, from_wide_buf, pcwstr, wide};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::System::Threading::{
    CreateMutexExW, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, SYNCHRONIZATION_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
    OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetShellWindow, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindowVisible, PostMessageW, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow,
    ShowWindowAsync,
};
use windows::core::{PCWSTR, PWSTR};

pub const WINDOW_TITLE: &str = "Rust Task Manager";
const IFEO_TASKMGR: &str =
    "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options\\taskmgr.exe";

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Remember the main window (taken from the windowing library when the window is created).
pub fn set_main_hwnd(hwnd: isize) {
    MAIN_HWND.store(hwnd, Ordering::Relaxed);
}

/// Our own top-level window (found by title if it was not registered, cached).
pub fn main_hwnd() -> HWND {
    let cached = MAIN_HWND.load(Ordering::Relaxed);
    if cached != 0 {
        return HWND(cached as *mut c_void);
    }
    let title = wide(WINDOW_TITLE);
    let hwnd = unsafe { FindWindowW(PCWSTR::null(), pcwstr(&title)) }.unwrap_or_default();
    if !hwnd.0.is_null() {
        MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    }
    hwnd
}

pub fn execute(file: &str, params: &str, verb: Option<&str>, mask: u32) -> Result<(), String> {
    let wfile = wide(file);
    let wparams = wide(params);
    let wverb = verb.map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | mask,
        hwnd: main_hwnd(),
        lpVerb: wverb.as_ref().map(|v| pcwstr(v)).unwrap_or(PCWSTR::null()),
        lpFile: pcwstr(&wfile),
        lpParameters: if params.is_empty() {
            PCWSTR::null()
        } else {
            pcwstr(&wparams)
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| err_msg(&e))
}

/// Split a command line into the program and its arguments (honours a quoted program path).
pub fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
        return (rest.to_string(), String::new());
    }
    // An unquoted path with spaces that exists as a whole (e.g. C:\Program Files\x\y.exe).
    if std::path::Path::new(cmd).exists() {
        return (cmd.to_string(), String::new());
    }
    match cmd.find(char::is_whitespace) {
        Some(pos) => (cmd[..pos].to_string(), cmd[pos..].trim().to_string()),
        None => (cmd.to_string(), String::new()),
    }
}

/// "Run new task": start a program, document or URL, optionally elevated.
pub fn run_task(command: &str, as_admin: bool) -> Result<(), String> {
    let (file, params) = split_command(&super::util::expand_env(command));
    if file.is_empty() {
        return Err(crate::i18n::tr(
            "Type the name of a program, folder, document or Internet resource.",
        )
        .into());
    }
    execute(
        &file,
        &params,
        if as_admin { Some("runas") } else { None },
        0,
    )
}

pub fn open_url(url: &str) -> Result<(), String> {
    execute(url, "", None, 0)
}

pub fn search_online(query: &str) -> Result<(), String> {
    let mut encoded = String::new();
    for b in query.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char)
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    open_url(&format!("https://www.bing.com/search?q={encoded}"))
}

/// Open Explorer with the file selected.
pub fn open_file_location(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(crate::i18n::tr("The file location of this item is not available.").into());
    }
    execute("explorer.exe", &format!("/select,\"{path}\""), None, 0)
}

/// Show the shell "Properties" dialog of a file.
pub fn show_properties(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(crate::i18n::tr("The file location of this item is not available.").into());
    }
    execute(path, "", Some("properties"), SEE_MASK_INVOKEIDLIST)
}

/// Standard "Open" dialog for the Run new task box.
pub fn browse_for_program() -> Option<String> {
    let mut file = vec![0u16; 2048];
    let filter: Vec<u16> = "Programs\0*.exe;*.com;*.bat;*.cmd;*.msc;*.lnk\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = wide("Browse");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: main_hwnd(),
        lpstrFilter: pcwstr(&filter),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: pcwstr(&title),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        let path = from_wide_buf(&file);
        (!path.is_empty()).then_some(path)
    } else {
        None
    }
}

/// Sanitize a suggested CSV file name for Windows file-system and common-dialog use.
fn sanitize_csv_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "export.csv".to_string()
    } else if trimmed
        .as_bytes()
        .last_chunk::<4>()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b".csv"))
    {
        trimmed.to_string()
    } else {
        format!("{trimmed}.csv")
    }
}

/// Open a native Windows "Save As" dialog filtered to `.csv` and write `content` to the chosen
/// path. Returns `Ok(None)` when the user cancels the dialog.
pub fn save_csv_file(default_name: &str, content: &str) -> Result<Option<PathBuf>, String> {
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let com_init =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let _com_guard = ComGuard(com_init);

    let safe_name = sanitize_csv_filename(default_name);
    let mut file = vec![0u16; 2048];
    let name_w: Vec<u16> = safe_name.encode_utf16().collect();
    let copy_len = name_w.len().min(file.len() - 1);
    file[..copy_len].copy_from_slice(&name_w[..copy_len]);

    let filter: Vec<u16> = "CSV files (*.csv)\0*.csv\0All files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = wide("Save CSV");
    let def_ext = wide("csv");

    // Only attach `main_hwnd()` as modal owner when invoked on the UI thread; passing a
    // cross-thread owner HWND to a Win32 common dialog can deadlock input queues.
    let candidate = main_hwnd();
    let owner = if !candidate.0.is_null()
        && unsafe { GetWindowThreadProcessId(candidate, None) } == unsafe { GetCurrentThreadId() }
    {
        candidate
    } else {
        HWND::default()
    };

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: pcwstr(&filter),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: pcwstr(&title),
        lpstrDefExt: pcwstr(&def_ext),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };

    if unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        let path_str = from_wide_buf(&file);
        if path_str.is_empty() {
            return Ok(None);
        }
        let path = PathBuf::from(path_str);
        std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Some(path))
    } else {
        let code = unsafe { CommDlgExtendedError() }.0;
        if code == 0 {
            Ok(None)
        } else {
            Err(format!("Save dialog error (0x{code:04X})"))
        }
    }
}

fn system_explorer_path() -> String {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    if len > 0 && len < buf.len() {
        format!("{}\\explorer.exe", String::from_utf16_lossy(&buf[..len]))
    } else {
        "explorer.exe".to_string()
    }
}

fn current_session_explorer_pids(session_id: u32) -> Vec<u32> {
    let mut buf: Vec<u8> = vec![0u8; 256 * 1024];
    let mut ret_len = 0u32;
    loop {
        let status = unsafe {
            nt::NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut ret_len,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let next = (ret_len as usize).max(buf.len() * 2) + 64 * 1024;
            buf.resize(next, 0);
            continue;
        }
        if status < 0 {
            return Vec::new();
        }
        break;
    }

    let mut pids = Vec::new();
    let mut offset = 0usize;
    while offset + size_of::<SystemProcessInformation>() <= buf.len() {
        let spi = unsafe { &*(buf.as_ptr().add(offset) as *const SystemProcessInformation) };
        let pid = spi.unique_process_id as u32;
        if pid > 4 && spi.session_id == session_id {
            let name = unsafe { spi.image_name.to_string_lossy() };
            if name.eq_ignore_ascii_case("explorer.exe") && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
        if spi.next_entry_offset == 0 {
            break;
        }
        offset = match offset.checked_add(spi.next_entry_offset as usize) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    pids
}

fn shell_window_pid() -> u32 {
    let hwnd = unsafe { GetShellWindow() };
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Cleanly restart the current session's Windows desktop shell (`explorer.exe`).
///
/// Requests a graceful shell exit first, terminates any remaining `explorer.exe` processes in the
/// current session, waits for shutdown, and relaunches `%SystemRoot%\explorer.exe` unless Windows
/// has already restored a fresh desktop shell.
pub fn restart_explorer() -> Result<(), String> {
    static RESTARTING: AtomicBool = AtomicBool::new(false);
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            RESTARTING.store(false, Ordering::Release);
        }
    }
    if RESTARTING.swap(true, Ordering::Acquire) {
        return Err("Explorer restart is already in progress.".into());
    }
    let _guard = Guard;

    let explorer_path = system_explorer_path();
    let mut session_id = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) }
        .map_err(|e| err_msg(&e))?;

    let old_pids = current_session_explorer_pids(session_id);
    let tray_class = wide("Shell_TrayWnd");
    let tray_hwnd = unsafe { FindWindowW(pcwstr(&tray_class), PCWSTR::null()) }.unwrap_or_default();
    let mut tray_pid = 0u32;
    if !tray_hwnd.0.is_null() {
        unsafe { GetWindowThreadProcessId(tray_hwnd, Some(&mut tray_pid)) };
    }

    // Acquire termination + wait handles up front so we do not strand the desktop halfway.
    let mut opened: Vec<(u32, Handle)> = Vec::with_capacity(old_pids.len());
    let mut first_err: Option<String> = None;
    for &pid in &old_pids {
        match unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(h) => opened.push((pid, Handle(h))),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(err_msg(&e));
                }
            }
        }
    }
    if !old_pids.is_empty() && opened.is_empty() {
        return Err(first_err.unwrap_or_else(|| "Could not access explorer.exe.".into()));
    }

    // Ask the desktop shell taskbar to exit cleanly (`WM_USER + 436` = 0x05B4) before forcing.
    const WM_EXIT_EXPLORER: u32 = 0x05B4;
    if !tray_hwnd.0.is_null()
        && let Some((_, shell_handle)) = opened.iter().find(|(pid, _)| *pid == tray_pid)
        && unsafe { PostMessageW(Some(tray_hwnd), WM_EXIT_EXPLORER, WPARAM(0), LPARAM(0)) }.is_ok()
    {
        unsafe { WaitForSingleObject(shell_handle.raw(), 2000) };
    }

    // Finish shutting down every remaining current-session explorer.exe process.
    let mut forced = false;
    for (_, handle) in &opened {
        if unsafe { WaitForSingleObject(handle.raw(), 0) } == WAIT_OBJECT_0 {
            continue;
        }
        forced = true;
        if let Err(e) = unsafe { TerminateProcess(handle.raw(), 1) }
            && first_err.is_none()
        {
            first_err = Some(err_msg(&e));
        }
        unsafe { WaitForSingleObject(handle.raw(), 3000) };
    }
    drop(opened);

    // After a forced termination Windows may auto-recover the desktop shell; avoid launching a
    // second Explorer window on top of it.
    if forced {
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            let new_pid = shell_window_pid();
            if new_pid != 0 && !old_pids.contains(&new_pid) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    } else {
        let new_pid = shell_window_pid();
        if new_pid != 0 && !old_pids.contains(&new_pid) {
            return Ok(());
        }
    }

    std::process::Command::new(&explorer_path)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Relaunch ourselves with a UAC prompt. On success the caller should exit.
pub fn restart_elevated() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    execute(
        &exe.to_string_lossy(),
        "--elevated-restart",
        Some("runas"),
        0,
    )
}

/// Returns false when another instance is already running (and brings it to the front).
///
/// Uses `CreateMutexExW` with `SYNCHRONIZATION_SYNCHRONIZE` (not `MUTEX_ALL_ACCESS`) so a
/// standard-user launch can open an elevated instance's mutex without `ERROR_ACCESS_DENIED`,
/// and accepts `WAIT_ABANDONED` so a crash in a previous instance never locks out future launches.
pub fn acquire_single_instance(wait_for_previous: bool) -> bool {
    let name = wide("Local\\RustTaskManager.SingleInstance");
    let wait_ms = if wait_for_previous { 8_000 } else { 0 };
    unsafe {
        match CreateMutexExW(
            None,
            pcwstr(&name),
            Default::default(),
            SYNCHRONIZATION_SYNCHRONIZE.0,
        ) {
            Ok(h) => {
                let guard = Handle(h);
                let waited = WaitForSingleObject(guard.raw(), wait_ms);
                if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
                    // Keep the owned mutex handle for the lifetime of the process.
                    std::mem::forget(guard);
                    return true;
                }
                drop(guard);
            }
            Err(_) => {
                // If opening the mutex fails (for example under a custom DACL), only treat it as
                // another running instance when a responsive window is actually present.
                let hwnd = main_hwnd();
                if hwnd.0.is_null() || IsHungAppWindow(hwnd).as_bool() {
                    return true;
                }
            }
        }
    }
    let hwnd = main_hwnd();
    if hwnd.0.is_null() {
        return false;
    }
    // A task manager must come up even when its other instance is frozen.
    if unsafe { IsHungAppWindow(hwnd).as_bool() } {
        return true;
    }
    // Activate the running instance from a helper thread and never wait long for it, so that
    // this process cannot hang on a window that stops answering.
    let raw = hwnd.0 as isize;
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || unsafe {
        let h = HWND(raw as *mut c_void);
        if !IsWindowVisible(h).as_bool() {
            // It was closed to the tray: bring it back.
            let _ = ShowWindowAsync(h, SW_SHOW);
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(std::time::Duration::from_millis(600));
    false
}

/// Path registered as the Task Manager replacement (IFEO "Debugger" of taskmgr.exe), if any.
pub fn task_manager_replacement() -> Option<String> {
    let key = Key::open(HKEY_LOCAL_MACHINE, IFEO_TASKMGR, KEY_READ | KEY_WOW64_64KEY)?;
    key.get_string("Debugger").filter(|s| !s.trim().is_empty())
}

/// Is *this* executable registered as the Task Manager replacement?
pub fn is_replacing_task_manager() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    replacement_is(&exe.to_string_lossy())
}

pub fn replacement_is(exe: &str) -> bool {
    task_manager_replacement()
        .map(|dbg| dbg.trim().trim_matches('"').eq_ignore_ascii_case(exe))
        .unwrap_or(false)
}

/// Make Ctrl+Shift+Esc (and every other way of starting taskmgr.exe) open `exe` instead of
/// Windows Task Manager, or undo that with `None`. Needs administrator rights.
///
/// This sets the "Debugger" value under Image File Execution Options for taskmgr.exe - the
/// documented hook that Process Explorer also uses. taskmgr.exe itself is not modified.
pub fn set_task_manager_replacement(exe: Option<&str>) -> Result<(), String> {
    match exe {
        Some(exe) => {
            let key = Key::create(
                HKEY_LOCAL_MACHINE,
                IFEO_TASKMGR,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
            )?;
            key.set_string("Debugger", &format!("\"{exe}\""))
        }
        None => match Key::open(
            HKEY_LOCAL_MACHINE,
            IFEO_TASKMGR,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
        ) {
            Some(key) => {
                if task_manager_replacement().is_some() {
                    key.delete_value("Debugger")
                } else {
                    Ok(())
                }
            }
            None => {
                if task_manager_replacement().is_some() {
                    Err("Access is denied.".into())
                } else {
                    Ok(())
                }
            }
        },
    }
}

pub fn set_replace_task_manager(enable: bool) -> Result<(), String> {
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        set_task_manager_replacement(Some(&exe.to_string_lossy()))
    } else {
        set_task_manager_replacement(None)
    }
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "RustTaskManager";

/// Command registered to start with Windows for the current user, if any.
pub fn autostart_command() -> Option<String> {
    Key::open(HKEY_CURRENT_USER, RUN_KEY, KEY_READ)?
        .get_string(RUN_VALUE)
        .filter(|s| !s.trim().is_empty())
}

pub fn autostart_enabled() -> bool {
    autostart_command().is_some()
}

/// Start with Windows (hidden, in the tray) for the current user.
pub fn set_autostart(enable: bool) -> Result<(), String> {
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let key = Key::create(HKEY_CURRENT_USER, RUN_KEY, KEY_SET_VALUE)?;
        key.set_string(RUN_VALUE, &format!("\"{}\" --tray", exe.to_string_lossy()))
    } else {
        match Key::open(HKEY_CURRENT_USER, RUN_KEY, KEY_SET_VALUE) {
            Some(key) if autostart_enabled() => key.delete_value(RUN_VALUE),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{sanitize_csv_filename, split_command};

    #[test]
    fn splits_program_and_arguments() {
        assert_eq!(
            split_command("notepad"),
            ("notepad".to_string(), String::new())
        );
        assert_eq!(
            split_command("  cmd /c echo hi "),
            ("cmd".to_string(), "/c echo hi".to_string())
        );
        assert_eq!(
            split_command("\"C:\\Program Files\\App\\app.exe\" --flag x"),
            (
                "C:\\Program Files\\App\\app.exe".to_string(),
                "--flag x".to_string()
            )
        );
    }

    #[test]
    fn sanitizes_csv_filenames() {
        assert_eq!(sanitize_csv_filename("processes"), "processes.csv");
        assert_eq!(sanitize_csv_filename("processes.CSV"), "processes.CSV");
        assert_eq!(
            sanitize_csv_filename("rtm:proc/list?.csv"),
            "rtm_proc_list_.csv"
        );
        assert_eq!(sanitize_csv_filename("   ...  "), "export.csv");
        // Multi-byte UTF-8 where byte length - 4 falls inside a code point must not panic.
        assert_eq!(sanitize_csv_filename("进程"), "进程.csv");
        assert_eq!(sanitize_csv_filename("进程.csv"), "进程.csv");
        assert_eq!(sanitize_csv_filename("日本語"), "日本語.csv");
    }
}
