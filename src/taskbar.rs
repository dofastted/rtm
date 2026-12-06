//! Embedded live status bar on the Windows taskbar.
//!
//! Renders selected system metrics (Network, CPU, GPU, Memory, Disk) directly over an open area of
//! the Windows 10 / 11 taskbar using a per-pixel-alpha layered Win32 window (`UpdateLayeredWindow`)
//! with smooth value transitions, animated sparklines / level bars, automatic light/dark taskbar
//! theme matching, fullscreen auto-hide, horizontal drag positioning, a live hover detail popup,
//! and a right-click menu.

use crate::collector::Shared;
use crate::i18n::tr;
use crate::model::{HISTORY_LEN, Snapshot};
use crate::settings::{
    DEFAULT_FONT_FAMILY, DEFAULT_TASKBAR_FONT_SIZE, FontWeight, MeterMetrics, Settings, Tab,
    TaskbarClickAction, TaskbarDock, TaskbarStyle, strip_font_weight_suffix,
};
use crate::sys::reg::Key;
use crate::sys::shell;
use crate::sys::util::{from_wide_buf, pcwstr, wide};
use crate::tray::{self, TrayCommand};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_NCRENDERING_POLICY,
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EnumFontFamiliesExW, FF_SWISS, GdiFlush, GetDC,
    GetDeviceCaps, GetMonitorInfoW, HBITMAP, HDC, HFONT, HGDIOBJ, LOGFONTW, LOGPIXELSX,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_TT_PRECIS, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, TRUETYPE_FONTTYPE,
    ValidateRect,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW, GW_HWNDPREV, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindow, GetWindowRect, HWND_TOPMOST,
    IDC_ARROW, IsWindowVisible, KillTimer, LoadCursorW, MA_NOACTIVATE, MF_CHECKED, MF_GRAYED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSENDCHANGING,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetMenuDefaultItem, SetTimer, SetWindowPos,
    ShowWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WM_APP, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCPAINT,
    WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::PCWSTR;

const WM_REFRESH: u32 = WM_APP + 10;
const WM_SHUTDOWN: u32 = WM_APP + 11;

const TIMER_ANIM: usize = 1;
const TIMER_DOCK: usize = 2;
const TIMER_HOVER: usize = 3;

const ANIM_DURATION_MS: f32 = 220.0;
const ANIM_FRAME_MS: u32 = 33;
const DOCK_POLL_MS: u32 = 600;
const HOVER_POLL_MS: u32 = 90;
const TIP_DELAY_MS: u128 = 320;
const DRAG_THRESHOLD_PX: i32 = 5;

const CMD_OPEN: usize = 1;
const CMD_PERFORMANCE: usize = 2;
const CMD_RUN: usize = 3;
const CMD_STYLE_GRAPH: usize = 10;
const CMD_STYLE_BARS: usize = 11;
const CMD_METRIC_NET: usize = 20;
const CMD_METRIC_CPU: usize = 21;
const CMD_METRIC_GPU: usize = 22;
const CMD_METRIC_MEM: usize = 23;
const CMD_METRIC_DISK: usize = 24;
const CMD_RESET_POS: usize = 30;
const CMD_HIDE_BAR: usize = 31;
const CMD_DOCK_RIGHT: usize = 32;
const CMD_DOCK_LEFT: usize = 33;
const CMD_AUTOSTART: usize = 40;
const CMD_EXIT: usize = 50;

static BAR_HWND: AtomicIsize = AtomicIsize::new(0);
static STYLE: AtomicU8 = AtomicU8::new(1);
static METRICS: AtomicU8 = AtomicU8::new(0x1f);
static DOCK: AtomicU8 = AtomicU8::new(0);
static OFFSET_X: AtomicI32 = AtomicI32::new(0);
static CLICK_ACTION: AtomicU8 = AtomicU8::new(0);
static LIGHT_TASKBAR: AtomicBool = AtomicBool::new(false);
static LIGHT_TASKBAR_INIT: AtomicBool = AtomicBool::new(false);
static LOGICAL_TASKBAR_H: AtomicI32 = AtomicI32::new(48);
static FONT_GEN: AtomicU64 = AtomicU64::new(1);
static FONT_SPEC: Mutex<Option<FontSpec>> = Mutex::new(None);

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FontSpec {
    pub family: String,
    pub weight: FontWeight,
    pub bold_family: String,
    pub bold_weight: Option<FontWeight>,
    pub size: u8,
}

impl Default for FontSpec {
    fn default() -> Self {
        Self {
            family: DEFAULT_FONT_FAMILY.to_string(),
            weight: FontWeight::Regular,
            bold_family: String::new(),
            bold_weight: None,
            size: DEFAULT_TASKBAR_FONT_SIZE,
        }
    }
}

impl FontSpec {
    pub fn from_settings(s: &Settings) -> Self {
        let family = if s.font_family.trim().is_empty() {
            DEFAULT_FONT_FAMILY.to_string()
        } else {
            s.font_family.trim().to_string()
        };
        Self {
            family,
            weight: s.font_weight,
            bold_family: s.bold_font_family.trim().to_string(),
            bold_weight: s.bold_font_weight,
            size: s.taskbar_font_size.clamp(10, 15),
        }
    }
}

