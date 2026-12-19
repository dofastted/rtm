//! GPU adapters (DXGI) and utilisation / memory counters (PDH "GPU Engine" counter sets).

use super::pdh;
use super::reg::Key;
use super::util::from_wide_buf;
use crate::model::{GpuEngine, GpuInfo, gpu_device_label, push_hist};
use std::collections::HashMap;
use std::sync::Arc;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
const DISPLAY_CLASS: &str =
    "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";

#[derive(Clone, Default)]
pub struct ProcGpu {
    pub usage: f32,
    /// `usage` per adapter index.
    pub usage_split: Vec<f32>,
    pub engine: Arc<str>,
    pub dedicated: u64,
    /// `dedicated` per adapter index.
    pub dedicated_split: Vec<u64>,
    /// Adapters in use, one bit per adapter index.
    pub mask: u32,
    pub device: Arc<str>,
}

/// Merely opening an adapter (to list the GPUs, say) leaves an entry with next to no memory;
/// a process counts as running on a GPU from this much memory, or from visible activity.
const MIN_GPU_MEMORY: f64 = 1024.0 * 1024.0;
const MIN_GPU_USAGE: f64 = 0.05;

struct Adapter {
    luid: (u32, u32), // (high, low)
    info: GpuInfo,
    engine_hist: HashMap<String, Vec<f32>>,
}

pub struct GpuSampler {
    adapters: Vec<Adapter>,
    query: Option<pdh::Query>,
    engine_util: Option<pdh::Counter>,
    proc_dedicated: Option<pdh::Counter>,
    proc_shared: Option<pdh::Counter>,
    adapter_dedicated: Option<pdh::Counter>,
    adapter_shared: Option<pdh::Counter>,
}

/// Parsed pieces of a GPU counter instance name such as
/// `pid_1234_luid_0x00000000_0x0000D3F5_phys_0_eng_0_engtype_3D`.
#[derive(Default, Debug)]
struct Instance<'a> {
    pid: Option<u32>,
    luid: Option<(u32, u32)>,
    engine: Option<u32>,
    engine_type: &'a str,
}

fn parse_instance(name: &str) -> Instance<'_> {
    let mut inst = Instance::default();
    if let Some(pos) = name.find("engtype_") {
        inst.engine_type = &name[pos + 8..];
    }
    let head = match name.find("_engtype_") {
        Some(pos) => &name[..pos],
        None => name,
    };
    let parts: Vec<&str> = head.split('_').collect();
    let mut i = 0;
    while i < parts.len() {
        match parts[i] {
            "pid" if i + 1 < parts.len() => {
                inst.pid = parts[i + 1].parse().ok();
                i += 2;
            }
            "luid" if i + 2 < parts.len() => {
                let hex = |s: &str| {
                    u32::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16)
                        .ok()
                };
                if let (Some(h), Some(l)) = (hex(parts[i + 1]), hex(parts[i + 2])) {
                    inst.luid = Some((h, l));
                }
                i += 3;
            }
            "eng" if i + 1 < parts.len() => {
                inst.engine = parts[i + 1].parse().ok();
                i += 2;
            }
            _ => i += 1,
        }
    }
    inst
}

fn pretty_engine(name: &str) -> String {
    match name {
        "VideoDecode" => "Video Decode".to_string(),
        "VideoEncode" => "Video Encode".to_string(),
        "VideoProcessing" => "Video Processing".to_string(),
        other => other.replace('_', " "),
    }
}

fn engine_rank(name: &str) -> u32 {
    match name {
        "3D" => 0,
        "Copy" => 1,
        "Video Decode" => 2,
        "Video Encode" => 3,
        "Video Processing" => 4,
        _ => 10,
    }
}

impl GpuSampler {
    pub fn new() -> Self {
        let adapters = enumerate_adapters();
        let query = pdh::Query::new();
        let add = |path: &str| query.as_ref().and_then(|q| q.add(path));
        let engine_util = add("\\GPU Engine(*)\\Utilization Percentage");
        let proc_dedicated = add("\\GPU Process Memory(*)\\Dedicated Usage");
        let proc_shared = add("\\GPU Process Memory(*)\\Shared Usage");
        let adapter_dedicated = add("\\GPU Adapter Memory(*)\\Dedicated Usage");
        let adapter_shared = add("\\GPU Adapter Memory(*)\\Shared Usage");
        if let Some(q) = &query {
            q.collect();
        }
        Self {
            adapters,
            query,
            engine_util,
            proc_dedicated,
            proc_shared,
            adapter_dedicated,
            adapter_shared,
        }
    }

