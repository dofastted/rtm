//! User settings, stored as JSON in `%APPDATA%\RustTaskManager\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum Tab {
    #[default]
    Processes,
    Performance,
    AppHistory,
    Startup,
    Users,
    Details,
    Services,
    Settings,
}

impl Tab {
    pub const PAGES: [Tab; 7] = [
        Tab::Processes,
        Tab::Performance,
        Tab::AppHistory,
        Tab::Startup,
        Tab::Users,
        Tab::Details,
        Tab::Services,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Processes => "Processes",
            Tab::Performance => "Performance",
            Tab::AppHistory => "App history",
            Tab::Startup => "Startup apps",
            Tab::Users => "Users",
            Tab::Details => "Details",
            Tab::Services => "Services",
            Tab::Settings => "Settings",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum UpdateSpeed {
    High,
    #[default]
    Normal,
    Low,
    Paused,
}

impl UpdateSpeed {
    pub const ALL: [UpdateSpeed; 4] = [
        UpdateSpeed::High,
        UpdateSpeed::Normal,
        UpdateSpeed::Low,
        UpdateSpeed::Paused,
    ];

    pub fn label(self) -> &'static str {
        match self {
            UpdateSpeed::High => "High (0.5 s)",
            UpdateSpeed::Normal => "Normal (1 s)",
            UpdateSpeed::Low => "Low (4 s)",
            UpdateSpeed::Paused => "Paused",
        }
    }

    pub fn interval_ms(self) -> u64 {
        match self {
            UpdateSpeed::High => 500,
            UpdateSpeed::Normal | UpdateSpeed::Paused => 1000,
            UpdateSpeed::Low => 4000,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePref {
    pub const ALL: [ThemePref; 3] = [ThemePref::System, ThemePref::Light, ThemePref::Dark];
    pub fn label(self) -> &'static str {
        match self {
            ThemePref::System => "Use system setting",
            ThemePref::Light => "Light",
            ThemePref::Dark => "Dark",
        }
    }
}

/// What is shown directly on the Windows taskbar.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TaskbarStyle {
    Off,
    /// Mini animated sparklines with live readings.
    #[default]
    Graph,
    /// Animated level bars with live readings.
    Bars,
}

impl TaskbarStyle {
    pub const ALL: [TaskbarStyle; 3] = [TaskbarStyle::Graph, TaskbarStyle::Bars, TaskbarStyle::Off];
    pub fn label(self) -> &'static str {
        match self {
            TaskbarStyle::Off => "Off",
            TaskbarStyle::Graph => "Sparkline graphs",
            TaskbarStyle::Bars => "Level bars",
        }
    }
}

/// Which side of the Windows taskbar the status bar docks to by default.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TaskbarDock {
    /// Flush against the right side (immediately beside the system tray).
    #[default]
    Right,
    /// Flush against the left side of the taskbar.
    Left,
}

impl TaskbarDock {
    pub const ALL: [TaskbarDock; 2] = [TaskbarDock::Right, TaskbarDock::Left];

    pub fn label(self) -> &'static str {
        match self {
            TaskbarDock::Right => "Right",
            TaskbarDock::Left => "Left",
        }
    }
}

/// How clicking the taskbar status bar or tray icon opens/toggles the main window.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TaskbarClickAction {
    #[default]
    SingleClick,
    DoubleClick,
}

impl TaskbarClickAction {
    pub const ALL: [TaskbarClickAction; 2] = [
        TaskbarClickAction::SingleClick,
        TaskbarClickAction::DoubleClick,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TaskbarClickAction::SingleClick => "Single click",
            TaskbarClickAction::DoubleClick => "Double click",
        }
    }
}

/// Font weight used for the taskbar status bar and UI typography.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FontWeight {
    Light,
    #[default]
    Regular,
    Medium,
    Semibold,
    Bold,
}

impl FontWeight {
    pub const ALL: [FontWeight; 5] = [
        FontWeight::Light,
        FontWeight::Regular,
        FontWeight::Medium,
        FontWeight::Semibold,
        FontWeight::Bold,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FontWeight::Light => "Light (300)",
            FontWeight::Regular => "Regular (400)",
            FontWeight::Medium => "Medium (500)",
            FontWeight::Semibold => "Semibold (600)",
            FontWeight::Bold => "Bold (700)",
        }
    }

    /// Win32 GDI weight for labels and tooltip body text.
    pub fn label_weight(self) -> i32 {
        match self {
            FontWeight::Light => 300,
            FontWeight::Regular => 400,
            FontWeight::Medium => 500,
            FontWeight::Semibold => 600,
            FontWeight::Bold => 700,
        }
    }

    /// Win32 GDI weight for primary values and titles.
    pub fn value_weight(self) -> i32 {
        match self {
            FontWeight::Light => 400,
            FontWeight::Regular => 600,
            FontWeight::Medium => 600,
            FontWeight::Semibold => 700,
            FontWeight::Bold => 800,
        }
    }
}