fn current_font_spec() -> FontSpec {
    FONT_SPEC
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

fn store_font_spec(spec: FontSpec) {
    if let Ok(mut g) = FONT_SPEC.lock()
        && g.as_ref() != Some(&spec)
    {
        *g = Some(spec);
        FONT_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

fn dock_to_u8(d: TaskbarDock) -> u8 {
    match d {
        TaskbarDock::Right => 0,
        TaskbarDock::Left => 1,
    }
}

fn dock_from_u8(v: u8) -> TaskbarDock {
    match v {
        1 => TaskbarDock::Left,
        _ => TaskbarDock::Right,
    }
}

fn click_to_u8(a: TaskbarClickAction) -> u8 {
    match a {
        TaskbarClickAction::SingleClick => 0,
        TaskbarClickAction::DoubleClick => 1,
    }
}

/// Active click mode for opening/toggling the main window from the taskbar meter or tray icon.
pub fn click_action() -> TaskbarClickAction {
    if CLICK_ACTION.load(Ordering::Relaxed) == 1 {
        TaskbarClickAction::DoubleClick
    } else {
        TaskbarClickAction::SingleClick
    }
}

fn style_to_u8(s: TaskbarStyle) -> u8 {
    match s {
        TaskbarStyle::Off => 0,
        TaskbarStyle::Graph => 1,
        TaskbarStyle::Bars => 2,
    }
}

fn style_from_u8(v: u8) -> TaskbarStyle {
    match v {
        1 => TaskbarStyle::Graph,
        2 => TaskbarStyle::Bars,
        _ => TaskbarStyle::Off,
    }
}

// ---------------------------------------------------------------------------------------------
// Shared palette & formatting (kept consistent with theme.rs / tray.rs)
// ---------------------------------------------------------------------------------------------

pub const NET_RGB_DARK: [u8; 3] = [0xf2, 0xa6, 0x00];
pub const NET_UP_RGB_DARK: [u8; 3] = [0x4f, 0xc3, 0xf7];
pub const NET_RGB_LIGHT: [u8; 3] = [0xd4, 0x88, 0x00];
pub const NET_UP_RGB_LIGHT: [u8; 3] = [0x02, 0x84, 0xc7];

pub const CPU_RGB_DARK: [u8; 3] = [0x33, 0x8c, 0xed];
pub const CPU_RGB_LIGHT: [u8; 3] = [0x25, 0x7d, 0xe0];

pub const MEM_RGB_DARK: [u8; 3] = [0xe7, 0x66, 0x24];
pub const MEM_RGB_LIGHT: [u8; 3] = [0xd9, 0x5c, 0x1e];

pub const GPU_RGB_DARK: [u8; 3] = [0xe2, 0x4d, 0x8b];
pub const GPU_RGB_LIGHT: [u8; 3] = [0xd6, 0x3b, 0x7a];

pub const DISK_RGB_DARK: [u8; 3] = [0x00, 0xb8, 0x94];
pub const DISK_RGB_LIGHT: [u8; 3] = [0x00, 0x99, 0x7a];

#[derive(Clone, Copy)]
struct BarColors {
    light: bool,
    text: [u8; 3],
    text_dim: [u8; 3],
    track: [u8; 3],
    track_alpha: u8,
    box_bg: [u8; 3],
    box_alpha: u8,
    box_border: [u8; 3],
    box_border_alpha: u8,
    hover_bg: [u8; 3],
    hover_alpha: u8,
    hover_border: [u8; 3],
    hover_border_alpha: u8,
    tip_bg: [u8; 3],
    tip_border: [u8; 3],
    cpu: [u8; 3],
    mem: [u8; 3],
    gpu: [u8; 3],
    disk: [u8; 3],
    net_down: [u8; 3],
    net_up: [u8; 3],
}

impl BarColors {
    fn for_theme(light: bool) -> Self {
        if light {
            Self {
                light: true,
                text: [0x14, 0x17, 0x1c],
                text_dim: [0x50, 0x56, 0x60],
                track: [0x00, 0x00, 0x00],
                track_alpha: 34,
                box_bg: [0x00, 0x00, 0x00],
                box_alpha: 15,
                box_border: [0x00, 0x00, 0x00],
                box_border_alpha: 32,
                hover_bg: [0xff, 0xff, 0xff],
                hover_alpha: 135,
                hover_border: [0x00, 0x00, 0x00],
                hover_border_alpha: 28,
                tip_bg: [0xf7, 0xf8, 0xfa],
                tip_border: [0xc8, 0xcd, 0xd4],
                cpu: CPU_RGB_LIGHT,
                mem: MEM_RGB_LIGHT,
                gpu: GPU_RGB_LIGHT,
                disk: DISK_RGB_LIGHT,
                net_down: NET_RGB_LIGHT,
                net_up: NET_UP_RGB_LIGHT,
            }
        } else {
            Self {
                light: false,
                text: [0xf3, 0xf5, 0xf8],
                text_dim: [0xa9, 0xb1, 0xbc],
                track: [0xff, 0xff, 0xff],
                track_alpha: 36,
                box_bg: [0x0c, 0x10, 0x16],
                box_alpha: 96,
                box_border: [0xff, 0xff, 0xff],
                box_border_alpha: 26,
                hover_bg: [0xff, 0xff, 0xff],
                hover_alpha: 22,
                hover_border: [0xff, 0xff, 0xff],
                hover_border_alpha: 36,
                tip_bg: [0x1d, 0x20, 0x26],
                tip_border: [0x3d, 0x43, 0x4d],
                cpu: CPU_RGB_DARK,
                mem: MEM_RGB_DARK,
                gpu: GPU_RGB_DARK,
                disk: DISK_RGB_DARK,
                net_down: NET_RGB_DARK,
                net_up: NET_UP_RGB_DARK,
            }
        }
    }
}

/// Format a byte-per-second network rate compactly for the taskbar (`0 B/s`, `48.2 KB/s`, `2.4 MB/s`).
pub fn fmt_net_bytes(bytes_per_sec: f64) -> String {
    let v = bytes_per_sec.max(0.0);
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if v >= GB {
        if v >= 10.0 * GB {
            format!("{:.0} GB/s", v / GB)
        } else {
            format!("{:.1} GB/s", v / GB)
        }
    } else if v >= MB {
        if v >= 100.0 * MB {
            format!("{:.0} MB/s", v / MB)
        } else {
            format!("{:.1} MB/s", v / MB)
        }
    } else if v >= KB {
        if v >= 100.0 * KB {
            format!("{:.0} KB/s", v / KB)
        } else {
            format!("{:.1} KB/s", v / KB)
        }
    } else if v >= 1.0 {
        format!("{v:.0} B/s")
    } else {
        "0 B/s".to_string()
    }
}

/// Element-wise right-aligned sum of history slices (converted to bytes/s via `scale`).
pub fn sum_hist_scaled<'a>(parts: impl Iterator<Item = &'a [f32]>, scale: f32) -> Vec<f32> {
    let mut out = vec![0f32; HISTORY_LEN];
    let mut longest = 0usize;
    for h in parts {
        let n = h.len().min(HISTORY_LEN);
        longest = longest.max(n);
        for (i, v) in h[h.len() - n..].iter().enumerate() {
            out[HISTORY_LEN - n + i] += *v * scale;
        }
    }
    out.split_off(HISTORY_LEN - longest)
}

/// Round peak up to 1, 2, 5 x 10^n (floor prevents noise from pinning the meter at 100%).
pub fn nice_scale(peak: f32, floor: f32) -> f32 {
    let v = peak.max(floor);
    let exp = v.log10().floor();
    let base = 10f32.powf(exp);
    let m = v / base;
    let nice = if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * base
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Snapshot distilled into the five taskbar metrics.
#[derive(Clone, Debug, Default)]
pub struct BarSample {
    pub seq: u64,
    pub net_up_bytes: f64,
    pub net_down_bytes: f64,
    pub net_up_hist: Vec<f32>,
    pub net_down_hist: Vec<f32>,
    pub net_scale: f32,
    pub net_adapter: String,

    pub cpu_pct: f32,
    pub cpu_ghz: f64,
    pub cpu_hist: Vec<f32>,

    pub gpu_pct: Option<f32>,
    pub gpu_hist: Vec<f32>,
    pub gpu_vram_used: u64,
    pub gpu_vram_total: u64,

    pub mem_pct: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub mem_hist: Vec<f32>,

    pub disk_pct: Option<f32>,
    pub disk_hist: Vec<f32>,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
}

impl BarSample {
    pub fn from_snapshot(snap: &Snapshot) -> Self {
        let p = &snap.perf;
        // NetInfo stores throughput in bits/s; convert to bytes/s (/ 8.0).
        let net_up_bytes: f64 = p.nets.iter().map(|n| n.send_bps).sum::<f64>() / 8.0;
        let net_down_bytes: f64 = p.nets.iter().map(|n| n.recv_bps).sum::<f64>() / 8.0;
        let net_up_hist = sum_hist_scaled(p.nets.iter().map(|n| n.hist_send.as_slice()), 0.125);
        let net_down_hist = sum_hist_scaled(p.nets.iter().map(|n| n.hist_recv.as_slice()), 0.125);
        let net_peak = net_up_hist
            .iter()
            .chain(net_down_hist.iter())
            .copied()
            .fold(0.0f32, f32::max)
            .max(net_up_bytes as f32)
            .max(net_down_bytes as f32);
        // Minimum full-scale 10 KB/s so idle background traffic stays modest.
        let net_scale = nice_scale(net_peak, 10_240.0);
        let net_adapter = p
            .nets
            .iter()
            .max_by(|a, b| (a.send_bps + a.recv_bps).total_cmp(&(b.send_bps + b.recv_bps)))
            .map(|n| n.alias.clone())
            .unwrap_or_default();

        let gpu = p
            .gpus
            .iter()
            .filter(|g| g.has_counters)
            .max_by(|a, b| a.usage.total_cmp(&b.usage))
            .or_else(|| p.gpus.first());
        let disk_pct = p.disk_total_pct();
        let disk_hist = p.disk_total_hist();
        let disk_read_bps: f64 = p.disks.iter().map(|d| d.read_bps).sum();
        let disk_write_bps: f64 = p.disks.iter().map(|d| d.write_bps).sum();

        Self {
            seq: snap.seq,
            net_up_bytes,
            net_down_bytes,
            net_up_hist,
            net_down_hist,
            net_scale,
            net_adapter,
            cpu_pct: p.cpu.usage.clamp(0.0, 100.0),
            cpu_ghz: p.cpu.speed_mhz / 1000.0,
            cpu_hist: p.cpu.hist_usage.clone(),
            gpu_pct: gpu.and_then(|g| g.has_counters.then_some(g.usage.clamp(0.0, 100.0))),
            gpu_hist: gpu.map(|g| g.hist_usage.clone()).unwrap_or_default(),
            gpu_vram_used: gpu.map(|g| g.dedicated_used).unwrap_or(0),
            gpu_vram_total: gpu.map(|g| g.dedicated_total).unwrap_or(0),
            mem_pct: p.mem.used_pct().clamp(0.0, 100.0),
            mem_used: p.mem.in_use(),
            mem_total: p.mem.total,
            mem_hist: p.mem.hist_used_pct.clone(),
            disk_pct,
            disk_hist,
            disk_read_bps,
            disk_write_bps,
        }
    }
}

/// Animated scalar levels (0..=1) interpolated smoothly between samples.
#[derive(Clone, Copy, Debug, Default)]
pub struct AnimLevels {
    pub net_up: f32,
    pub net_down: f32,
    pub cpu: f32,
    pub gpu: f32,
    pub mem: f32,
    pub disk: f32,
}

impl AnimLevels {
    pub fn from_sample(s: &BarSample) -> Self {
        let scale = s.net_scale.max(1.0);
        Self {
            net_up: (s.net_up_bytes as f32 / scale).clamp(0.0, 1.0),
            net_down: (s.net_down_bytes as f32 / scale).clamp(0.0, 1.0),
            cpu: (s.cpu_pct / 100.0).clamp(0.0, 1.0),
            gpu: (s.gpu_pct.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0),
            mem: (s.mem_pct / 100.0).clamp(0.0, 1.0),
            disk: (s.disk_pct.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0),
        }
    }

    pub fn lerp(self, to: Self, t: f32) -> Self {
        let l = |a: f32, b: f32| a + (b - a) * t;
        Self {
            net_up: l(self.net_up, to.net_up),
            net_down: l(self.net_down, to.net_down),
            cpu: l(self.cpu, to.cpu),
            gpu: l(self.gpu, to.gpu),
            mem: l(self.mem, to.mem),
            disk: l(self.disk, to.disk),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pure-Rust premultiplied BGRA 2D canvas (testable without a window)
// ---------------------------------------------------------------------------------------------

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![0u8; w * h * 4],
        }
    }

    /// Porter-Duff SRC_OVER into premultiplied BGRA.
    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, rgb: [u8; 3], a: u8) {
        if a == 0 || x < 0 || y < 0 || (x as usize) >= self.w || (y as usize) >= self.h {
            return;
        }
        let idx = (y as usize * self.w + x as usize) * 4;
        let sa = a as u32;
        let inv = 255 - sa;
        let sb = (rgb[2] as u32 * sa + 127) / 255;
        let sg = (rgb[1] as u32 * sa + 127) / 255;
        let sr = (rgb[0] as u32 * sa + 127) / 255;

        let db = self.px[idx] as u32;
        let dg = self.px[idx + 1] as u32;
        let dr = self.px[idx + 2] as u32;
        let da = self.px[idx + 3] as u32;

        self.px[idx] = (sb + (db * inv + 127) / 255).min(255) as u8;
        self.px[idx + 1] = (sg + (dg * inv + 127) / 255).min(255) as u8;
        self.px[idx + 2] = (sr + (dr * inv + 127) / 255).min(255) as u8;
        self.px[idx + 3] = (sa + (da * inv + 127) / 255).min(255) as u8;
    }

    /// Signed distance to a rounded rectangle centered at `(cx, cy)` with half-extents `(hx, hy)`.
    #[inline]
    fn rrect_sdf(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
        let qx = (px - cx).abs() - (hx - r).max(0.0);
        let qy = (py - cy).abs() - (hy - r).max(0.0);
        let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        let inside = qx.max(qy).min(0.0);
        out + inside - r
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        rgb: [u8; 3],
        alpha: u8,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha == 0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5;
        let hy = h * 0.5;
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = Self::rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.002 {
                    self.blend_px(px, py, rgb, (alpha as f32 * cov).round() as u8);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        rgb: [u8; 3],
        alpha: u8,
    ) {
        if w <= 1.0 || h <= 1.0 || alpha == 0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - 0.5;
        let hy = h * 0.5 - 0.5;
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = Self::rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hx, hy, r);
                let cov = (1.0 - d.abs()).clamp(0.0, 1.0);
                if cov > 0.002 {
                    self.blend_px(px, py, rgb, (alpha as f32 * cov).round() as u8);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: [u8; 3], alpha: u8) {
        if radius <= 0.0 || alpha == 0 {
            return;
        }
        let x0 = ((cx - radius).floor() as i32 - 1).max(0);
        let y0 = ((cy - radius).floor() as i32 - 1).max(0);
        let x1 = ((cx + radius).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((cy + radius).ceil() as i32 + 1).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.002 {
                    self.blend_px(px, py, rgb, (alpha as f32 * cov).round() as u8);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_aa_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        rgb: [u8; 3],
        alpha: u8,
    ) {
        if alpha == 0 {
            return;
        }
        let half = (thickness * 0.5).max(0.45);
        let pad = half + 1.2;
        let min_x = (x0.min(x1) - pad).floor() as i32;
        let max_x = (x0.max(x1) + pad).ceil() as i32;
        let min_y = (y0.min(y1) - pad).floor() as i32;
        let max_y = (y0.max(y1) + pad).ceil() as i32;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len2 = dx * dx + dy * dy;
        for py in min_y.max(0)..max_y.min(self.h as i32) {
            for px in min_x.max(0)..max_x.min(self.w as i32) {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let t = if len2 > 1e-5 {
                    ((fx - x0) * dx + (fy - y0) * dy) / len2
                } else {
                    0.0
                }
                .clamp(0.0, 1.0);
                let cx = x0 + t * dx;
                let cy = y0 + t * dy;
                let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.002 {
                    self.blend_px(px, py, rgb, (alpha as f32 * cov).round() as u8);
                }
            }
        }
    }

    /// Draw a smooth animated sparkline inside `(x, y, w, h)`.
    /// `values` are normalized 0..=1, newest last. `current` overrides the right-most point for
    /// smooth animation between samples, and `scroll_t` (0..=1) slides the wave left.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_sparkline(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        values: &[f32],
        current: f32,
        scroll_t: f32,
        rgb: [u8; 3],
        fill_area: bool,
        dot: bool,
    ) {
        let slots = 16usize;
        let inner_x = x + 1.5;
        let inner_y = y + 2.0;
        let inner_w = (w - 3.0).max(4.0);
        let inner_h = (h - 4.0).max(4.0);
        let step = inner_w / (slots - 1) as f32;

        // Build right-aligned point list.
        let mut pts: Vec<(f32, f32)> = Vec::with_capacity(slots + 1);
        let avail = values.len();
        let take = avail.min(slots);
        let slide = (1.0 - scroll_t.clamp(0.0, 1.0)) * step;

        if take >= 2 {
            let slice = &values[avail - take..];
            for (i, &val) in slice.iter().enumerate() {
                let is_last = i + 1 == take;
                let v = if is_last { current } else { val }.clamp(0.0, 1.0);
                let from_right = (take - 1 - i) as f32;
                let px = (inner_x + inner_w - from_right * step
                    + if is_last { 0.0 } else { slide })
                .clamp(inner_x, inner_x + inner_w);
                let py = inner_y + inner_h - v * inner_h;
                pts.push((px, py));
            }
        } else {
            let v = current.clamp(0.0, 1.0);
            let py = inner_y + inner_h - v * inner_h;
            pts.push((inner_x, py));
            pts.push((inner_x + inner_w, py));
        }

        // Gradient fill under the curve.
        if fill_area && pts.len() >= 2 {
            let bx0 = inner_x.floor() as i32;
            let bx1 = (inner_x + inner_w).ceil() as i32;
            let bottom = inner_y + inner_h;
            let by1 = bottom.ceil() as i32;
            for seg in pts.windows(2) {
                let (x0, y0) = seg[0];
                let (x1, y1) = seg[1];
                let sx0 = (x0.floor() as i32).max(bx0).max(0);
                let sx1 = (x1.ceil() as i32).min(bx1).min(self.w as i32);
                let span = (x1 - x0).max(1e-4);
                for px in sx0..sx1 {
                    let frac = ((px as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                    let top_y = y0 + (y1 - y0) * frac;
                    let sy0 = (top_y.floor() as i32).max(0);
                    let sy1 = by1.min(self.h as i32);
                    for py in sy0..sy1 {
                        let fy = py as f32 + 0.5;
                        if fy < top_y {
                            continue;
                        }
                        let depth = ((fy - top_y) / inner_h).clamp(0.0, 1.0);
                        let a = (92.0 * (1.0 - depth * 0.82)).round() as u8;
                        self.blend_px(px, py, rgb, a);
                    }
                }
            }
        }

        // Anti-aliased curve stroke.
        for seg in pts.windows(2) {
            self.draw_aa_line(seg[0].0, seg[0].1, seg[1].0, seg[1].1, 1.35, rgb, 245);
        }

        // Glowing dot at the live edge.
        if dot && let Some(&(lx, ly)) = pts.last() {
            self.fill_circle(lx, ly, 2.2, rgb, 90);
            self.fill_circle(lx, ly, 1.3, [255, 255, 255], 210);
            self.fill_circle(lx, ly, 1.1, rgb, 255);
        }
    }

    /// Draw a vertical level bar with rounded track and bright top cap (inspired by `tray::render_meter`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_level_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        level: f32,
        rgb: [u8; 3],
        track: [u8; 3],
        track_alpha: u8,
    ) {
        let r = (w * 0.45).min(2.5);
        self.fill_rounded_rect(x, y, w, h, r, track, track_alpha);
        let fill_h = (level.clamp(0.0, 1.0) * h).max(2.0).min(h);
        let fy = y + h - fill_h;
        self.fill_rounded_rect(x, fy, w, fill_h, r, rgb, 245);
        // Subtle bright highlight at the top of the bar.
        let hi = [
            rgb[0].saturating_add(45),
            rgb[1].saturating_add(45),
            rgb[2].saturating_add(45),
        ];
        self.fill_rounded_rect(x, fy, w, 1.5f32.min(fill_h), r * 0.5, hi, 190);
    }
}

// ---------------------------------------------------------------------------------------------
// GDI grayscale anti-aliased text rasterizer (zero black halos on UpdateLayeredWindow)
// ---------------------------------------------------------------------------------------------

struct TextRaster {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    w: usize,
    h: usize,
    font_label: HFONT,
    font_value: HFONT,
    font_tip_title: HFONT,
    font_tip_body: HFONT,
    dpi_scale: f32,
    spec: FontSpec,
}

impl TextRaster {
    unsafe fn new(dpi_scale: f32, spec: FontSpec) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return None;
            }
            let (font_label, font_value, font_tip_title, font_tip_body) =
                create_fonts(dpi_scale, &spec);
            let mut r = Self {
                dc,
                bmp: HBITMAP::default(),
                old_bmp: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                w: 0,
                h: 0,
                font_label,
                font_value,
                font_tip_title,
                font_tip_body,
                dpi_scale,
                spec,
            };
            r.ensure_size(256, 48);
            Some(r)
        }
    }

    unsafe fn set_style(&mut self, dpi_scale: f32, spec: &FontSpec) {
        if (self.dpi_scale - dpi_scale).abs() < 0.02 && &self.spec == spec {
            return;
        }
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.font_label.0));
            let _ = DeleteObject(HGDIOBJ(self.font_value.0));
            let _ = DeleteObject(HGDIOBJ(self.font_tip_title.0));
            let _ = DeleteObject(HGDIOBJ(self.font_tip_body.0));
            let (fl, fv, ftt, ftb) = create_fonts(dpi_scale, spec);
            self.font_label = fl;
            self.font_value = fv;
            self.font_tip_title = ftt;
            self.font_tip_body = ftb;
            self.dpi_scale = dpi_scale;
            self.spec = spec.clone();
        }
    }

    unsafe fn ensure_size(&mut self, w: usize, h: usize) {
        if w <= self.w && h <= self.h && !self.bits.is_null() {
            return;
        }
        unsafe {
            let nw = w.max(self.w).max(64);
            let nh = h.max(self.h).max(32);
            if !self.bmp.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                    self.old_bmp = HGDIOBJ::default();
                }
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                self.bmp = HBITMAP::default();
                self.bits = std::ptr::null_mut();
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: nw as i32,
                    biHeight: -(nh as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ptr: *mut c_void = std::ptr::null_mut();
            if let Ok(bmp) =
                CreateDIBSection(Some(self.dc), &bmi, DIB_RGB_COLORS, &mut ptr, None, 0)
            {
                self.old_bmp = SelectObject(self.dc, HGDIOBJ(bmp.0));
                self.bmp = bmp;
                self.bits = ptr as *mut u8;
                self.w = nw;
                self.h = nh;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        font: HFONT,
        text: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgb: [u8; 3],
        alpha: u8,
        right_align: bool,
    ) {
        if w <= 0 || h <= 0 || text.is_empty() {
            return;
        }
        unsafe {
            let uw = w as usize;
            let uh = h as usize;
            self.ensure_size(uw, uh);
            if self.bits.is_null() {
                return;
            }
            // Match GDI's native ClearType gamma curve to text polarity: render dark text as
            // black-on-white (inverted coverage) and light text as white-on-black so light-theme
            // taskbars stay crisp instead of bloated/blurry.
            let dark_ink =
                (rgb[0] as u32 * 77 + rgb[1] as u32 * 150 + rgb[2] as u32 * 29) < 128 * 256;
            let clear_byte = if dark_ink { 0xFFu8 } else { 0x00u8 };
            for row in 0..uh {
                let row_ptr = self.bits.add(row * self.w * 4);
                std::ptr::write_bytes(row_ptr, clear_byte, uw * 4);
            }
            let prev_font = SelectObject(self.dc, HGDIOBJ(font.0));
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(
                self.dc,
                COLORREF(if dark_ink { 0x0000_0000 } else { 0x00FF_FFFF }),
            );
            let mut wide_txt: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let align = if right_align { DT_RIGHT } else { DT_LEFT };
            DrawTextW(
                self.dc,
                &mut wide_txt,
                &mut rc,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, prev_font);
            // Ensure GDI finishes writing to the DIB section before CPU reads `self.bits`.
            let _ = GdiFlush();

            // Aggregate ClearType RGB subpixel coverage into fringe-free grayscale alpha.
            for row in 0..uh {
                let cy = y + row as i32;
                if cy < 0 || (cy as usize) >= canvas.h {
                    continue;
                }
                let row_slice = std::slice::from_raw_parts(self.bits.add(row * self.w * 4), uw * 4);
                for col in 0..uw {
                    let b = row_slice[col * 4] as u32;
                    let g = row_slice[col * 4 + 1] as u32;
                    let r = row_slice[col * 4 + 2] as u32;
                    let luma = ((r * 77 + g * 150 + b * 29 + 128) >> 8).min(255);
                    let cov = if dark_ink { 255 - luma } else { luma } as u8;
                    if cov > 0 {
                        let a = ((cov as u32 * alpha as u32 + 127) / 255) as u8;
                        canvas.blend_px(x + col as i32, cy, rgb, a);
                    }
                }
            }
        }
    }
}

impl Drop for TextRaster {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                }
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
            let _ = DeleteObject(HGDIOBJ(self.font_label.0));
            let _ = DeleteObject(HGDIOBJ(self.font_value.0));
            let _ = DeleteObject(HGDIOBJ(self.font_tip_title.0));
            let _ = DeleteObject(HGDIOBJ(self.font_tip_body.0));
            if !self.dc.0.is_null() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

unsafe fn make_font(px_height: i32, weight: i32, face: &str) -> HFONT {
    let mut name = [0u16; 32];
    for (dst, src) in name.iter_mut().take(31).zip(face.encode_utf16()) {
        *dst = src;
    }
    unsafe {
        CreateFontW(
            -px_height.max(8),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(name.as_ptr()),
        )
    }
}

/// Resolve a saved font family name to its canonical GDI base family when the saved name carried
/// a weight suffix (e.g. `"HarmonyOS Sans Light"` -> `"HarmonyOS Sans"`) and that base family is
/// installed, so GDI honours `FontWeight` instead of locking to a single sub-family face.
pub fn canonical_gdi_face(family: &str) -> &str {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return DEFAULT_FONT_FAMILY;
    }
    let base = strip_font_weight_suffix(trimmed);
    if base.len() < trimmed.len()
        && available_fonts()
            .iter()
            .any(|f| f.eq_ignore_ascii_case(base))
    {
        return base;
    }
    trimmed
}

