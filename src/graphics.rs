//! Resilient Windows graphics startup for `eframe` / `wgpu`.
//!
//! Avoids the most common Windows startup failures across VMs, RDP sessions, Windows Server,
//! older/DX11-only GPUs, hybrid laptops, and machines with broken Vulkan layers or stale
//! `dxcompiler.dll` copies on `PATH`:
//! - Tries DX12 first (instead of initializing Vulkan before DX12) with inbox FXC
//!   (`d3dcompiler_47.dll`) unless `WGPU_DX12_COMPILER` is explicitly set.
//! - Clamps requested device limits to the adapter's reported limits (starting from WebGL2
//!   downlevel limits with the adapter's texture resolution/alignment) so older or virtual
//!   adapters never fail with `LimitsExceeded` or huge D3D12 descriptor allocations.
//! - Verifies surface support + non-empty formats/present modes before returning an adapter so
//!   `egui-wgpu` never panics during swapchain configuration.
//! - Retries across multiple hardware adapters, then falls back cleanly to DX12 WARP software
//!   rendering (Microsoft Basic Render Driver), Vulkan (hardware -> software), and OpenGL (WGL).
//! - Records startup diagnostics to `%APPDATA%\RustTaskManager\startup.log` whenever fallback or
//!   startup failure occurs.

use crate::settings;
use crate::sys::process;
use crate::sys::reg::Key;
use eframe::egui;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

/// Maximum distinct adapters to attempt within a single backend stage.
const MAX_ADAPTERS_PER_STAGE: usize = 4;

/// Maximum D3D12 non-sampler descriptor views requested up front.
/// `wgpu`'s default (`1_000_000`) reserves significant shared RAM on iGPUs / low-memory VMs;
/// egui only needs a modest pool for its font atlas and UI/process icon textures.
const MAX_NON_SAMPLER_BINDINGS: u32 = 65_536;

static ACTIVE_RENDERER: Mutex<Option<String>> = Mutex::new(None);

/// User preference for how graphics rendering should start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicsRequest {
    /// Persisted "Hardware acceleration" setting.
    pub hardware_acceleration: bool,
    /// Per-launch `--software` command-line override.
    pub force_software: bool,
}

impl GraphicsRequest {
    pub fn prefer_software(self) -> bool {
        self.force_software || !self.hardware_acceleration
    }
}

/// Which adapter class a startup stage accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterFilter {
    HardwareOnly,
    SoftwareOnly,
    Any,
}

/// One backend + adapter-class step in the graphics fallback sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicsStage {
    pub label: &'static str,
    pub backends: wgpu::Backends,
    pub filter: AdapterFilter,
    pub is_fallback: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AdapterKey {
    backend: wgpu::Backend,
    vendor: u32,
    device: u32,
    name: String,
}

#[derive(Clone, Debug)]
struct AttemptRecord {
    stage: &'static str,
    adapter: Option<String>,
    error: String,
}

/// Detailed failure returned only after every graphics backend has failed.
#[derive(Debug)]
pub struct StartupFailure {
    pub summary: String,
    pub log_path: PathBuf,
}

/// Human-readable description of the graphics backend + adapter that initialized the window.
pub fn active_renderer() -> Option<String> {
    ACTIVE_RENDERER.lock().ok().and_then(|g| g.clone())
}

