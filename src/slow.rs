//! Counters that can be slow to initialise or collect (PDH: GPU engines, CPU clock speed).
//!
//! They run on their own thread so that neither the process list nor the UI ever waits for them.

use crate::model::GpuInfo;
use crate::sys::gpu::{GpuSampler, ProcGpu};
use crate::sys::pdh;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct SlowData {
    pub gpus: Vec<GpuInfo>,
    pub proc_gpu: HashMap<u32, ProcGpu>,
    /// "% Processor Performance" of all processors.
    pub cpu_speed_pct: Option<f64>,
    /// "% Processor Utility" of all processors (matches Windows Task Manager's CPU %).
    pub cpu_utility_pct: Option<f64>,
    /// "% Privileged Utility" of all processors (kernel portion of Task Manager's CPU %).
    pub cpu_privileged_pct: Option<f64>,
    /// Cost of the last collection in milliseconds.
    pub cost_ms: f32,
}

pub struct SlowCounters {
    data: Mutex<Arc<SlowData>>,
    /// Collect CPU PDH counters while the window or taskbar meter is visible.
    pub active: AtomicBool,
    /// Collect GPU engine counters only when visible and GPU monitoring is enabled.
    pub gpu_active: AtomicBool,
    pub interval_ms: AtomicU64,
    quit: AtomicBool,
}

impl SlowCounters {
    pub fn spawn(interval_ms: u64) -> Arc<SlowCounters> {
        let shared = Arc::new(SlowCounters {
            data: Mutex::new(Arc::new(SlowData::default())),
            active: AtomicBool::new(true),
            gpu_active: AtomicBool::new(true),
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
        let speed = query
            .as_ref()
            .and_then(|q| q.add("\\Processor Information(_Total)\\% Processor Performance"));
        let utility = query
            .as_ref()
            .and_then(|q| q.add("\\Processor Information(_Total)\\% Processor Utility"));
        let privileged = query
            .as_ref()
            .and_then(|q| q.add("\\Processor Information(_Total)\\% Privileged Utility"));
        if let Some(q) = &query {
            q.collect();
        }

        let mut first = true;
        while !self.quit.load(Ordering::Relaxed) {
            if self.active.load(Ordering::Relaxed) || first {
                let t = Instant::now();
                let (gpus, proc_gpu) = if self.gpu_active.load(Ordering::Relaxed) {
                    gpu.sample()
                } else {
                    (Vec::new(), HashMap::new())
                };
                let (cpu_speed_pct, cpu_utility_pct, cpu_privileged_pct) = match &query {
                    Some(q) if q.collect() => (
                        speed.as_ref().and_then(|c| c.value()),
                        utility.as_ref().and_then(|c| c.value()),
                        privileged.as_ref().and_then(|c| c.value()),
                    ),
                    _ => (None, None, None),
                };
                let data = SlowData {
                    gpus,
                    proc_gpu,
                    cpu_speed_pct,
                    cpu_utility_pct,
                    cpu_privileged_pct,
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
