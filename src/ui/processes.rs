//! Processes page: apps, background processes and Windows processes, grouped and heat-shaded.
//!
//! The grouped view is rebuilt only when a new sample arrives or the sort / filter / expansion
//! changes - not on every frame - and only the rows inside the viewport are laid out.

use super::theme::Resource;
use super::widgets::{
    cell_label, cell_text, chevron, fmt_bits, fmt_mem, fmt_pct, fmt_rate, fmt_time, heat_cell,
    leaf_icon, right_text, strong,
};
use super::{Action, Env, build_csv, ci_cmp, header_cell_resp, matches, toggle_sort};
use crate::i18n::{tr, trf};
use crate::model::{Priority, Proc, ProcKey, ProcKind, ProcStatus, gpu_device_label};
use eframe::egui::{self, Sense, Ui, vec2};
use egui_extras::{Column, TableBuilder};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const HEADER_H: f32 = 44.0;
const ROW_H: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Col {
    Name,
    Pid,
    Status,
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    /// Utilisation of one adapter, by index.
    GpuOn(u8),
    GpuMem,
    /// Memory on one adapter, by index.
    GpuMemOn(u8),
    GpuDevice,
    Threads,
    Handles,
    User,
    Publisher,
    CommandLine,
}

impl Col {
    pub const DEFAULT: [Col; 7] = [
        Col::Name,
        Col::Status,
        Col::Cpu,
        Col::Memory,
        Col::Disk,
        Col::Network,
        Col::Gpu,
    ];

    const OPTIONAL: [Col; 8] = [
        Col::Pid,
        Col::User,
        Col::Threads,
        Col::Handles,
        Col::GpuMem,
        Col::GpuDevice,
        Col::Publisher,
        Col::CommandLine,
    ];

    /// Every column except the per-GPU ones, whose number depends on the PC.
    pub const ALL: [Col; 15] = [
        Col::Name,
        Col::Pid,
        Col::Status,
        Col::Cpu,
        Col::Memory,
        Col::Disk,
        Col::Network,
        Col::Gpu,
        Col::GpuMem,
        Col::GpuDevice,
        Col::Threads,
        Col::Handles,
        Col::User,
        Col::Publisher,
        Col::CommandLine,
    ];

    pub fn id(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Col::Name => "name",
            Col::Pid => "pid",
            Col::Status => "status",
            Col::Cpu => "cpu",
            Col::Memory => "memory",
            Col::Disk => "disk",
            Col::Network => "network",
            Col::Gpu => "gpu",
            Col::GpuOn(i) => return Cow::Owned(format!("gpu_{i}")),
            Col::GpuMem => "gpu_mem",
            Col::GpuMemOn(i) => return Cow::Owned(format!("gpu_mem_{i}")),
            Col::GpuDevice => "gpu_device",
            Col::Threads => "threads",
            Col::Handles => "handles",
            Col::User => "user",
            Col::Publisher => "publisher",
            Col::CommandLine => "command_line",
        })
    }

    pub fn from_id(id: &str) -> Option<Col> {
        if let Some(i) = id.strip_prefix("gpu_mem_") {
            return i.parse().ok().map(Col::GpuMemOn);
        }
        if let Some(i) = id.strip_prefix("gpu_").and_then(|i| i.parse().ok()) {
            return Some(Col::GpuOn(i));
        }
        Col::ALL.iter().copied().find(|c| c.id() == id)
    }

    /// The title in English, as listed in the translation table.
    pub fn label(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Pid => "PID",
            Col::Status => "Status",
            Col::Cpu => "CPU",
            Col::Memory => "Memory",
            Col::Disk => "Disk",
            Col::Network => "Network",
            Col::Gpu => "GPU",
            Col::GpuOn(_) => "GPU {0}",
            Col::GpuMem => "GPU memory",
            Col::GpuMemOn(_) => "GPU {0} memory",
            Col::GpuDevice => "GPU device",
            Col::Threads => "Threads",
            Col::Handles => "Handles",
            Col::User => "User name",
            Col::Publisher => "Publisher",
            Col::CommandLine => "Command line",
        }
    }

    /// The title as shown.
    fn title(self) -> Cow<'static, str> {
        match self {
            Col::GpuOn(i) | Col::GpuMemOn(i) => Cow::Owned(trf(self.label(), &[&i])),
            _ => Cow::Borrowed(tr(self.label())),
        }
    }

    /// The optional columns for the column menus, with usage and memory columns for each GPU
    /// when the PC has several.
    fn optional(gpu_count: usize) -> Vec<Col> {
        let mut cols = Col::OPTIONAL.to_vec();
        if gpu_count > 1 {
            cols.extend((0..gpu_count as u8).map(Col::GpuOn));
            cols.extend((0..gpu_count as u8).map(Col::GpuMemOn));
        }
        cols
    }

    /// Where the column goes in the table; per-GPU columns follow their total.
    fn order(self) -> (Option<usize>, usize) {
        let (col, nth) = match self {
            Col::GpuOn(i) => (Col::Gpu, i as usize + 1),
            Col::GpuMemOn(i) => (Col::GpuMem, i as usize + 1),
            c => (c, 0),
        };
        (Col::ALL.iter().position(|x| *x == col), nth)
    }

    fn right_align(self) -> bool {
        matches!(
            self,
            Col::Pid
                | Col::Cpu
                | Col::Memory
                | Col::Disk
                | Col::Network
                | Col::Gpu
                | Col::GpuOn(_)
                | Col::GpuMem
                | Col::GpuMemOn(_)
                | Col::Threads
                | Col::Handles
        )
    }

    fn default_desc(self) -> bool {
        !matches!(
            self,
            Col::Name | Col::Pid | Col::User | Col::Publisher | Col::CommandLine
        )
    }

    fn table_column(self) -> Column {
        match self {
            Col::Name => Column::remainder().at_least(220.0).clip(true),
            Col::Pid => Column::initial(64.0).at_least(48.0),
            Col::Status => Column::initial(128.0).at_least(60.0).clip(true),
            Col::Cpu => Column::initial(78.0).at_least(56.0),
            Col::Memory => Column::initial(96.0).at_least(64.0),
            Col::Disk => Column::initial(92.0).at_least(64.0),
            Col::Network => Column::initial(96.0).at_least(64.0),
            Col::Gpu | Col::GpuOn(_) => Column::initial(68.0).at_least(48.0),
            Col::GpuMem => Column::initial(96.0).at_least(64.0),
            Col::GpuMemOn(_) => Column::initial(108.0).at_least(64.0),
            Col::GpuDevice => Column::initial(210.0).at_least(64.0).clip(true),
            Col::Threads => Column::initial(72.0).at_least(52.0),
            Col::Handles => Column::initial(72.0).at_least(52.0),
            Col::User => Column::initial(112.0).at_least(64.0).clip(true),
            Col::Publisher => Column::initial(170.0).at_least(80.0).clip(true),
            Col::CommandLine => Column::initial(260.0).at_least(100.0).clip(true),
        }
    }
}

fn resolve_columns(saved_columns: &[String]) -> Vec<Col> {
    let mut columns: Vec<Col> = saved_columns
        .iter()
        .filter_map(|id| Col::from_id(id))
        .collect();
    if columns.is_empty() {
        return Col::DEFAULT.to_vec();
    }
    columns.push(Col::Name);
    columns.sort_by_key(|c| c.order());
    columns.dedup();
    columns
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Sel {
    Group(String),
    Proc(ProcKey),
}

struct Group {
    key: String,
    name: String,
    sort_name: String,
    kind: ProcKind,
    procs: Vec<usize>,
    icon: Arc<str>,
    cpu: f32,
    mem: u64,
    disk: f64,
    net: Option<f64>,
    gpu: f32,
    gpu_split: Vec<f32>,
    gpu_mem: u64,
    gpu_mem_split: Vec<u64>,
    gpu_mask: u32,
    gpu_device: String,
    threads: u64,
    handles: u64,
    pid: Option<u32>,
    user: String,
    publisher: String,
    cmdline: String,
    status: ProcStatus,
    efficiency: bool,
    expandable: bool,
}

enum Row {
    Section(ProcKind, usize),
    Group(usize),
    Proc(usize),
    Window(usize, usize),
    Service(usize, usize),
}

enum HeaderAction {
    Sort(Col, bool),
    Hide(Col),
    Toggle(Col),
    ResetColumns,
}

pub struct State {
    sort: (Col, bool),
    columns: Vec<Col>,
    expanded: HashSet<String>,
    pub selected: Option<Sel>,
    built_seq: u64,
    dirty: bool,
    last_search: String,
    last_group_by: bool,
    last_hide_system: bool,
    hidden_count: usize,
    sort_paused: bool,
    sort_stale: bool,
    force_resort: bool,
    context_col: Option<Col>,
    groups: Vec<Group>,
    rows: Vec<Row>,
}

impl Default for State {
    fn default() -> Self {
        Self::new(&[])
    }
}

fn kind_label(kind: ProcKind) -> &'static str {
    match kind {
        ProcKind::App => tr("Apps"),
        ProcKind::Background => tr("Background processes"),
        ProcKind::Windows => tr("Windows processes"),
    }
}

fn status_rank(s: ProcStatus) -> u8 {
    match s {
        ProcStatus::NotResponding => 2,
        ProcStatus::Suspended => 1,
        ProcStatus::Running => 0,
    }
}

fn shared_field(procs: &[Proc], indices: &[usize], f: impl Fn(&Proc) -> &str) -> String {
    let Some(&first_i) = indices.first() else {
        return String::new();
    };
    let first = f(&procs[first_i]);
    if first.is_empty() {
        return String::new();
    }
    if indices[1..].iter().all(|&i| f(&procs[i]) == first) {
        first.to_string()
    } else {
        String::new()
    }
}