/// Plan the ordered list of graphics startup stages.
pub fn build_stages(
    prefer_software: bool,
    env_backends: Option<wgpu::Backends>,
) -> Vec<GraphicsStage> {
    if let Some(backends) = env_backends.filter(|b| !b.is_empty()) {
        if prefer_software {
            return vec![
                GraphicsStage {
                    label: "Custom (WGPU_BACKEND, Software)",
                    backends,
                    filter: AdapterFilter::SoftwareOnly,
                    is_fallback: false,
                },
                GraphicsStage {
                    label: "Custom (WGPU_BACKEND)",
                    backends,
                    filter: AdapterFilter::Any,
                    is_fallback: true,
                },
            ];
        }
        return vec![GraphicsStage {
            label: "Custom (WGPU_BACKEND)",
            backends,
            filter: AdapterFilter::Any,
            is_fallback: false,
        }];
    }

    if prefer_software {
        vec![
            GraphicsStage {
                label: "DX12 (Software / WARP)",
                backends: wgpu::Backends::DX12,
                filter: AdapterFilter::SoftwareOnly,
                is_fallback: false,
            },
            GraphicsStage {
                label: "Vulkan (Software)",
                backends: wgpu::Backends::VULKAN,
                filter: AdapterFilter::SoftwareOnly,
                is_fallback: true,
            },
            GraphicsStage {
                label: "OpenGL",
                backends: wgpu::Backends::GL,
                filter: AdapterFilter::Any,
                is_fallback: true,
            },
            // Last-resort safety net (mirrors Argus): if no software rasterizer is available,
            // still try hardware so the user is never left without a Task Manager.
            GraphicsStage {
                label: "DX12 (Hardware)",
                backends: wgpu::Backends::DX12,
                filter: AdapterFilter::HardwareOnly,
                is_fallback: true,
            },
            GraphicsStage {
                label: "Vulkan (Hardware)",
                backends: wgpu::Backends::VULKAN,
                filter: AdapterFilter::HardwareOnly,
                is_fallback: true,
            },
        ]
    } else {
        vec![
            GraphicsStage {
                label: "DX12 (Hardware)",
                backends: wgpu::Backends::DX12,
                filter: AdapterFilter::HardwareOnly,
                is_fallback: false,
            },
            GraphicsStage {
                label: "DX12 (Software / WARP)",
                backends: wgpu::Backends::DX12,
                filter: AdapterFilter::SoftwareOnly,
                is_fallback: true,
            },
            GraphicsStage {
                label: "Vulkan (Hardware)",
                backends: wgpu::Backends::VULKAN,
                filter: AdapterFilter::HardwareOnly,
                is_fallback: true,
            },
            GraphicsStage {
                label: "Vulkan (Software)",
                backends: wgpu::Backends::VULKAN,
                filter: AdapterFilter::SoftwareOnly,
                is_fallback: true,
            },
            GraphicsStage {
                label: "OpenGL",
                backends: wgpu::Backends::GL,
                filter: AdapterFilter::Any,
                is_fallback: true,
            },
        ]
    }
}

/// Build safe device limits that never exceed `supported` while preserving the adapter's
/// texture resolution and alignment capabilities.
pub fn required_limits_for(supported: &wgpu::Limits) -> wgpu::Limits {
    let mut required = wgpu::Limits::downlevel_webgl2_defaults()
        .using_resolution(supported.clone())
        .using_alignment(supported.clone())
        .or_worse_values_from(supported);
    required.max_non_sampler_bindings = required
        .max_non_sampler_bindings
        .min(MAX_NON_SAMPLER_BINDINGS);
    required
}

fn device_descriptor_for(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let supported = adapter.limits();
    wgpu::DeviceDescriptor {
        label: Some("rtm wgpu device"),
        required_features: wgpu::Features::empty(),
        required_limits: required_limits_for(&supported),
        ..Default::default()
    }
}

fn matches_filter(device_type: wgpu::DeviceType, filter: AdapterFilter) -> bool {
    match filter {
        AdapterFilter::HardwareOnly => !matches!(device_type, wgpu::DeviceType::Cpu),
        AdapterFilter::SoftwareOnly => matches!(device_type, wgpu::DeviceType::Cpu),
        AdapterFilter::Any => true,
    }
}

/// Lower number = preferred adapter. Prefers integrated GPUs over discrete GPUs for hardware
/// stages so opening Task Manager does not needlessly wake a sleeping dGPU on hybrid laptops.
fn device_rank(device_type: wgpu::DeviceType, filter: AdapterFilter) -> u8 {
    match filter {
        AdapterFilter::SoftwareOnly => match device_type {
            wgpu::DeviceType::Cpu => 0,
            wgpu::DeviceType::VirtualGpu => 1,
            wgpu::DeviceType::IntegratedGpu => 2,
            wgpu::DeviceType::DiscreteGpu => 3,
            wgpu::DeviceType::Other => 4,
        },
        AdapterFilter::HardwareOnly | AdapterFilter::Any => match device_type {
            wgpu::DeviceType::IntegratedGpu => 0,
            wgpu::DeviceType::DiscreteGpu => 1,
            wgpu::DeviceType::VirtualGpu => 2,
            wgpu::DeviceType::Other => 3,
            wgpu::DeviceType::Cpu => 4,
        },
    }
}

fn adapter_key(info: &wgpu::AdapterInfo) -> AdapterKey {
    AdapterKey {
        backend: info.backend,
        vendor: info.vendor,
        device: info.device,
        name: info.name.clone(),
    }
}

fn backend_label(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Dx12 => "DX12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "Noop",
    }
}