unsafe fn create_fonts(scale: f32, spec: &FontSpec) -> (HFONT, HFONT, HFONT, HFONT) {
    let face = canonical_gdi_face(&spec.family);
    let bold_face = if spec.bold_family.trim().is_empty() {
        face
    } else {
        canonical_gdi_face(&spec.bold_family)
    };
    let base_px = spec.size.clamp(10, 15) as f32;
    let label_w = spec.weight.label_weight();
    let value_w = spec
        .bold_weight
        .map_or_else(|| spec.weight.value_weight(), FontWeight::label_weight);
    unsafe {
        let label = make_font(
            ((base_px - 1.0).max(9.0) * scale).round() as i32,
            label_w,
            face,
        );
        let value = make_font((base_px * scale).round() as i32, value_w, bold_face);
        let tip_title = make_font(((base_px + 1.0) * scale).round() as i32, value_w, bold_face);
        let tip_body = make_font((base_px * scale).round() as i32, label_w, face);
        (label, value, tip_title, tip_body)
    }
}

/// Enumerate installed TrueType font families on Windows, pinning Microsoft YaHei UI and other
/// crisp UI fonts at the top for quick selection.
pub fn available_fonts() -> &'static [String] {
    static FONTS: OnceLock<Vec<String>> = OnceLock::new();
    FONTS.get_or_init(|| {
        unsafe extern "system" fn enum_cb(
            lf: *const LOGFONTW,
            _tm: *const TEXTMETRICW,
            font_type: u32,
            lparam: LPARAM,
        ) -> i32 {
            if font_type & TRUETYPE_FONTTYPE == 0 || lf.is_null() {
                return 1;
            }
            let set = unsafe { &mut *(lparam.0 as *mut HashSet<String>) };
            let name = unsafe { from_wide_buf(&(*lf).lfFaceName) };
            let trimmed = name.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('@') {
                set.insert(trimmed.to_string());
            }
            1
        }

        let mut discovered: HashSet<String> = HashSet::new();
        unsafe {
            let dc = GetDC(None);
            if !dc.0.is_null() {
                let lf = LOGFONTW {
                    lfCharSet: DEFAULT_CHARSET,
                    ..Default::default()
                };
                let _ = EnumFontFamiliesExW(
                    dc,
                    &lf,
                    Some(enum_cb),
                    LPARAM(&mut discovered as *mut HashSet<String> as isize),
                    0,
                );
                let _ = ReleaseDC(None, dc);
            }
        }

        const RECOMMENDED: &[&str] = &[
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "Segoe UI",
            "Segoe UI Variable Text",
            "DengXian",
            "Consolas",
            "Cascadia Mono",
            "SimHei",
            "Yu Gothic UI",
            "Meiryo UI",
        ];

        let discovered_lower: HashSet<String> =
            discovered.iter().map(|n| n.to_ascii_lowercase()).collect();

        let mut list: Vec<String> = Vec::with_capacity(discovered.len().max(1));
        let mut seen_lower: HashSet<String> = HashSet::new();
        for &fav in RECOMMENDED {
            if discovered.contains(fav) || fav == DEFAULT_FONT_FAMILY {
                let key = fav.to_ascii_lowercase();
                if seen_lower.insert(key) {
                    list.push(fav.to_string());
                }
            }
        }
        let mut rest: Vec<String> = discovered
            .into_iter()
            .filter(|name| {
                // Collapse weight-suffixed sub-families (e.g. "HarmonyOS Sans Light",
                // "Microsoft YaHei UI Light") when the base family itself is present; weight is
                // controlled uniformly by the dedicated Font weight setting.
                let base = strip_font_weight_suffix(name);
                if base.len() < name.len() && discovered_lower.contains(&base.to_ascii_lowercase())
                {
                    return false;
                }
                seen_lower.insert(name.to_ascii_lowercase())
            })
            .collect();
        rest.sort_by_key(|a| a.to_ascii_lowercase());
        list.extend(rest);
        list
    })
}