fn sort_groups(groups: &mut [Group], sort: (Col, bool)) {
    let (col, desc) = sort;
    groups.sort_by(|a, b| {
        use std::cmp::Ordering;
        let ord = if col == Col::Pid {
            match (a.pid, b.pid) {
                (Some(x), Some(y)) => {
                    let o = x.cmp(&y);
                    if desc { o.reverse() } else { o }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        } else {
            let ord = match col {
                Col::Name => a.sort_name.cmp(&b.sort_name),
                Col::Pid => unreachable!(),
                Col::Status => status_rank(a.status).cmp(&status_rank(b.status)),
                Col::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(Ordering::Equal),
                Col::Memory => a.mem.cmp(&b.mem),
                Col::Disk => a.disk.partial_cmp(&b.disk).unwrap_or(Ordering::Equal),
                Col::Network => a
                    .net
                    .unwrap_or(0.0)
                    .partial_cmp(&b.net.unwrap_or(0.0))
                    .unwrap_or(Ordering::Equal),
                Col::Gpu => a.gpu.partial_cmp(&b.gpu).unwrap_or(Ordering::Equal),
                Col::GpuOn(i) => split_usage(&a.gpu_split, a.gpu_mask, i)
                    .partial_cmp(&split_usage(&b.gpu_split, b.gpu_mask, i))
                    .unwrap_or(Ordering::Equal),
                Col::GpuMem => a.gpu_mem.cmp(&b.gpu_mem),
                Col::GpuMemOn(i) => a
                    .gpu_mem_split
                    .get(i as usize)
                    .cmp(&b.gpu_mem_split.get(i as usize)),
                Col::GpuDevice => a.gpu_mask.cmp(&b.gpu_mask),
                Col::Threads => a.threads.cmp(&b.threads),
                Col::Handles => a.handles.cmp(&b.handles),
                Col::User => ci_cmp(&a.user, &b.user),
                Col::Publisher => ci_cmp(&a.publisher, &b.publisher),
                Col::CommandLine => ci_cmp(&a.cmdline, &b.cmdline),
            };
            if desc { ord.reverse() } else { ord }
        };
        ord.then_with(|| a.sort_name.cmp(&b.sort_name))
    });
}

fn status_text(status: ProcStatus, efficiency: bool) -> String {
    match status {
        ProcStatus::NotResponding => tr("Not responding").to_string(),
        ProcStatus::Suspended => tr("Suspended").to_string(),
        ProcStatus::Running if efficiency => tr("Efficiency mode").to_string(),
        ProcStatus::Running => String::new(),
    }
}

/// Utilisation of one GPU; `None` when the process is not running on it.
fn split_usage(split: &[f32], mask: u32, gpu: u8) -> Option<f32> {
    (mask & (1 << gpu) != 0).then(|| split.get(gpu as usize).copied().unwrap_or(0.0))
}

/// Memory on one GPU; blank when the process has none there.
fn split_mem_text(split: &[u64], gpu: u8) -> String {
    match split.get(gpu as usize) {
        Some(&bytes) if bytes > 0 => fmt_mem(bytes),
        _ => String::new(),
    }
}

fn group_cell_text(g: &Group, col: Col, has_gpu: bool) -> String {
    match col {
        Col::Name => {
            if g.procs.len() > 1 {
                format!("{} ({})", g.name, g.procs.len())
            } else {
                g.name.clone()
            }
        }
        Col::Pid => g.pid.map(|id| id.to_string()).unwrap_or_default(),
        Col::Status => status_text(g.status, g.efficiency),
        Col::Cpu => fmt_pct(g.cpu),
        Col::Memory => fmt_mem(g.mem),
        Col::Disk => fmt_rate(g.disk),
        Col::Network => g.net.map(|n| fmt_bits(n * 8.0)).unwrap_or_default(),
        Col::Gpu => {
            if has_gpu {
                fmt_pct(g.gpu)
            } else {
                String::new()
            }
        }
        Col::GpuOn(i) => split_usage(&g.gpu_split, g.gpu_mask, i)
            .map(fmt_pct)
            .unwrap_or_default(),
        Col::GpuMem => {
            if has_gpu || g.gpu_mem > 0 {
                fmt_mem(g.gpu_mem)
            } else {
                String::new()
            }
        }
        Col::GpuMemOn(i) => split_mem_text(&g.gpu_mem_split, i),
        Col::GpuDevice => g.gpu_device.clone(),
        Col::Threads => g.threads.to_string(),
        Col::Handles => g.handles.to_string(),
        Col::User => g.user.clone(),
        Col::Publisher => g.publisher.clone(),
        Col::CommandLine => g.cmdline.clone(),
    }
}

fn proc_cell_text(p: &Proc, col: Col, has_gpu: bool) -> String {
    match col {
        Col::Name => match p.windows.first() {
            Some(w) => w.title.to_string(),
            None => p.name.to_string(),
        },
        Col::Pid => p.pid.to_string(),
        Col::Status => status_text(p.status, p.efficiency),
        Col::Cpu => fmt_pct(p.cpu),
        Col::Memory => fmt_mem(p.mem),
        Col::Disk => fmt_rate(p.disk_bps()),
        Col::Network => p.net_bps().map(|n| fmt_bits(n * 8.0)).unwrap_or_default(),
        Col::Gpu => {
            if has_gpu {
                fmt_pct(p.gpu)
            } else {
                String::new()
            }
        }
        Col::GpuOn(i) => split_usage(&p.gpu_split, p.gpu_mask, i)
            .map(fmt_pct)
            .unwrap_or_default(),
        Col::GpuMem => {
            if has_gpu || p.gpu_mem > 0 {
                fmt_mem(p.gpu_mem)
            } else {
                String::new()
            }
        }
        Col::GpuMemOn(i) => split_mem_text(&p.gpu_mem_split, i),
        Col::GpuDevice => p.gpu_device.to_string(),
        Col::Threads => p.threads.to_string(),
        Col::Handles => p.handles.to_string(),
        Col::User => p.user.to_string(),
        Col::Publisher => p.company.to_string(),
        Col::CommandLine => p.cmdline.to_string(),
    }
}

fn format_row_details(columns: &[Col], mut cell: impl FnMut(Col) -> String) -> String {
    columns
        .iter()
        .filter_map(|&col| {
            let val = cell(col);
            if val.is_empty() {
                None
            } else {
                Some(format!("{}: {}", col.title(), val))
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

impl State {
    pub fn new(saved_columns: &[String]) -> Self {
        Self {
            sort: (Col::Name, false),
            columns: resolve_columns(saved_columns),
            expanded: HashSet::new(),
            selected: None,
            built_seq: 0,
            dirty: true,
            last_search: String::new(),
            last_group_by: true,
            last_hide_system: false,
            hidden_count: 0,
            sort_paused: false,
            sort_stale: false,
            force_resort: false,
            context_col: None,
            groups: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// True while sorting is temporarily frozen because the user hovers the table or opened a menu.
    pub fn is_sort_paused(&self) -> bool {
        self.sort_paused
    }

    /// Rebuild the view on the next frame (the language changed, for example).
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    fn set_column_visible(&mut self, col: Col, visible: bool) -> bool {
        if col == Col::Name {
            return false;
        }
        let currently = self.columns.contains(&col);
        if currently == visible {
            return false;
        }
        if visible {
            self.columns.push(col);
            self.columns.sort_by_key(|c| c.order());
        } else {
            self.columns.retain(|c| *c != col);
            if self.sort.0 == col {
                self.sort = (Col::Name, false);
                self.force_resort = true;
                self.dirty = true;
            }
        }
        true
    }

    fn toggle_column(&mut self, col: Col) -> bool {
        let visible = !self.columns.contains(&col);
        self.set_column_visible(col, visible)
    }

    fn reset_columns(&mut self) -> bool {
        if self.columns.as_slice() == Col::DEFAULT.as_slice() {
            return false;
        }
        self.columns = Col::DEFAULT.to_vec();
        if !self.columns.contains(&self.sort.0) {
            self.sort = (Col::Name, false);
            self.force_resort = true;
            self.dirty = true;
        }
        true
    }

    fn persist_columns(&self, env: &mut Env) {
        env.settings.process_columns = self.columns.iter().map(|c| c.id().to_string()).collect();
        env.settings.save();
    }

    fn set_sort_paused(&mut self, paused: bool) -> bool {
        let changed = self.sort_paused != paused;
        self.sort_paused = paused;
        if !paused && self.sort_stale {
            self.sort_stale = false;
            self.dirty = true;
            return true;
        }
        changed
    }

    fn rebuild(&mut self, env: &Env, freeze_order: bool) {
        let snap = env.snap;
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut groups: Vec<Group> = Vec::new();
        let mut hidden_count: usize = 0;

        for (i, p) in snap.procs.iter().enumerate() {
            if p.pid == 0 {
                continue; // the idle "process" only appears on the Details page
            }
            if env.settings.hide_system_processes && (p.kind == ProcKind::Windows || p.pid == 4) {
                hidden_count += 1;
                continue;
            }
            let is_service_host =
                !p.services.is_empty() && p.name.eq_ignore_ascii_case("svchost.exe");
            let key = match p.kind {
                _ if is_service_host => format!("s|{}", p.pid),
                ProcKind::App => {
                    format!(
                        "a|{}|{}",
                        p.session,
                        if p.exe.is_empty() { &p.name } else { &p.exe }.to_ascii_lowercase()
                    )
                }
                ProcKind::Background => format!("b|{}", p.display_name()),
                ProcKind::Windows => format!("w|{}", p.display_name()),
            };
            let gi = *index.entry(key.clone()).or_insert_with(|| {
                let name = if is_service_host {
                    let first = &p.services[0];
                    let display = snap
                        .services
                        .iter()
                        .find(|s| s.name == *first)
                        .map(|s| s.display.to_string())
                        .unwrap_or_else(|| first.to_string());
                    if p.services.len() == 1 {
                        trf("Service Host: {0}", &[&display])
                    } else {
                        trf(
                            "Service Host: {0} (+{1})",
                            &[&display, &(p.services.len() - 1)],
                        )
                    }
                } else {
                    p.display_name().to_string()
                };
                groups.push(Group {
                    key,
                    sort_name: name.to_lowercase(),
                    name,
                    kind: p.kind,
                    procs: Vec::new(),
                    icon: p.exe.clone(),
                    cpu: 0.0,
                    mem: 0,
                    disk: 0.0,
                    net: None,
                    gpu: 0.0,
                    gpu_split: Vec::new(),
                    gpu_mem: 0,
                    gpu_mem_split: Vec::new(),
                    gpu_mask: 0,
                    gpu_device: String::new(),
                    threads: 0,
                    handles: 0,
                    pid: None,
                    user: String::new(),
                    publisher: String::new(),
                    cmdline: String::new(),
                    status: ProcStatus::Running,
                    efficiency: false,
                    expandable: false,
                });
                groups.len() - 1
            });
            let g = &mut groups[gi];
            g.procs.push(i);
            g.cpu += p.cpu;
            g.mem = g.mem.saturating_add(p.mem);
            g.disk += p.disk_bps();
            if let Some(n) = p.net_bps() {
                g.net = Some(g.net.unwrap_or(0.0) + n);
            }
            g.gpu = g.gpu.max(p.gpu);
            if g.gpu_split.len() < p.gpu_split.len() {
                g.gpu_split.resize(p.gpu_split.len(), 0.0);
            }
            for (max, usage) in g.gpu_split.iter_mut().zip(&p.gpu_split) {
                *max = max.max(*usage);
            }
            g.gpu_mem = g.gpu_mem.saturating_add(p.gpu_mem);
            if g.gpu_mem_split.len() < p.gpu_mem_split.len() {
                g.gpu_mem_split.resize(p.gpu_mem_split.len(), 0);
            }
            for (sum, mem) in g.gpu_mem_split.iter_mut().zip(&p.gpu_mem_split) {
                *sum = sum.saturating_add(*mem);
            }
            g.gpu_mask |= p.gpu_mask;
            g.threads = g.threads.saturating_add(p.threads as u64);
            g.handles = g.handles.saturating_add(p.handles as u64);
            if status_rank(p.status) > status_rank(g.status) {
                g.status = p.status;
            }
            g.efficiency |= p.efficiency;
            // An app is named and iconed after the process that owns its window.
            if p.kind == ProcKind::App && !p.windows.is_empty() && g.procs.len() > 1 {
                g.icon = p.exe.clone();
            }
        }

        for g in &mut groups {
            let first = &snap.procs[g.procs[0]];
            g.expandable = g.procs.len() > 1
                || (g.kind == ProcKind::App && !first.windows.is_empty())
                || (g.key.starts_with("s|") && !first.services.is_empty());
            g.pid = if g.procs.len() == 1 {
                Some(first.pid)
            } else {
                None
            };
            g.gpu_device = gpu_device_label(g.gpu_mask, &snap.perf.gpus);
            g.user = shared_field(&snap.procs, &g.procs, |p| &p.user);
            g.publisher = shared_field(&snap.procs, &g.procs, |p| &p.company);
            g.cmdline = shared_field(&snap.procs, &g.procs, |p| &p.cmdline);
        }

        // Filter
        let needle = env.search;
        if !needle.is_empty() {
            groups.retain(|g| {
                matches(&g.name, needle)
                    || g.procs.iter().any(|&i| {
                        let p = &snap.procs[i];
                        matches(&p.name, needle)
                            || matches(&p.company, needle)
                            || p.pid.to_string().contains(needle)
                            || p.services.iter().any(|s| matches(s, needle))
                    })
            });
        }

        // Sort (or preserve previous group order when sort is held on hover/menu)
        if freeze_order && !self.groups.is_empty() {
            let prev_pos: HashMap<&str, usize> = self
                .groups
                .iter()
                .enumerate()
                .map(|(idx, g)| (g.key.as_str(), idx))
                .collect();
            let mut existing: Vec<(usize, Group)> = Vec::with_capacity(groups.len());
            let mut added: Vec<Group> = Vec::new();
            for g in groups {
                if let Some(&pos) = prev_pos.get(g.key.as_str()) {
                    existing.push((pos, g));
                } else {
                    added.push(g);
                }
            }
            existing.sort_by_key(|(pos, _)| *pos);
            sort_groups(&mut added, self.sort);
            groups = existing.into_iter().map(|(_, g)| g).collect();
            groups.extend(added);
            self.sort_stale = true;
        } else {
            sort_groups(&mut groups, self.sort);
            self.sort_stale = false;
        }

        // Flatten into rows
        let mut rows: Vec<Row> = Vec::with_capacity(groups.len() + 8);
        let push_group = |rows: &mut Vec<Row>, gi: usize, g: &Group| {
            rows.push(Row::Group(gi));
            if g.expandable && self.expanded.contains(&g.key) {
                if g.procs.len() > 1 {
                    for &pi in &g.procs {
                        rows.push(Row::Proc(pi));
                    }
                } else {
                    let pi = g.procs[0];
                    let p = &snap.procs[pi];
                    if g.key.starts_with("s|") {
                        for si in 0..p.services.len() {
                            rows.push(Row::Service(pi, si));
                        }
                    } else {
                        for wi in 0..p.windows.len() {
                            rows.push(Row::Window(pi, wi));
                        }
                    }
                }
            }
        };
        if env.settings.group_by_type {
            for kind in [ProcKind::App, ProcKind::Background, ProcKind::Windows] {
                let count = groups.iter().filter(|g| g.kind == kind).count();
                if count == 0 {
                    continue;
                }
                rows.push(Row::Section(kind, count));
                for (gi, g) in groups.iter().enumerate().filter(|(_, g)| g.kind == kind) {
                    push_group(&mut rows, gi, g);
                }
            }
        } else {
            for (gi, g) in groups.iter().enumerate() {
                push_group(&mut rows, gi, g);
            }
        }

        self.groups = groups;
        self.rows = rows;
        self.hidden_count = hidden_count;
        self.built_seq = snap.seq;
        self.dirty = false;
        self.force_resort = false;
    }

    fn ensure_built(&mut self, env: &Env) {
        if !env.settings.hold_sort_on_hover {
            self.sort_paused = false;
            if self.sort_stale {
                self.sort_stale = false;
                self.dirty = true;
            }
        }
        let search_changed = self.last_search != env.search;
        let group_by_changed = self.last_group_by != env.settings.group_by_type;
        let hide_sys_changed = self.last_hide_system != env.settings.hide_system_processes;
        if self.dirty
            || self.built_seq != env.snap.seq
            || search_changed
            || group_by_changed
            || hide_sys_changed
        {
            let freeze_order = env.settings.hold_sort_on_hover
                && self.sort_paused
                && !self.force_resort
                && !search_changed
                && !group_by_changed
                && !hide_sys_changed;
            self.last_search = env.search.to_string();
            self.last_group_by = env.settings.group_by_type;
            self.last_hide_system = env.settings.hide_system_processes;
            self.rebuild(env, freeze_order);
        }
    }

    /// Processes covered by the current selection (for the End task / Efficiency mode buttons).
    pub fn selected_pids(&mut self, env: &Env) -> Vec<(u32, String)> {
        self.ensure_built(env);
        match &self.selected {
            Some(Sel::Group(key)) => self
                .groups
                .iter()
                .find(|g| &g.key == key)
                .map(|g| {
                    g.procs
                        .iter()
                        .map(|&i| (env.snap.procs[i].pid, env.snap.procs[i].name.to_string()))
                        .collect()
                })
                .unwrap_or_default(),
            Some(Sel::Proc(k)) => env
                .snap
                .procs
                .iter()
                .find(|p| p.key() == *k)
                .map(|p| vec![(p.pid, p.name.to_string())])
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    pub fn selected_copy_name(&mut self, env: &Env) -> Option<String> {
        self.ensure_built(env);
        match &self.selected {
            Some(Sel::Group(key)) => self
                .groups
                .iter()
                .find(|g| &g.key == key)
                .map(|g| g.name.clone()),
            Some(Sel::Proc(k)) => env
                .snap
                .procs
                .iter()
                .find(|p| p.key() == *k)
                .map(|p| p.name.to_string()),
            None => None,
        }
    }

    pub fn selected_copy_details(&mut self, env: &Env) -> Option<String> {
        self.ensure_built(env);
        let has_gpu = env.snap.perf.gpus.iter().any(|g| g.has_counters);
        match &self.selected {
            Some(Sel::Group(key)) => self
                .groups
                .iter()
                .find(|g| &g.key == key)
                .map(|g| format_row_details(&self.columns, |c| group_cell_text(g, c, has_gpu))),
            Some(Sel::Proc(k)) => env
                .snap
                .procs
                .iter()
                .find(|p| p.key() == *k)
                .map(|p| format_row_details(&self.columns, |c| proc_cell_text(p, c, has_gpu))),
            None => None,
        }
    }

    fn export_csv(&mut self, env: &Env) -> String {
        self.ensure_built(env);
        let has_gpu = env.snap.perf.gpus.iter().any(|g| g.has_counters);
        let labels: Vec<Cow<str>> = self.columns.iter().map(|c| c.title()).collect();
        let headers: Vec<&str> = labels.iter().map(|l| &**l).collect();
        let mut out_rows: Vec<Vec<String>> = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            match row {
                Row::Group(gi) => {
                    let g = &self.groups[*gi];
                    out_rows.push(
                        self.columns
                            .iter()
                            .map(|&c| group_cell_text(g, c, has_gpu))
                            .collect(),
                    );
                }
                Row::Proc(pi) => {
                    let p = &env.snap.procs[*pi];
                    out_rows.push(
                        self.columns
                            .iter()
                            .map(|&c| proc_cell_text(p, c, has_gpu))
                            .collect(),
                    );
                }
                Row::Section(_, _) | Row::Window(_, _) | Row::Service(_, _) => {}
            }
        }
        build_csv(&headers, &out_rows)
    }

    fn selection_is_efficient(&self, env: &Env) -> bool {
        match &self.selected {
            Some(Sel::Group(key)) => self
                .groups
                .iter()
                .find(|g| &g.key == key)
                .map(|g| g.efficiency)
                .unwrap_or(false),
            Some(Sel::Proc(k)) => env
                .snap
                .procs
                .iter()
                .find(|p| p.key() == *k)
                .map(|p| p.efficiency)
                .unwrap_or(false),
            None => false,
        }
    }

    fn selection_kind(&self, env: &Env) -> Option<ProcKind> {
        match &self.selected {
            Some(Sel::Group(key)) => self.groups.iter().find(|g| &g.key == key).map(|g| g.kind),
            Some(Sel::Proc(k)) => env
                .snap
                .procs
                .iter()
                .find(|p| p.key() == *k)
                .map(|p| p.kind),
            None => None,
        }
    }

    pub fn toolbar(&mut self, ui: &mut Ui, env: &mut Env) {
        self.ensure_built(env);
        let pids = self.selected_pids(env);
        let has_sel = !pids.is_empty();
        // Right-to-left layout: the last command comes first.
        ui.menu_button(tr("View"), |ui| {
            if ui
                .checkbox(&mut env.settings.group_by_type, tr("Group by type"))
                .changed()
            {
                self.dirty = true;
                env.settings.save();
            }
            if ui
                .checkbox(
                    &mut env.settings.hide_system_processes,
                    tr("Hide system processes"),
                )
                .changed()
            {
                self.dirty = true;
                env.settings.save();
            }
            ui.separator();
            let gpu_count = env.snap.perf.gpus.len();
            ui.menu_button(tr("Columns"), |ui| {
                let mut changed = false;
                for c in Col::DEFAULT {
                    let mut on = self.columns.contains(&c);
                    if ui
                        .add_enabled(c != Col::Name, egui::Checkbox::new(&mut on, &*c.title()))
                        .changed()
                    {
                        changed |= self.set_column_visible(c, on);
                    }
                }
                ui.separator();
                for c in Col::optional(gpu_count) {
                    let mut on = self.columns.contains(&c);
                    if ui.checkbox(&mut on, &*c.title()).changed() {
                        changed |= self.set_column_visible(c, on);
                    }
                }
                ui.separator();
                if ui.button(tr("Reset default columns")).clicked() {
                    changed |= self.reset_columns();
                    ui.close();
                }
                if changed {
                    self.persist_columns(env);
                }
            });
            ui.separator();
            if ui.button(tr("Expand all")).clicked() {
                self.expanded = self
                    .groups
                    .iter()
                    .filter(|g| g.expandable)
                    .map(|g| g.key.clone())
                    .collect();
                self.dirty = true;
                ui.close();
            }
            if ui.button(tr("Collapse all")).clicked() {
                self.expanded.clear();
                self.dirty = true;
                ui.close();
            }
            ui.separator();
            if ui.button(tr("Export CSV\u{2026}")).clicked() {
                let content = self.export_csv(env);
                env.actions.push(Action::ExportCsv {
                    default_name: "rtm-processes.csv".into(),
                    content,
                });
                ui.close();
            }
        });
        let efficient = self.selection_is_efficient(env);
        let can_throttle = has_sel && self.selection_kind(env) != Some(ProcKind::Windows);
        if ui
            .add_enabled(
                can_throttle,
                egui::Button::new(if efficient {
                    tr("Leave efficiency mode")
                } else {
                    tr("Efficiency mode")
                }),
            )
            .on_hover_text(tr(
                "Lower the priority and power use of the selected process",
            ))
            .clicked()
        {
            env.actions.push(Action::Efficiency {
                pids: pids.clone(),
                on: !efficient,
            });
        }
        if ui
            .add_enabled(has_sel, egui::Button::new(tr("End task")))
            .clicked()
        {
            env.actions.push(Action::EndProcesses {
                pids,
                tree: false,
                confirm: false,
            });
        }
        if ui.button(tr("Run new task")).clicked() {
            env.actions.push(Action::RunTaskDialog);
        }
    }

    pub fn end_selected(&mut self, env: &mut Env) {
        let pids = self.selected_pids(env);
        if !pids.is_empty() {
            env.actions.push(Action::EndProcesses {
                pids,
                tree: false,
                confirm: false,
            });
        }
    }

    pub fn end_selected_force(&mut self, env: &mut Env) {
        let pids = self.selected_pids(env);
        if !pids.is_empty() {
            env.actions.push(Action::EndTaskForce(pids));
        }
    }

    pub fn show(&mut self, ui: &mut Ui, env: &mut Env) {
        self.ensure_built(env);

        if self.rows.is_empty() && !env.search.is_empty() {
            if self.set_sort_paused(false) {
                ui.ctx().request_repaint();
            }
            super::nothing_matches(ui, env);
            return;
        }
        let pal = env.pal;
        let snap = env.snap;
        let perf = &snap.perf;
        let confirm_end = env.settings.confirm_end_process;
        let total_mem = perf.mem.total.max(1) as f32;
        let disk_total = perf.disk_total_pct().unwrap_or(0.0);
        let net_total: f64 = perf.nets.iter().map(|n| n.send_bps + n.recv_bps).sum();
        let gpu_total = perf.gpus.iter().map(|g| g.usage).fold(0.0f32, f32::max);
        let has_disk_perf = perf.disks.iter().any(|d| d.has_perf);
        let has_gpu = perf.gpus.iter().any(|g| g.has_counters);

        let gpu_count = perf.gpus.len();
        let columns = self.columns.clone();
        let hidden_count = self.hidden_count;
        let saved_context_col = self.context_col;
        let sort = self.sort;
        let sorted = |c: Col| if sort.0 == c { Some(sort.1) } else { None };
        let pointer_x = ui
            .ctx()
            .pointer_interact_pos()
            .or_else(|| ui.ctx().pointer_hover_pos())
            .map(|p| p.x);

        let mut clicked: Option<Sel> = None;
        let mut toggle: Option<String> = None;
        let mut sort_click: Option<Col> = None;
        let mut header_action: Option<HeaderAction> = None;
        let mut menu_open = false;
        let mut rect_hovered = false;
        let mut row_hovered = false;
        let mut new_context_col: Option<Col> = None;
        let mut context_col_updated = false;

        let groups = &self.groups;
        let rows = &self.rows;
        let expanded = &self.expanded;
        let selected = &self.selected;

        let scroll = egui::ScrollArea::horizontal()
            .id_salt("processes-x")
            .auto_shrink([false, false]);
        scroll.show(ui, |ui| {
            let mut body_rect = ui.available_rect_before_wrap();
            body_rect.min.y = (body_rect.min.y + HEADER_H).min(body_rect.max.y);
            rect_hovered = ui.rect_contains_pointer(body_rect);

            let mut table = TableBuilder::new(ui)
                .id_salt(("processes", &columns))
                .striped(false)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .min_scrolled_height(0.0);
            for &col in &columns {
                table = table.column(col.table_column());
            }

            table
                .header(HEADER_H, |mut h| {
                    for &col in &columns {
                        h.col(|ui| {
                            let top: Option<String> = match col {
                                Col::Name if hidden_count > 0 => {
                                    Some(trf("{0} hidden", &[&hidden_count]))
                                }
                                Col::Cpu => Some(format!("{:.0}%", perf.cpu.usage)),
                                Col::Memory => Some(format!("{:.0}%", perf.mem.used_pct())),
                                Col::Disk => Some(if has_disk_perf {
                                    format!("{disk_total:.0}%")
                                } else {
                                    "\u{2013}".to_string()
                                }),
                                Col::Network => Some(fmt_bits(net_total)),
                                Col::Gpu => Some(if has_gpu {
                                    format!("{gpu_total:.0}%")
                                } else {
                                    "\u{2013}".to_string()
                                }),
                                Col::GpuOn(i) => {
                                    Some(match perf.gpus.iter().find(|g| g.index == i as u32) {
                                        Some(g) if g.has_counters => format!("{:.0}%", g.usage),
                                        _ => "\u{2013}".to_string(),
                                    })
                                }
                                _ => None,
                            };
                            let mut resp = header_cell_resp(
                                ui,
                                &pal,
                                &col.title(),
                                top.as_deref(),
                                col.right_align(),
                                sorted(col),
                            );
                            if col == Col::Network && !snap.net_tracing {
                                resp = resp.on_hover_text(tr(
                                    "The total is always shown. Per-process network use needs administrator rights:\nuse \"Restart as administrator\" at the bottom of the window.",
                                ));
                            }
                            if resp.clicked() {
                                sort_click = Some(col);
                            }
                            resp.context_menu(|ui| {
                                menu_open = true;
                                if ui.button(tr("Sort ascending")).clicked() {
                                    header_action = Some(HeaderAction::Sort(col, false));
                                    ui.close();
                                }
                                if ui.button(tr("Sort descending")).clicked() {
                                    header_action = Some(HeaderAction::Sort(col, true));
                                    ui.close();
                                }
                                ui.separator();
                                let hide_label = trf("Hide \"{0}\"", &[&col.title()]);
                                if ui
                                    .add_enabled(col != Col::Name, egui::Button::new(hide_label))
                                    .clicked()
                                {
                                    header_action = Some(HeaderAction::Hide(col));
                                    ui.close();
                                }
                                ui.separator();
                                for c in Col::DEFAULT {
                                    let mut on = columns.contains(&c);
                                    if ui
                                        .add_enabled(
                                            c != Col::Name,
                                            egui::Checkbox::new(&mut on, &*c.title()),
                                        )
                                        .changed()
                                    {
                                        header_action = Some(HeaderAction::Toggle(c));
                                    }
                                }
                                ui.separator();
                                for c in Col::optional(gpu_count) {
                                    let mut on = columns.contains(&c);
                                    if ui.checkbox(&mut on, &*c.title()).changed() {
                                        header_action = Some(HeaderAction::Toggle(c));
                                    }
                                }
                                ui.separator();
                                if ui.button(tr("Reset default columns")).clicked() {
                                    header_action = Some(HeaderAction::ResetColumns);
                                    ui.close();
                                }
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(ROW_H, rows.len(), |mut row| {
                        match &rows[row.index()] {
                            Row::Section(kind, count) => {
                                for &col in &columns {
                                    row.col(|ui| {
                                        if col == Col::Name {
                                            ui.add_space(6.0);
                                            ui.label(
                                                strong(format!("{} ({count})", kind_label(*kind)), 13.5)
                                                    .color(pal.text),
                                            );
                                        }
                                    });
                                }
                            }
                            Row::Group(gi) => {
                                let g = &groups[*gi];
                                let open = expanded.contains(&g.key);
                                row.set_selected(
                                    matches!(selected, Some(Sel::Group(k)) if *k == g.key),
                                );
                                let mut pointer_col: Option<Col> = None;
                                for &col in &columns {
                                    row.col(|ui| {
                                        if let Some(px) = pointer_x {
                                            let rect = ui.max_rect();
                                            let pad = ui.spacing().item_spacing.x * 0.5;
                                            if px >= rect.left() - pad && px <= rect.right() + pad {
                                                pointer_col = Some(col);
                                            }
                                        }
                                        match col {
                                            Col::Name => {
                                                ui.add_space(6.0);
                                                if g.expandable {
                                                    if chevron(ui, open, &pal) {
                                                        toggle = Some(g.key.clone());
                                                    }
                                                } else {
                                                    ui.add_space(16.0 + ui.spacing().item_spacing.x);
                                                }
                                                env.icons.show(ui, &g.icon, &pal);
                                                let label = if g.procs.len() > 1 {
                                                    format!("{} ({})", g.name, g.procs.len())
                                                } else {
                                                    g.name.clone()
                                                };
                                                let r = cell_label(ui, &label, pal.text);
                                                if g.procs.len() == 1 {
                                                    r.on_hover_ui(|ui| {
                                                        proc_card(ui, &snap.procs[g.procs[0]], &pal)
                                                    });
                                                }
                                            }
                                            Col::Pid => {
                                                if let Some(pid) = g.pid {
                                                    right_text(ui, &pid.to_string(), pal.text);
                                                }
                                            }
                                            Col::Status => {
                                                status_cell(ui, g.status, g.efficiency, &pal)
                                            }
                                            Col::Cpu => heat_cell(
                                                ui,
                                                &fmt_pct(g.cpu),
                                                g.cpu / 40.0,
                                                Resource::Cpu,
                                                &pal,
                                            ),
                                            Col::Memory => heat_cell(
                                                ui,
                                                &fmt_mem(g.mem),
                                                g.mem as f32 / (total_mem * 0.12),
                                                Resource::Memory,
                                                &pal,
                                            ),
                                            Col::Disk => heat_cell(
                                                ui,
                                                &fmt_rate(g.disk),
                                                (g.disk / 20e6) as f32,
                                                Resource::Disk,
                                                &pal,
                                            ),
                                            Col::Network => {
                                                if let Some(n) = g.net {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_bits(n * 8.0),
                                                        (n * 8.0 / 20e6) as f32,
                                                        Resource::Network,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::Gpu => {
                                                if has_gpu {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_pct(g.gpu),
                                                        g.gpu / 40.0,
                                                        Resource::Gpu,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::GpuOn(i) => {
                                                if let Some(usage) = split_usage(&g.gpu_split, g.gpu_mask, i) {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_pct(usage),
                                                        usage / 40.0,
                                                        Resource::Gpu,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::GpuMem => {
                                                if has_gpu || g.gpu_mem > 0 {
                                                    right_text(ui, &fmt_mem(g.gpu_mem), pal.text);
                                                }
                                            }
                                            Col::GpuMemOn(i) => right_text(
                                                ui,
                                                &split_mem_text(&g.gpu_mem_split, i),
                                                pal.text,
                                            ),
                                            Col::GpuDevice => {
                                                cell_text(ui, &g.gpu_device, pal.text)
                                            }
                                            Col::Threads => {
                                                right_text(ui, &g.threads.to_string(), pal.text)
                                            }
                                            Col::Handles => {
                                                right_text(ui, &g.handles.to_string(), pal.text)
                                            }
                                            Col::User => cell_text(ui, &g.user, pal.text),
                                            Col::Publisher => cell_text(ui, &g.publisher, pal.text),
                                            Col::CommandLine => cell_text(ui, &g.cmdline, pal.text),
                                        }
                                    });
                                }

                                let resp = row.response();
                                if resp.hovered() {
                                    row_hovered = true;
                                }
                                if resp.clicked() || resp.secondary_clicked() {
                                    clicked = Some(Sel::Group(g.key.clone()));
                                }
                                if resp.secondary_clicked() {
                                    new_context_col = pointer_col;
                                    context_col_updated = true;
                                }
                                if resp.double_clicked() && g.expandable {
                                    toggle = Some(g.key.clone());
                                }
                                let first = &snap.procs[g.procs[0]];
                                let pids: Vec<(u32, String)> = g
                                    .procs
                                    .iter()
                                    .map(|&i| (snap.procs[i].pid, snap.procs[i].name.to_string()))
                                    .collect();
                                resp.context_menu(|ui| {
                                    menu_open = true;
                                    let active_col = if resp.secondary_clicked() {
                                        pointer_col
                                    } else {
                                        saved_context_col
                                    };
                                    if g.expandable
                                        && ui
                                            .button(if open { tr("Collapse") } else { tr("Expand") })
                                            .clicked()
                                    {
                                        toggle = Some(g.key.clone());
                                        ui.close();
                                    }
                                    let window = g
                                        .procs
                                        .iter()
                                        .find_map(|&i| snap.procs[i].windows.first());
                                    if let Some(w) = window
                                        && ui.button(tr("Switch to")).clicked()
                                    {
                                        env.actions.push(Action::SwitchTo(w.hwnd));
                                        ui.close();
                                    }
                                    let is_explorer = g.procs.iter().any(|&i| {
                                        snap.procs[i].name.eq_ignore_ascii_case("explorer.exe")
                                    });
                                    let copy = CopyData {
                                        clicked: active_col
                                            .map(|c| (c, group_cell_text(g, c, has_gpu))),
                                        name: &g.name,
                                        pid: g.pid,
                                        exe: if !g.icon.is_empty() {
                                            &g.icon
                                        } else {
                                            &first.exe
                                        },
                                        cmdline: &g.cmdline,
                                        details: format_row_details(&columns, |c| {
                                            group_cell_text(g, c, has_gpu)
                                        }),
                                    };
                                    proc_menu_body(
                                        ui,
                                        first,
                                        &pids,
                                        g.kind,
                                        g.efficiency,
                                        g.procs.len() == 1,
                                        is_explorer,
                                        confirm_end,
                                        copy,
                                        env.actions,
                                    );
                                });
                            }
                            Row::Proc(pi) => {
                                let p = &snap.procs[*pi];
                                row.set_selected(
                                    matches!(selected, Some(Sel::Proc(k)) if *k == p.key()),
                                );
                                let mut pointer_col: Option<Col> = None;
                                for &col in &columns {
                                    row.col(|ui| {
                                        if let Some(px) = pointer_x {
                                            let rect = ui.max_rect();
                                            let pad = ui.spacing().item_spacing.x * 0.5;
                                            if px >= rect.left() - pad && px <= rect.right() + pad {
                                                pointer_col = Some(col);
                                            }
                                        }
                                        match col {
                                            Col::Name => {
                                                ui.add_space(
                                                    6.0 + 24.0 + 16.0 + ui.spacing().item_spacing.x,
                                                );
                                                env.icons.show(ui, &p.exe, &pal);
                                                let label = match p.windows.first() {
                                                    Some(w) => w.title.to_string(),
                                                    None => p.name.to_string(),
                                                };
                                                cell_label(ui, &label, pal.text)
                                                    .on_hover_ui(|ui| proc_card(ui, p, &pal));
                                            }
                                            Col::Pid => {
                                                right_text(ui, &p.pid.to_string(), pal.text)
                                            }
                                            Col::Status => {
                                                status_cell(ui, p.status, p.efficiency, &pal)
                                            }
                                            Col::Cpu => heat_cell(
                                                ui,
                                                &fmt_pct(p.cpu),
                                                p.cpu / 40.0,
                                                Resource::Cpu,
                                                &pal,
                                            ),
                                            Col::Memory => heat_cell(
                                                ui,
                                                &fmt_mem(p.mem),
                                                p.mem as f32 / (total_mem * 0.12),
                                                Resource::Memory,
                                                &pal,
                                            ),
                                            Col::Disk => heat_cell(
                                                ui,
                                                &fmt_rate(p.disk_bps()),
                                                (p.disk_bps() / 20e6) as f32,
                                                Resource::Disk,
                                                &pal,
                                            ),
                                            Col::Network => {
                                                if let Some(n) = p.net_bps() {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_bits(n * 8.0),
                                                        (n * 8.0 / 20e6) as f32,
                                                        Resource::Network,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::Gpu => {
                                                if has_gpu {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_pct(p.gpu),
                                                        p.gpu / 40.0,
                                                        Resource::Gpu,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::GpuOn(i) => {
                                                if let Some(usage) = split_usage(&p.gpu_split, p.gpu_mask, i) {
                                                    heat_cell(
                                                        ui,
                                                        &fmt_pct(usage),
                                                        usage / 40.0,
                                                        Resource::Gpu,
                                                        &pal,
                                                    );
                                                }
                                            }
                                            Col::GpuMem => {
                                                if has_gpu || p.gpu_mem > 0 {
                                                    right_text(ui, &fmt_mem(p.gpu_mem), pal.text);
                                                }
                                            }
                                            Col::GpuMemOn(i) => right_text(
                                                ui,
                                                &split_mem_text(&p.gpu_mem_split, i),
                                                pal.text,
                                            ),
                                            Col::GpuDevice => {
                                                cell_text(ui, &p.gpu_device, pal.text)
                                            }
                                            Col::Threads => {
                                                right_text(ui, &p.threads.to_string(), pal.text)
                                            }
                                            Col::Handles => {
                                                right_text(ui, &p.handles.to_string(), pal.text)
                                            }
                                            Col::User => cell_text(ui, &p.user, pal.text),
                                            Col::Publisher => cell_text(ui, &p.company, pal.text),
                                            Col::CommandLine => cell_text(ui, &p.cmdline, pal.text),
                                        }
                                    });
                                }
                                let resp = row.response();
                                if resp.hovered() {
                                    row_hovered = true;
                                }
                                if resp.clicked() || resp.secondary_clicked() {
                                    clicked = Some(Sel::Proc(p.key()));
                                }
                                if resp.secondary_clicked() {
                                    new_context_col = pointer_col;
                                    context_col_updated = true;
                                }
                                resp.context_menu(|ui| {
                                    menu_open = true;
                                    let active_col = if resp.secondary_clicked() {
                                        pointer_col
                                    } else {
                                        saved_context_col
                                    };
                                    if let Some(w) = p.windows.first()
                                        && ui.button(tr("Switch to")).clicked()
                                    {
                                        env.actions.push(Action::SwitchTo(w.hwnd));
                                        ui.close();
                                    }
                                    let pids = vec![(p.pid, p.name.to_string())];
                                    let is_explorer = p.name.eq_ignore_ascii_case("explorer.exe");
                                    let copy = CopyData {
                                        clicked: active_col
                                            .map(|c| (c, proc_cell_text(p, c, has_gpu))),
                                        name: &p.name,
                                        pid: Some(p.pid),
                                        exe: &p.exe,
                                        cmdline: &p.cmdline,
                                        details: format_row_details(&columns, |c| {
                                            proc_cell_text(p, c, has_gpu)
                                        }),
                                    };
                                    proc_menu_body(
                                        ui,
                                        p,
                                        &pids,
                                        p.kind,
                                        p.efficiency,
                                        true,
                                        is_explorer,
                                        confirm_end,
                                        copy,
                                        env.actions,
                                    );
                                });
                            }
                            Row::Window(pi, wi) => {
                                let p = &snap.procs[*pi];
                                let w = &p.windows[*wi];
                                for &col in &columns {
                                    row.col(|ui| match col {
                                        Col::Name => {
                                            ui.add_space(
                                                6.0 + 24.0 + 16.0 + ui.spacing().item_spacing.x,
                                            );
                                            env.icons.show(ui, &p.exe, &pal);
                                            cell_text(ui, &w.title, pal.text);
                                        }
                                        Col::Status if w.hung => {
                                            cell_text(ui, tr("Not responding"), pal.critical);
                                        }
                                        _ => {}
                                    });
                                }
                                let resp = row.response();
                                if resp.hovered() {
                                    row_hovered = true;
                                }
                                if resp.double_clicked() {
                                    env.actions.push(Action::SwitchTo(w.hwnd));
                                }
                                resp.context_menu(|ui| {
                                    menu_open = true;
                                    if ui.button(tr("Switch to")).clicked() {
                                        env.actions.push(Action::SwitchTo(w.hwnd));
                                        ui.close();
                                    }
                                });
                            }
                            Row::Service(pi, si) => {
                                let p = &snap.procs[*pi];
                                let name = &p.services[*si];
                                let display = snap
                                    .services
                                    .iter()
                                    .find(|s| s.name == *name)
                                    .map(|s| s.display.clone());
                                for &col in &columns {
                                    row.col(|ui| match col {
                                        Col::Name => {
                                            ui.add_space(
                                                6.0 + 24.0
                                                    + 16.0
                                                    + 16.0
                                                    + 2.0 * ui.spacing().item_spacing.x,
                                            );
                                            cell_text(
                                                ui,
                                                display.as_deref().unwrap_or(name),
                                                pal.text,
                                            );
                                        }
                                        Col::Status => cell_text(ui, name, pal.text_dim),
                                        _ => {}
                                    });
                                }
                                let resp = row.response();
                                if resp.hovered() {
                                    row_hovered = true;
                                }
                                resp.context_menu(|ui| {
                                    menu_open = true;
                                    if ui.button(tr("Stop")).clicked() {
                                        env.actions.push(Action::ServiceStop(name.to_string()));
                                        ui.close();
                                    }
                                    if ui.button(tr("Restart")).clicked() {
                                        env.actions.push(Action::ServiceRestart(name.to_string()));
                                        ui.close();
                                    }
                                    if ui.button(tr("Open Services")).clicked() {
                                        env.actions.push(Action::GoToServices(p.pid));
                                        ui.close();
                                    }
                                });
                            }
                        }
                    });
                });
        });

        let mut needs_repaint = false;
        if context_col_updated {
            self.context_col = new_context_col;
        }
        if let Some(col) = sort_click {
            toggle_sort(&mut self.sort, col, col.default_desc());
            self.force_resort = true;
            self.dirty = true;
            needs_repaint = true;
        }
        if let Some(act) = header_action {
            match act {
                HeaderAction::Sort(col, desc) => {
                    self.sort = (col, desc);
                    self.force_resort = true;
                    self.dirty = true;
                }
                HeaderAction::Hide(col) => {
                    if self.set_column_visible(col, false) {
                        self.persist_columns(env);
                    }
                }
                HeaderAction::Toggle(col) => {
                    if self.toggle_column(col) {
                        self.persist_columns(env);
                    }
                }
                HeaderAction::ResetColumns => {
                    if self.reset_columns() {
                        self.persist_columns(env);
                    }
                }
            }
            needs_repaint = true;
        }
        if let Some(key) = toggle {
            if !self.expanded.remove(&key) {
                self.expanded.insert(key);
            }
            self.dirty = true;
            needs_repaint = true;
        }
        if let Some(sel) = clicked {
            self.selected = Some(sel);
        }
        let body_hovered = rect_hovered || row_hovered;
        let paused_now = env.settings.hold_sort_on_hover && (body_hovered || menu_open);
        if self.set_sort_paused(paused_now) || needs_repaint {
            ui.ctx().request_repaint();
        }
    }
}

fn status_cell(ui: &mut Ui, status: ProcStatus, efficiency: bool, pal: &super::theme::Palette) {
    match status {
        ProcStatus::NotResponding => cell_text(ui, tr("Not responding"), pal.critical),
        ProcStatus::Suspended => cell_text(ui, tr("Suspended"), pal.text_dim),
        ProcStatus::Running => {
            if efficiency {
                let (r, resp) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                leaf_icon(ui.painter(), r.center(), pal.good);
                resp.on_hover_text(tr("Efficiency mode"));
                cell_text(ui, tr("Efficiency mode"), pal.text_dim);
            }
        }
    }
}

struct CopyData<'a> {
    clicked: Option<(Col, String)>,
    name: &'a str,
    pid: Option<u32>,
    exe: &'a str,
    cmdline: &'a str,
    details: String,
}

/// Menu entries shared by group and process rows.
#[allow(clippy::too_many_arguments)]
fn proc_menu_body(
    ui: &mut Ui,
    p: &Proc,
    pids: &[(u32, String)],
    kind: ProcKind,
    efficiency: bool,
    single: bool,
    is_explorer: bool,
    confirm_end: bool,
    copy: CopyData<'_>,
    actions: &mut Vec<Action>,
) {
    let system = p.pid <= 4;
    if ui.button(tr("End task")).clicked() {
        actions.push(Action::EndProcesses {
            pids: pids.to_vec(),
            tree: false,
            confirm: false,
        });
        ui.close();
    }
    if is_explorer && ui.button(tr("Restart Explorer")).clicked() {
        actions.push(Action::RestartExplorer);
        ui.close();
    }
    if single
        && ui
            .add_enabled(!system, egui::Button::new(tr("End process tree")))
            .clicked()
    {
        actions.push(Action::EndProcesses {
            pids: vec![(p.pid, p.name.to_string())],
            tree: true,
            confirm: confirm_end,
        });
        ui.close();
    }
    if kind != ProcKind::Windows {
        let label = if efficiency {
            tr("Leave efficiency mode")
        } else {
            tr("Efficiency mode")
        };
        if ui.button(label).clicked() {
            actions.push(Action::Efficiency {
                pids: pids.to_vec(),
                on: !efficiency,
            });
            ui.close();
        }
    }
    if single {
        ui.separator();
        ui.add_enabled_ui(!system, |ui| {
            ui.menu_button(tr("Set priority"), |ui| {
                for pr in Priority::ALL {
                    if ui.radio(p.priority == pr, tr(pr.label())).clicked() {
                        actions.push(Action::SetPriority(p.pid, pr));
                        ui.close();
                    }
                }
            });
        });
        if ui
            .add_enabled(!system, egui::Button::new(tr("Set affinity\u{2026}")))
            .clicked()
        {
            actions.push(Action::AffinityDialog(p.pid, p.name.to_string()));
            ui.close();
        }
        if p.status == ProcStatus::Suspended {
            if ui.button(tr("Resume")).clicked() {
                actions.push(Action::Resume(p.pid));
                ui.close();
            }
        } else if ui
            .add_enabled(!system, egui::Button::new(tr("Suspend")))
            .clicked()
        {
            actions.push(Action::Suspend(p.pid));
            ui.close();
        }
    }
    ui.separator();
    if single
        && ui
            .add_enabled(!system, egui::Button::new(tr("Create memory dump file")))
            .clicked()
    {
        actions.push(Action::Dump(p.pid, p.name.to_string()));
        ui.close();
    }
    if ui.button(tr("Go to details")).clicked() {
        actions.push(Action::GoToDetails(p.key()));
        ui.close();
    }
    if !p.services.is_empty() && ui.button(tr("Go to service(s)")).clicked() {
        actions.push(Action::GoToServices(p.pid));
        ui.close();
    }
    if ui
        .add_enabled(
            !p.exe.is_empty(),
            egui::Button::new(tr("Open file location")),
        )
        .clicked()
    {
        actions.push(Action::OpenLocation(p.exe.to_string()));
        ui.close();
    }
    if ui.button(tr("Search online")).clicked() {
        actions.push(Action::SearchOnline(format!(
            "{} {}",
            p.name, p.description
        )));
        ui.close();
    }
    if ui
        .add_enabled(!p.exe.is_empty(), egui::Button::new(tr("Properties")))
        .clicked()
    {
        actions.push(Action::Properties(p.exe.to_string()));
        ui.close();
    }
    ui.separator();
    ui.menu_button(tr("Copy"), |ui| {
        if let Some((col, text)) = &copy.clicked
            && !text.is_empty()
        {
            let label = trf("Copy \"{0}\"", &[&col.title()]);
            if ui.button(label).clicked() {
                actions.push(Action::Copy(text.clone()));
                ui.close();
            }
            ui.separator();
        }
        if ui.button(tr("Name")).clicked() {
            actions.push(Action::Copy(copy.name.to_string()));
            ui.close();
        }
        if let Some(pid) = copy.pid
            && ui.button(tr("PID")).clicked()
        {
            actions.push(Action::Copy(pid.to_string()));
            ui.close();
        }
        if ui
            .add_enabled(!copy.exe.is_empty(), egui::Button::new(tr("Image path")))
            .clicked()
        {
            actions.push(Action::Copy(copy.exe.to_string()));
            ui.close();
        }
        if ui
            .add_enabled(
                !copy.cmdline.is_empty(),
                egui::Button::new(tr("Command line")),
            )
            .clicked()
        {
            actions.push(Action::Copy(copy.cmdline.to_string()));
            ui.close();
        }
        if ui
            .add_enabled(
                !copy.details.is_empty(),
                egui::Button::new(tr("Row details")),
            )
            .clicked()
        {
            actions.push(Action::Copy(copy.details.clone()));
            ui.close();
        }
    });
}

/// What a program is and where it lives - shown when the pointer rests on its name.
pub fn proc_card(ui: &mut Ui, p: &Proc, pal: &super::theme::Palette) {
    ui.set_max_width(460.0);
    ui.label(strong(p.display_name(), 14.0).color(pal.text));
    let mut line = |label: &str, value: &str| {
        if value.is_empty() {
            return;
        }
        ui.horizontal_top(|ui| {
            ui.add_sized(
                [74.0, 16.0],
                egui::Label::new(egui::RichText::new(label).color(pal.text_dim).size(12.5))
                    .halign(egui::Align::LEFT),
            );
            ui.add(egui::Label::new(egui::RichText::new(value).size(12.5)).wrap());
        });
    };
    line(tr("Program"), &format!("{} (PID {})", p.name, p.pid));
    line(tr("Publisher"), &p.company);
    line(tr("Location"), &p.exe);
    line(tr("Run by"), &p.user);
    line(tr("Started"), &fmt_time(p.start_unix));
    let cmd: String = if p.cmdline.chars().count() > 260 {
        format!(
            "{}\u{2026}",
            p.cmdline.chars().take(260).collect::<String>()
        )
    } else {
        p.cmdline.to_string()
    };
    line(tr("Command"), &cmd);
    if !p.resolved {
        ui.label(
            egui::RichText::new(tr("Details are still being read\u{2026}"))
                .color(pal.text_dim)
                .size(12.5),
        );
    } else if p.exe.is_empty() && p.pid > 4 {
        ui.label(
            egui::RichText::new(tr(
                "Windows only shares this program's details with administrators.",
            ))
            .color(pal.text_dim)
            .size(12.5),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Snapshot;
    use crate::settings::Settings;
    use crate::ui::icons::IconCache;
    use crate::ui::theme::Palette;

    fn make_proc(pid: u32, name: &str) -> Proc {
        Proc {
            pid,
            name: Arc::from(name),
            kind: ProcKind::Background,
            ..Default::default()
        }
    }

    fn make_env<'a>(
        snap: &'a Snapshot,
        icons: &'a mut IconCache,
        settings: &'a mut Settings,
        actions: &'a mut Vec<Action>,
    ) -> Env<'a> {
        Env {
            snap,
            pal: Palette::dark(),
            icons,
            settings,
            actions,
            search: "",
            elevated: false,
        }
    }

    #[test]
    fn selected_pids_rebuilds_when_snapshot_shrinks() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings::default();
        let mut actions = Vec::new();
        let mut state = State::default();

        let snap1 = Snapshot {
            seq: 1,
            procs: vec![
                make_proc(10, "alpha.exe"),
                make_proc(20, "beta.exe"),
                make_proc(30, "gamma.exe"),
            ],
            ..Default::default()
        };
        {
            let env1 = make_env(&snap1, &mut icons, &mut settings, &mut actions);
            state.rebuild(&env1, false);
        }
        state.selected = Some(Sel::Group("b|gamma.exe".into()));

        // Process count shrank so cached index 2 is now out of bounds (len == 2).
        let snap2 = Snapshot {
            seq: 2,
            procs: vec![make_proc(10, "alpha.exe"), make_proc(30, "gamma.exe")],
            ..Default::default()
        };
        {
            let env2 = make_env(&snap2, &mut icons, &mut settings, &mut actions);
            assert_eq!(state.selected_pids(&env2), vec![(30, "gamma.exe".into())]);
        }

        // Selected group exited completely in the next snapshot.
        let snap3 = Snapshot {
            seq: 3,
            procs: vec![make_proc(10, "alpha.exe")],
            ..Default::default()
        };
        {
            let env3 = make_env(&snap3, &mut icons, &mut settings, &mut actions);
            assert!(state.selected_pids(&env3).is_empty());
        }
    }

    #[test]
    fn end_selected_tracks_reordered_snapshot() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings::default();
        let mut actions = Vec::new();
        let mut state = State::default();

        let snap1 = Snapshot {
            seq: 1,
            procs: vec![make_proc(10, "alpha.exe"), make_proc(20, "beta.exe")],
            ..Default::default()
        };
        {
            let env1 = make_env(&snap1, &mut icons, &mut settings, &mut actions);
            state.rebuild(&env1, false);
        }
        state.selected = Some(Sel::Group("b|alpha.exe".into()));

        // New snapshot swaps process order before show() runs.
        let snap2 = Snapshot {
            seq: 2,
            procs: vec![make_proc(20, "beta.exe"), make_proc(10, "alpha.exe")],
            ..Default::default()
        };
        {
            let mut env2 = make_env(&snap2, &mut icons, &mut settings, &mut actions);
            state.end_selected(&mut env2);
        }
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::EndProcesses { pids, .. } => {
                assert_eq!(pids, &vec![(10, "alpha.exe".into())]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn usage_and_memory_columns_per_gpu() {
        assert_eq!(Col::optional(1), Col::OPTIONAL);
        let offered = Col::optional(6);
        assert_eq!(offered.len(), Col::OPTIONAL.len() + 12);
        for i in 0..6 {
            assert!(offered.contains(&Col::GpuOn(i)));
            assert!(offered.contains(&Col::GpuMemOn(i)));
        }

        // Saved choices come back, in table order.
        let saved = [
            "gpu_device",
            "gpu_mem_5",
            "gpu_mem_0",
            "gpu_1",
            "gpu_mem",
            "gpu_mem_x",
        ];
        assert_eq!(
            resolve_columns(&saved.map(String::from)),
            [
                Col::Name,
                Col::GpuOn(1),
                Col::GpuMem,
                Col::GpuMemOn(0),
                Col::GpuMemOn(5),
                Col::GpuDevice
            ]
        );
        for c in Col::ALL {
            assert_eq!(Col::from_id(&c.id()), Some(c));
        }
    }

    #[test]
    fn columns_persistence_name_lock_and_sort_fallback() {
        let default_state = State::new(&[]);
        assert_eq!(default_state.columns, Col::DEFAULT);
        assert_eq!(default_state.columns[0], Col::Name);

        let fallback = State::new(&["unknown_col".into()]);
        assert_eq!(fallback.columns, Col::DEFAULT);

        let mut custom = State::new(&["command_line".into(), "pid".into(), "pid".into()]);
        assert_eq!(custom.columns, vec![Col::Name, Col::Pid, Col::CommandLine]);

        // Col::Name cannot be hidden and remains locked at index 0.
        assert!(!custom.set_column_visible(Col::Name, false));
        assert_eq!(custom.columns[0], Col::Name);

        // Hiding the active sort column resets sort to Name ascending.
        custom.sort = (Col::CommandLine, true);
        custom.dirty = false;
        assert!(custom.set_column_visible(Col::CommandLine, false));
        assert_eq!(custom.sort, (Col::Name, false));
        assert!(custom.dirty);
        assert_eq!(custom.columns, vec![Col::Name, Col::Pid]);

        // Resetting default columns also falls back to Name if sort column is optional.
        custom.sort = (Col::Pid, true);
        custom.dirty = false;
        assert!(custom.reset_columns());
        assert_eq!(custom.columns, Col::DEFAULT);
        assert_eq!(custom.sort, (Col::Name, false));
        assert!(custom.dirty);
    }

    #[test]
    fn hold_sort_preserves_order_and_updates_metrics() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings {
            group_by_type: false,
            hold_sort_on_hover: true,
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut state = State {
            sort: (Col::Cpu, true),
            ..Default::default()
        };

        let mut p1 = make_proc(10, "alpha.exe");
        p1.cpu = 80.0;
        let mut p2 = make_proc(20, "beta.exe");
        p2.cpu = 20.0;
        let snap1 = Snapshot {
            seq: 1,
            procs: vec![p1, p2],
            ..Default::default()
        };
        {
            let env1 = make_env(&snap1, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env1);
        }
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| g.key.as_str())
                .collect::<Vec<_>>(),
            vec!["b|alpha.exe", "b|beta.exe"]
        );

        // Pause sorting (simulating pointer hover / open context menu).
        assert!(state.set_sort_paused(true));
        assert!(state.is_sort_paused());

        // CPU usage inverts and a new process arrives: existing order stays frozen, metrics update.
        let mut p1_next = make_proc(10, "alpha.exe");
        p1_next.cpu = 10.0;
        let mut p2_next = make_proc(20, "beta.exe");
        p2_next.cpu = 90.0;
        let mut p3_next = make_proc(30, "gamma.exe");
        p3_next.cpu = 50.0;
        let snap2 = Snapshot {
            seq: 2,
            procs: vec![p1_next, p2_next, p3_next],
            ..Default::default()
        };
        {
            let env2 = make_env(&snap2, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env2);
        }
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| (g.key.as_str(), g.cpu))
                .collect::<Vec<_>>(),
            vec![
                ("b|alpha.exe", 10.0),
                ("b|beta.exe", 90.0),
                ("b|gamma.exe", 50.0),
            ]
        );

        // Existing process exits while still paused: bounds-safe removal without shuffling.
        let mut p2_third = make_proc(20, "beta.exe");
        p2_third.cpu = 5.0;
        let mut p3_third = make_proc(30, "gamma.exe");
        p3_third.cpu = 75.0;
        let snap3 = Snapshot {
            seq: 3,
            procs: vec![p2_third, p3_third],
            ..Default::default()
        };
        {
            let env3 = make_env(&snap3, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env3);
        }
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| (g.key.as_str(), g.cpu))
                .collect::<Vec<_>>(),
            vec![("b|beta.exe", 5.0), ("b|gamma.exe", 75.0)]
        );

        // Leaving table / closing menu resumes live sorting on next build.
        assert!(state.set_sort_paused(false));
        assert!(!state.is_sort_paused());
        {
            let env3 = make_env(&snap3, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env3);
        }
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| g.key.as_str())
                .collect::<Vec<_>>(),
            vec!["b|gamma.exe", "b|beta.exe"]
        );

        // Disabling hold_sort_on_hover while paused/stale immediately clears pause and re-sorts.
        state.set_sort_paused(true);
        let mut p2_fourth = make_proc(20, "beta.exe");
        p2_fourth.cpu = 95.0;
        let mut p3_fourth = make_proc(30, "gamma.exe");
        p3_fourth.cpu = 5.0;
        let snap4 = Snapshot {
            seq: 4,
            procs: vec![p2_fourth, p3_fourth],
            ..Default::default()
        };
        {
            let env4 = make_env(&snap4, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env4);
        }
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| g.key.as_str())
                .collect::<Vec<_>>(),
            vec!["b|gamma.exe", "b|beta.exe"]
        );
        settings.hold_sort_on_hover = false;
        {
            let env4 = make_env(&snap4, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env4);
        }
        assert!(!state.is_sort_paused());
        assert_eq!(
            state
                .groups
                .iter()
                .map(|g| g.key.as_str())
                .collect::<Vec<_>>(),
            vec!["b|beta.exe", "b|gamma.exe"]
        );
    }

    #[test]
    fn hide_system_processes_filters_windows_and_pid4() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings::default();
        let mut actions = Vec::new();
        let mut state = State::default();

        let mut idle = make_proc(0, "System Idle Process");
        idle.kind = ProcKind::Windows;
        let mut sys4 = make_proc(4, "System");
        sys4.kind = ProcKind::Background; // PID 4 must still be hidden regardless of kind
        let mut csrss = make_proc(100, "csrss.exe");
        csrss.kind = ProcKind::Windows;
        let mut app = make_proc(200, "editor.exe");
        app.kind = ProcKind::App;
        let bg = make_proc(300, "worker.exe");

        let mut snap = Snapshot {
            seq: 1,
            procs: vec![idle, sys4, csrss, app, bg],
            ..Default::default()
        };
        snap.perf.cpu.usage = 42.0;

        {
            let env = make_env(&snap, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env);
        }
        assert_eq!(state.hidden_count, 0);
        assert_eq!(state.groups.len(), 4);

        settings.hide_system_processes = true;
        {
            let env = make_env(&snap, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env);
        }
        assert_eq!(state.hidden_count, 2);
        assert_eq!(state.groups.len(), 2);
        assert!(
            state
                .groups
                .iter()
                .all(|g| g.kind != ProcKind::Windows && g.pid != Some(4))
        );
        // Header system totals remain untouched.
        assert_eq!(snap.perf.cpu.usage, 42.0);
    }

    #[test]
    fn group_aggregation_copy_force_end_and_csv_export() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings {
            group_by_type: false,
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut state = State::new(&[
            "name".into(),
            "pid".into(),
            "threads".into(),
            "handles".into(),
            "gpu_mem".into(),
            "user".into(),
            "publisher".into(),
            "command_line".into(),
        ]);

        let mut c1 = make_proc(101, "browser.exe");
        c1.kind = ProcKind::App;
        c1.exe = Arc::from("C:\\browser.exe");
        c1.description = Arc::from("Browser");
        c1.company = Arc::from("Acme Corp");
        c1.user = Arc::from("alice");
        c1.cmdline = Arc::from("browser.exe --main");
        c1.threads = 10;
        c1.handles = 200;
        c1.gpu_mem = 64 * 1024 * 1024;
        c1.gpu_mask = 0b01;
        c1.gpu_split = vec![5.0, 0.0];
        c1.gpu_mem_split = vec![c1.gpu_mem, 0];

        let mut c2 = make_proc(102, "browser.exe");
        c2.kind = ProcKind::App;
        c2.exe = Arc::from("C:\\browser.exe");
        c2.description = Arc::from("Browser");
        c2.company = Arc::from("Acme Corp");
        c2.user = Arc::from("alice");
        c2.cmdline = Arc::from("browser.exe --renderer");
        c2.threads = 6;
        c2.handles = 150;
        c2.gpu_mem = 32 * 1024 * 1024;
        c2.gpu_mask = 0b10;
        c2.gpu_split = vec![3.0, 40.0];
        c2.gpu_mem_split = vec![0, c2.gpu_mem];

        let snap = Snapshot {
            seq: 1,
            procs: vec![c1, c2],
            ..Default::default()
        };
        {
            let env = make_env(&snap, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env);
        }
        assert_eq!(state.groups.len(), 1);
        let g = &state.groups[0];
        assert_eq!(g.pid, None);
        assert_eq!(g.threads, 16);
        assert_eq!(g.handles, 350);
        assert_eq!(g.gpu_mem, 96 * 1024 * 1024);
        assert_eq!(g.gpu_mask, 0b11);
        assert_eq!(g.gpu_split, [5.0, 40.0]);
        assert_eq!(g.gpu_mem_split, [64 * 1024 * 1024, 32 * 1024 * 1024]);
        assert_eq!(g.user, "alice");
        assert_eq!(g.publisher, "Acme Corp");
        assert_eq!(g.cmdline, "");

        state.selected = Some(Sel::Group(g.key.clone()));
        {
            let env = make_env(&snap, &mut icons, &mut settings, &mut actions);
            assert_eq!(state.selected_copy_name(&env), Some("Browser".into()));
            let details = state.selected_copy_details(&env).unwrap();
            assert!(details.contains("Browser (2)"));
            assert!(details.contains("Acme Corp"));
            let csv = state.export_csv(&env);
            assert!(csv.starts_with('\u{FEFF}'));
            assert!(csv.contains("Browser (2)"));
            assert!(csv.contains("Acme Corp"));
        }
        {
            let mut env = make_env(&snap, &mut icons, &mut settings, &mut actions);
            state.end_selected_force(&mut env);
        }
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::EndTaskForce(pids) => {
                assert_eq!(
                    pids,
                    &vec![(101, "browser.exe".into()), (102, "browser.exe".into())]
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
