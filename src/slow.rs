//! Counters that can be slow to initialise or collect (PDH: GPU engines, CPU clock speed).
//!
//! They run on their own thread so that neither the process list nor the UI ever waits for them.

use crate::model::GpuInfo;
use crate::sys::gpu::{GpuSampler, ProcGpu};
use crate::sys::pdh;
use crate::sys::perf::CpuSpeed;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct SlowData {
    pub gpus: Vec<GpuInfo>,
    pub proc_gpu: HashMap<u32, ProcGpu>,
    /// Real-time CPU clock speed from PDH ("Actual Frequency" or "% Processor Performance").
    pub cpu_speed: Option<CpuSpeed>,
    /// Cost of the last collection in milliseconds.
    pub cost_ms: f32,
}

pub struct SlowCounters {
    data: Mutex<Arc<SlowData>>,
    /// Collect only while someone can see the result.
    pub active: AtomicBool,
    pub interval_ms: AtomicU64,
    quit: AtomicBool,
}

impl SlowCounters {
    pub fn spawn(interval_ms: u64) -> Arc<SlowCounters> {
        let shared = Arc::new(SlowCounters {
            data: Mutex::new(Arc::new(SlowData::default())),
            active: AtomicBool::new(true),
            interval_ms: AtomicU64::new(interval_ms),
            quit: AtomicBool::new(false),
        });
        let s = shared.clone();
        let _ = std::thread::Builder::new()
            .name("slow-counters".into())
            .spawn(move || s.run());
        shared
    }

    pub fn latest(&self) -> Arc<SlowData> {
        self.data.lock().map(|d| d.clone()).unwrap_or_default()
    }

    pub fn quit(&self) {
        self.quit.store(true, Ordering::Relaxed);
    }

    fn run(&self) {
        let mut gpu = GpuSampler::new();
        let query = pdh::Query::new();
        // Prefer "Actual Frequency" (Windows 11+): it reports the OS-measured active-weighted
        // clock directly in MHz and handles heterogeneous P/E/LPE cores accurately. Keep
        // "% Processor Performance" as fallback for older Windows builds and VMs.
        let actual_freq = query
            .as_ref()
            .and_then(|q| q.add("\\Processor Information(_Total)\\Actual Frequency"));
        let speed_pct = query
            .as_ref()
            .and_then(|q| q.add("\\Processor Information(_Total)\\% Processor Performance"));
        let has_speed = actual_freq.is_some() || speed_pct.is_some();
        if has_speed && let Some(q) = &query {
            q.collect();
        }

        let mut first = true;
        while !self.quit.load(Ordering::Relaxed) {
            if self.active.load(Ordering::Relaxed) || first {
                let t = Instant::now();
                let (gpus, proc_gpu) = gpu.sample();
                let cpu_speed = if has_speed && query.as_ref().is_some_and(|q| q.collect()) {
                    actual_freq
                        .as_ref()
                        .and_then(|c| c.value())
                        .filter(|&mhz| mhz > 10.0)
                        .map(CpuSpeed::Mhz)
                        .or_else(|| {
                            speed_pct
                                .as_ref()
                                .and_then(|c| c.value())
                                .filter(|&pct| pct > 1.0)
                                .map(CpuSpeed::Pct)
                        })
                } else {
                    None
                };
                let data = SlowData {
                    gpus,
                    proc_gpu,
                    cpu_speed,
                    cost_ms: t.elapsed().as_secs_f32() * 1000.0,
                };
                if let Ok(mut d) = self.data.lock() {
                    *d = Arc::new(data);
                }
                first = false;
            }
            // Sleep in short slices so speed changes and shutdown are picked up quickly.
            let wait = Duration::from_millis(self.interval_ms.load(Ordering::Relaxed).max(250));
            let start = Instant::now();
            while start.elapsed() < wait && !self.quit.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100).min(wait));
            }
        }
    }
}
