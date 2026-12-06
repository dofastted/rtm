//! Performance page: CPU, memory, disks, network adapters and GPUs.

use super::Env;
use super::theme::{Palette, Resource};
use super::widgets::{
    Graph, Series, fmt_bits, fmt_bytes, fmt_rate, fmt_uptime, nice_max, paint_sparkline, strong,
};
use crate::i18n::{tr, trf};
use crate::model::{DiskInfo, GpuInfo, HISTORY_LEN, NetInfo, Snapshot};
use crate::settings::CpuGraphMode;
use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Ui, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PerfSel {
    Cpu,
    Memory,
    Disk(u32),
    Net(u64),
    Gpu(u32),
}

pub struct State {
    pub sel: PerfSel,
    /// Height everything except the main graph needed on the previous frame, per resource:
    /// the graph gets exactly what is left, so a normal window never has to scroll.
    reserve: Option<(PerfSel, bool, f32)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            sel: PerfSel::Cpu,
            reserve: None,
        }
    }
}

/// One line of the "vitals" strip in the navigation rail.
pub struct Vital {
    pub sel: PerfSel,
    pub label: &'static str,
    pub value: String,
    pub hist: Vec<f32>,
    pub max: f32,
    pub resource: Resource,
}

/// Element-wise sum of several histories, right-aligned.
fn sum_hist<'a>(parts: impl Iterator<Item = &'a [f32]>) -> Vec<f32> {
    let mut out = vec![0f32; HISTORY_LEN];
    let mut longest = 0;
    for h in parts {
        let n = h.len().min(HISTORY_LEN);
        longest = longest.max(n);
        for (i, v) in h[h.len() - n..].iter().enumerate() {
            out[HISTORY_LEN - n + i] += *v;
        }
    }
    out.split_off(HISTORY_LEN - longest)
}

pub fn vitals(snap: &Snapshot) -> Vec<Vital> {
    let p = &snap.perf;
    let mut v = vec![
        Vital {
            sel: PerfSel::Cpu,
            label: "CPU",
            value: format!("{:.0}%", p.cpu.usage),
            hist: p.cpu.hist_usage.clone(),
            max: 100.0,
            resource: Resource::Cpu,
        },
        Vital {
            sel: PerfSel::Memory,
            label: tr("Memory"),
            value: format!("{:.0}%", p.mem.used_pct()),
            hist: p.mem.hist_used_pct.clone(),
            max: 100.0,
            resource: Resource::Memory,
        },
    ];
    if let Some(disk_pct) = p.disk_total_pct() {
        let busiest = p
            .disks
            .iter()
            .filter(|d| d.has_perf)
            .max_by(|a, b| a.active_pct.total_cmp(&b.active_pct))
            .map(|d| d.index)
            .unwrap_or(0);
        v.push(Vital {
            sel: PerfSel::Disk(busiest),
            label: tr("Disk"),
            value: format!("{disk_pct:.0}%"),
            hist: p.disk_total_hist(),
            max: 100.0,
            resource: Resource::Disk,
        });
    }
    if let Some(first) = p.nets.first() {
        let hist = sum_hist(
            p.nets
                .iter()
                .flat_map(|n| [n.hist_send.as_slice(), n.hist_recv.as_slice()]),
        );
        let total: f64 = p.nets.iter().map(|n| n.send_bps + n.recv_bps).sum();
        let max = nice_max(hist.iter().copied().fold(0.0, f32::max), 100_000.0);
        v.push(Vital {
            sel: PerfSel::Net(first.key),
            label: tr("Network"),
            value: fmt_bits(total),
            hist,
            max,
            resource: Resource::Network,
        });
    }
    if let Some(g) = p.gpus.iter().find(|g| g.has_counters) {
        v.push(Vital {
            sel: PerfSel::Gpu(g.index),
            label: "GPU",
            value: format!("{:.0}%", g.usage),
            hist: g.hist_usage.clone(),
            max: 100.0,
            resource: Resource::Gpu,
        });
    }
    v
}

// ---------------------------------------------------------------------------------------------
// Small layout helpers
// ---------------------------------------------------------------------------------------------