/// Disable DWM transition animations, non-client frame rendering, rounded-corner clipping, and
/// Aero Peek interference on our per-pixel-alpha overlay windows (prevents 1-frame black flashes
/// on show, hover, drag, and style/metric switches).
unsafe fn configure_layered_window(hwnd: HWND) {
    unsafe {
        let disable_transitions: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &disable_transitions as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let nc_disabled = DWMNCRP_DISABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &nc_disabled as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let no_round = DWMWCP_DONOTROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let exclude_peek: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &exclude_peek as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Persistent DIB surface for flicker-free `UpdateLayeredWindow` presentation.
/// Only reallocates its GDI bitmap when dimensions change.
struct LayeredSurface {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    w: usize,
    h: usize,
}

impl LayeredSurface {
    unsafe fn new() -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return None;
            }
            Some(Self {
                dc,
                bmp: HBITMAP::default(),
                old_bmp: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                w: 0,
                h: 0,
            })
        }
    }

    unsafe fn ensure_size(&mut self, w: usize, h: usize) -> bool {
        if w == self.w && h == self.h && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if !self.bmp.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                    self.old_bmp = HGDIOBJ::default();
                }
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                self.bmp = HBITMAP::default();
                self.bits = std::ptr::null_mut();
                self.w = 0;
                self.h = 0;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down matches Canvas row order
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            if let Ok(hbmp) =
                CreateDIBSection(Some(self.dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                && !bits.is_null()
            {
                self.old_bmp = SelectObject(self.dc, HGDIOBJ(hbmp.0));
                self.bmp = hbmp;
                self.bits = bits as *mut u8;
                self.w = w;
                self.h = h;
                true
            } else {
                false
            }
        }
    }

    /// Push a premultiplied BGRA `Canvas` onto a `WS_EX_LAYERED` window.
    /// Always supplies `psize` alongside `hdcSrc` — Win32 skips updating the layered window's
    /// surface pixels when `psize` is `None`.
    /// Returns `true` if `UpdateLayeredWindow` succeeded.
    unsafe fn present(&mut self, hwnd: HWND, canvas: &Canvas, pos: POINT) -> bool {
        unsafe {
            if !self.ensure_size(canvas.w, canvas.h) {
                return false;
            }
            std::ptr::copy_nonoverlapping(canvas.px.as_ptr(), self.bits, canvas.px.len());
            let size = SIZE {
                cx: canvas.w as i32,
                cy: canvas.h as i32,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pos as *const POINT),
                Some(&size),
                Some(self.dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok()
        }
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                }
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
            if !self.dc.0.is_null() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Layout & drawing of the taskbar status bar and hover card
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct LayoutSpec {
    pad_x: i32,
    item_gap: i32,
    inner_gap: i32,
    net_arrow_w: i32,
    net_text_w: i32,
    pct_text_w: i32,
    graph_w: i32,
    bar_single_w: i32,
    bar_net_w: i32,
    win_h: i32,
}

impl LayoutSpec {
    fn compute(scale: f32, taskbar_h: i32, font_size: u8) -> Self {
        let s = |v: f32| (v * scale).round() as i32;
        let fs = font_size.clamp(10, 15) as f32 / 12.0;
        let win_h = (taskbar_h - s(6.0)).clamp(s(26.0), s(44.0));
        Self {
            pad_x: s(6.0),
            item_gap: s(9.0),
            inner_gap: s(5.0),
            net_arrow_w: s(10.0 * fs),
            net_text_w: s(70.0 * fs),
            pct_text_w: s(30.0 * fs),
            graph_w: s(28.0),
            bar_single_w: s(5.0),
            bar_net_w: s(12.0),
            win_h,
        }
    }

    fn item_width(&self, style: TaskbarStyle, is_net: bool) -> i32 {
        let graphic_w = match style {
            TaskbarStyle::Graph => self.graph_w,
            TaskbarStyle::Bars => {
                if is_net {
                    self.bar_net_w
                } else {
                    self.bar_single_w
                }
            }
            TaskbarStyle::Off => 0,
        };
        let text_w = if is_net {
            self.net_text_w
        } else {
            self.pct_text_w
        };
        graphic_w + self.inner_gap + text_w
    }

    fn total_width(&self, style: TaskbarStyle, metrics: MeterMetrics) -> i32 {
        let mut count = 0;
        let mut w = self.pad_x * 2;
        for (enabled, is_net) in [
            (metrics.network, true),
            (metrics.cpu, false),
            (metrics.gpu, false),
            (metrics.memory, false),
            (metrics.disk, false),
        ] {
            if enabled {
                if count > 0 {
                    w += self.item_gap;
                }
                w += self.item_width(style, is_net);
                count += 1;
            }
        }
        w.max(self.pad_x * 2)
    }
}

/// Render the taskbar status bar into a fresh premultiplied BGRA `Canvas`.
/// When `raster` is `None` (unit tests), graphics and layout are drawn without GDI text.
#[allow(clippy::too_many_arguments)]
fn render_bar_canvas(
    style: TaskbarStyle,
    metrics: MeterMetrics,
    sample: &BarSample,
    levels: AnimLevels,
    scroll_t: f32,
    light: bool,
    hovered: bool,
    scale: f32,
    taskbar_h: i32,
    font_size: u8,
    mut raster: Option<&mut TextRaster>,
) -> Canvas {
    let spec = LayoutSpec::compute(scale, taskbar_h, font_size);
    let w = spec.total_width(style, metrics).max(16) as usize;
    let h = spec.win_h.max(20) as usize;
    let mut canvas = Canvas::new(w, h);
    let col = BarColors::for_theme(light);

    // Subtle Windows 11 pill highlight on hover. When unhovered, paint an invisible alpha=1 pill
    // interior so Win32 hit-testing stays continuous across gaps between metric items (outer
    // corners stay alpha=0 so the taskbar shows through).
    let pill_radius = 6.0 * scale;
    if hovered {
        canvas.fill_rounded_rect(
            0.5,
            0.5,
            w as f32 - 1.0,
            h as f32 - 1.0,
            pill_radius,
            col.hover_bg,
            col.hover_alpha,
        );
        canvas.stroke_rounded_rect(
            0.5,
            0.5,
            w as f32 - 1.0,
            h as f32 - 1.0,
            pill_radius,
            col.hover_border,
            col.hover_border_alpha,
        );
    } else {
        canvas.fill_rounded_rect(
            0.5,
            0.5,
            w as f32 - 1.0,
            h as f32 - 1.0,
            pill_radius,
            [0, 0, 0],
            1,
        );
    }

    let graphic_h = (h as f32 - 10.0 * scale).clamp(16.0 * scale, 26.0 * scale);
    let graphic_y = (h as f32 - graphic_h) * 0.5;
    let want_line_h = ((font_size.clamp(10, 15) as f32 + 4.0) * scale).round() as i32;
    let line_h = want_line_h.clamp((12.0 * scale).round() as i32, (h as i32 / 2).max(10));
    let top_y = ((h as i32 - line_h * 2) / 2).max(0);
    let bot_y = top_y + line_h;

    let mut x = spec.pad_x;
    let mut drawn = 0;

    // 1. Network
    if metrics.network {
        if drawn > 0 {
            x += spec.item_gap;
        }
        let gx = x as f32;
        let gw = match style {
            TaskbarStyle::Graph => {
                let bw = spec.graph_w as f32;
                let r = 3.0 * scale;
                canvas.fill_rounded_rect(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    r,
                    col.box_bg,
                    col.box_alpha,
                );
                let inv_scale = 1.0 / sample.net_scale.max(1.0);
                let down_norm: Vec<f32> = sample
                    .net_down_hist
                    .iter()
                    .map(|v| (v * inv_scale).clamp(0.0, 1.0))
                    .collect();
                let up_norm: Vec<f32> = sample
                    .net_up_hist
                    .iter()
                    .map(|v| (v * inv_scale).clamp(0.0, 1.0))
                    .collect();
                canvas.draw_sparkline(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    &down_norm,
                    levels.net_down,
                    scroll_t,
                    col.net_down,
                    true,
                    true,
                );
                canvas.draw_sparkline(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    &up_norm,
                    levels.net_up,
                    scroll_t,
                    col.net_up,
                    false,
                    false,
                );
                canvas.stroke_rounded_rect(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    r,
                    col.box_border,
                    col.box_border_alpha,
                );
                spec.graph_w
            }
            TaskbarStyle::Bars => {
                let bar_gap = (2.0 * scale).round().max(2.0);
                let single = ((spec.bar_net_w as f32 - bar_gap) * 0.5).max(2.0);
                canvas.draw_level_bar(
                    gx,
                    graphic_y,
                    single,
                    graphic_h,
                    levels.net_up,
                    col.net_up,
                    col.track,
                    col.track_alpha,
                );
                canvas.draw_level_bar(
                    gx + single + bar_gap,
                    graphic_y,
                    single,
                    graphic_h,
                    levels.net_down,
                    col.net_down,
                    col.track,
                    col.track_alpha,
                );
                spec.bar_net_w
            }
            TaskbarStyle::Off => 0,
        };
        let tx = x + gw + spec.inner_gap;
        if let Some(trast) = raster.as_deref_mut() {
            let up = fmt_net_bytes(sample.net_up_bytes);
            let down = fmt_net_bytes(sample.net_down_bytes);
            let val_x = tx + spec.net_arrow_w;
            let val_w = (spec.net_text_w - spec.net_arrow_w).max(16);
            unsafe {
                trast.draw_text(
                    &mut canvas,
                    trast.font_label,
                    "\u{2191}",
                    tx,
                    top_y,
                    spec.net_arrow_w,
                    line_h,
                    col.net_up,
                    250,
                    false,
                );
                trast.draw_text(
                    &mut canvas,
                    trast.font_label,
                    &up,
                    val_x,
                    top_y,
                    val_w,
                    line_h,
                    if col.light { col.text } else { col.text_dim },
                    245,
                    false,
                );
                trast.draw_text(
                    &mut canvas,
                    trast.font_value,
                    "\u{2193}",
                    tx,
                    bot_y,
                    spec.net_arrow_w,
                    line_h,
                    col.net_down,
                    255,
                    false,
                );
                trast.draw_text(
                    &mut canvas,
                    trast.font_value,
                    &down,
                    val_x,
                    bot_y,
                    val_w,
                    line_h,
                    col.text,
                    255,
                    false,
                );
            }
        }
        x = tx + spec.net_text_w;
        drawn += 1;
    }

    struct PctItem<'a> {
        enabled: bool,
        tag: &'a str,
        pct: Option<f32>,
        level: f32,
        hist: &'a [f32],
        rgb: [u8; 3],
    }

    // Helper for the four percentage-based metrics.
    let items = [
        PctItem {
            enabled: metrics.cpu,
            tag: "CPU",
            pct: Some(sample.cpu_pct),
            level: levels.cpu,
            hist: &sample.cpu_hist,
            rgb: col.cpu,
        },
        PctItem {
            enabled: metrics.gpu,
            tag: "GPU",
            pct: sample.gpu_pct,
            level: levels.gpu,
            hist: &sample.gpu_hist,
            rgb: col.gpu,
        },
        PctItem {
            enabled: metrics.memory,
            tag: "MEM",
            pct: Some(sample.mem_pct),
            level: levels.mem,
            hist: &sample.mem_hist,
            rgb: col.mem,
        },
        PctItem {
            enabled: metrics.disk,
            tag: "DSK",
            pct: sample.disk_pct,
            level: levels.disk,
            hist: &sample.disk_hist,
            rgb: col.disk,
        },
    ];

    for PctItem {
        enabled,
        tag,
        pct: pct_opt,
        level,
        hist,
        rgb,
    } in items
    {
        if !enabled {
            continue;
        }
        if drawn > 0 {
            x += spec.item_gap;
        }
        let gx = x as f32;
        let gw = match style {
            TaskbarStyle::Graph => {
                let bw = spec.graph_w as f32;
                let r = 3.0 * scale;
                canvas.fill_rounded_rect(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    r,
                    col.box_bg,
                    col.box_alpha,
                );
                let norm: Vec<f32> = hist.iter().map(|v| (v / 100.0).clamp(0.0, 1.0)).collect();
                canvas.draw_sparkline(
                    gx, graphic_y, bw, graphic_h, &norm, level, scroll_t, rgb, true, true,
                );
                canvas.stroke_rounded_rect(
                    gx,
                    graphic_y,
                    bw,
                    graphic_h,
                    r,
                    col.box_border,
                    col.box_border_alpha,
                );
                spec.graph_w
            }
            TaskbarStyle::Bars => {
                canvas.draw_level_bar(
                    gx,
                    graphic_y,
                    spec.bar_single_w as f32,
                    graphic_h,
                    level,
                    rgb,
                    col.track,
                    col.track_alpha,
                );
                spec.bar_single_w
            }
            TaskbarStyle::Off => 0,
        };
        let tx = x + gw + spec.inner_gap;
        if let Some(trast) = raster.as_deref_mut() {
            let val = match pct_opt {
                Some(v) => format!("{v:.0}%"),
                None => "\u{2013}".to_string(),
            };
            unsafe {
                trast.draw_text(
                    &mut canvas,
                    trast.font_label,
                    tag,
                    tx,
                    top_y,
                    spec.pct_text_w,
                    line_h,
                    col.text_dim,
                    235,
                    false,
                );
                trast.draw_text(
                    &mut canvas,
                    trast.font_value,
                    &val,
                    tx,
                    bot_y,
                    spec.pct_text_w,
                    line_h,
                    col.text,
                    255,
                    false,
                );
            }
        }
        x = tx + spec.pct_text_w;
        drawn += 1;
    }

    canvas
}