pub const DEFAULT_FONT_FAMILY: &str = "Microsoft YaHei UI";
pub const DEFAULT_TASKBAR_FONT_SIZE: u8 = 12;
pub const TASKBAR_FONT_SIZES: [u8; 6] = [10, 11, 12, 13, 14, 15];

/// Which system resources are shown on the taskbar widget and tray meter.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct MeterMetrics {
    pub network: bool,
    pub cpu: bool,
    pub gpu: bool,
    pub memory: bool,
    pub disk: bool,
}

impl Default for MeterMetrics {
    fn default() -> Self {
        Self {
            network: true,
            cpu: true,
            gpu: true,
            memory: true,
            disk: true,
        }
    }
}

impl MeterMetrics {
    pub const BIT_NETWORK: u8 = 1 << 0;
    pub const BIT_CPU: u8 = 1 << 1;
    pub const BIT_GPU: u8 = 1 << 2;
    pub const BIT_MEMORY: u8 = 1 << 3;
    pub const BIT_DISK: u8 = 1 << 4;

    pub fn any(self) -> bool {
        self.network || self.cpu || self.gpu || self.memory || self.disk
    }

    pub fn to_bits(self) -> u8 {
        (if self.network { Self::BIT_NETWORK } else { 0 })
            | (if self.cpu { Self::BIT_CPU } else { 0 })
            | (if self.gpu { Self::BIT_GPU } else { 0 })
            | (if self.memory { Self::BIT_MEMORY } else { 0 })
            | (if self.disk { Self::BIT_DISK } else { 0 })
    }

    pub fn from_bits(bits: u8) -> Self {
        Self {
            network: bits & Self::BIT_NETWORK != 0,
            cpu: bits & Self::BIT_CPU != 0,
            gpu: bits & Self::BIT_GPU != 0,
            memory: bits & Self::BIT_MEMORY != 0,
            disk: bits & Self::BIT_DISK != 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CpuGraphMode {
    #[default]
    Overall,
    Logical,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub language: crate::i18n::Language,
    pub default_tab: Tab,
    pub update_speed: UpdateSpeed,
    pub theme: ThemePref,
    pub always_on_top: bool,
    pub nav_collapsed: bool,
    /// Processes tab: group into Apps / Background processes / Windows processes.
    pub group_by_type: bool,
    pub cpu_graph: CpuGraphMode,
    pub show_kernel_times: bool,
    pub confirm_end_process: bool,
    /// Sample GPU counters (the most expensive data source).
    pub monitor_gpu: bool,
    /// Use GPU hardware acceleration for the window (off = prefer software rendering / WARP).
    pub hardware_acceleration: bool,
    /// Names of the visible columns on the Details tab (empty = defaults).
    pub details_columns: Vec<String>,
    /// Embedded live status bar on the Windows taskbar.
    pub taskbar: TaskbarStyle,
    /// Which metrics are displayed in the taskbar status bar.
    pub meter_metrics: MeterMetrics,
    /// Which side of the taskbar the status bar docks to (`Right` or `Left`).
    pub taskbar_dock: TaskbarDock,
    /// User horizontal drag offset (in physical pixels) relative to default taskbar dock position.
    pub taskbar_offset_x: i32,
    /// Single-click or double-click on the taskbar status bar / tray icon to open RTM.
    pub taskbar_click: TaskbarClickAction,
    /// Preferred Windows font family for regular body text and taskbar labels
    /// (defaults to Microsoft YaHei UI).
    pub font_family: String,
    /// Preferred font weight for regular body text and taskbar labels.
    pub font_weight: FontWeight,
    /// Preferred Windows font family for bold headings, emphasis, and taskbar values
    /// (empty = follow `font_family`).
    pub bold_font_family: String,
    /// Optional explicit font weight for bold headings, emphasis, and taskbar values
    /// (`None` = automatically derive a heavier weight from `font_weight`).
    pub bold_font_weight: Option<FontWeight>,
    /// Base font size (in logical pixels, 10..=15) for the taskbar status bar.
    pub taskbar_font_size: u8,
    /// Closing the window keeps the program (and the meter) running.
    pub close_to_tray: bool,
    pub welcome_seen: bool,
    /// The "still running here" notification is shown only once.
    pub tray_hint_shown: bool,
    /// "Not now" on the reminder to use this as the Task Manager: never ask again.
    pub takeover_prompt_dismissed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: crate::i18n::Language::System,
            default_tab: Tab::Processes,
            update_speed: UpdateSpeed::Normal,
            theme: ThemePref::System,
            always_on_top: false,
            nav_collapsed: false,
            group_by_type: true,
            cpu_graph: CpuGraphMode::Overall,
            show_kernel_times: false,
            confirm_end_process: true,
            monitor_gpu: true,
            hardware_acceleration: true,
            details_columns: Vec::new(),
            taskbar: TaskbarStyle::Graph,
            meter_metrics: MeterMetrics::default(),
            taskbar_dock: TaskbarDock::Right,
            taskbar_offset_x: 0,
            taskbar_click: TaskbarClickAction::SingleClick,
            font_family: DEFAULT_FONT_FAMILY.to_string(),
            font_weight: FontWeight::Regular,
            bold_font_family: String::new(),
            bold_font_weight: None,
            taskbar_font_size: DEFAULT_TASKBAR_FONT_SIZE,
            close_to_tray: true,
            welcome_seen: false,
            tray_hint_shown: false,
            takeover_prompt_dismissed: false,
        }
    }
}

/// Strip a trailing font weight suffix (e.g. `"HarmonyOS Sans Light"` -> `"HarmonyOS Sans"`,
/// `"MiSans-Regular"` -> `"MiSans"`) so weight selection operates on the base family rather than
/// locking both regular and bold faces to a single sub-family.
pub fn strip_font_weight_suffix(name: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "extra light",
        "ultra light",
        "semi light",
        "extra bold",
        "ultra bold",
        "semi bold",
        "demi bold",
        "extralight",
        "ultralight",
        "semilight",
        "extrabold",
        "ultrabold",
        "semibold",
        "demibold",
        "regular",
        "normal",
        "medium",
        "light",
        "heavy",
        "black",
        "thin",
        "book",
        "bold",
    ];
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in SUFFIXES {
        if let Some(prefix) = lower.strip_suffix(suffix)
            && matches!(prefix.as_bytes().last(), Some(b' ' | b'-'))
        {
            let cut = prefix.len() - 1;
            let base = trimmed[..cut].trim_end_matches([' ', '-']);
            if !base.is_empty() {
                return base;
            }
        }
    }
    trimmed
}