fn pct(v: f32) -> String {
    format!("{v:.0}%")
}

/// Caption row, graph, and the time axis labels underneath.
fn graph_block(
    ui: &mut Ui,
    pal: &Palette,
    caption: &str,
    top_label: &str,
    height: f32,
    graph: &Graph,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(caption).color(pal.text_dim).size(12.5));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(top_label).color(pal.text_dim).size(12.5));
        });
    });
    let width = ui.available_width();
    graph.show(ui, vec2(width, height), pal);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(super::widgets::span_label())
                .color(pal.text_dim)
                .size(11.5),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("0").color(pal.text_dim).size(11.5));
        });
    });
}

fn legend(ui: &mut Ui, pal: &Palette, items: &[(&str, Color32, bool)]) {
    ui.horizontal(|ui| {
        for (label, color, dashed) in items {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 12.0), Sense::hover());
            let y = r.center().y;
            if *dashed {
                ui.painter().extend(egui::Shape::dashed_line(
                    &[pos2(r.left(), y), pos2(r.right(), y)],
                    egui::Stroke::new(2.0, *color),
                    5.0,
                    4.0,
                ));
            } else {
                ui.painter().line_segment(
                    [pos2(r.left(), y), pos2(r.right(), y)],
                    egui::Stroke::new(2.0, *color),
                );
            }
            ui.label(RichText::new(*label).color(pal.text_dim).size(12.5));
            ui.add_space(10.0);
        }
    });
}

/// A headline number with its label above it.
fn stat(ui: &mut Ui, pal: &Palette, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(RichText::new(label).color(pal.text_dim).size(12.0));
        ui.label(strong(value, 18.0).color(pal.text));
    });
}

fn stats_row(ui: &mut Ui, pal: &Palette, items: &[(&str, String)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 28.0;
        for (label, value) in items {
            stat(ui, pal, label, value);
        }
    });
}

fn facts(ui: &mut Ui, pal: &Palette, id: &str, items: &[(&str, String)]) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([18.0, 4.0])
        .show(ui, |ui| {
            for (label, value) in items {
                if value.is_empty() {
                    continue;
                }
                ui.label(RichText::new(*label).color(pal.text_dim).size(12.5));
                ui.label(RichText::new(value).size(12.5));
                ui.end_row();
            }
        });
}

fn title(ui: &mut Ui, pal: &Palette, name: &str, detail: &str) {
    ui.horizontal(|ui| {
        ui.label(strong(name, 22.0).color(pal.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Label::new(RichText::new(detail).color(pal.text_dim).size(14.0)).truncate(),
            );
        });
    });
    ui.add_space(2.0);
}

// ---------------------------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------------------------

struct Entry<'a> {
    sel: PerfSel,
    title: String,
    line1: String,
    line2: String,
    hist: &'a [f32],
    max: f32,
    color: Color32,
}

