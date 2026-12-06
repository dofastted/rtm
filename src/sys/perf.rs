//! CPU and memory sampling.

use super::nt::{self, MemoryListInformation, ProcessorPerformance};
use super::reg::Key;
use crate::model::{CpuInfo, HISTORY_LEN, MemInfo, MemLists, push_hist};
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformation, GetPhysicallyInstalledSystemMemory, GetSystemFirmwareTable,
    GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, RSMB, RelationCache,
    RelationProcessorCore, RelationProcessorPackage, SYSTEM_INFO,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
};
use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};

pub fn logical_cpu_count() -> u32 {
    let mut si = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut si) };
    si.dwNumberOfProcessors.max(1)
}

#[derive(Default)]
struct KernelCounts {
    processes: u32,
    threads: u32,
    handles: u32,
    commit_total: u64,
    commit_limit: u64,
    system_cache: u64,
    paged: u64,
    nonpaged: u64,
}

fn kernel_counts() -> KernelCounts {
    let mut pi = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    if unsafe { GetPerformanceInfo(&mut pi, size_of::<PERFORMANCE_INFORMATION>() as u32) }.is_err()
    {
        return KernelCounts::default();
    }
    let page = pi.PageSize as u64;
    KernelCounts {
        processes: pi.ProcessCount,
        threads: pi.ThreadCount,
        handles: pi.HandleCount,
        commit_total: pi.CommitTotal as u64 * page,
        commit_limit: pi.CommitLimit as u64 * page,
        system_cache: pi.SystemCache as u64 * page,
        paged: pi.KernelPaged as u64 * page,
        nonpaged: pi.KernelNonpaged as u64 * page,
    }
}

// ---------------------------------------------------------------------------------------------
// CPU
// ---------------------------------------------------------------------------------------------

pub struct CpuSampler {
    info: CpuInfo,
    prev: Vec<ProcessorPerformance>,
}

impl CpuSampler {
    pub fn new() -> Self {
        let logical = logical_cpu_count();
        let mut info = CpuInfo {
            logical,
            ..Default::default()
        };

        if let Some(k) = Key::open_read(
            HKEY_LOCAL_MACHINE,
            "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",
        ) {
            info.name = k
                .get_string("ProcessorNameString")
                .unwrap_or_default()
                .trim()
                .to_string();
            info.base_mhz = k.get_u32("~MHz").unwrap_or(0) as f64;
        }
        info.speed_mhz = info.base_mhz;
        read_topology(&mut info);
        if info.cores == 0 {
            info.cores = logical;
        }
        if info.sockets == 0 {
            info.sockets = 1;
        }
        info.virtualization =
            Some(unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED).as_bool() });
        info.hist_cores = vec![Vec::with_capacity(HISTORY_LEN); logical as usize];
        info.hist_cores_kernel = vec![Vec::with_capacity(HISTORY_LEN); logical as usize];

        Self {
            info,
            prev: Vec::new(),
        }
    }

    /// `speed_pct`, `utility_pct`, and `privileged_pct` come from PDH
    /// `\Processor Information(_Total)` counters sampled on the slow-counter thread.
    ///
    /// When `% Processor Utility` is available, it is used for overall CPU usage (clamped to
    /// `0..=100%`) so the readout matches Windows Task Manager under Turbo Boost / frequency
    /// scaling; otherwise we seamlessly fall back to `NtQuerySystemInformation` idle deltas.
    pub fn sample(
        &mut self,
        speed_pct: Option<f64>,
        utility_pct: Option<f64>,
        privileged_pct: Option<f64>,
    ) -> CpuInfo {
        let n = self.info.logical as usize;
        let mut cur = vec![ProcessorPerformance::default(); n];
        let mut ret = 0u32;
        let mut nt_usage = self.info.usage;
        let mut nt_kernel = self.info.kernel;
        let status = unsafe {
            nt::NtQuerySystemInformation(
                nt::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                cur.as_mut_ptr() as *mut c_void,
                (n * size_of::<ProcessorPerformance>()) as u32,
                &mut ret,
            )
        };
        if status >= 0 {
            let got = (ret as usize / size_of::<ProcessorPerformance>()).min(n);
            cur.truncate(got);
            let mut per_core = vec![0f32; n];
            let mut per_core_kernel = vec![0f32; n];
            let (mut sum_total, mut sum_idle, mut sum_kernel) = (0i64, 0i64, 0i64);
            if self.prev.len() == cur.len() {
                for (i, (c, p)) in cur.iter().zip(self.prev.iter()).enumerate() {
                    // KernelTime includes idle time.
                    let d_total = (c.kernel_time + c.user_time) - (p.kernel_time + p.user_time);
                    let d_idle = c.idle_time - p.idle_time;
                    let d_kernel = (c.kernel_time - p.kernel_time) - d_idle;
                    if d_total > 0 {
                        per_core[i] = (100.0 * (1.0 - d_idle as f64 / d_total as f64))
                            .clamp(0.0, 100.0) as f32;
                        per_core_kernel[i] =
                            (100.0 * d_kernel as f64 / d_total as f64).clamp(0.0, 100.0) as f32;
                        sum_total += d_total;
                        sum_idle += d_idle;
                        sum_kernel += d_kernel;
                    }
                }
            }
            if sum_total > 0 {
                nt_usage =
                    (100.0 * (1.0 - sum_idle as f64 / sum_total as f64)).clamp(0.0, 100.0) as f32;
                nt_kernel =
                    (100.0 * sum_kernel as f64 / sum_total as f64).clamp(0.0, 100.0) as f32;
                self.info.usage = nt_usage;
                self.info.kernel = nt_kernel;
            }
            self.info.per_core = per_core;
            self.info.per_core_kernel = per_core_kernel;
            self.prev = cur;
        }

        let (usage, kernel) = resolve_cpu_usage(nt_usage, nt_kernel, utility_pct, privileged_pct);
        self.info.usage = usage;
        self.info.kernel = kernel;

        if let Some(pct) = speed_pct
            && pct > 1.0
            && self.info.base_mhz > 0.0
        {
            self.info.speed_mhz = self.info.base_mhz * pct / 100.0;
        }

        let k = kernel_counts();
        self.info.processes = k.processes;
        self.info.threads = k.threads;
        self.info.handles = k.handles;
        self.info.uptime_secs = unsafe { GetTickCount64() } / 1000;

        push_hist(&mut self.info.hist_usage, self.info.usage);
        push_hist(&mut self.info.hist_kernel, self.info.kernel);
        for i in 0..n {
            let (u, kk) = (
                self.info.per_core.get(i).copied().unwrap_or(0.0),
                self.info.per_core_kernel.get(i).copied().unwrap_or(0.0),
            );
            push_hist(&mut self.info.hist_cores[i], u);
            push_hist(&mut self.info.hist_cores_kernel[i], kk);
        }
        self.info.clone()
    }
}