/// Render the hover tooltip card with detailed numbers for all metrics.
unsafe fn render_tooltip(
    sample: &BarSample,
    light: bool,
    scale: f32,
    raster: &mut TextRaster,
) -> Canvas {
    let col = BarColors::for_theme(light);
    let s = |v: f32| (v * scale).round() as i32;

    let mut rows: Vec<([u8; 3], &str, String)> = Vec::with_capacity(5);
    let net_val = format!(
        "\u{2191} {}   \u{2193} {}",
        fmt_net_bytes(sample.net_up_bytes),
        fmt_net_bytes(sample.net_down_bytes)
    );
    rows.push((col.net_down, tr("Network"), net_val));

    let cpu_val = if sample.cpu_ghz > 0.05 {
        format!("{:.0}%  ({:.2} GHz)", sample.cpu_pct, sample.cpu_ghz)
    } else {
        format!("{:.0}%", sample.cpu_pct)
    };
    rows.push((col.cpu, "CPU", cpu_val));

    let mem_val = format!(
        "{:.0}%  ({:.1} / {:.1} GB)",
        sample.mem_pct,
        sample.mem_used as f64 / 1_073_741_824.0,
        sample.mem_total as f64 / 1_073_741_824.0
    );
    rows.push((col.mem, tr("Memory"), mem_val));

    let gpu_val = match sample.gpu_pct {
        Some(pct) if sample.gpu_vram_total > 0 => format!(
            "{:.0}%  ({:.1} / {:.1} GB)",
            pct,
            sample.gpu_vram_used as f64 / 1_073_741_824.0,
            sample.gpu_vram_total as f64 / 1_073_741_824.0
        ),
        Some(pct) => format!("{pct:.0}%"),
        None => tr("N/A").to_string(),
    };
    rows.push((col.gpu, "GPU", gpu_val));

    let disk_val = match sample.disk_pct {
        Some(pct) => format!(
            "{:.0}%  (R {} / W {})",
            pct,
            fmt_net_bytes(sample.disk_read_bps),
            fmt_net_bytes(sample.disk_write_bps)
        ),
        None => format!(
            "R {} / W {}",
            fmt_net_bytes(sample.disk_read_bps),
            fmt_net_bytes(sample.disk_write_bps)
        ),
    };
    rows.push((col.disk, tr("Disk"), disk_val));

    let pad = s(10.0);
    let title_h = s(20.0);
    let row_h = s(20.0);
    let w = s(276.0);
    let h = pad * 2 + title_h + s(4.0) + row_h * rows.len() as i32;

    let mut canvas = Canvas::new(w as usize, h as usize);
    let r = 8.0 * scale;
    canvas.fill_rounded_rect(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0, r, col.tip_bg, 245);
    canvas.stroke_rounded_rect(
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        r,
        col.tip_border,
        215,
    );

    unsafe {
        raster.draw_text(
            &mut canvas,
            raster.font_tip_title,
            "Rust Task Manager",
            pad,
            pad,
            w - pad * 2,
            title_h,
            col.text,
            255,
            false,
        );
        if !sample.net_adapter.is_empty() {
            raster.draw_text(
                &mut canvas,
                raster.font_label,
                &sample.net_adapter,
                pad + s(130.0),
                pad,
                w - pad * 2 - s(130.0),
                title_h,
                col.text_dim,
                220,
                true,
            );
        }
        let mut y = pad + title_h + s(4.0);
        for (rgb, label, value) in &rows {
            canvas.fill_circle(
                (pad + s(4.0)) as f32,
                (y + row_h / 2) as f32,
                3.2 * scale,
                *rgb,
                255,
            );
            raster.draw_text(
                &mut canvas,
                raster.font_tip_body,
                label,
                pad + s(13.0),
                y,
                s(58.0),
                row_h,
                col.text_dim,
                250,
                false,
            );
            raster.draw_text(
                &mut canvas,
                raster.font_tip_body,
                value,
                pad + s(72.0),
                y,
                w - pad * 2 - s(72.0),
                row_h,
                col.text,
                255,
                true,
            );
            y += row_h;
        }
    }
    canvas
}

// ---------------------------------------------------------------------------------------------
// Windows taskbar geometry, theme & fullscreen detection
// ---------------------------------------------------------------------------------------------

fn system_uses_light_taskbar() -> bool {
    let key = Key::open(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        KEY_READ,
    );
    key.and_then(|k| k.get_u32("SystemUsesLightTheme"))
        .map(|v| v != 0)
        .unwrap_or(false)
}

unsafe fn dpi_scale() -> f32 {
    unsafe {
        let hdc = GetDC(None);
        let dpi = if !hdc.0.is_null() {
            let v = GetDeviceCaps(Some(hdc), LOGPIXELSX);
            let _ = ReleaseDC(None, hdc);
            v
        } else {
            96
        };
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    }
}

struct TaskbarGeom {
    tray_hwnd: HWND,
    bar_rect: RECT,
    monitor_rect: RECT,
    notify_rect: Option<RECT>,
    visible: bool,
    on_top_edge: bool,
}

unsafe fn query_taskbar() -> Option<TaskbarGeom> {
    unsafe {
        let cls = wide("Shell_TrayWnd");
        let tray_hwnd = FindWindowW(pcwstr(&cls), PCWSTR::null()).ok()?;
        if tray_hwnd.0.is_null() {
            return None;
        }
        let mut bar_rect = RECT::default();
        GetWindowRect(tray_hwnd, &mut bar_rect).ok()?;
        let mon = MonitorFromWindow(tray_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor_rect = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: bar_rect.right,
                bottom: bar_rect.bottom,
            }
        };

        // Intersection with monitor decides whether an auto-hide taskbar is currently hidden.
        let vis_w =
            (bar_rect.right.min(monitor_rect.right) - bar_rect.left.max(monitor_rect.left)).max(0);
        let vis_h =
            (bar_rect.bottom.min(monitor_rect.bottom) - bar_rect.top.max(monitor_rect.top)).max(0);
        let visible = IsWindowVisible(tray_hwnd).as_bool() && vis_w >= 64 && vis_h >= 16;

        let notify_cls = wide("TrayNotifyWnd");
        let notify_rect = FindWindowExW(Some(tray_hwnd), None, pcwstr(&notify_cls), PCWSTR::null())
            .ok()
            .and_then(|h| {
                let mut r = RECT::default();
                GetWindowRect(h, &mut r).ok().map(|()| r)
            });

        let mon_mid_y = (monitor_rect.top + monitor_rect.bottom) / 2;
        let on_top_edge = bar_rect.top < mon_mid_y && (bar_rect.bottom - bar_rect.top) < 160;

        Some(TaskbarGeom {
            tray_hwnd,
            bar_rect,
            monitor_rect,
            notify_rect,
            visible,
            on_top_edge,
        })
    }
}

/// Compute the horizontal screen X coordinate of the taskbar status bar for the active dock
/// side (`Right` hugs immediately against the system tray / far right; `Left` hugs the far left
/// edge of the taskbar), applying any horizontal drag offset and clamping inside `bar_rect`.
fn compute_bar_x(
    dock: TaskbarDock,
    bar_rect: RECT,
    notify_rect: Option<RECT>,
    w: i32,
    offset_x: i32,
    scale: f32,
) -> i32 {
    let right_gap = (2.0 * scale).round() as i32;
    let left_gap = (4.0 * scale).round() as i32;
    let default_x = match dock {
        TaskbarDock::Right => match notify_rect {
            Some(nr) if nr.right > nr.left && nr.left > bar_rect.left + w + right_gap => {
                nr.left - w - right_gap
            }
            _ => bar_rect.right - w - right_gap,
        },
        TaskbarDock::Left => bar_rect.left + left_gap,
    };
    let min_x = bar_rect.left + 2;
    let max_x = (bar_rect.right - w - 2).max(min_x);
    (default_x + offset_x).clamp(min_x, max_x)
}

/// True when a fullscreen application covers the taskbar's monitor.
unsafe fn fullscreen_app_active(monitor_rect: RECT, self_hwnd: HWND, tip_hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == self_hwnd || fg == tip_hwnd || !IsWindowVisible(fg).as_bool() {
            return false;
        }
        let mut cls_buf = [0u16; 64];
        let len = GetClassNameW(fg, &mut cls_buf).max(0) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
        ) {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        r.left <= monitor_rect.left
            && r.top <= monitor_rect.top
            && r.right >= monitor_rect.right
            && r.bottom >= monitor_rect.bottom
    }
}

// ---------------------------------------------------------------------------------------------
// Thread state & window procedure
// ---------------------------------------------------------------------------------------------