impl State {
    pub fn show(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let snap = env.snap;
        let perf = &snap.perf;

        // Resource list ------------------------------------------------------------------
        let net_sums: Vec<Vec<f32>> = perf
            .nets
            .iter()
            .map(|n| sum_hist([n.hist_send.as_slice(), n.hist_recv.as_slice()].into_iter()))
            .collect();
        let mut entries: Vec<Entry> = Vec::new();
        entries.push(Entry {
            sel: PerfSel::Cpu,
            title: "CPU".into(),
            line1: format!(
                "{}  {:.2} GHz",
                pct(perf.cpu.usage),
                perf.cpu.speed_mhz / 1000.0
            ),
            line2: String::new(),
            hist: &perf.cpu.hist_usage,
            max: 100.0,
            color: pal.cpu,
        });
        entries.push(Entry {
            sel: PerfSel::Memory,
            title: tr("Memory").into(),
            line1: format!(
                "{:.1}/{:.1} GB ({})",
                perf.mem.in_use() as f64 / 1073741824.0,
                perf.mem.total as f64 / 1073741824.0,
                pct(perf.mem.used_pct())
            ),
            line2: String::new(),
            hist: &perf.mem.hist_used_pct,
            max: 100.0,
            color: pal.memory,
        });
        for d in &perf.disks {
            entries.push(Entry {
                sel: PerfSel::Disk(d.index),
                title: d.title(),
                line1: tr(&d.kind).to_string(),
                line2: if d.has_perf {
                    pct(d.active_pct)
                } else {
                    fmt_bytes(d.capacity)
                },
                hist: &d.hist_active,
                max: 100.0,
                color: pal.disk,
            });
        }
        for (n, sum) in perf.nets.iter().zip(&net_sums) {
            entries.push(Entry {
                sel: PerfSel::Net(n.key),
                title: tr(&n.kind).to_string(),
                line1: n.alias.clone(),
                line2: format!(
                    "\u{2191} {}  \u{2193} {}",
                    fmt_bits(n.send_bps),
                    fmt_bits(n.recv_bps)
                ),
                hist: sum,
                max: nice_max(sum.iter().copied().fold(0.0, f32::max), 100_000.0),
                color: pal.network,
            });
        }
        for g in &perf.gpus {
            entries.push(Entry {
                sel: PerfSel::Gpu(g.index),
                title: format!("GPU {}", g.index),
                line1: g.name.clone(),
                line2: if g.has_counters {
                    pct(g.usage)
                } else {
                    String::new()
                },
                hist: &g.hist_usage,
                max: 100.0,
                color: pal.gpu,
            });
        }
        if !entries.iter().any(|e| e.sel == self.sel) {
            self.sel = PerfSel::Cpu;
        }

        egui::Panel::left("perf-list")
            .resizable(false)
            .exact_size(236.0)
            .frame(
                egui::Frame::new()
                    .fill(pal.surface)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 6,
                        bottom: 6,
                    }),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for e in &entries {
                            let (rect, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 62.0),
                                Sense::click(),
                            );
                            let selected = self.sel == e.sel;
                            if selected {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::same(6), pal.selected);
                            } else if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::same(6), pal.hover);
                            }
                            let spark =
                                Rect::from_min_size(rect.min + vec2(8.0, 9.0), vec2(72.0, 44.0));
                            paint_sparkline(ui.painter(), spark, e.hist, e.max, e.color, &pal);
                            let x = spark.right() + 10.0;
                            let p = ui.painter().with_clip_rect(rect.shrink(4.0));
                            p.text(
                                pos2(x, rect.top() + 7.0),
                                egui::Align2::LEFT_TOP,
                                &e.title,
                                egui::FontId::new(14.5, super::theme::semibold()),
                                pal.text,
                            );
                            p.text(
                                pos2(x, rect.top() + 27.0),
                                egui::Align2::LEFT_TOP,
                                &e.line1,
                                egui::FontId::proportional(12.0),
                                pal.text_dim,
                            );
                            p.text(
                                pos2(x, rect.top() + 42.0),
                                egui::Align2::LEFT_TOP,
                                &e.line2,
                                egui::FontId::proportional(12.0),
                                pal.text_dim,
                            );
                            if resp.clicked() {
                                self.sel = e.sel;
                            }
                        }
                    });
            });

        // Detail ---------------------------------------------------------------------------
        let sel = self.sel;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(pal.surface)
                    .inner_margin(egui::Margin {
                        left: 14,
                        right: 16,
                        top: 6,
                        bottom: 8,
                    }),
            )
            .show(ui, |ui| {
                let page_h = ui.available_height();
                let logical = env.settings.cpu_graph == CpuGraphMode::Logical;
                let reserve = match self.reserve {
                    Some((s, l, r)) if s == sel && l == logical => r,
                    _ => 300.0,
                };
                let graph_h = (page_h - reserve).clamp(110.0, 560.0);
                let mut used = 0.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Keep clear of the scroll bar when the window is too small to fit everything.
                        ui.set_width(ui.available_width() - 10.0);
                        match sel {
                            PerfSel::Cpu => cpu_panel(ui, env, graph_h),
                            PerfSel::Memory => memory_panel(ui, env, graph_h),
                            PerfSel::Disk(i) => {
                                if let Some(d) = perf.disks.iter().find(|d| d.index == i) {
                                    disk_panel(ui, &pal, d, graph_h);
                                }
                            }
                            PerfSel::Net(k) => {
                                if let Some(n) = perf.nets.iter().find(|n| n.key == k) {
                                    net_panel(ui, &pal, n, graph_h);
                                }
                            }
                            PerfSel::Gpu(i) => {
                                if let Some(g) = perf.gpus.iter().find(|g| g.index == i) {
                                    gpu_panel(ui, &pal, g, graph_h);
                                }
                            }
                        }
                        used = ui.min_rect().height();
                    });
                let needed = (used - graph_h + 6.0).max(0.0);
                if (needed - reserve).abs() > 1.0 {
                    self.reserve = Some((sel, logical, needed));
                    ui.ctx().request_repaint();
                }
            });
    }
}

