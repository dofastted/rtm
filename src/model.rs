//! Plain data types shared between the sampler thread and the UI.

use std::collections::HashMap;
use std::sync::Arc;

/// Number of samples kept for every graph (Task Manager shows 60 seconds).
pub const HISTORY_LEN: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ProcKind {
    App,
    #[default]
    Background,
    Windows,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ProcStatus {
    #[default]
    Running,
    Suspended,
    NotResponding,
}

impl ProcStatus {
    pub fn label(self) -> &'static str {
        match self {
            ProcStatus::Running => "Running",
            ProcStatus::Suspended => "Suspended",
            ProcStatus::NotResponding => "Not responding",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, PartialOrd, Ord)]
pub enum Priority {
    Idle,
    BelowNormal,
    #[default]
    Normal,
    AboveNormal,
    High,
    Realtime,
    Unknown,
}

impl Priority {
    pub const ALL: [Priority; 6] = [
        Priority::Realtime,
        Priority::High,
        Priority::AboveNormal,
        Priority::Normal,
        Priority::BelowNormal,
        Priority::Idle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Priority::Idle => "Low",
            Priority::BelowNormal => "Below normal",
            Priority::Normal => "Normal",
            Priority::AboveNormal => "Above normal",
            Priority::High => "High",
            Priority::Realtime => "Realtime",
            Priority::Unknown => "N/A",
        }
    }

    /// Map the kernel base priority of a process to its priority class.
    pub fn from_base(base: i32) -> Priority {
        match base {
            0 => Priority::Unknown,
            1..=4 => Priority::Idle,
            5..=6 => Priority::BelowNormal,
            7..=8 => Priority::Normal,
            9..=10 => Priority::AboveNormal,
            11..=15 => Priority::High,
            _ => Priority::Realtime,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Arch {
    #[default]
    Unknown,
    X64,
    X86,
    Arm64,
    Arm,
}

impl Arch {
    pub fn label(self) -> &'static str {
        match self {
            Arch::Unknown => "",
            Arch::X64 => "x64",
            Arch::X86 => "x86",
            Arch::Arm64 => "ARM64",
            Arch::Arm => "ARM",
        }
    }
}

/// One process, as shown in the Processes / Details / Users tabs.
#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Image name, e.g. `chrome.exe`.
    pub name: Arc<str>,
    /// Full path of the executable (empty when it could not be queried).
    pub exe: Arc<str>,
    /// File description from the version resource, falls back to the image name.
    pub description: Arc<str>,
    pub company: Arc<str>,
    pub cmdline: Arc<str>,
    pub user: Arc<str>,
    /// False until path / description / owner have been looked up (done lazily in the background).
    pub resolved: bool,
    pub session: u32,
    pub kind: ProcKind,
    pub status: ProcStatus,
    pub efficiency: bool,
    pub priority: Priority,
    pub arch: Arch,
    pub elevated: Option<bool>,
    /// Process creation time, seconds since the Unix epoch (0 = unknown).
    pub start_unix: i64,
    /// Raw creation time (FILETIME ticks); together with the pid it identifies a process.
    pub create_time: i64,

    /// CPU usage in percent of all logical processors (0..=100).
    pub cpu: f32,
    /// Total CPU time used, in milliseconds.
    pub cpu_time_ms: u64,
    /// Private working set in bytes (the "Memory" column of Task Manager).
    pub mem: u64,
    pub working_set: u64,
    pub peak_working_set: u64,
    /// Private committed bytes.
    pub commit: u64,
    pub threads: u32,
    pub handles: u32,
    pub page_faults: u32,

    pub io_read_bps: f64,
    pub io_write_bps: f64,
    pub io_read_total: u64,
    pub io_write_total: u64,
    /// Changes since the previous sample (used for the App history tab).
    pub delta_cpu_ms: u64,
    pub delta_read: u64,
    pub delta_write: u64,
    pub delta_net: u64,

    /// Bytes per second; `None` when per-process network tracing is unavailable.
    pub net_send_bps: Option<f64>,
    pub net_recv_bps: Option<f64>,

    /// GPU utilisation of the busiest engine used by this process, percent.
    pub gpu: f32,
    /// `gpu` per adapter, by [`GpuInfo::index`].
    pub gpu_split: Vec<f32>,
    pub gpu_engine: Arc<str>,
    pub gpu_mem: u64,
    /// `gpu_mem` per adapter, by [`GpuInfo::index`].
    pub gpu_mem_split: Vec<u64>,
    /// Adapters this process is running on, one bit per [`GpuInfo::index`].
    pub gpu_mask: u32,
    /// `gpu_mask` as text, see [`gpu_device_label`].
    pub gpu_device: Arc<str>,

    /// Titles of visible top-level windows owned by this process.
    pub windows: Vec<AppWindow>,
    /// Names of services hosted in this process.
    pub services: Vec<Arc<str>>,
}

impl Proc {
    pub fn disk_bps(&self) -> f64 {
        self.io_read_bps + self.io_write_bps
    }
    pub fn net_bps(&self) -> Option<f64> {
        match (self.net_send_bps, self.net_recv_bps) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        }
    }
    /// Friendly name shown on the Processes tab.
    pub fn display_name(&self) -> &str {
        if self.description.is_empty() {
            &self.name
        } else {
            &self.description
        }
    }
    pub fn key(&self) -> ProcKey {
        (self.pid, self.create_time)
    }
}