/// Prefer PDH `% Processor Utility` / `% Privileged Utility` when available (matching Windows Task
/// Manager under Turbo Boost / dynamic frequency scaling), falling back to `NtQuerySystemInformation`
/// idle deltas when PDH counters are unavailable.
fn resolve_cpu_usage(
    nt_usage: f32,
    nt_kernel: f32,
    utility_pct: Option<f64>,
    privileged_pct: Option<f64>,
) -> (f32, f32) {
    let nt_u = nt_usage.clamp(0.0, 100.0);
    let nt_k = nt_kernel.clamp(0.0, nt_u);
    let Some(u) = utility_pct.filter(|v| v.is_finite()) else {
        return (nt_u, nt_k);
    };
    let usage = u.clamp(0.0, 100.0) as f32;
    let kernel = match privileged_pct.filter(|v| v.is_finite()) {
        Some(k) => (k.clamp(0.0, 100.0) as f32).min(usage),
        None if nt_u > 0.0 => (usage * (nt_k / nt_u)).clamp(0.0, usage),
        None => nt_k.min(usage),
    };
    (usage, kernel)
}

fn read_topology(info: &mut CpuInfo) {
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformation(None, &mut len);
        if len == 0 {
            return;
        }
        let item = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let count = len as usize / item + 1;
        let mut buf = vec![SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default(); count];
        let mut len2 = (count * item) as u32;
        if GetLogicalProcessorInformation(Some(buf.as_mut_ptr()), &mut len2).is_err() {
            return;
        }
        for e in &buf[..(len2 as usize / item).min(count)] {
            if e.Relationship == RelationProcessorCore {
                info.cores += 1;
            } else if e.Relationship == RelationProcessorPackage {
                info.sockets += 1;
            } else if e.Relationship == RelationCache {
                let c = e.Anonymous.Cache;
                match c.Level {
                    1 => info.l1_bytes += c.Size as u64,
                    2 => info.l2_bytes += c.Size as u64,
                    3 => info.l3_bytes += c.Size as u64,
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------------------------

pub struct MemSampler {
    info: MemInfo,
    installed: u64,
}

impl MemSampler {
    pub fn new() -> Self {
        let mut info = MemInfo::default();
        read_smbios_memory(&mut info);
        let mut kb = 0u64;
        let installed = if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok() {
            kb * 1024
        } else {
            0
        };
        Self { info, installed }
    }

    /// `compressed` is the working set of the "Memory Compression" process.
    pub fn sample(&mut self, compressed: u64) -> MemInfo {
        let mut ms = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
            self.info.total = ms.ullTotalPhys;
            self.info.available = ms.ullAvailPhys;
        }
        let k = kernel_counts();
        self.info.committed = k.commit_total;
        self.info.commit_limit = k.commit_limit;
        self.info.paged_pool = k.paged;
        self.info.nonpaged_pool = k.nonpaged;
        self.info.cached = k.system_cache;
        self.info.compressed = compressed;
        self.info.hw_reserved = self.installed.saturating_sub(self.info.total);

        self.info.lists = query_memory_lists();
        if let Some(l) = self.info.lists {
            self.info.cached = l.standby + l.modified;
        }
        let pct = self.info.used_pct();
        push_hist(&mut self.info.hist_used_pct, pct);
        self.info.clone()
    }
}

/// Standby / modified / free lists. Needs `SeProfileSingleProcessPrivilege` (administrators).
fn query_memory_lists() -> Option<MemLists> {
    let mut li = MemoryListInformation::default();
    let mut ret = 0u32;
    let status = unsafe {
        nt::NtQuerySystemInformation(
            nt::SYSTEM_MEMORY_LIST_INFORMATION,
            &mut li as *mut _ as *mut c_void,
            size_of::<MemoryListInformation>() as u32,
            &mut ret,
        )
    };
    if status < 0 {
        return None;
    }
    let mut si = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut si) };
    let page = si.dwPageSize.max(4096) as u64;
    let standby: usize = li.page_count_by_priority.iter().sum();
    let lists = MemLists {
        modified: li.modified_page_count as u64 * page,
        standby: standby as u64 * page,
        free: (li.zero_page_count + li.free_page_count) as u64 * page,
    };
    // All zero means the class is not really implemented (e.g. under emulation).
    (lists.modified + lists.standby + lists.free > 0).then_some(lists)
}

/// Memory speed, slot usage and form factor from the SMBIOS "Memory Device" (type 17) tables.
fn read_smbios_memory(info: &mut MemInfo) {
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) } as usize;
    if size < 8 {
        return;
    }
    let mut buf = vec![0u8; size];
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut buf)) } as usize;
    if got < 8 || got > buf.len() {
        return;
    }
    let table_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let data = &buf[8..(8 + table_len).min(got)];

    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let ty = data[pos];
        let len = data[pos + 1] as usize;
        if len < 4 || pos + len > data.len() {
            break;
        }
        let s = &data[pos..pos + len];
        if ty == 17 && len >= 0x17 {
            info.slots_total += 1;
            let size_field = u16::from_le_bytes([s[0x0C], s[0x0D]]);
            if size_field != 0 && size_field != 0xFFFF {
                info.slots_used += 1;
                let form = match s[0x0E] {
                    0x09 => "DIMM",
                    0x0D => "SODIMM",
                    0x0B => "Row of chips",
                    0x0F => "FB-DIMM",
                    0x03 => "SIMM",
                    _ => "",
                };
                if info.form_factor.is_empty() && !form.is_empty() {
                    info.form_factor = form.to_string();
                }
                let mut speed = u16::from_le_bytes([s[0x15], s[0x16]]) as u32;
                if len >= 0x22 {
                    let configured = u16::from_le_bytes([s[0x20], s[0x21]]) as u32;
                    if configured != 0 && configured != 0xFFFF {
                        speed = configured;
                    }
                }
                if speed != 0 && speed != 0xFFFF && info.speed_mhz == 0 {
                    info.speed_mhz = speed;
                }
            }
        }
        if ty == 127 {
            break;
        }
        // Skip the string area: terminated by a double NUL.
        let mut p = pos + len;
        while p + 1 < data.len() && !(data[p] == 0 && data[p + 1] == 0) {
            p += 1;
        }
        pos = p + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_cpu_usage;

    #[test]
    fn prefers_pdh_processor_utility_and_clamps_turbo_over_100() {
        assert_eq!(
            resolve_cpu_usage(5.0, 2.0, Some(11.4), Some(4.2)),
            (11.4, 4.2)
        );
        assert_eq!(
            resolve_cpu_usage(80.0, 20.0, Some(132.5), Some(110.0)),
            (100.0, 100.0)
        );
        // Kernel portion never exceeds total usage even if counters were sampled slightly apart.
        assert_eq!(
            resolve_cpu_usage(5.0, 2.0, Some(10.0), Some(14.0)),
            (10.0, 10.0)
        );
    }

    #[test]
    fn falls_back_to_nt_times_and_scales_kernel_when_privileged_counter_missing() {
        assert_eq!(resolve_cpu_usage(12.5, 4.0, None, None), (12.5, 4.0));
        let (u, k) = resolve_cpu_usage(10.0, 2.5, Some(20.0), None);
        assert_eq!(u, 20.0);
        assert!((k - 5.0).abs() < 1e-4);
    }
}