fn cpu_panel(ui: &mut Ui, env: &mut Env, graph_h: f32) {
    let pal = env.pal;
    let cpu = &env.snap.perf.cpu;
    title(ui, &pal, "CPU", &cpu.name);

    ui.horizontal(|ui| {
        let mut mode = env.settings.cpu_graph;
        ui.selectable_value(&mut mode, CpuGraphMode::Overall, tr("Overall utilization"));
        ui.selectable_value(&mut mode, CpuGraphMode::Logical, tr("Logical processors"));
        ui.add_space(8.0);
        let mut kernel = env.settings.show_kernel_times;
        ui.checkbox(&mut kernel, tr("Show kernel times"));
        if mode != env.settings.cpu_graph || kernel != env.settings.show_kernel_times {
            env.settings.cpu_graph = mode;
            env.settings.show_kernel_times = kernel;
            env.settings.save();
        }
    });
    let kernel = env.settings.show_kernel_times;
    let fmt = |v: f32| format!("{v:.0}%");
    let height = graph_h;

    match env.settings.cpu_graph {
        CpuGraphMode::Overall => {
            let mut series = vec![Series {
                data: &cpu.hist_usage,
                color: pal.cpu,
                fill: true,
                dashed: false,
                label: if kernel { tr("Total") } else { "" },
            }];
            if kernel {
                series.push(Series {
                    data: &cpu.hist_kernel,
                    color: pal.text_dim,
                    fill: false,
                    dashed: true,
                    label: tr("Kernel"),
                });
            }
            let g = Graph {
                series,
                max: Some(100.0),
                format: &fmt,
                grid: true,
            };
            graph_block(ui, &pal, tr("% Utilization"), "100%", height, &g);
        }
        CpuGraphMode::Logical => {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr("% Utilization per logical processor"))
                        .color(pal.text_dim)
                        .size(12.5),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new("100%").color(pal.text_dim).size(12.5));
                });
            });
            let n = cpu.hist_cores.len().max(1);
            let width = ui.available_width();
            // Pick the column count that keeps the cells closest to 2:1.
            let mut cols = 1;
            let mut best = f32::MAX;
            for c in 1..=n.min(16) {
                let rows = n.div_ceil(c);
                let (w, h) = (width / c as f32, height / rows as f32);
                let score = (w / h.max(1.0) - 2.0).abs();
                if score < best {
                    best = score;
                    cols = c;
                }
            }
            let rows = n.div_ceil(cols);
            let gap = 4.0;
            let cell = vec2(
                (width - gap * (cols as f32 - 1.0)) / cols as f32,
                (height - gap * (rows as f32 - 1.0)) / rows as f32,
            );
            ui.spacing_mut().item_spacing = vec2(gap, gap);
            for r in 0..rows {
                ui.horizontal(|ui| {
                    for c in 0..cols {
                        let i = r * cols + c;
                        if i >= n {
                            break;
                        }
                        let label = format!("CPU {i}");
                        let mut series = vec![Series {
                            data: &cpu.hist_cores[i],
                            color: pal.cpu,
                            fill: true,
                            dashed: false,
                            label: &label,
                        }];
                        if kernel && let Some(k) = cpu.hist_cores_kernel.get(i) {
                            series.push(Series {
                                data: k,
                                color: pal.text_dim,
                                fill: false,
                                dashed: true,
                                label: tr("Kernel"),
                            });
                        }
                        Graph {
                            series,
                            max: Some(100.0),
                            format: &fmt,
                            grid: false,
                        }
                        .show(ui, cell, &pal);
                    }
                });
            }
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        }
    }
    if kernel {
        legend(
            ui,
            &pal,
            &[
                (tr("Total"), pal.cpu, false),
                (tr("Kernel"), pal.text_dim, true),
            ],
        );
    }

    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            stats_row(
                ui,
                &pal,
                &[
                    (tr("Utilization"), pct(cpu.usage)),
                    (tr("Speed"), format!("{:.2} GHz", cpu.speed_mhz / 1000.0)),
                ],
            );
            ui.add_space(4.0);
            stats_row(
                ui,
                &pal,
                &[
                    (tr("Processes"), cpu.processes.to_string()),
                    (tr("Threads"), cpu.threads.to_string()),
                    (tr("Handles"), cpu.handles.to_string()),
                ],
            );
            ui.add_space(4.0);
            stats_row(ui, &pal, &[(tr("Up time"), fmt_uptime(cpu.uptime_secs))]);
        });
        ui.add_space(36.0);
        let cache = |b: u64| {
            if b == 0 {
                String::new()
            } else if b >= 1 << 20 {
                format!("{:.1} MB", b as f64 / 1048576.0)
            } else {
                format!("{} KB", b / 1024)
            }
        };
        facts(
            ui,
            &pal,
            "cpu-facts",
            &[
                (
                    tr("Base speed"),
                    if cpu.base_mhz > 0.0 {
                        format!("{:.2} GHz", cpu.base_mhz / 1000.0)
                    } else {
                        String::new()
                    },
                ),
                (tr("Sockets"), cpu.sockets.to_string()),
                (tr("Cores"), cpu.cores.to_string()),
                (tr("Logical processors"), cpu.logical.to_string()),
                (
                    tr("Virtualization"),
                    match cpu.virtualization {
                        Some(true) => tr("Enabled").into(),
                        Some(false) => tr("Disabled").into(),
                        None => String::new(),
                    },
                ),
                (tr("L1 cache"), cache(cpu.l1_bytes)),
                (tr("L2 cache"), cache(cpu.l2_bytes)),
                (tr("L3 cache"), cache(cpu.l3_bytes)),
            ],
        );
    });
}