struct State {
    shared: Arc<Shared>,
    commands: Sender<TrayCommand>,
    repaint: Box<dyn Fn()>,
    tip_hwnd: HWND,
    bar_surface: LayeredSurface,
    tip_surface: LayeredSurface,
    raster: TextRaster,
    taskbar_created: u32,

    sample: BarSample,
    from_levels: AnimLevels,
    target_levels: AnimLevels,
    anim_start: Option<Instant>,
    anim_running: bool,

    light_theme: bool,
    scale: f32,
    taskbar_h: i32,
    on_top_edge: bool,
    last_rect: RECT,
    shown: bool,

    hovered: bool,
    hover_since: Option<Instant>,
    tip_shown: bool,
    tip_key: Option<(u64, u64, bool, u32, RECT)>,
    menu_open: bool,

    dragging: bool,
    drag_moved: bool,
    drag_start_cursor_x: i32,
    drag_start_offset_x: i32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

impl State {
    fn current_anim(&self) -> (AnimLevels, f32, bool) {
        let Some(start) = self.anim_start else {
            return (self.target_levels, 1.0, false);
        };
        let raw = (start.elapsed().as_secs_f32() * 1000.0 / ANIM_DURATION_MS).clamp(0.0, 1.0);
        let eased = ease_out_cubic(raw);
        let lv = self.from_levels.lerp(self.target_levels, eased);
        (lv, eased, raw < 1.0)
    }

    fn ingest_snapshot(&mut self, hwnd: HWND) {
        let snap = self.shared.snapshot();
        if snap.seq == self.sample.seq && self.sample.seq != 0 {
            return;
        }
        let (cur, _, _) = self.current_anim();
        let next = BarSample::from_snapshot(&snap);
        let target = AnimLevels::from_sample(&next);
        self.from_levels = cur;
        self.target_levels = target;
        self.sample = next;
        self.anim_start = Some(Instant::now());
        if !self.anim_running {
            self.anim_running = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_ANIM, ANIM_FRAME_MS, None);
            }
        }
    }

    fn hide_tip(&mut self) {
        if self.tip_shown {
            self.tip_shown = false;
            self.tip_key = None;
            unsafe {
                let _ = ShowWindow(self.tip_hwnd, SW_HIDE);
            }
        }
    }

    fn show_or_update_tip(&mut self) {
        if !self.shown || self.dragging || self.menu_open {
            self.hide_tip();
            return;
        }
        let key = (
            self.sample.seq,
            FONT_GEN.load(Ordering::Relaxed),
            self.light_theme,
            (self.scale * 100.0).round() as u32,
            self.last_rect,
        );
        if self.tip_shown && self.tip_key == Some(key) {
            return;
        }
        unsafe {
            let canvas =
                render_tooltip(&self.sample, self.light_theme, self.scale, &mut self.raster);
            let gap = (8.0 * self.scale).round() as i32;
            let bar_cx = (self.last_rect.left + self.last_rect.right) / 2;
            let mut tx = bar_cx - canvas.w as i32 / 2;
            let mut ty = if self.on_top_edge {
                self.last_rect.bottom + gap
            } else {
                self.last_rect.top - canvas.h as i32 - gap
            };
            if let Some(geom) = query_taskbar() {
                let mr = geom.monitor_rect;
                tx = tx.clamp(mr.left + 6, (mr.right - canvas.w as i32 - 6).max(mr.left));
                ty = ty.clamp(mr.top + 6, (mr.bottom - canvas.h as i32 - 6).max(mr.top));
            }
            let need_show = !self.tip_shown;
            self.tip_surface
                .present(self.tip_hwnd, &canvas, POINT { x: tx, y: ty });
            if need_show {
                self.tip_shown = true;
                let _ = SetWindowPos(
                    self.tip_hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOREDRAW
                        | SWP_NOSENDCHANGING
                        | SWP_SHOWWINDOW,
                );
            }
            self.tip_key = Some(key);
        }
    }

    fn sync_and_paint(&mut self, hwnd: HWND, force_zorder: bool) {
        let style = style_from_u8(STYLE.load(Ordering::Relaxed));
        let metrics = MeterMetrics::from_bits(METRICS.load(Ordering::Relaxed));
        if style == TaskbarStyle::Off || !metrics.any() {
            if self.shown {
                self.shown = false;
                self.hide_tip();
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            return;
        }

        let geom = unsafe { query_taskbar() };
        let Some(geom) = geom else {
            if self.shown {
                self.shown = false;
                self.hide_tip();
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            return;
        };

        let fullscreen = unsafe { fullscreen_app_active(geom.monitor_rect, hwnd, self.tip_hwnd) };
        if !geom.visible || fullscreen {
            if self.shown {
                self.shown = false;
                self.hide_tip();
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            return;
        }

        let scale = unsafe { dpi_scale() };
        self.scale = scale;
        let font_spec = current_font_spec();
        unsafe { self.raster.set_style(scale, &font_spec) };

        let tb_h = (geom.bar_rect.bottom - geom.bar_rect.top).max(32);
        let tb_w = geom.bar_rect.right - geom.bar_rect.left;
        // Guard vertical taskbars (rare on Win10) by capping effective bar height.
        let eff_h = if tb_w >= tb_h {
            tb_h
        } else {
            (40.0 * scale).round() as i32
        };
        self.taskbar_h = eff_h;
        LOGICAL_TASKBAR_H.store(
            (eff_h as f32 / scale).round().clamp(32.0, 64.0) as i32,
            Ordering::Relaxed,
        );
        self.on_top_edge = geom.on_top_edge;

        let (levels, scroll_t, still_animating) = self.current_anim();
        if !still_animating && self.anim_running {
            self.anim_running = false;
            self.anim_start = None;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
            }
        }

        let canvas = render_bar_canvas(
            style,
            metrics,
            &self.sample,
            levels,
            scroll_t,
            self.light_theme,
            self.hovered || self.dragging,
            scale,
            eff_h,
            font_spec.size,
            Some(&mut self.raster),
        );

        let w = canvas.w as i32;
        let h = canvas.h as i32;
        let dock = dock_from_u8(DOCK.load(Ordering::Relaxed));
        let x = compute_bar_x(
            dock,
            geom.bar_rect,
            geom.notify_rect,
            w,
            OFFSET_X.load(Ordering::Relaxed),
            scale,
        );
        let y = geom.bar_rect.top + (tb_h - h) / 2;

        self.last_rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };

        let need_show = !self.shown;
        unsafe {
            self.bar_surface.present(hwnd, &canvas, POINT { x, y });
            // UpdateLayeredWindow already positioned and sized the layered surface atomically;
            // only use SetWindowPos for Z-order / initial show, never for move/size or redraw.
            let need_zorder = force_zorder || need_show || !is_above(hwnd, geom.tray_hwnd);
            if need_zorder {
                let mut flags =
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOSENDCHANGING;
                if need_show {
                    flags |= SWP_SHOWWINDOW;
                }
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
        }
        self.shown = true;

        if self.tip_shown {
            self.show_or_update_tip();
        }
    }

    fn show_menu(&mut self, hwnd: HWND) {
        self.menu_open = true;
        self.hide_tip();
        let cur_style = style_from_u8(STYLE.load(Ordering::Relaxed));
        let cur_metrics = MeterMetrics::from_bits(METRICS.load(Ordering::Relaxed));
        let cur_dock = dock_from_u8(DOCK.load(Ordering::Relaxed));
        let has_offset = OFFSET_X.load(Ordering::Relaxed) != 0;

        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                self.menu_open = false;
                return;
            };
            let item = |m, id: usize, text: &str, checked: bool, enabled: bool| {
                let w = wide(text);
                let mut flags = MF_STRING;
                if checked {
                    flags |= MF_CHECKED;
                }
                if !enabled {
                    flags |= MF_GRAYED;
                }
                let _ = AppendMenuW(m, flags, id, pcwstr(&w));
            };

            item(menu, CMD_OPEN, tr("Open Rust Task Manager"), false, true);
            item(menu, CMD_PERFORMANCE, tr("Performance"), false, true);
            item(menu, CMD_RUN, tr("Run new task\u{2026}"), false, true);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            // Style submenu
            if let Ok(style_menu) = CreatePopupMenu() {
                item(
                    style_menu,
                    CMD_STYLE_GRAPH,
                    tr(TaskbarStyle::Graph.label()),
                    cur_style == TaskbarStyle::Graph,
                    true,
                );
                item(
                    style_menu,
                    CMD_STYLE_BARS,
                    tr(TaskbarStyle::Bars.label()),
                    cur_style == TaskbarStyle::Bars,
                    true,
                );
                let title = wide(tr("Taskbar style"));
                let _ = AppendMenuW(menu, MF_POPUP, style_menu.0 as usize, pcwstr(&title));
            }

            // Metrics submenu
            if let Ok(metrics_menu) = CreatePopupMenu() {
                item(
                    metrics_menu,
                    CMD_METRIC_NET,
                    tr("Network"),
                    cur_metrics.network,
                    true,
                );
                item(metrics_menu, CMD_METRIC_CPU, "CPU", cur_metrics.cpu, true);
                item(metrics_menu, CMD_METRIC_GPU, "GPU", cur_metrics.gpu, true);
                item(
                    metrics_menu,
                    CMD_METRIC_MEM,
                    tr("Memory"),
                    cur_metrics.memory,
                    true,
                );
                item(
                    metrics_menu,
                    CMD_METRIC_DISK,
                    tr("Disk"),
                    cur_metrics.disk,
                    true,
                );
                let title = wide(tr("Displayed metrics"));
                let _ = AppendMenuW(menu, MF_POPUP, metrics_menu.0 as usize, pcwstr(&title));
            }

            // Position submenu (Right / Left / Reset offset)
            if let Ok(pos_menu) = CreatePopupMenu() {
                item(
                    pos_menu,
                    CMD_DOCK_RIGHT,
                    tr(TaskbarDock::Right.label()),
                    cur_dock == TaskbarDock::Right,
                    true,
                );
                item(
                    pos_menu,
                    CMD_DOCK_LEFT,
                    tr(TaskbarDock::Left.label()),
                    cur_dock == TaskbarDock::Left,
                    true,
                );
                let _ = AppendMenuW(pos_menu, MF_SEPARATOR, 0, PCWSTR::null());
                item(
                    pos_menu,
                    CMD_RESET_POS,
                    tr("Reset taskbar position"),
                    false,
                    has_offset,
                );
                let title = wide(tr("Taskbar position"));
                let _ = AppendMenuW(menu, MF_POPUP, pos_menu.0 as usize, pcwstr(&title));
            }
            item(menu, CMD_HIDE_BAR, tr("Hide taskbar bar"), false, true);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            item(
                menu,
                CMD_AUTOSTART,
                tr("Start with Windows"),
                shell::autostart_enabled(),
                true,
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            item(menu, CMD_EXIT, tr("Exit"), false, true);
            let _ = SetMenuDefaultItem(menu, CMD_OPEN as u32, 0);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            self.menu_open = false;

            match cmd.0 as usize {
                CMD_OPEN => self.open(None),
                CMD_PERFORMANCE => self.open(Some(Tab::Performance)),
                CMD_RUN => {
                    let _ = self.commands.send(TrayCommand::RunTask);
                    tray::show_main_window();
                    (self.repaint)();
                }
                CMD_STYLE_GRAPH => self.mutate_settings(hwnd, |s| s.taskbar = TaskbarStyle::Graph),
                CMD_STYLE_BARS => self.mutate_settings(hwnd, |s| s.taskbar = TaskbarStyle::Bars),
                CMD_METRIC_NET => self
                    .mutate_settings(hwnd, |s| s.meter_metrics.network = !s.meter_metrics.network),
                CMD_METRIC_CPU => {
                    self.mutate_settings(hwnd, |s| s.meter_metrics.cpu = !s.meter_metrics.cpu)
                }
                CMD_METRIC_GPU => {
                    self.mutate_settings(hwnd, |s| s.meter_metrics.gpu = !s.meter_metrics.gpu)
                }
                CMD_METRIC_MEM => {
                    self.mutate_settings(hwnd, |s| s.meter_metrics.memory = !s.meter_metrics.memory)
                }
                CMD_METRIC_DISK => {
                    self.mutate_settings(hwnd, |s| s.meter_metrics.disk = !s.meter_metrics.disk)
                }
                CMD_DOCK_RIGHT => self.mutate_settings(hwnd, |s| {
                    s.taskbar_dock = TaskbarDock::Right;
                    s.taskbar_offset_x = 0;
                }),
                CMD_DOCK_LEFT => self.mutate_settings(hwnd, |s| {
                    s.taskbar_dock = TaskbarDock::Left;
                    s.taskbar_offset_x = 0;
                }),
                CMD_RESET_POS => self.mutate_settings(hwnd, |s| s.taskbar_offset_x = 0),
                CMD_HIDE_BAR => self.mutate_settings(hwnd, |s| s.taskbar = TaskbarStyle::Off),
                CMD_AUTOSTART => {
                    let _ = shell::set_autostart(!shell::autostart_enabled());
                }
                CMD_EXIT => {
                    self.hide_tip();
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    tray::shutdown();
                    self.shared.quit();
                    self.shared
                        .wait_done(std::time::Duration::from_millis(1500));
                    std::process::exit(0);
                }
                _ => {}
            }
        }
    }

    fn mutate_settings(&mut self, hwnd: HWND, f: impl FnOnce(&mut Settings)) {
        let updated = Settings::update_on_disk(f);
        STYLE.store(style_to_u8(updated.taskbar), Ordering::Relaxed);
        METRICS.store(updated.meter_metrics.to_bits(), Ordering::Relaxed);
        DOCK.store(dock_to_u8(updated.taskbar_dock), Ordering::Relaxed);
        OFFSET_X.store(updated.taskbar_offset_x, Ordering::Relaxed);
        self.shared
            .set_tray_active(updated.taskbar != TaskbarStyle::Off && updated.meter_metrics.any());
        let _ = self.commands.send(TrayCommand::SettingsUpdated);
        (self.repaint)();
        self.sync_and_paint(hwnd, true);
    }

    fn open(&mut self, tab: Option<Tab>) {
        let _ = self.commands.send(TrayCommand::Open(tab));
        tray::show_main_window();
        (self.repaint)();
    }
}