    pub fn sample(&mut self) -> (Vec<GpuInfo>, HashMap<u32, ProcGpu>) {
        let mut procs: HashMap<u32, ProcGpu> = HashMap::new();
        let collected = self.query.as_ref().map(|q| q.collect()).unwrap_or(false);

        // (luid, engine index) -> (type, summed utilisation)
        let mut engines: HashMap<((u32, u32), u32), (String, f64)> = HashMap::new();
        let mut have_util = false;
        // (pid, adapter index) -> dedicated + shared bytes
        let mut proc_mem: HashMap<(u32, usize), f64> = HashMap::new();
        if collected {
            if let Some(c) = &self.engine_util {
                let values = c.array();
                have_util = !values.is_empty();
                for (name, value) in values {
                    let inst = parse_instance(&name);
                    let (Some(luid), Some(eng)) = (inst.luid, inst.engine) else {
                        continue;
                    };
                    let ty = pretty_engine(inst.engine_type);
                    let e = engines
                        .entry((luid, eng))
                        .or_insert_with(|| (ty.clone(), 0.0));
                    e.1 += value;
                    if let Some(pid) = inst.pid
                        && value > 0.0
                    {
                        let p = procs.entry(pid).or_default();
                        let adapter = self.adapter_index(Some(luid));
                        if let Some(idx) = adapter {
                            p.usage_split.resize(self.adapters.len(), 0.0);
                            let usage = &mut p.usage_split[idx];
                            *usage = usage.max((value as f32).min(100.0));
                            if value >= MIN_GPU_USAGE {
                                p.mask |= 1 << idx;
                            }
                        }
                        if value as f32 > p.usage {
                            p.usage = (value as f32).min(100.0);
                            let idx = adapter.unwrap_or(0);
                            p.engine = Arc::from(format!("GPU {idx} - {ty}").as_str());
                        }
                    }
                }
            }
            if let Some(c) = &self.proc_dedicated {
                for (name, value) in c.array() {
                    let inst = parse_instance(&name);
                    if let Some(pid) = inst.pid {
                        let p = procs.entry(pid).or_default();
                        p.dedicated += value.max(0.0) as u64;
                        if let Some(idx) = self.adapter_index(inst.luid) {
                            p.dedicated_split.resize(self.adapters.len(), 0);
                            p.dedicated_split[idx] += value.max(0.0) as u64;
                            *proc_mem.entry((pid, idx)).or_default() += value.max(0.0);
                        }
                    }
                }
            }
            // Integrated GPUs may keep everything in shared memory.
            if let Some(c) = &self.proc_shared {
                for (name, value) in c.array() {
                    let inst = parse_instance(&name);
                    if let (Some(pid), Some(idx)) = (inst.pid, self.adapter_index(inst.luid)) {
                        *proc_mem.entry((pid, idx)).or_default() += value.max(0.0);
                    }
                }
            }
            for ((pid, idx), bytes) in proc_mem {
                if bytes >= MIN_GPU_MEMORY {
                    procs.entry(pid).or_default().mask |= 1 << idx;
                }
            }
        }

        let mut ded: HashMap<(u32, u32), u64> = HashMap::new();
        let mut shared: HashMap<(u32, u32), u64> = HashMap::new();
        if collected {
            if let Some(c) = &self.adapter_dedicated {
                for (name, value) in c.array() {
                    if let Some(l) = parse_instance(&name).luid {
                        *ded.entry(l).or_default() += value.max(0.0) as u64;
                    }
                }
            }
            if let Some(c) = &self.adapter_shared {
                for (name, value) in c.array() {
                    if let Some(l) = parse_instance(&name).luid {
                        *shared.entry(l).or_default() += value.max(0.0) as u64;
                    }
                }
            }
        }

        for a in &mut self.adapters {
            // Collapse engines of the same type (use the busiest one).
            let mut by_type: HashMap<String, f32> = HashMap::new();
            for ((luid, _), (ty, value)) in &engines {
                if *luid == a.luid {
                    let v = (*value as f32).clamp(0.0, 100.0);
                    let e = by_type.entry(ty.clone()).or_insert(0.0);
                    if v > *e {
                        *e = v;
                    }
                }
            }
            a.info.has_counters = have_util && !by_type.is_empty();
            a.info.usage = by_type.values().copied().fold(0.0, f32::max);
            a.engine_hist.retain(|k, _| by_type.contains_key(k));
            let mut list: Vec<GpuEngine> = Vec::new();
            for (ty, v) in by_type {
                let hist = a.engine_hist.entry(ty.clone()).or_default();
                push_hist(hist, v);
                list.push(GpuEngine {
                    name: ty,
                    usage: v,
                    hist: hist.clone(),
                });
            }
            list.sort_by(|x, y| {
                engine_rank(&x.name)
                    .cmp(&engine_rank(&y.name))
                    .then_with(|| x.name.cmp(&y.name))
            });
            a.info.engines = list;
            a.info.dedicated_used = ded.get(&a.luid).copied().unwrap_or(0);
            a.info.shared_used = shared.get(&a.luid).copied().unwrap_or(0);
            push_hist(&mut a.info.hist_usage, a.info.usage);
            let pct = |used: u64, total: u64| {
                if total == 0 {
                    0.0
                } else {
                    (used as f32 * 100.0 / total as f32).min(100.0)
                }
            };
            let (d, s) = (
                pct(a.info.dedicated_used, a.info.dedicated_total),
                pct(a.info.shared_used, a.info.shared_total),
            );
            push_hist(&mut a.info.hist_dedicated, d);
            push_hist(&mut a.info.hist_shared, s);
        }

        let gpus: Vec<GpuInfo> = self.adapters.iter().map(|a| a.info.clone()).collect();
        // Few distinct combinations exist, so processes share the text.
        let mut labels: HashMap<u32, Arc<str>> = HashMap::new();
        for p in procs.values_mut() {
            p.device = labels
                .entry(p.mask)
                .or_insert_with(|| Arc::from(gpu_device_label(p.mask, &gpus)))
                .clone();
        }
        (gpus, procs)
    }