fn memory_panel(ui: &mut Ui, env: &mut Env, graph_h: f32) {
    let pal = env.pal;
    let m = &env.snap.perf.mem;
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1073741824.0);
    title(ui, &pal, tr("Memory"), &gb(m.total));

    let total = m.total.max(1) as f32;
    let fmt = move |v: f32| format!("{:.1} GB ({v:.0}%)", v / 100.0 * total / 1073741824.0);
    let height = graph_h;
    let g = Graph {
        series: vec![Series {
            data: &m.hist_used_pct,
            color: pal.memory,
            fill: true,
            dashed: false,
            label: "",
        }],
        max: Some(100.0),
        format: &fmt,
        grid: true,
    };
    graph_block(ui, &pal, tr("Memory usage"), &gb(m.total), height, &g);

    // Composition: a single bar split into what the memory is used for.
    ui.add_space(4.0);
    ui.label(
        RichText::new(tr("Memory composition"))
            .color(pal.text_dim)
            .size(12.5),
    );
    let segments: Vec<(&str, u64, Color32)> = match m.lists {
        Some(l) => vec![
            (tr("In use"), m.in_use(), pal.memory),
            (tr("Modified"), l.modified, pal.memory.gamma_multiply(0.6)),
            (tr("Standby"), l.standby, pal.memory.gamma_multiply(0.3)),
            (tr("Free"), l.free, pal.grid),
        ],
        None => vec![
            (tr("In use"), m.in_use(), pal.memory),
            (tr("Available"), m.available, pal.grid),
        ],
    };
    let sum: u64 = segments.iter().map(|s| s.1).sum::<u64>().max(1);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let mut x = rect.left();
    let hover = resp.hover_pos();
    let mut tip: Option<String> = None;
    for (label, bytes, color) in &segments {
        let w = rect.width() * (*bytes as f32 / sum as f32);
        // 2 px surface gap between neighbouring fills
        let seg = Rect::from_min_size(pos2(x, rect.top()), vec2((w - 2.0).max(1.0), rect.height()));
        ui.painter().rect_filled(seg, CornerRadius::same(3), *color);
        if let Some(p) = hover
            && p.x >= x
            && p.x < x + w
        {
            tip = Some(format!("{label}: {}", fmt_bytes(*bytes)));
        }
        x += w;
    }
    if let Some(t) = tip {
        resp.on_hover_text_at_pointer(t);
    }
    ui.horizontal(|ui| {
        for (label, bytes, color) in &segments {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(2), *color);
            ui.label(
                RichText::new(format!("{label} {}", fmt_bytes(*bytes)))
                    .color(pal.text_dim)
                    .size(12.5),
            );
            ui.add_space(10.0);
        }
    });

    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            let in_use = if m.compressed > 0 {
                trf(
                    "{0} ({1} compressed)",
                    &[&(gb(m.in_use())), &(fmt_bytes(m.compressed))],
                )
            } else {
                gb(m.in_use())
            };
            stats_row(
                ui,
                &pal,
                &[(tr("In use"), in_use), (tr("Available"), gb(m.available))],
            );
            ui.add_space(4.0);
            stats_row(
                ui,
                &pal,
                &[
                    (
                        tr("Committed"),
                        format!(
                            "{}/{}",
                            gb(m.committed).trim_end_matches(" GB"),
                            gb(m.commit_limit)
                        ),
                    ),
                    (tr("Cached"), gb(m.cached)),
                ],
            );
            ui.add_space(4.0);
            stats_row(
                ui,
                &pal,
                &[
                    (tr("Paged pool"), fmt_bytes(m.paged_pool)),
                    (tr("Non-paged pool"), fmt_bytes(m.nonpaged_pool)),
                ],
            );
        });
        ui.add_space(36.0);
        facts(
            ui,
            &pal,
            "mem-facts",
            &[
                (
                    tr("Speed"),
                    if m.speed_mhz > 0 {
                        format!("{} MHz", m.speed_mhz)
                    } else {
                        String::new()
                    },
                ),
                (
                    tr("Slots used"),
                    if m.slots_total > 0 {
                        format!("{} of {}", m.slots_used, m.slots_total)
                    } else {
                        String::new()
                    },
                ),
                (tr("Form factor"), m.form_factor.clone()),
                (
                    tr("Hardware reserved"),
                    if m.hw_reserved > 0 {
                        fmt_bytes(m.hw_reserved)
                    } else {
                        String::new()
                    },
                ),
            ],
        );
    });
}

