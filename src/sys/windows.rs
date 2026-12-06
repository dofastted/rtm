//! Top-level application windows (what Task Manager lists under "Apps") and main-window Win32
//! DPI subclassing workaround for `winit 0.30.x`.

use crate::model::AppWindow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWLP_WNDPROC,
    GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindowVisible, SW_RESTORE, SWP_NOMOVE, SWP_NOSIZE,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WINDOWPOS, WM_DPICHANGED, WM_NCDESTROY,
    WM_WINDOWPOSCHANGING, WNDPROC,
};
use windows::core::BOOL;

const WS_EX_TOOLWINDOW: isize = 0x0000_0080;

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    unsafe {
        let out = &mut *(lparam.0 as *mut HashMap<u32, Vec<AppWindow>>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER)
            && !owner.0.is_null()
        {
            return BOOL(1);
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW != 0 {
            return BOOL(1);
        }
        let mut title = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut title);
        if len <= 0 {
            return BOOL(1);
        }
        // UWP apps keep invisible ("cloaked") windows around.
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            4,
        )
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }
        let mut class = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..clen]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        out.entry(pid).or_default().push(AppWindow {
            hwnd: hwnd.0 as isize,
            title: Arc::from(String::from_utf16_lossy(&title[..len as usize]).as_str()),
            hung: IsHungAppWindow(hwnd).as_bool(),
        });
        BOOL(1)
    }
}