/// True if `hwnd` appears above `other` in the Z-order.
unsafe fn is_above(hwnd: HWND, other: HWND) -> bool {
    unsafe {
        let mut cur = hwnd;
        for _ in 0..16 {
            let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            if prev == other {
                return false;
            }
            cur = prev;
        }
        true
    }
}

fn handle_layered_paint_msg(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
    match msg {
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_PAINT => {
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            Some(LRESULT(0))
        }
        WM_NCPAINT => Some(LRESULT(0)),
        WM_NCCALCSIZE if wparam.0 != 0 => Some(LRESULT(0)),
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        _ => None,
    }
}

unsafe extern "system" fn tip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = handle_layered_paint_msg(hwnd, msg, wparam) {
        return res;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = handle_layered_paint_msg(hwnd, msg, wparam) {
        return res;
    }
    let handled = STATE.with(|s| {
        let Ok(mut guard) = s.try_borrow_mut() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        match msg {
            WM_REFRESH => {
                state.ingest_snapshot(hwnd);
                state.sync_and_paint(hwnd, false);
                true
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_ANIM => {
                        state.sync_and_paint(hwnd, false);
                    }
                    TIMER_DOCK => {
                        let light = system_uses_light_taskbar();
                        LIGHT_TASKBAR.store(light, Ordering::Relaxed);
                        LIGHT_TASKBAR_INIT.store(true, Ordering::Relaxed);
                        if light != state.light_theme {
                            state.light_theme = light;
                        }
                        state.ingest_snapshot(hwnd);
                        state.sync_and_paint(hwnd, false);
                    }
                    TIMER_HOVER => {
                        let mut pt = POINT::default();
                        let inside = unsafe { GetCursorPos(&mut pt).is_ok() }
                            && pt.x >= state.last_rect.left
                            && pt.x < state.last_rect.right
                            && pt.y >= state.last_rect.top
                            && pt.y < state.last_rect.bottom;
                        if !inside && !state.dragging {
                            state.hovered = false;
                            state.hover_since = None;
                            state.hide_tip();
                            unsafe {
                                let _ = KillTimer(Some(hwnd), TIMER_HOVER);
                            }
                            state.sync_and_paint(hwnd, false);
                        } else if inside
                            && !state.tip_shown
                            && !state.dragging
                            && !state.menu_open
                            && state
                                .hover_since
                                .is_some_and(|t| t.elapsed().as_millis() >= TIP_DELAY_MS)
                        {
                            state.show_or_update_tip();
                        }
                    }
                    _ => {}
                }
                true
            }
            WM_MOUSEMOVE => {
                if state.dragging {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        let dx = pt.x - state.drag_start_cursor_x;
                        if dx.abs() >= DRAG_THRESHOLD_PX {
                            state.drag_moved = true;
                        }
                        if state.drag_moved {
                            OFFSET_X.store(state.drag_start_offset_x + dx, Ordering::Relaxed);
                            state.sync_and_paint(hwnd, false);
                        }
                    }
                } else if !state.hovered {
                    state.hovered = true;
                    state.hover_since = Some(Instant::now());
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_HOVER, HOVER_POLL_MS, None);
                    }
                    state.sync_and_paint(hwnd, false);
                }
                true
            }
            WM_LBUTTONDOWN => {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                state.dragging = true;
                state.drag_moved = false;
                state.drag_start_cursor_x = pt.x;
                state.drag_start_offset_x = OFFSET_X.load(Ordering::Relaxed);
                state.hide_tip();
                unsafe {
                    SetCapture(hwnd);
                }
                true
            }
            WM_LBUTTONDBLCLK => {
                if state.dragging {
                    state.dragging = false;
                    state.drag_moved = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                state.hide_tip();
                if click_action() == TaskbarClickAction::DoubleClick {
                    if tray::main_window_shown() {
                        tray::hide_main_window();
                    } else {
                        state.open(None);
                    }
                }
                true
            }
            WM_LBUTTONUP => {
                if state.dragging {
                    let moved = state.drag_moved;
                    state.dragging = false;
                    state.drag_moved = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if moved {
                        // Persist clamped offset to disk.
                        let off = OFFSET_X.load(Ordering::Relaxed);
                        state.mutate_settings(hwnd, |s| s.taskbar_offset_x = off);
                    } else if click_action() == TaskbarClickAction::SingleClick {
                        if tray::main_window_shown() {
                            tray::hide_main_window();
                        } else {
                            state.open(None);
                        }
                    }
                }
                true
            }
            WM_RBUTTONUP => {
                state.show_menu(hwnd);
                true
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                let light = system_uses_light_taskbar();
                LIGHT_TASKBAR.store(light, Ordering::Relaxed);
                LIGHT_TASKBAR_INIT.store(true, Ordering::Relaxed);
                state.light_theme = light;
                state.sync_and_paint(hwnd, true);
                true
            }
            WM_SHUTDOWN => {
                state.hide_tip();
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    let _ = KillTimer(Some(hwnd), TIMER_DOCK);
                    let _ = KillTimer(Some(hwnd), TIMER_HOVER);
                    let _ = DestroyWindow(state.tip_hwnd);
                    let _ = DestroyWindow(hwnd);
                    PostQuitMessage(0);
                }
                true
            }
            m if m == state.taskbar_created && m != 0 => {
                state.shown = false;
                let light = system_uses_light_taskbar();
                LIGHT_TASKBAR.store(light, Ordering::Relaxed);
                LIGHT_TASKBAR_INIT.store(true, Ordering::Relaxed);
                state.light_theme = light;
                state.sync_and_paint(hwnd, true);
                true
            }
            _ => false,
        }
    });
    if handled {
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

// ---------------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------------

pub fn spawn(
    shared: Arc<Shared>,
    settings: &Settings,
    commands: Sender<TrayCommand>,
    repaint: impl Fn() + Send + 'static,
) {
    STYLE.store(style_to_u8(settings.taskbar), Ordering::Relaxed);
    METRICS.store(settings.meter_metrics.to_bits(), Ordering::Relaxed);
    DOCK.store(dock_to_u8(settings.taskbar_dock), Ordering::Relaxed);
    OFFSET_X.store(settings.taskbar_offset_x, Ordering::Relaxed);
    CLICK_ACTION.store(click_to_u8(settings.taskbar_click), Ordering::Relaxed);
    store_font_spec(FontSpec::from_settings(settings));

    let _ = std::thread::Builder::new()
        .name("taskbar".into())
        .spawn(move || unsafe {
            let class = wide("RustTaskManagerTaskbar");
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(wnd_proc),
                hCursor: cursor,
                lpszClassName: pcwstr(&class),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let tip_class = wide("RustTaskManagerTaskbarTip");
            let tip_wc = WNDCLASSW {
                lpfnWndProc: Some(tip_wnd_proc),
                lpszClassName: pcwstr(&tip_class),
                ..Default::default()
            };
            RegisterClassW(&tip_wc);

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                pcwstr(&class),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            ) else {
                return;
            };

            let Ok(tip_hwnd) = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT,
                pcwstr(&tip_class),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            ) else {
                let _ = DestroyWindow(hwnd);
                return;
            };

            configure_layered_window(hwnd);
            configure_layered_window(tip_hwnd);

            let scale = dpi_scale();
            let init_font = current_font_spec();
            let (Some(raster), Some(bar_surface), Some(tip_surface)) = (
                TextRaster::new(scale, init_font),
                LayeredSurface::new(),
                LayeredSurface::new(),
            ) else {
                let _ = DestroyWindow(tip_hwnd);
                let _ = DestroyWindow(hwnd);
                return;
            };

            let created = wide("TaskbarCreated");
            let snap = shared.snapshot();
            let init_sample = BarSample::from_snapshot(&snap);
            let init_levels = AnimLevels::from_sample(&init_sample);
            let init_light = system_uses_light_taskbar();
            LIGHT_TASKBAR.store(init_light, Ordering::Relaxed);
            LIGHT_TASKBAR_INIT.store(true, Ordering::Relaxed);

            STATE.with(|s| {
                *s.borrow_mut() = Some(State {
                    shared,
                    commands,
                    repaint: Box::new(repaint),
                    tip_hwnd,
                    bar_surface,
                    tip_surface,
                    raster,
                    taskbar_created: RegisterWindowMessageW(pcwstr(&created)),
                    sample: init_sample,
                    from_levels: init_levels,
                    target_levels: init_levels,
                    anim_start: None,
                    anim_running: false,
                    light_theme: init_light,
                    scale,
                    taskbar_h: 48,
                    on_top_edge: false,
                    last_rect: RECT::default(),
                    shown: false,
                    hovered: false,
                    hover_since: None,
                    tip_shown: false,
                    tip_key: None,
                    menu_open: false,
                    dragging: false,
                    drag_moved: false,
                    drag_start_cursor_x: 0,
                    drag_start_offset_x: 0,
                });
            });

            BAR_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
            let _ = SetTimer(Some(hwnd), TIMER_DOCK, DOCK_POLL_MS, None);
            let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            STATE.with(|s| *s.borrow_mut() = None);
            BAR_HWND.store(0, Ordering::Relaxed);
        });
}