fn disk_panel(ui: &mut Ui, pal: &Palette, d: &DiskInfo, graph_h: f32) {
    title(ui, pal, &d.title(), &d.model);
    if d.has_perf {
        let fmt_pct = |v: f32| format!("{v:.0}%");
        let height = graph_h;
        let g = Graph {
            series: vec![Series {
                data: &d.hist_active,
                color: pal.disk,
                fill: true,
                dashed: false,
                label: "",
            }],
            max: Some(100.0),
            format: &fmt_pct,
            grid: true,
        };
        graph_block(ui, pal, tr("Active time"), "100%", height, &g);

        ui.add_space(4.0);
        let fmt_r = |v: f32| fmt_rate(v as f64);
        let g = Graph {
            series: vec![
                Series {
                    data: &d.hist_read,
                    color: pal.disk,
                    fill: true,
                    dashed: false,
                    label: tr("Read"),
                },
                Series {
                    data: &d.hist_write,
                    color: pal.disk,
                    fill: false,
                    dashed: true,
                    label: tr("Write"),
                },
            ],
            max: None,
            format: &fmt_r,
            grid: true,
        };
        let top = fmt_rate(g.scale_max(102_400.0) as f64);
        let g = Graph {
            max: Some(g.scale_max(102_400.0)),
            ..g
        };
        graph_block(ui, pal, tr("Disk transfer rate"), &top, 96.0, &g);
        legend(
            ui,
            pal,
            &[(tr("Read"), pal.disk, false), (tr("Write"), pal.disk, true)],
        );
    } else {
        ui.add_space(10.0);
        ui.label(
            RichText::new(tr("Activity counters are not available for this device."))
                .color(pal.text_dim),
        );
    }

    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        if d.has_perf {
            ui.vertical(|ui| {
                stats_row(
                    ui,
                    pal,
                    &[
                        (tr("Active time"), format!("{:.0}%", d.active_pct)),
                        (
                            tr("Average response time"),
                            format!("{:.1} ms", d.response_ms),
                        ),
                    ],
                );
                ui.add_space(4.0);
                stats_row(
                    ui,
                    pal,
                    &[
                        (tr("Read speed"), fmt_rate(d.read_bps)),
                        (tr("Write speed"), fmt_rate(d.write_bps)),
                    ],
                );
            });
            ui.add_space(36.0);
        }
        let yes_no = |b: bool| {
            if b {
                tr("Yes").to_string()
            } else {
                "No".to_string()
            }
        };
        facts(
            ui,
            pal,
            "disk-facts",
            &[
                (tr("Capacity"), fmt_bytes(d.capacity)),
                (
                    tr("Formatted"),
                    if d.formatted > 0 {
                        fmt_bytes(d.formatted)
                    } else {
                        String::new()
                    },
                ),
                (tr("System disk"), yes_no(d.system_disk)),
                (tr("Page file"), yes_no(d.page_file)),
                (tr("Type"), tr(&d.kind).to_string()),
            ],
        );
    });
}