#[derive(Clone, Debug, Default)]
pub struct AppWindow {
    pub hwnd: isize,
    pub title: Arc<str>,
    pub hung: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    pub name: String,
    pub usage: f32,
    pub kernel: f32,
    pub per_core: Vec<f32>,
    pub per_core_kernel: Vec<f32>,
    pub speed_mhz: f64,
    pub base_mhz: f64,
    pub sockets: u32,
    pub cores: u32,
    pub logical: u32,
    pub virtualization: Option<bool>,
    pub l1_bytes: u64,
    pub l2_bytes: u64,
    pub l3_bytes: u64,
    pub processes: u32,
    pub threads: u32,
    pub handles: u32,
    pub uptime_secs: u64,
    pub hist_usage: Vec<f32>,
    pub hist_kernel: Vec<f32>,
    pub hist_cores: Vec<Vec<f32>>,
    pub hist_cores_kernel: Vec<Vec<f32>>,
}

#[derive(Clone, Debug, Default)]
pub struct MemInfo {
    pub total: u64,
    pub available: u64,
    pub committed: u64,
    pub commit_limit: u64,
    pub cached: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub compressed: u64,
    /// Standby / modified / free page lists; `None` without the required privilege.
    pub lists: Option<MemLists>,
    pub hw_reserved: u64,
    pub speed_mhz: u32,
    pub slots_used: u32,
    pub slots_total: u32,
    pub form_factor: String,
    pub hist_used_pct: Vec<f32>,
}