fn post(msg: u32) {
    let h = BAR_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn notify_update() {
    if STYLE.load(Ordering::Relaxed) != 0 && METRICS.load(Ordering::Relaxed) != 0 {
        post(WM_REFRESH);
    }
}

pub fn set_config(settings: &Settings) {
    STYLE.store(style_to_u8(settings.taskbar), Ordering::Relaxed);
    METRICS.store(settings.meter_metrics.to_bits(), Ordering::Relaxed);
    DOCK.store(dock_to_u8(settings.taskbar_dock), Ordering::Relaxed);
    OFFSET_X.store(settings.taskbar_offset_x, Ordering::Relaxed);
    CLICK_ACTION.store(click_to_u8(settings.taskbar_click), Ordering::Relaxed);
    store_font_spec(FontSpec::from_settings(settings));
    post(WM_REFRESH);
}

pub fn is_active() -> bool {
    STYLE.load(Ordering::Relaxed) != 0
        && METRICS.load(Ordering::Relaxed) != 0
        && BAR_HWND.load(Ordering::Relaxed) != 0
}

/// Whether the Windows taskbar currently uses a light theme (kept synced by the taskbar thread).
pub fn is_light_taskbar() -> bool {
    if LIGHT_TASKBAR_INIT.load(Ordering::Relaxed) {
        LIGHT_TASKBAR.load(Ordering::Relaxed)
    } else {
        let light = system_uses_light_taskbar();
        LIGHT_TASKBAR.store(light, Ordering::Relaxed);
        LIGHT_TASKBAR_INIT.store(true, Ordering::Relaxed);
        light
    }
}

/// Convert premultiplied BGRA (Win32 DIB / `Canvas`) to premultiplied RGBA (egui `ColorImage`).
pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

thread_local! {
    static PREVIEW_RASTER: RefCell<Option<TextRaster>> = const { RefCell::new(None) };
}

/// Render the exact live taskbar status bar content into a premultiplied RGBA image for in-app
/// preview (single source of truth: calls the exact same `render_bar_canvas` + `TextRaster` path
/// as the Windows taskbar overlay).
pub fn render_preview_rgba(
    style: TaskbarStyle,
    metrics: MeterMetrics,
    font: &FontSpec,
    snap: &Snapshot,
    light: bool,
    hovered: bool,
    scale: f32,
) -> (usize, usize, Vec<u8>) {
    let scale = scale.clamp(1.0, 3.0);
    let taskbar_h =
        (LOGICAL_TASKBAR_H.load(Ordering::Relaxed).clamp(32, 64) as f32 * scale).round() as i32;
    let sample = BarSample::from_snapshot(snap);
    let levels = AnimLevels::from_sample(&sample);
    let canvas = PREVIEW_RASTER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = unsafe { TextRaster::new(scale, font.clone()) };
        }
        if let Some(raster) = slot.as_mut() {
            unsafe { raster.set_style(scale, font) };
        }
        render_bar_canvas(
            style,
            metrics,
            &sample,
            levels,
            1.0,
            light,
            hovered,
            scale,
            taskbar_h,
            font.size,
            slot.as_mut(),
        )
    });
    let rgba = bgra_to_rgba(&canvas.px);
    (canvas.w, canvas.h, rgba)
}

pub fn shutdown() {
    post(WM_SHUTDOWN);
    for _ in 0..40 {
        if BAR_HWND.load(Ordering::Relaxed) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_network_bytes_compactly() {
        assert_eq!(fmt_net_bytes(0.0), "0 B/s");
        assert_eq!(fmt_net_bytes(512.0), "512 B/s");
        assert_eq!(fmt_net_bytes(1536.0), "1.5 KB/s");
        assert_eq!(fmt_net_bytes(250.0 * 1024.0), "250 KB/s");
        assert_eq!(fmt_net_bytes(2.5 * 1024.0 * 1024.0), "2.5 MB/s");
        assert_eq!(fmt_net_bytes(1.5 * 1024.0 * 1024.0 * 1024.0), "1.5 GB/s");
    }

    #[test]
    fn animation_interpolation_is_bounded() {
        let a = AnimLevels {
            net_up: 0.1,
            net_down: 0.2,
            cpu: 0.2,
            gpu: 0.0,
            mem: 0.5,
            disk: 0.1,
        };
        let b = AnimLevels {
            net_up: 0.9,
            net_down: 0.8,
            cpu: 0.8,
            gpu: 1.0,
            mem: 0.7,
            disk: 0.5,
        };
        let mid = a.lerp(b, ease_out_cubic(0.5));
        assert!(mid.cpu > 0.5 && mid.cpu < 0.8);
        let end = a.lerp(b, ease_out_cubic(1.0));
        assert!((end.gpu - 1.0).abs() < 1e-6);
    }

    #[test]
    fn bar_canvas_renders_both_styles_and_adapts_width_to_metrics() {
        let sample = BarSample {
            seq: 1,
            net_up_bytes: 120_000.0,
            net_down_bytes: 2_400_000.0,
            net_up_hist: vec![50_000.0, 90_000.0, 120_000.0],
            net_down_hist: vec![1_000_000.0, 1_800_000.0, 2_400_000.0],
            net_scale: 5_000_000.0,
            net_adapter: "Ethernet".into(),
            cpu_pct: 42.0,
            cpu_ghz: 3.6,
            cpu_hist: vec![20.0, 35.0, 42.0],
            gpu_pct: Some(25.0),
            gpu_hist: vec![10.0, 18.0, 25.0],
            mem_pct: 64.0,
            mem_hist: vec![63.0, 64.0, 64.0],
            disk_pct: Some(12.0),
            disk_hist: vec![5.0, 8.0, 12.0],
            ..Default::default()
        };
        let levels = AnimLevels::from_sample(&sample);
        let all = MeterMetrics::default();
        let cpu_only = MeterMetrics {
            network: false,
            cpu: true,
            gpu: false,
            memory: false,
            disk: false,
        };

        let c_graph_all = render_bar_canvas(
            TaskbarStyle::Graph,
            all,
            &sample,
            levels,
            1.0,
            false,
            false,
            1.0,
            48,
            DEFAULT_TASKBAR_FONT_SIZE,
            None,
        );
        let c_graph_one = render_bar_canvas(
            TaskbarStyle::Graph,
            cpu_only,
            &sample,
            levels,
            1.0,
            false,
            false,
            1.0,
            48,
            DEFAULT_TASKBAR_FONT_SIZE,
            None,
        );
        let c_bars_all = render_bar_canvas(
            TaskbarStyle::Bars,
            all,
            &sample,
            levels,
            1.0,
            true,
            true,
            1.0,
            48,
            DEFAULT_TASKBAR_FONT_SIZE,
            None,
        );

        assert!(c_graph_all.w > c_graph_one.w);
        assert!(c_graph_all.w > c_bars_all.w);
        // Non-transparent pixels were actually drawn in all modes.
        assert!(c_graph_all.px.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        assert!(c_bars_all.px.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        // Unhovered corners stay fully transparent so the taskbar shows through.
        assert_eq!(c_graph_all.px[3], 0);
    }

    #[test]
    fn meter_metrics_bitmask_roundtrip() {
        for bits in 0u8..32 {
            let m = MeterMetrics::from_bits(bits);
            assert_eq!(m.to_bits(), bits);
            assert_eq!(m.any(), bits != 0);
        }
    }

    #[test]
    fn preview_rgba_matches_live_taskbar_renderer() {
        let snap = Snapshot::default();
        let all = MeterMetrics::default();
        let font = FontSpec::default();
        let (w, h, rgba) =
            render_preview_rgba(TaskbarStyle::Graph, all, &font, &snap, false, false, 1.0);
        assert!(w > 100 && h >= 26);
        assert_eq!(rgba.len(), w * h * 4);
        // Outer corner remains transparent; interior has rendered content.
        assert_eq!(rgba[3], 0);
        assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 200));

        // Light theme renders crisp dark ink via black-on-white ClearType path too.
        let (wl, hl, rgba_l) =
            render_preview_rgba(TaskbarStyle::Bars, all, &font, &snap, true, false, 1.0);
        assert!(wl > 60 && hl >= 26);
        assert!(rgba_l.as_chunks::<4>().0.iter().any(|p| p[3] > 200));

        // Default font Microsoft YaHei UI is included in enumerated fonts.
        assert!(available_fonts().iter().any(|f| f == DEFAULT_FONT_FAMILY));

        // BGRA -> RGBA channel swap preserves premultiplied alpha.
        assert_eq!(bgra_to_rgba(&[10, 20, 30, 200]), vec![30, 20, 10, 200]);
    }

    #[test]
    fn dock_position_hugs_right_tray_or_left_edge() {
        let bar = RECT {
            left: 0,
            top: 1032,
            right: 1920,
            bottom: 1080,
        };
        let notify = RECT {
            left: 1680,
            top: 1032,
            right: 1920,
            bottom: 1080,
        };
        // Right dock with TrayNotifyWnd hugs immediately to its left (2px gap).
        assert_eq!(
            compute_bar_x(TaskbarDock::Right, bar, Some(notify), 300, 0, 1.0),
            1680 - 300 - 2
        );
        // Right dock without TrayNotifyWnd hugs far right edge of taskbar.
        assert_eq!(
            compute_bar_x(TaskbarDock::Right, bar, None, 300, 0, 1.0),
            1920 - 300 - 2
        );
        // Left dock sits at the left edge of the taskbar.
        assert_eq!(
            compute_bar_x(TaskbarDock::Left, bar, Some(notify), 300, 0, 1.0),
            4
        );
        // Drag offset shifts and clamps cleanly inside the taskbar.
        assert_eq!(
            compute_bar_x(TaskbarDock::Left, bar, Some(notify), 300, 120, 1.0),
            124
        );
        assert_eq!(
            compute_bar_x(TaskbarDock::Left, bar, Some(notify), 300, -500, 1.0),
            2
        );
    }

    #[test]
    fn layered_surface_present_succeeds_on_repeated_same_size_updates() {
        unsafe {
            let class = wide("RtmLayeredSurfaceTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tip_wnd_proc),
                lpszClassName: pcwstr(&class),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pcwstr(&class),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .expect("create hidden layered test window");
            let mut surf = LayeredSurface::new().expect("create layered surface");
            let mut canvas = Canvas::new(64, 32);
            canvas.fill_rounded_rect(1.0, 1.0, 62.0, 30.0, 4.0, [20, 40, 80], 220);
            let pos = POINT { x: 100, y: 100 };

            assert!(
                surf.present(hwnd, &canvas, pos),
                "first present must succeed"
            );
            let first_bmp = surf.bmp;
            // Subsequent tick at identical position & size (the normal live-refresh case).
            canvas.fill_rounded_rect(8.0, 8.0, 20.0, 16.0, 2.0, [240, 180, 0], 255);
            assert!(
                surf.present(hwnd, &canvas, pos),
                "repeated same-size present must succeed so live updates repaint"
            );
            assert_eq!(
                surf.bmp, first_bmp,
                "same-size update must reuse DIB bitmap"
            );
            let dib_bytes = std::slice::from_raw_parts(surf.bits, canvas.px.len());
            assert_eq!(
                dib_bytes,
                canvas.px.as_slice(),
                "DIB surface must reflect updated frame pixels"
            );

            // Resize reallocates the DIB cleanly and succeeds.
            let mut wider = Canvas::new(96, 32);
            wider.fill_rounded_rect(1.0, 1.0, 94.0, 30.0, 4.0, [10, 90, 60], 220);
            assert!(
                surf.present(hwnd, &wider, pos),
                "resized present must succeed"
            );
            assert_eq!((surf.w, surf.h), (96, 32));

            let _ = DestroyWindow(hwnd);
        }
    }
}