fn net_panel(ui: &mut Ui, pal: &Palette, n: &NetInfo, graph_h: f32) {
    title(ui, pal, tr(&n.kind), &n.adapter);
    let fmt = |v: f32| fmt_bits(v as f64);
    let height = graph_h;
    let g = Graph {
        series: vec![
            Series {
                data: &n.hist_recv,
                color: pal.network,
                fill: true,
                dashed: false,
                label: tr("Receive"),
            },
            Series {
                data: &n.hist_send,
                color: pal.network,
                fill: false,
                dashed: true,
                label: tr("Send"),
            },
        ],
        max: None,
        format: &fmt,
        grid: true,
    };
    let max = g.scale_max(100_000.0);
    let g = Graph {
        max: Some(max),
        ..g
    };
    graph_block(ui, pal, tr("Throughput"), &fmt_bits(max as f64), height, &g);
    legend(
        ui,
        pal,
        &[
            (tr("Receive"), pal.network, false),
            (tr("Send"), pal.network, true),
        ],
    );

    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            stats_row(
                ui,
                pal,
                &[
                    (tr("Send"), fmt_bits(n.send_bps)),
                    (tr("Receive"), fmt_bits(n.recv_bps)),
                ],
            );
            ui.add_space(4.0);
            stats_row(
                ui,
                pal,
                &[
                    (tr("Sent"), fmt_bytes(n.total_sent)),
                    (tr("Received"), fmt_bytes(n.total_recv)),
                ],
            );
        });
        ui.add_space(36.0);
        facts(
            ui,
            pal,
            "net-facts",
            &[
                (tr("Adapter name"), n.alias.clone()),
                (tr("Connection type"), tr(&n.kind).to_string()),
                (
                    tr("Link speed"),
                    if n.link_bps > 0 {
                        fmt_bits(n.link_bps as f64)
                    } else {
                        String::new()
                    },
                ),
                (tr("DNS suffix"), n.dns_suffix.clone()),
                (tr("IPv4 address"), n.ipv4.join(", ")),
                (tr("IPv6 address"), n.ipv6.join(", ")),
            ],
        );
    });
}

