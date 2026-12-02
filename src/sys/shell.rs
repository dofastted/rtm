//! Shell integration: launching programs, Explorer, properties, dialogs, elevation.

use super::reg::Key;
use super::util::{err_msg, from_wide_buf, pcwstr, wide};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY,
};
use windows::Win32::System::Threading::{
    CreateMutexExW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsHungAppWindow, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
    SetForegroundWindow, ShowWindowAsync,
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
    let wait_ms = if wait_for_previous { 3_000 } else { 0 };
    unsafe {
        match CreateMutexExW(
            None,
            pcwstr(&name),
            Default::default(),
            SYNCHRONIZATION_SYNCHRONIZE.0,
        ) {
            Ok(h) => {
                let guard = super::util::Handle(h);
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
    use super::split_command;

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
}