    fn adapter_index(&self, luid: Option<(u32, u32)>) -> Option<usize> {
        self.adapters.iter().position(|a| Some(a.luid) == luid)
    }
}

fn enumerate_adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return out;
        };
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            if i > 16 {
                break;
            }
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0 {
                continue;
            }
            let name = from_wide_buf(&desc.Description);
            if name.contains("Microsoft Basic Render") {
                continue;
            }
            let luid = (desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart);
            if out.iter().any(|a: &Adapter| a.luid == luid) {
                continue;
            }
            let (driver_version, driver_date) = driver_info(&name);
            out.push(Adapter {
                luid,
                info: GpuInfo {
                    index: out.len() as u32,
                    name,
                    dedicated_total: desc.DedicatedVideoMemory as u64,
                    shared_total: desc.SharedSystemMemory as u64,
                    driver_version,
                    driver_date,
                    ..Default::default()
                },
                engine_hist: HashMap::new(),
            });
        }
    }
    out
}

fn driver_info(adapter_name: &str) -> (String, String) {
    let Some(class) = Key::open_read(HKEY_LOCAL_MACHINE, DISPLAY_CLASS) else {
        return Default::default();
    };
    for sub in class.subkeys() {
        let Some(k) = Key::open_read(HKEY_LOCAL_MACHINE, &format!("{DISPLAY_CLASS}\\{sub}")) else {
            continue;
        };
        if k.get_string("DriverDesc").as_deref() == Some(adapter_name) {
            return (
                k.get_string("DriverVersion").unwrap_or_default(),
                k.get_string("DriverDate").unwrap_or_default(),
            );
        }
    }
    Default::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_engine_instance() {
        let i =
            parse_instance("pid_1234_luid_0x00000000_0x0000D3F5_phys_0_eng_3_engtype_VideoDecode");
        assert_eq!(i.pid, Some(1234));
        assert_eq!(i.luid, Some((0, 0xD3F5)));
        assert_eq!(i.engine, Some(3));
        assert_eq!(i.engine_type, "VideoDecode");
        let p = parse_instance("pid_1234_luid_0x00000000_0x0000D3F5_phys_0");
        assert_eq!((p.pid, p.luid), (Some(1234), Some((0, 0xD3F5))));
        let m = parse_instance("luid_0x00000000_0x0000D3F5_phys_0");
        assert_eq!(m.pid, None);
        assert_eq!(m.luid, Some((0, 0xD3F5)));
    }

    #[test]
    fn labels_the_adapters_in_use() {
        let gpus: Vec<GpuInfo> = ["iGPU", "dGPU"]
            .iter()
            .enumerate()
            .map(|(i, name)| GpuInfo {
                index: i as u32,
                name: name.to_string(),
                ..Default::default()
            })
            .collect();
        assert_eq!(gpu_device_label(0, &gpus), "");
        assert_eq!(gpu_device_label(0b10, &gpus), "GPU 1 - dGPU");
        assert_eq!(gpu_device_label(0b11, &gpus), "GPU 0 + GPU 1");
    }
}