fn gpu_panel(ui: &mut Ui, pal: &Palette, g: &GpuInfo, graph_h: f32) {
    title(ui, pal, &format!("GPU {}", g.index), &g.name);
    let fmt = |v: f32| format!("{v:.0}%");
    if g.has_counters {
        // Small multiples: one graph per engine, all on the same 0-100 % scale.
        let engines: Vec<_> = g.engines.iter().take(4).collect();
        let cols = if engines.len() > 1 { 2 } else { 1 };
        let rows = engines.len().div_ceil(cols).max(1);
        let total_h = graph_h;
        let cell_h = ((total_h - (rows as f32 - 1.0) * 26.0) / rows as f32).max(70.0);
        let width = (ui.available_width() - (cols as f32 - 1.0) * 10.0) / cols as f32;
        for r in 0..rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for c in 0..cols {
                    let Some(e) = engines.get(r * cols + c) else {
                        break;
                    };
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&e.name).color(pal.text_dim).size(12.5));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.0}%", e.usage))
                                            .color(pal.text_dim)
                                            .size(12.5),
                                    );
                                },
                            );
                        });
                        Graph {
                            series: vec![Series {
                                data: &e.hist,
                                color: pal.gpu,
                                fill: true,
                                dashed: false,
                                label: "",
                            }],
                            max: Some(100.0),
                            format: &fmt,
                            grid: true,
                        }
                        .show(ui, vec2(width, cell_h), pal);
                    });
                }
            });
        }
    } else {
        ui.add_space(10.0);
        ui.label(
            RichText::new(tr(
                "Utilization counters are not available for this adapter.",
            ))
            .color(pal.text_dim),
        );
    }

    ui.add_space(6.0);
    let mem_fmt_d = |v: f32| {
        format!(
            "{} ({v:.0}%)",
            fmt_bytes((v as f64 / 100.0 * g.dedicated_total as f64) as u64)
        )
    };
    let mem_fmt_s = |v: f32| {
        format!(
            "{} ({v:.0}%)",
            fmt_bytes((v as f64 / 100.0 * g.shared_total as f64) as u64)
        )
    };
    if g.dedicated_total > 0 {
        let graph = Graph {
            series: vec![Series {
                data: &g.hist_dedicated,
                color: pal.gpu,
                fill: true,
                dashed: false,
                label: "",
            }],
            max: Some(100.0),
            format: &mem_fmt_d,
            grid: true,
        };
        graph_block(
            ui,
            pal,
            tr("Dedicated GPU memory usage"),
            &fmt_bytes(g.dedicated_total),
            64.0,
            &graph,
        );
    }
    if g.shared_total > 0 {
        let graph = Graph {
            series: vec![Series {
                data: &g.hist_shared,
                color: pal.gpu,
                fill: true,
                dashed: false,
                label: "",
            }],
            max: Some(100.0),
            format: &mem_fmt_s,
            grid: true,
        };
        graph_block(
            ui,
            pal,
            tr("Shared GPU memory usage"),
            &fmt_bytes(g.shared_total),
            64.0,
            &graph,
        );
    }

    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            stats_row(
                ui,
                pal,
                &[
                    (
                        tr("Utilization"),
                        if g.has_counters {
                            format!("{:.0}%", g.usage)
                        } else {
                            "\u{2013}".into()
                        },
                    ),
                    (
                        tr("Dedicated GPU memory"),
                        format!(
                            "{}/{}",
                            fmt_bytes(g.dedicated_used),
                            fmt_bytes(g.dedicated_total)
                        ),
                    ),
                ],
            );
            ui.add_space(4.0);
            stats_row(
                ui,
                pal,
                &[
                    (
                        tr("GPU memory"),
                        format!(
                            "{}/{}",
                            fmt_bytes(g.dedicated_used + g.shared_used),
                            fmt_bytes(g.dedicated_total + g.shared_total)
                        ),
                    ),
                    (
                        tr("Shared GPU memory"),
                        format!("{}/{}", fmt_bytes(g.shared_used), fmt_bytes(g.shared_total)),
                    ),
                ],
            );
        });
        ui.add_space(36.0);
        facts(
            ui,
            pal,
            "gpu-facts",
            &[
                (tr("Driver version"), g.driver_version.clone()),
                (tr("Driver date"), g.driver_date.clone()),
            ],
        );
    });
}