/// Visible, unowned top-level windows grouped by owning process id.
pub fn app_windows() -> HashMap<u32, Vec<AppWindow>> {
    let mut map: HashMap<u32, Vec<AppWindow>> = HashMap::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

/// Bring a window to the foreground ("Switch to").
pub fn switch_to(hwnd: isize) {
    unsafe {
        let h = HWND(hwnd as *mut c_void);
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

// ---------------------------------------------------------------------------------------------
// Mixed-DPI multi-monitor fix for `winit 0.30.13`
// ---------------------------------------------------------------------------------------------
//
// In `winit 0.30.13`, the Win32 `WM_DPICHANGED` handler ignores Windows' `suggested_rect` sizing
// and checks `MonitorFromWindow(hwnd)` (which still points to the *old* monitor during a move or
// `Win+Shift+Arrow` transition). That causes winit to nudge the window back onto the monitor seam,
// triggering recursive `WM_DPICHANGED` ping-ponging, runaway surface resizes, and DX12/wgpu
// staging buffer crashes.
//
// Subclassing the main window lets winit still receive `WM_DPICHANGED` (so its internal
// `scale_factor` and `egui-winit`'s `pixels_per_point` stay in sync), while overriding the
// subsequent `WM_WINDOWPOSCHANGING` from winit's `SetWindowPos` call with Windows' exact
// `suggested_rect` and blocking re-entrant `WM_DPICHANGED` loops.

#[derive(Clone, Copy)]
struct SubclassEntry {
    orig_proc: WNDPROC,
    max_side: i32,
}

thread_local! {
    static SUBCLASSES: RefCell<HashMap<isize, SubclassEntry>> = RefCell::new(HashMap::new());
    static DPI_DEPTH: Cell<u32> = const { Cell::new(0) };
    static PENDING_DPI_RECT: Cell<Option<(isize, RECT)>> = const { Cell::new(None) };
}

struct DpiGuard {
    prev_pending: Option<(isize, RECT)>,
}

impl Drop for DpiGuard {
    fn drop(&mut self) {
        PENDING_DPI_RECT.set(self.prev_pending);
        DPI_DEPTH.set(DPI_DEPTH.get().saturating_sub(1));
    }
}

fn sanitize_dpi_rect(rect: RECT, max_side: i32) -> Option<RECT> {
    let w = rect.right.saturating_sub(rect.left);
    let h = rect.bottom.saturating_sub(rect.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let limit = max_side.max(1024);
    let clamped_w = w.min(limit);
    let clamped_h = h.min(limit);
    Some(RECT {
        left: rect.left,
        top: rect.top,
        right: rect.left.saturating_add(clamped_w),
        bottom: rect.top.saturating_add(clamped_h),
    })
}

fn apply_pending_dpi_rect(wp: &mut WINDOWPOS, rect: RECT) -> bool {
    let no_move_or_size = SWP_NOMOVE.0 | SWP_NOSIZE.0;
    if (wp.flags.0 & no_move_or_size) == no_move_or_size {
        return false;
    }
    wp.x = rect.left;
    wp.y = rect.top;
    wp.cx = rect.right.saturating_sub(rect.left);
    wp.cy = rect.bottom.saturating_sub(rect.top);
    wp.flags.0 &= !no_move_or_size;
    true
}

fn clamp_windowpos_size(wp: &mut WINDOWPOS, max_side: i32) {
    if (wp.flags.0 & SWP_NOSIZE.0) != 0 {
        return;
    }
    let limit = max_side.max(1024);
    if wp.cx > limit {
        wp.cx = limit;
    }
    if wp.cy > limit {
        wp.cy = limit;
    }
}

unsafe extern "system" fn dpi_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let key = hwnd.0 as isize;
    let entry = SUBCLASSES.with(|map| map.borrow().get(&key).copied());
    let Some(entry) = entry else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_DPICHANGED => {
            if DPI_DEPTH.get() > 0 {
                // Block re-entrant DPI ping-ponging while applying a DPI transition.
                return LRESULT(0);
            }
            let suggested = if lparam.0 != 0 {
                let raw = unsafe { *(lparam.0 as *const RECT) };
                sanitize_dpi_rect(raw, entry.max_side)
            } else {
                None
            };
            DPI_DEPTH.set(DPI_DEPTH.get() + 1);
            let prev_pending = PENDING_DPI_RECT.replace(suggested.map(|r| (key, r)));
            let _guard = DpiGuard { prev_pending };
            unsafe { CallWindowProcW(entry.orig_proc, hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
                if let Some((target, rect)) = PENDING_DPI_RECT.get()
                    && target == key
                    && apply_pending_dpi_rect(wp, rect)
                {
                    PENDING_DPI_RECT.set(None);
                }
                clamp_windowpos_size(wp, entry.max_side);
            }
            unsafe { CallWindowProcW(entry.orig_proc, hwnd, msg, wparam, lparam) }
        }
        WM_NCDESTROY => {
            SUBCLASSES.with(|map| {
                map.borrow_mut().remove(&key);
            });
            if let Some(orig) = entry.orig_proc {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, orig as usize as isize);
                }
            }
            unsafe { CallWindowProcW(entry.orig_proc, hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { CallWindowProcW(entry.orig_proc, hwnd, msg, wparam, lparam) },
    }
}

/// Install the Win32 `WM_DPICHANGED` fix on our main window (`hwnd`), clamping window dimensions
/// to `max_texture_side` so mixed-DPI monitor transitions never produce runaway swapchain sizes.
pub fn install_dpi_fix(hwnd: isize, max_texture_side: u32) {
    if hwnd == 0 {
        return;
    }
    let already = SUBCLASSES.with(|map| map.borrow().contains_key(&hwnd));
    if already {
        return;
    }
    let h = HWND(hwnd as *mut c_void);
    let max_side = (max_texture_side as i32).clamp(2048, 16_384);
    let prev = unsafe {
        SetWindowLongPtrW(
            h,
            GWLP_WNDPROC,
            dpi_subclass_proc as *const () as usize as isize,
        )
    };
    if prev == 0 {
        return;
    }
    let orig_proc: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(prev) };
    SUBCLASSES.with(|map| {
        map.borrow_mut().insert(
            hwnd,
            SubclassEntry {
                orig_proc,
                max_side,
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::{apply_pending_dpi_rect, clamp_windowpos_size, sanitize_dpi_rect};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WINDOWPOS,
    };

    #[test]
    fn sanitize_dpi_rect_rejects_empty_and_clamps_runaway_sizes() {
        assert!(
            sanitize_dpi_rect(
                RECT {
                    left: 100,
                    top: 100,
                    right: 100,
                    bottom: 400
                },
                8192
            )
            .is_none()
        );
        let r = sanitize_dpi_rect(
            RECT {
                left: 1920,
                top: 0,
                right: 1920 + 12_000,
                bottom: 9_000,
            },
            8192,
        )
        .unwrap();
        assert_eq!(
            (r.left, r.top, r.right - r.left, r.bottom - r.top),
            (1920, 0, 8192, 8192)
        );
    }

    #[test]
    fn apply_pending_dpi_rect_overrides_move_resize_but_skips_zorder_only() {
        let target = RECT {
            left: 3840,
            top: 120,
            right: 3840 + 1080,
            bottom: 120 + 720,
        };
        let mut z_only = WINDOWPOS {
            flags: SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            x: 10,
            y: 20,
            cx: 300,
            cy: 400,
            ..Default::default()
        };
        assert!(!apply_pending_dpi_rect(&mut z_only, target));
        assert_eq!(
            (z_only.x, z_only.y, z_only.cx, z_only.cy),
            (10, 20, 300, 400)
        );

        let mut move_resize = WINDOWPOS {
            flags: SWP_NOZORDER | SWP_NOACTIVATE,
            x: 2000,
            y: 50,
            cx: 2160,
            cy: 1440,
            ..Default::default()
        };
        assert!(apply_pending_dpi_rect(&mut move_resize, target));
        assert_eq!(
            (move_resize.x, move_resize.y, move_resize.cx, move_resize.cy),
            (3840, 120, 1080, 720)
        );
    }

    #[test]
    fn clamp_windowpos_size_caps_oversized_surface_dimensions() {
        let mut wp = WINDOWPOS {
            flags: SET_WINDOW_POS_FLAGS(0),
            cx: 15_000,
            cy: 9_500,
            ..Default::default()
        };
        clamp_windowpos_size(&mut wp, 8192);
        assert_eq!((wp.cx, wp.cy), (8192, 8192));

        let mut nosize = WINDOWPOS {
            flags: SWP_NOSIZE,
            cx: 15_000,
            cy: 9_500,
            ..Default::default()
        };
        clamp_windowpos_size(&mut nosize, 8192);
        assert_eq!((nosize.cx, nosize.cy), (15_000, 9_500));
    }
}