impl MemInfo {
    pub fn in_use(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
    pub fn used_pct(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.in_use() as f32 * 100.0 / self.total as f32
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemLists {
    pub modified: u64,
    pub standby: u64,
    pub free: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DiskInfo {
    pub index: u32,
    /// Drive letters on this disk, e.g. `C: D:`.
    pub letters: String,
    pub model: String,
    /// `SSD`, `HDD`, `Removable`, ...
    pub kind: String,
    pub capacity: u64,
    /// Sum of the formatted volumes with a drive letter.
    pub formatted: u64,
    pub free: u64,
    pub system_disk: bool,
    pub page_file: bool,
    pub has_perf: bool,
    pub active_pct: f32,
    pub read_bps: f64,
    pub write_bps: f64,
    pub response_ms: f64,
    pub hist_active: Vec<f32>,
    pub hist_read: Vec<f32>,
    pub hist_write: Vec<f32>,
}

impl DiskInfo {
    pub fn title(&self) -> String {
        if self.letters.is_empty() {
            crate::i18n::trf("Disk {0}", &[&self.index])
        } else {
            crate::i18n::trf("Disk {0} ({1})", &[&self.index, &self.letters])
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetInfo {
    pub key: u64,
    /// Connection name, e.g. `Ethernet` or `Wi-Fi`.
    pub alias: String,
    /// Adapter (hardware) name.
    pub adapter: String,
    /// `Ethernet`, `Wi-Fi`, ...
    pub kind: String,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
    pub dns_suffix: String,
    pub link_bps: u64,
    pub send_bps: f64,
    pub recv_bps: f64,
    pub total_sent: u64,
    pub total_recv: u64,
    pub hist_send: Vec<f32>,
    pub hist_recv: Vec<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct GpuEngine {
    pub name: String,
    pub usage: f32,
    pub hist: Vec<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct GpuInfo {
    pub index: u32,
    pub name: String,
    pub usage: f32,
    pub engines: Vec<GpuEngine>,
    pub dedicated_used: u64,
    pub dedicated_total: u64,
    pub shared_used: u64,
    pub shared_total: u64,
    pub driver_version: String,
    pub driver_date: String,
    pub has_counters: bool,
    pub hist_usage: Vec<f32>,
    pub hist_dedicated: Vec<f32>,
    pub hist_shared: Vec<f32>,
}

/// Names the adapters in `mask`: the full name when there is one, just the numbers when a
/// process uses several (the Performance page shows which number is which).
pub fn gpu_device_label(mask: u32, gpus: &[GpuInfo]) -> String {
    let used: Vec<&GpuInfo> = gpus.iter().filter(|g| mask & (1 << g.index) != 0).collect();
    match used.as_slice() {
        [g] => format!("GPU {} - {}", g.index, g.name),
        many => many
            .iter()
            .map(|g| format!("GPU {}", g.index))
            .collect::<Vec<_>>()
            .join(" + "),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Perf {
    pub cpu: CpuInfo,
    pub mem: MemInfo,
    pub disks: Vec<DiskInfo>,
    pub nets: Vec<NetInfo>,
    pub gpus: Vec<GpuInfo>,
}

impl Perf {
    /// Overall disk active percentage across all physical disks with performance counters,
    /// matching Windows Task Manager's `\PhysicalDisk(_Total)` average semantics.
    pub fn disk_total_pct(&self) -> Option<f32> {
        let mut sum = 0.0f32;
        let mut count = 0u32;
        for d in &self.disks {
            if d.has_perf {
                sum += d.active_pct.clamp(0.0, 100.0);
                count += 1;
            }
        }
        (count > 0).then(|| (sum / count as f32).clamp(0.0, 100.0))
    }

    /// Right-aligned element-wise average of `hist_active` across all disks with performance
    /// counters, keeping the Processes header, nav rail sparkline, and taskbar meter consistent.
    pub fn disk_total_hist(&self) -> Vec<f32> {
        let mut sum = [0.0f32; HISTORY_LEN];
        let mut counts = [0u32; HISTORY_LEN];
        let mut longest = 0usize;
        for d in &self.disks {
            if !d.has_perf {
                continue;
            }
            let n = d.hist_active.len().min(HISTORY_LEN);
            longest = longest.max(n);
            let start = HISTORY_LEN - n;
            for (i, &v) in d.hist_active[d.hist_active.len() - n..].iter().enumerate() {
                sum[start + i] += v.clamp(0.0, 100.0);
                counts[start + i] += 1;
            }
        }
        if longest == 0 {
            return Vec::new();
        }
        let start = HISTORY_LEN - longest;
        (start..HISTORY_LEN)
            .map(|i| {
                if counts[i] > 0 {
                    (sum[i] / counts[i] as f32).clamp(0.0, 100.0)
                } else {
                    0.0
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ServiceState {
    #[default]
    Stopped,
    Running,
    Paused,
    StartPending,
    StopPending,
    ContinuePending,
    PausePending,
}

impl ServiceState {
    pub fn label(self) -> &'static str {
        match self {
            ServiceState::Stopped => "Stopped",
            ServiceState::Running => "Running",
            ServiceState::Paused => "Paused",
            ServiceState::StartPending => "Starting",
            ServiceState::StopPending => "Stopping",
            ServiceState::ContinuePending => "Resuming",
            ServiceState::PausePending => "Pausing",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Service {
    pub name: Arc<str>,
    pub display: Arc<str>,
    pub description: Arc<str>,
    pub group: Arc<str>,
    pub start_type: Arc<str>,
    pub pid: u32,
    pub state: ServiceState,
    pub can_stop: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartupSource {
    RegistryUser,
    RegistryMachine,
    RegistryMachine32,
    FolderUser,
    FolderCommon,
}

impl StartupSource {
    pub fn label(self) -> &'static str {
        match self {
            StartupSource::RegistryUser => "Registry (current user)",
            StartupSource::RegistryMachine => "Registry (all users)",
            StartupSource::RegistryMachine32 => "Registry (all users, 32-bit)",
            StartupSource::FolderUser => "Startup folder (current user)",
            StartupSource::FolderCommon => "Startup folder (all users)",
        }
    }
    pub fn needs_admin(self) -> bool {
        !matches!(
            self,
            StartupSource::RegistryUser | StartupSource::FolderUser
        )
    }
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    /// Registry value name or file name in the startup folder.
    pub key: String,
    /// Friendly name (file description when available).
    pub name: String,
    pub publisher: String,
    pub command: String,
    /// Resolved executable path (may be empty).
    pub target: String,
    pub source: StartupSource,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StartupInfo {
    pub items: Vec<StartupItem>,
    /// "Last BIOS time" in milliseconds, when the firmware reports it.
    pub bios_time_ms: Option<u32>,
    pub loaded: bool,
}

#[derive(Clone, Debug, Default)]
pub struct UserSession {
    pub session_id: u32,
    pub user: String,
    pub domain: String,
    pub active: bool,
    pub state: String,
    pub is_current: bool,
}

/// Accumulated resource usage per application (App history tab).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AppUsage {
    pub cpu_ms: u64,
    pub net_bytes: u64,
    pub disk_read: u64,
    pub disk_write: u64,
    #[serde(default)]
    pub exe: String,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AppHistory {
    /// Unix time when recording started.
    pub since_unix: i64,
    pub apps: HashMap<String, AppUsage>,
}

/// An icon decoded to straight RGBA.
#[derive(Clone, Debug)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Identifies a process across samples (pids are reused, creation times are not).
pub type ProcKey = (u32, i64);

/// What one refresh cost, so efficiency can be checked instead of assumed.
#[derive(Clone, Debug, Default)]
pub struct Timings {
    /// Wall time of the last sample in milliseconds.
    pub total_ms: f32,
    /// Smoothed average of `total_ms`.
    pub avg_ms: f32,
    /// Time per data source for the last sample.
    pub parts: Vec<(&'static str, f32)>,
    /// Processes whose details are still being looked up.
    pub pending_details: usize,
}

/// Everything the UI needs for one refresh.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Increases with every published change.
    pub seq: u64,
    pub procs: Vec<Proc>,
    pub perf: Perf,
    // Slow-changing lists are shared between snapshots instead of being copied every tick.
    pub services: Arc<Vec<Service>>,
    pub users: Arc<Vec<UserSession>>,
    pub startup: Arc<StartupInfo>,
    pub history: Arc<AppHistory>,
    pub timings: Timings,
    /// True when per-process network statistics are being traced.
    pub net_tracing: bool,
}

/// Affinity masks of a process.
#[derive(Clone, Copy, Debug, Default)]
pub struct Affinity {
    pub process: u64,
    pub system: u64,
}

pub fn push_hist(hist: &mut Vec<f32>, value: f32) {
    if hist.len() >= HISTORY_LEN {
        let extra = hist.len() + 1 - HISTORY_LEN;
        hist.drain(0..extra);
    }
    hist.push(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bounded() {
        let mut h = Vec::new();
        for i in 0..(HISTORY_LEN + 25) {
            push_hist(&mut h, i as f32);
        }
        assert_eq!(h.len(), HISTORY_LEN);
        assert_eq!(*h.last().unwrap(), (HISTORY_LEN + 24) as f32);
        assert_eq!(h[0], 25.0);
    }

    #[test]
    fn base_priority_maps_to_class() {
        assert_eq!(Priority::from_base(4), Priority::Idle);
        assert_eq!(Priority::from_base(6), Priority::BelowNormal);
        assert_eq!(Priority::from_base(8), Priority::Normal);
        assert_eq!(Priority::from_base(10), Priority::AboveNormal);
        assert_eq!(Priority::from_base(13), Priority::High);
        assert_eq!(Priority::from_base(24), Priority::Realtime);
    }

    #[test]
    fn disk_total_averages_perf_disks_only() {
        let perf = Perf {
            disks: vec![
                DiskInfo {
                    index: 0,
                    has_perf: true,
                    active_pct: 94.0,
                    hist_active: vec![80.0, 94.0],
                    ..Default::default()
                },
                DiskInfo {
                    index: 1,
                    has_perf: true,
                    active_pct: 0.0,
                    hist_active: vec![10.0, 0.0],
                    ..Default::default()
                },
                DiskInfo {
                    index: 2,
                    has_perf: false,
                    active_pct: 100.0,
                    hist_active: vec![100.0, 100.0],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(perf.disk_total_pct(), Some(47.0));
        assert_eq!(perf.disk_total_hist(), vec![45.0, 47.0]);
    }
}