/// `%APPDATA%\RustTaskManager` (created on demand).
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("RustTaskManager");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

impl Settings {
    fn path() -> PathBuf {
        data_dir().join("settings.json")
    }

    pub fn load() -> Settings {
        let _g = SETTINGS_LOCK.lock().ok();
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _g = SETTINGS_LOCK.lock().ok();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), json);
        }
    }

    /// Atomically load, mutate, and save settings on disk (used when the taskbar/tray menu
    /// changes an option while the main window may be hidden).
    pub fn update_on_disk(f: impl FnOnce(&mut Settings)) -> Settings {
        let _g = SETTINGS_LOCK.lock().ok();
        let mut s: Settings = std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|txt| serde_json::from_str(&txt).ok())
            .unwrap_or_default();
        f(&mut s);
        if let Ok(json) = serde_json::to_string_pretty(&s) {
            let _ = std::fs::write(Self::path(), json);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_trailing_font_weight_suffixes_safely() {
        assert_eq!(
            strip_font_weight_suffix("HarmonyOS Sans Light"),
            "HarmonyOS Sans"
        );
        assert_eq!(
            strip_font_weight_suffix("Microsoft YaHei UI Light"),
            "Microsoft YaHei UI"
        );
        assert_eq!(strip_font_weight_suffix("MiSans-Regular"), "MiSans");
        assert_eq!(
            strip_font_weight_suffix("JetBrains Mono Extra Bold"),
            "JetBrains Mono"
        );
        assert_eq!(
            strip_font_weight_suffix("Microsoft YaHei UI"),
            "Microsoft YaHei UI"
        );
        assert_eq!(
            strip_font_weight_suffix("Segoe UI Variable Text"),
            "Segoe UI Variable Text"
        );
        assert_eq!(strip_font_weight_suffix("Light"), "Light");
    }

    #[test]
    fn hardware_acceleration_defaults_true_for_older_settings_json() {
        let loaded: Settings = serde_json::from_str("{}").expect("valid empty settings json");
        assert!(loaded.hardware_acceleration);
    }
}