fn format_adapter_info(info: &wgpu::AdapterInfo) -> String {
    let backend = backend_label(info.backend);
    let kind = if matches!(info.device_type, wgpu::DeviceType::Cpu) {
        " (Software)"
    } else {
        ""
    };
    let name = info.name.trim();
    if name.is_empty() {
        format!("{backend}{kind}")
    } else {
        format!("{backend}{kind} \u{2014} {name}")
    }
}

fn surface_compatible(adapter: &wgpu::Adapter, surface: Option<&wgpu::Surface<'_>>) -> bool {
    let Some(surface) = surface else {
        return true;
    };
    if !adapter.is_surface_supported(surface) {
        return false;
    }
    let caps = surface.get_capabilities(adapter);
    !caps.formats.is_empty() && !caps.present_modes.is_empty()
}

fn record_active_renderer(cc: &eframe::CreationContext<'_>) {
    let desc = cc
        .wgpu_render_state
        .as_ref()
        .map(|rs| format_adapter_info(&rs.adapter.get_info()));
    if let Ok(mut guard) = ACTIVE_RENDERER.lock() {
        *guard = desc;
    }
}

fn build_wgpu_options(
    stage: GraphicsStage,
    failed_adapters: Arc<Mutex<Vec<AdapterKey>>>,
    chosen: Arc<Mutex<Option<(AdapterKey, String)>>>,
    remaining_candidates: Arc<AtomicUsize>,
) -> WgpuConfiguration {
    let mut backend_options = wgpu::BackendOptions::from_env_or_default();
    if std::env::var_os("WGPU_DX12_COMPILER").is_none() {
        // Use Windows' inbox FXC (`d3dcompiler_47.dll`) by default so a stale or incompatible
        // `dxcompiler.dll` on PATH cannot abort DX12 initialization.
        backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    }

    let filter = stage.filter;
    let stage_label = stage.label;
    let selector = Arc::new(
        move |adapters: &[wgpu::Adapter],
              surface: Option<&wgpu::Surface<'_>>|
              -> Result<wgpu::Adapter, String> {
            let failed = failed_adapters
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let mut candidates: Vec<(u8, usize, &wgpu::Adapter, wgpu::AdapterInfo)> = Vec::new();
            for (index, adapter) in adapters.iter().enumerate() {
                let info = adapter.get_info();
                if !matches_filter(info.device_type, filter) {
                    continue;
                }
                let key = adapter_key(&info);
                if failed.contains(&key) {
                    continue;
                }
                if !surface_compatible(adapter, surface) {
                    continue;
                }
                candidates.push((device_rank(info.device_type, filter), index, adapter, info));
            }
            candidates.sort_by_key(|(rank, index, _, _)| (*rank, *index));
            if let Some((_, _, adapter, info)) = candidates.first() {
                remaining_candidates.store(candidates.len().saturating_sub(1), Ordering::SeqCst);
                if let Ok(mut guard) = chosen.lock() {
                    *guard = Some((adapter_key(info), format_adapter_info(info)));
                }
                Ok((*adapter).clone())
            } else {
                remaining_candidates.store(0, Ordering::SeqCst);
                Err(format!(
                    "no compatible adapter available for {stage_label} ({} enumerated)",
                    adapters.len()
                ))
            }
        },
    );

    let setup = WgpuSetupCreateNew {
        instance_descriptor: wgpu::InstanceDescriptor {
            backends: stage.backends,
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            backend_options,
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        },
        display_handle: None,
        power_preference: wgpu::PowerPreference::from_env()
            .unwrap_or(wgpu::PowerPreference::LowPower),
        native_adapter_selector: Some(selector),
        device_descriptor: Arc::new(device_descriptor_for),
    };

    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

/// Start `eframe` using staged graphics backend/adapter fallbacks.
///
/// `build_app` is only called after a graphics backend and window surface succeed.
pub fn run_with_fallback<F>(
    title: &str,
    viewport: egui::ViewportBuilder,
    centered: bool,
    request: GraphicsRequest,
    mut build_app: F,
) -> Result<(), StartupFailure>
where
    F: FnMut(&eframe::CreationContext<'_>) -> Box<dyn eframe::App>,
{
    let stages = build_stages(request.prefer_software(), wgpu::Backends::from_env());
    let failed_adapters: Arc<Mutex<Vec<AdapterKey>>> = Arc::new(Mutex::new(Vec::new()));
    let mut attempts: Vec<AttemptRecord> = Vec::new();
    let app_started = Arc::new(AtomicBool::new(false));

    'stages: for stage in stages {
        for _ in 0..MAX_ADAPTERS_PER_STAGE {
            let chosen: Arc<Mutex<Option<(AdapterKey, String)>>> = Arc::new(Mutex::new(None));
            let remaining_candidates = Arc::new(AtomicUsize::new(0));
            let wgpu_options = build_wgpu_options(
                stage,
                Arc::clone(&failed_adapters),
                Arc::clone(&chosen),
                Arc::clone(&remaining_candidates),
            );
            let native_options = eframe::NativeOptions {
                viewport: viewport.clone(),
                centered,
                run_and_return: true,
                wgpu_options,
                ..Default::default()
            };
            let started_flag = Arc::clone(&app_started);
            let build_app_ref = &mut build_app;
            let result = eframe::run_native(
                title,
                native_options,
                Box::new(move |cc| {
                    started_flag.store(true, Ordering::SeqCst);
                    record_active_renderer(cc);
                    Ok(build_app_ref(cc))
                }),
            );
            match result {
                Ok(()) => {
                    if !attempts.is_empty() || stage.is_fallback {
                        let _ = write_startup_log(
                            request,
                            &attempts,
                            Some((stage.label, active_renderer().as_deref())),
                        );
                    }
                    return Ok(());
                }
                Err(err) => {
                    let chosen_entry = chosen.lock().ok().and_then(|mut g| g.take());
                    attempts.push(AttemptRecord {
                        stage: stage.label,
                        adapter: chosen_entry.as_ref().map(|(_, s)| s.clone()),
                        error: err.to_string(),
                    });
                    if app_started.load(Ordering::SeqCst) {
                        break 'stages;
                    }
                    if let Some((key, _)) = chosen_entry {
                        if let Ok(mut guard) = failed_adapters.lock() {
                            guard.push(key);
                        }
                        if remaining_candidates.load(Ordering::SeqCst) > 0 {
                            continue;
                        }
                    }
                    break;
                }
            }
        }
    }

    let log_path = write_startup_log(request, &attempts, None);
    let summary = format_failure_summary(&attempts);
    Err(StartupFailure { summary, log_path })
}

fn format_failure_summary(attempts: &[AttemptRecord]) -> String {
    if attempts.is_empty() {
        return "No graphics backend was available.".to_string();
    }
    let mut lines = Vec::with_capacity(attempts.len());
    for attempt in attempts {
        match &attempt.adapter {
            Some(adapter) => lines.push(format!(
                "- {} ({adapter}): {}",
                attempt.stage, attempt.error
            )),
            None => lines.push(format!("- {}: {}", attempt.stage, attempt.error)),
        }
    }
    lines.join("\n")
}

/// Concise Windows version string read from the registry (e.g. `Windows 11 24H2 (build 26100.4061)`).
fn windows_version_summary() -> String {
    let Some(key) = Key::open_read(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
    ) else {
        return "Windows (version unavailable)".to_string();
    };
    let build = key
        .get_string("CurrentBuild")
        .or_else(|| key.get_string("CurrentBuildNumber"))
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let product = key.get_string("ProductName").unwrap_or_default();
    let name = if build >= 22000 {
        if product.contains("Server") {
            product.as_str()
        } else {
            "Windows 11"
        }
    } else if !product.is_empty() {
        product.as_str()
    } else {
        "Windows"
    };
    let display = key
        .get_string("DisplayVersion")
        .or_else(|| key.get_string("ReleaseId"))
        .filter(|v| !v.is_empty());
    let ubr = key.get_u32("UBR");
    let mut out = name.to_string();
    if let Some(d) = display {
        out.push(' ');
        out.push_str(&d);
    }
    if build > 0 {
        out.push_str(&format!(" (build {build}"));
        if let Some(u) = ubr {
            out.push_str(&format!(".{u}"));
        }
        out.push(')');
    }
    out
}

fn write_startup_log(
    request: GraphicsRequest,
    attempts: &[AttemptRecord],
    succeeded: Option<(&str, Option<&str>)>,
) -> PathBuf {
    let path = settings::data_dir().join("startup.log");
    let mut text = String::new();
    text.push_str(&format!(
        "Rust Task Manager {}\n",
        env!("CARGO_PKG_VERSION")
    ));
    text.push_str(&format!(
        "Environment: {}, arch {}, elevated={}\n",
        windows_version_summary(),
        std::env::consts::ARCH,
        process::is_elevated()
    ));
    text.push_str(&format!(
        "Graphics request: hardware_acceleration={}, force_software={}, WGPU_BACKEND={:?}\n",
        request.hardware_acceleration,
        request.force_software,
        std::env::var("WGPU_BACKEND").ok()
    ));
    if let Some((stage, adapter)) = succeeded {
        text.push_str(&format!(
            "Outcome: started via fallback stage '{stage}' ({})\n",
            adapter.unwrap_or("unknown adapter")
        ));
    } else {
        text.push_str("Outcome: failed to initialize any graphics backend\n");
    }
    if !attempts.is_empty() {
        text.push_str("Failed attempts:\n");
        for attempt in attempts {
            match &attempt.adapter {
                Some(adapter) => text.push_str(&format!(
                    "  - {} [{}]: {}\n",
                    attempt.stage, adapter, attempt.error
                )),
                None => text.push_str(&format!("  - {}: {}\n", attempt.stage, attempt.error)),
            }
        }
    }
    let _ = std::fs::write(&path, text);
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_plan_tries_dx12_hw_then_warp_before_vulkan_and_gl() {
        let stages = build_stages(false, None);
        let summary: Vec<_> = stages
            .iter()
            .map(|s| (s.backends, s.filter, s.is_fallback))
            .collect();
        assert_eq!(
            summary,
            vec![
                (wgpu::Backends::DX12, AdapterFilter::HardwareOnly, false),
                (wgpu::Backends::DX12, AdapterFilter::SoftwareOnly, true),
                (wgpu::Backends::VULKAN, AdapterFilter::HardwareOnly, true),
                (wgpu::Backends::VULKAN, AdapterFilter::SoftwareOnly, true),
                (wgpu::Backends::GL, AdapterFilter::Any, true),
            ]
        );
    }

    #[test]
    fn software_plan_prefers_warp_and_keeps_hardware_as_last_resort() {
        let stages = build_stages(true, None);
        assert_eq!(stages[0].backends, wgpu::Backends::DX12);
        assert_eq!(stages[0].filter, AdapterFilter::SoftwareOnly);
        assert!(!stages[0].is_fallback);
        assert_eq!(stages[1].backends, wgpu::Backends::VULKAN);
        assert_eq!(stages[1].filter, AdapterFilter::SoftwareOnly);
        assert_eq!(stages[2].backends, wgpu::Backends::GL);
        assert_eq!(stages[3].backends, wgpu::Backends::DX12);
        assert_eq!(stages[3].filter, AdapterFilter::HardwareOnly);
        assert!(stages[3].is_fallback);
    }

    #[test]
    fn env_backend_override_is_respected() {
        let stages = build_stages(false, Some(wgpu::Backends::VULKAN));
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].backends, wgpu::Backends::VULKAN);
        assert_eq!(stages[0].filter, AdapterFilter::Any);

        let sw_stages = build_stages(true, Some(wgpu::Backends::DX12));
        assert_eq!(sw_stages.len(), 2);
        assert_eq!(sw_stages[0].filter, AdapterFilter::SoftwareOnly);
        assert_eq!(sw_stages[1].filter, AdapterFilter::Any);
    }

    #[test]
    fn required_limits_never_exceed_constrained_adapter() {
        let mut constrained = wgpu::Limits::downlevel_webgl2_defaults();
        constrained.max_texture_dimension_2d = 4096;
        constrained.max_buffer_size = 64 << 20;
        constrained.max_non_sampler_bindings = 1_000_000;

        let req = required_limits_for(&constrained);
        assert!(req.check_limits(&constrained));
        assert_eq!(req.max_texture_dimension_2d, 4096);
        assert_eq!(req.max_buffer_size, 64 << 20);
        assert_eq!(req.max_non_sampler_bindings, MAX_NON_SAMPLER_BINDINGS);
    }

    #[test]
    fn device_ranking_prefers_integrated_for_hw_and_cpu_for_sw() {
        assert!(
            device_rank(wgpu::DeviceType::IntegratedGpu, AdapterFilter::HardwareOnly)
                < device_rank(wgpu::DeviceType::DiscreteGpu, AdapterFilter::HardwareOnly)
        );
        assert!(
            device_rank(wgpu::DeviceType::Cpu, AdapterFilter::SoftwareOnly)
                < device_rank(wgpu::DeviceType::IntegratedGpu, AdapterFilter::SoftwareOnly)
        );
    }
}
