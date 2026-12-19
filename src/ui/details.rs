//! Details page: one row per process, selectable columns, every per-process action.

use super::theme::Resource;
use super::widgets::{cell_text, fmt_bytes, fmt_cpu_time, fmt_time, heat_cell, right_text};
use super::{Action, Env, build_csv, header_cell_resp, matches, toggle_sort};
use crate::i18n::{tr, trf};
use crate::model::{Priority, Proc, ProcKey, ProcStatus};
use crate::settings::Settings;
use eframe::egui::{self, Sense, Ui};
use egui_extras::{Column, TableBuilder};
use std::collections::HashMap;

const ROW_H: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Pid,
    Status,
    User,
    Cpu,
    CpuTime,
    Memory,
    WorkingSet,
    PeakWorkingSet,
    Commit,
    Threads,
    Handles,
    Priority,
    Arch,
    Session,
    ParentPid,
    Elevated,
    Gpu,
    GpuMemory,
    GpuDevice,
    IoRead,
    IoWrite,
    PageFaults,
    Started,
    Description,
    Company,
    ImagePath,
    CommandLine,
}

impl Col {
    pub const ALL: [Col; 28] = [
        Col::Name,
        Col::Pid,
        Col::Status,
        Col::User,
        Col::Cpu,
        Col::CpuTime,
        Col::Memory,
        Col::WorkingSet,
        Col::PeakWorkingSet,
        Col::Commit,
        Col::Threads,
        Col::Handles,
        Col::Priority,
        Col::Arch,
        Col::Session,
        Col::ParentPid,
        Col::Elevated,
        Col::Gpu,
        Col::GpuMemory,
        Col::GpuDevice,
        Col::IoRead,
        Col::IoWrite,
        Col::PageFaults,
        Col::Started,
        Col::Description,
        Col::Company,
        Col::ImagePath,
        Col::CommandLine,
    ];
    const DEFAULT: [Col; 8] = [
        Col::Name,
        Col::Pid,
        Col::Status,
        Col::User,
        Col::Cpu,
        Col::Memory,
        Col::Arch,
        Col::Description,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Pid => "PID",
            Col::Status => "Status",
            Col::User => "User name",
            Col::Cpu => "CPU",
            Col::CpuTime => "CPU time",
            Col::Memory => "Memory (private working set)",
            Col::WorkingSet => "Working set",
            Col::PeakWorkingSet => "Peak working set",
            Col::Commit => "Commit size",
            Col::Threads => "Threads",
            Col::Handles => "Handles",
            Col::Priority => "Base priority",
            Col::Arch => "Architecture",
            Col::Session => "Session ID",
            Col::ParentPid => "Parent PID",
            Col::Elevated => "Elevated",
            Col::Gpu => "GPU",
            Col::GpuMemory => "Dedicated GPU memory",
            Col::GpuDevice => "GPU device",
            Col::IoRead => "I/O read bytes",
            Col::IoWrite => "I/O write bytes",
            Col::PageFaults => "Page faults",
            Col::Started => "Start time",
            Col::Description => "Description",
            Col::Company => "Publisher",
            Col::ImagePath => "Image path name",
            Col::CommandLine => "Command line",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Col::Memory => "Memory",
            Col::GpuMemory => "GPU memory",
            Col::Priority => "Priority",
            Col::Arch => "Arch.",
            other => other.title(),
        }
    }

    fn numeric(self) -> bool {
        matches!(
            self,
            Col::Pid
                | Col::Cpu
                | Col::CpuTime
                | Col::Memory
                | Col::WorkingSet
                | Col::PeakWorkingSet
                | Col::Commit
                | Col::Threads
                | Col::Handles
                | Col::Session
                | Col::ParentPid
                | Col::Gpu
                | Col::GpuMemory
                | Col::IoRead
                | Col::IoWrite
                | Col::PageFaults
        )
    }

    fn width(self) -> f32 {
        match self {
            Col::Name => 190.0,
            Col::Description | Col::Company | Col::GpuDevice => 230.0,
            Col::ImagePath | Col::CommandLine => 340.0,
            Col::User => 104.0,
            Col::Status => 100.0,
            Col::Started => 150.0,
            Col::Pid | Col::Cpu | Col::Gpu | Col::Arch | Col::Session => 62.0,
            Col::Threads | Col::Handles => 72.0,
            _ => 104.0,
        }
    }

    fn from_title(t: &str) -> Option<Col> {
        Col::ALL.iter().copied().find(|c| c.title() == t)
    }
}

pub struct State {
    sort: (Col, bool),
    pub selected: Option<ProcKey>,
    /// Scroll to the selection once (after "Go to details").
    pub reveal: bool,
    columns: Vec<Col>,
    order: Vec<usize>,
    /// Parallel to `order`: process keys for freezing row order while hovered or menu is open.
    order_keys: Vec<ProcKey>,
    built_seq: u64,
    dirty: bool,
    last_search: String,
    pub choosing_columns: bool,
    /// True while hovering the Details table body or keeping a table context menu open.
    sort_paused: bool,
    /// True if at least one snapshot arrived while paused and skipped full re-sorting.
    order_deferred: bool,
    /// Column right-clicked when opening a row context menu (for context-aware Copy).
    context_col: Option<(ProcKey, Col)>,
}

fn matches_filter(p: &Proc, needle: &str) -> bool {
    needle.is_empty()
        || matches(&p.name, needle)
        || matches(&p.description, needle)
        || matches(&p.user, needle)
        || p.pid.to_string().contains(needle)
}

fn compare_procs(x: &Proc, y: &Proc, col: Col, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    let ci = super::ci_cmp;
    let ord = match col {
        Col::Name => ci(&x.name, &y.name),
        Col::Pid => x.pid.cmp(&y.pid),
        Col::Status => (x.status as u8).cmp(&(y.status as u8)),
        Col::User => ci(&x.user, &y.user),
        Col::Cpu => x.cpu.partial_cmp(&y.cpu).unwrap_or(Equal),
        Col::CpuTime => x.cpu_time_ms.cmp(&y.cpu_time_ms),
        Col::Memory => x.mem.cmp(&y.mem),
        Col::WorkingSet => x.working_set.cmp(&y.working_set),
        Col::PeakWorkingSet => x.peak_working_set.cmp(&y.peak_working_set),
        Col::Commit => x.commit.cmp(&y.commit),
        Col::Threads => x.threads.cmp(&y.threads),
        Col::Handles => x.handles.cmp(&y.handles),
        Col::Priority => x.priority.cmp(&y.priority),
        Col::Arch => x.arch.label().cmp(y.arch.label()),
        Col::Session => x.session.cmp(&y.session),
        Col::ParentPid => x.ppid.cmp(&y.ppid),
        Col::Elevated => x.elevated.cmp(&y.elevated),
        Col::Gpu => x.gpu.partial_cmp(&y.gpu).unwrap_or(Equal),
        Col::GpuMemory => x.gpu_mem.cmp(&y.gpu_mem),
        Col::GpuDevice => x.gpu_mask.cmp(&y.gpu_mask),
        Col::IoRead => x.io_read_total.cmp(&y.io_read_total),
        Col::IoWrite => x.io_write_total.cmp(&y.io_write_total),
        Col::PageFaults => x.page_faults.cmp(&y.page_faults),
        Col::Started => x.start_unix.cmp(&y.start_unix),
        Col::Description => ci(&x.description, &y.description),
        Col::Company => ci(&x.company, &y.company),
        Col::ImagePath => ci(&x.exe, &y.exe),
        Col::CommandLine => ci(&x.cmdline, &y.cmdline),
    };
    let ord = if desc { ord.reverse() } else { ord };
    ord.then_with(|| x.pid.cmp(&y.pid))
}

fn status_text(p: &Proc) -> &'static str {
    match p.status {
        ProcStatus::Running if p.efficiency => tr("Efficiency mode"),
        ProcStatus::Running => tr("Running"),
        ProcStatus::Suspended => tr("Suspended"),
        ProcStatus::NotResponding => tr("Not responding"),
    }
}

fn elevated_text(p: &Proc) -> &'static str {
    match p.elevated {
        Some(true) => tr("Yes"),
        Some(false) => "No",
        None => "",
    }
}

fn cell_value(p: &Proc, col: Col) -> String {
    match col {
        Col::Name => p.name.to_string(),
        Col::Pid => p.pid.to_string(),
        Col::Status => status_text(p).to_string(),
        Col::User => p.user.to_string(),
        Col::Cpu => format!("{:.1}", p.cpu),
        Col::CpuTime => fmt_cpu_time(p.cpu_time_ms),
        Col::Memory => format!("{} K", group_thousands(p.mem / 1024)),
        Col::WorkingSet => format!("{} K", group_thousands(p.working_set / 1024)),
        Col::PeakWorkingSet => format!("{} K", group_thousands(p.peak_working_set / 1024)),
        Col::Commit => format!("{} K", group_thousands(p.commit / 1024)),
        Col::Threads => p.threads.to_string(),
        Col::Handles => p.handles.to_string(),
        Col::Priority => tr(p.priority.label()).to_string(),
        Col::Arch => p.arch.label().to_string(),
        Col::Session => p.session.to_string(),
        Col::ParentPid => p.ppid.to_string(),
        Col::Elevated => elevated_text(p).to_string(),
        Col::Gpu => format!("{:.1}", p.gpu),
        Col::GpuMemory => format!("{} K", group_thousands(p.gpu_mem / 1024)),
        Col::GpuDevice => p.gpu_device.to_string(),
        Col::IoRead => fmt_bytes(p.io_read_total),
        Col::IoWrite => fmt_bytes(p.io_write_total),
        Col::PageFaults => group_thousands(p.page_faults as u64),
        Col::Started => fmt_time(p.start_unix),
        Col::Description => p.description.to_string(),
        Col::Company => p.company.to_string(),
        Col::ImagePath => p.exe.to_string(),
        Col::CommandLine => p.cmdline.to_string(),
    }
}

fn format_row_details(p: &Proc, columns: &[Col]) -> String {
    let mut lines = Vec::with_capacity(columns.len());
    for &col in columns {
        let val = cell_value(p, col);
        if !val.trim().is_empty() {
            lines.push(format!("{}: {val}", tr(col.short())));
        }
    }
    lines.join("\n")
}

impl State {
    pub fn new(saved_columns: &[String]) -> Self {
        let mut columns: Vec<Col> = Vec::new();
        for t in saved_columns {
            if let Some(col) = Col::from_title(t)
                && !columns.contains(&col)
            {
                columns.push(col);
            }
        }
        if columns.is_empty() {
            columns = Col::DEFAULT.to_vec();
        } else if !columns.contains(&Col::Name) {
            columns.insert(0, Col::Name);
        }
        Self {
            sort: (Col::Name, false),
            selected: None,
            reveal: false,
            columns,
            order: Vec::new(),
            order_keys: Vec::new(),
            built_seq: 0,
            dirty: true,
            last_search: String::new(),
            choosing_columns: false,
            sort_paused: false,
            order_deferred: false,
            context_col: None,
        }
    }

    pub fn is_sort_paused(&self) -> bool {
        self.sort_paused
    }

    fn column_mask(&self) -> u64 {
        self.columns
            .iter()
            .fold(0u64, |mask, &c| mask | (1u64 << (c as u32)))
    }

    fn hide_column(&mut self, col: Col) -> bool {
        if col == Col::Name {
            return false;
        }
        let before = self.columns.len();
        self.columns.retain(|&c| c != col);
        if self.columns.len() == before {
            return false;
        }
        if !self.columns.contains(&self.sort.0) {
            self.sort = (Col::Name, false);
            self.dirty = true;
        }
        true
    }

    fn reset_default_columns(&mut self) {
        self.columns = Col::DEFAULT.to_vec();
        if !self.columns.contains(&self.sort.0) {
            self.sort = (Col::Name, false);
            self.dirty = true;
        }
    }

    fn persist_columns(&self, settings: &mut Settings) {
        settings.details_columns = self.columns.iter().map(|c| c.title().to_string()).collect();
        settings.save();
    }

    fn rebuild(&mut self, env: &Env) {
        let procs = &env.snap.procs;
        let needle = env.search;
        let mut order: Vec<usize> = (0..procs.len())
            .filter(|&i| matches_filter(&procs[i], needle))
            .collect();
        let (col, desc) = self.sort;
        order.sort_by(|&a, &b| compare_procs(&procs[a], &procs[b], col, desc));
        self.order_keys = order.iter().map(|&i| procs[i].key()).collect();
        self.order = order;
        self.built_seq = env.snap.seq;
        self.dirty = false;
        self.order_deferred = false;
    }

    fn rebuild_preserving_order(&mut self, env: &Env) {
        let procs = &env.snap.procs;
        let needle = env.search;
        let mut by_key: HashMap<ProcKey, usize> = HashMap::with_capacity(procs.len());
        for (i, p) in procs.iter().enumerate() {
            if matches_filter(p, needle) {
                by_key.insert(p.key(), i);
            }
        }

        let mut order = Vec::with_capacity(by_key.len());
        let mut order_keys = Vec::with_capacity(by_key.len());
        for &key in &self.order_keys {
            if let Some(idx) = by_key.remove(&key) {
                order.push(idx);
                order_keys.push(key);
            }
        }

        if !by_key.is_empty() {
            let mut added: Vec<usize> = by_key.into_values().collect();
            let (col, desc) = self.sort;
            added.sort_by(|&a, &b| compare_procs(&procs[a], &procs[b], col, desc));
            for idx in added {
                order.push(idx);
                order_keys.push(procs[idx].key());
            }
        }

        self.order = order;
        self.order_keys = order_keys;
        self.built_seq = env.snap.seq;
        self.order_deferred = true;
    }

    fn ensure_built(&mut self, env: &Env) {
        if !env.settings.hold_sort_on_hover {
            self.sort_paused = false;
            if self.order_deferred {
                self.dirty = true;
            }
        }
        let search_changed = self.last_search != env.search;
        if self.dirty || search_changed {
            self.last_search = env.search.to_string();
            self.rebuild(env);
        } else if self.built_seq != env.snap.seq {
            if env.settings.hold_sort_on_hover && self.sort_paused && !self.order_keys.is_empty() {
                self.rebuild_preserving_order(env);
            } else {
                self.rebuild(env);
            }
        }
    }

    fn selected_proc<'a>(&self, env: &'a Env) -> Option<&'a Proc> {
        let key = self.selected?;
        env.snap.procs.iter().find(|p| p.key() == key)
    }

    fn export_csv(&self, env: &Env) -> String {
        let headers: Vec<&str> = self.columns.iter().map(|c| tr(c.short())).collect();
        let rows: Vec<Vec<String>> = self
            .order
            .iter()
            .filter_map(|&idx| env.snap.procs.get(idx))
            .map(|p| self.columns.iter().map(|&c| cell_value(p, c)).collect())
            .collect();
        build_csv(&headers, &rows)
    }

    pub fn toolbar(&mut self, ui: &mut Ui, env: &mut Env) {
        self.ensure_built(env);
        let sel = self.selected_proc(env).map(|p| (p.pid, p.name.to_string()));
        if ui.button(tr("Export CSV\u{2026}")).clicked() {
            let content = self.export_csv(env);
            env.actions.push(Action::ExportCsv {
                default_name: "rtm-details.csv".into(),
                content,
            });
        }
        if ui
            .button(tr("Columns"))
            .on_hover_text(tr("Choose which columns are shown"))
            .clicked()
        {
            self.choosing_columns = true;
        }
        if ui
            .add_enabled(sel.is_some(), egui::Button::new(tr("End task")))
            .clicked()
            && let Some(s) = sel
        {
            env.actions.push(Action::EndProcesses {
                pids: vec![s],
                tree: false,
                confirm: env.settings.confirm_end_process,
            });
        }
        if ui.button(tr("Run new task")).clicked() {
            env.actions.push(Action::RunTaskDialog);
        }
    }

    pub fn end_selected(&self, env: &mut Env) {
        if let Some(p) = self.selected_proc(env) {
            let confirm = env.settings.confirm_end_process;
            env.actions.push(Action::EndProcesses {
                pids: vec![(p.pid, p.name.to_string())],
                tree: false,
                confirm,
            });
        }
    }

    pub fn end_selected_force(&self, env: &mut Env) {
        if let Some(p) = self.selected_proc(env) {
            env.actions
                .push(Action::EndTaskForce(vec![(p.pid, p.name.to_string())]));
        }
    }

    pub fn selected_copy_name(&self, env: &Env) -> Option<String> {
        self.selected_proc(env).map(|p| p.name.to_string())
    }

    pub fn selected_copy_details(&self, env: &Env) -> Option<String> {
        self.selected_proc(env)
            .map(|p| format_row_details(p, &self.columns))
    }

    /// The "Select columns" window.
    pub fn columns_window(&mut self, ctx: &egui::Context, env: &mut Env) {
        if !self.choosing_columns {
            return;
        }
        let mut open = true;
        let mut changed = false;
        egui::Window::new(tr("Select columns"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(tr("Columns shown on the Details page:"));
                egui::ScrollArea::vertical()
                    .max_height(380.0)
                    .show(ui, |ui| {
                        ui.set_min_width(280.0);
                        for col in Col::ALL {
                            let mut on = self.columns.contains(&col);
                            let enabled = col != Col::Name;
                            if ui
                                .add_enabled(enabled, egui::Checkbox::new(&mut on, tr(col.title())))
                                .changed()
                            {
                                if on {
                                    // Keep the canonical order.
                                    self.columns.push(col);
                                    self.columns
                                        .sort_by_key(|c| Col::ALL.iter().position(|x| x == c));
                                } else {
                                    self.columns.retain(|c| *c != col);
                                }
                                changed = true;
                            }
                        }
                    });
                ui.add_space(4.0);
                if ui.button(tr("Reset to defaults")).clicked() {
                    self.reset_default_columns();
                    changed = true;
                }
            });
        if changed {
            if !self.columns.contains(&self.sort.0) {
                self.sort = (Col::Name, false);
                self.dirty = true;
            }
            self.persist_columns(env.settings);
        }
        if !open {
            self.choosing_columns = false;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, env: &mut Env) {
        self.ensure_built(env);
        if self.order.is_empty() && !env.search.is_empty() {
            if std::mem::take(&mut self.sort_paused) {
                ui.ctx().request_repaint();
            }
            self.context_col = None;
            super::nothing_matches(ui, env);
            return;
        }
        let pal = env.pal;
        let snap = env.snap;
        let total_mem = snap.perf.mem.total.max(1) as f32;
        let columns = self.columns.clone();
        let col_mask = self.column_mask();
        let reveal = std::mem::take(&mut self.reveal);
        let order = &self.order;
        let selected = self.selected;
        let sort = self.sort;
        let confirm_end = env.settings.confirm_end_process;
        let prev_context_col = self.context_col;
        let pointer_pos = ui.ctx().pointer_latest_pos();

        let mut sort_click: Option<Col> = None;
        let mut sort_set: Option<(Col, bool)> = None;
        let mut hide_col: Option<Col> = None;
        let mut open_columns = false;
        let mut reset_columns = false;
        let mut clicked: Option<ProcKey> = None;
        let mut new_context_col: Option<(ProcKey, Col)> = None;
        let mut body_hovered = false;
        let mut header_menu_open = false;
        let mut row_menu_open = false;

        // Many columns can be switched on, so this table also scrolls sideways.
        let scroll = egui::ScrollArea::horizontal()
            .id_salt("details-x")
            .auto_shrink([false, false]);
        scroll.show(ui, |ui| {
            let mut table = TableBuilder::new(ui)
                .id_salt(("details", col_mask))
                .striped(true)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .min_scrolled_height(0.0);
            for c in &columns {
                table = table.column(Column::initial(c.width()).at_least(44.0).clip(true));
            }
            if reveal
                && let Some(key) = selected
                && let Some(pos) = order.iter().position(|&i| snap.procs[i].key() == key)
            {
                table = table.scroll_to_row(pos, Some(egui::Align::Center));
            }

            let body_out = table
                .header(28.0, |mut h| {
                    for c in &columns {
                        h.col(|ui| {
                            let s = if sort.0 == *c { Some(sort.1) } else { None };
                            let resp =
                                header_cell_resp(ui, &pal, tr(c.short()), None, c.numeric(), s);
                            if resp.clicked() {
                                sort_click = Some(*c);
                            }
                            if resp.secondary_clicked() {
                                header_menu_open = true;
                            }
                            resp.context_menu(|ui| {
                                header_menu_open = true;
                                if ui
                                    .radio(sort == (*c, false), tr("Sort ascending"))
                                    .clicked()
                                {
                                    sort_set = Some((*c, false));
                                    ui.close();
                                }
                                if ui
                                    .radio(sort == (*c, true), tr("Sort descending"))
                                    .clicked()
                                {
                                    sort_set = Some((*c, true));
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(
                                        *c != Col::Name,
                                        egui::Button::new(trf("Hide \"{0}\"", &[&tr(c.short())])),
                                    )
                                    .clicked()
                                {
                                    hide_col = Some(*c);
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button(tr("Select columns")).clicked() {
                                    open_columns = true;
                                    ui.close();
                                }
                                if ui.button(tr("Reset default columns")).clicked() {
                                    reset_columns = true;
                                    ui.close();
                                }
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(ROW_H, order.len(), |mut row| {
                        let p = &snap.procs[order[row.index()]];
                        row.set_selected(selected == Some(p.key()));
                        let mut row_clicked_col: Option<Col> = None;
                        let mut row_hovered_col: Option<Col> = None;
                        for c in &columns {
                            let (_rect, cell_resp) = row.col(|ui| match c {
                                Col::Name => {
                                    ui.add_space(4.0);
                                    env.icons.show(ui, &p.exe, &pal);
                                    super::widgets::cell_label(ui, &p.name, pal.text)
                                        .on_hover_ui(|ui| super::processes::proc_card(ui, p, &pal));
                                }
                                Col::Pid => right_text(ui, &p.pid.to_string(), pal.text),
                                Col::Status => {
                                    let color = match p.status {
                                        ProcStatus::Running if p.efficiency => pal.text_dim,
                                        ProcStatus::Running => pal.text,
                                        ProcStatus::Suspended => pal.text_dim,
                                        ProcStatus::NotResponding => pal.critical,
                                    };
                                    cell_text(ui, status_text(p), color);
                                }
                                Col::User => cell_text(ui, &p.user, pal.text),
                                Col::Cpu => heat_cell(
                                    ui,
                                    &format!("{:.1}", p.cpu),
                                    p.cpu / 40.0,
                                    Resource::Cpu,
                                    &pal,
                                ),
                                Col::CpuTime => {
                                    right_text(ui, &fmt_cpu_time(p.cpu_time_ms), pal.text)
                                }
                                Col::Memory => heat_cell(
                                    ui,
                                    &format!("{} K", group_thousands(p.mem / 1024)),
                                    p.mem as f32 / (total_mem * 0.12),
                                    Resource::Memory,
                                    &pal,
                                ),
                                Col::WorkingSet => right_text(
                                    ui,
                                    &format!("{} K", group_thousands(p.working_set / 1024)),
                                    pal.text,
                                ),
                                Col::PeakWorkingSet => right_text(
                                    ui,
                                    &format!("{} K", group_thousands(p.peak_working_set / 1024)),
                                    pal.text,
                                ),
                                Col::Commit => right_text(
                                    ui,
                                    &format!("{} K", group_thousands(p.commit / 1024)),
                                    pal.text,
                                ),
                                Col::Threads => right_text(ui, &p.threads.to_string(), pal.text),
                                Col::Handles => right_text(ui, &p.handles.to_string(), pal.text),
                                Col::Priority => cell_text(ui, tr(p.priority.label()), pal.text),
                                Col::Arch => cell_text(ui, p.arch.label(), pal.text),
                                Col::Session => right_text(ui, &p.session.to_string(), pal.text),
                                Col::ParentPid => right_text(ui, &p.ppid.to_string(), pal.text),
                                Col::Elevated => cell_text(ui, elevated_text(p), pal.text),
                                Col::Gpu => heat_cell(
                                    ui,
                                    &format!("{:.1}", p.gpu),
                                    p.gpu / 40.0,
                                    Resource::Gpu,
                                    &pal,
                                ),
                                Col::GpuMemory => right_text(
                                    ui,
                                    &format!("{} K", group_thousands(p.gpu_mem / 1024)),
                                    pal.text,
                                ),
                                Col::GpuDevice => cell_text(ui, &p.gpu_device, pal.text),
                                Col::IoRead => {
                                    right_text(ui, &fmt_bytes(p.io_read_total), pal.text)
                                }
                                Col::IoWrite => {
                                    right_text(ui, &fmt_bytes(p.io_write_total), pal.text)
                                }
                                Col::PageFaults => {
                                    right_text(ui, &group_thousands(p.page_faults as u64), pal.text)
                                }
                                Col::Started => cell_text(ui, &fmt_time(p.start_unix), pal.text),
                                Col::Description => cell_text(ui, &p.description, pal.text),
                                Col::Company => cell_text(ui, &p.company, pal.text),
                                Col::ImagePath => cell_text(ui, &p.exe, pal.text),
                                Col::CommandLine => cell_text(ui, &p.cmdline, pal.text),
                            });
                            if cell_resp.secondary_clicked() {
                                row_clicked_col = Some(*c);
                            } else if row_hovered_col.is_none()
                                && (cell_resp.hovered()
                                    || pointer_pos.is_some_and(|pos| cell_resp.rect.contains(pos)))
                            {
                                row_hovered_col = Some(*c);
                            }
                        }
                        let resp = row.response();
                        if resp.hovered() {
                            body_hovered = true;
                        }
                        if resp.clicked() || resp.secondary_clicked() {
                            clicked = Some(p.key());
                        }
                        let row_col = if resp.secondary_clicked() {
                            row_menu_open = true;
                            let chosen = row_clicked_col.or(row_hovered_col);
                            if let Some(col) = chosen {
                                new_context_col = Some((p.key(), col));
                            }
                            chosen
                        } else {
                            prev_context_col
                                .filter(|(k, _)| *k == p.key())
                                .map(|(_, c)| c)
                        };
                        resp.context_menu(|ui| {
                            row_menu_open = true;
                            context_menu(ui, p, &columns, row_col, env.actions, confirm_end);
                        });
                    });
                });
            if ui.rect_contains_pointer(body_out.inner_rect) {
                body_hovered = true;
            }
        });

        let mut request_repaint = false;
        if let Some((col, desc)) = sort_set {
            self.sort = (col, desc);
            self.dirty = true;
            request_repaint = true;
        } else if let Some(col) = sort_click {
            toggle_sort(&mut self.sort, col, col.numeric() && col != Col::Pid);
            self.dirty = true;
            request_repaint = true;
        }
        if let Some(col) = hide_col
            && self.hide_column(col)
        {
            self.persist_columns(env.settings);
            request_repaint = true;
        }
        if open_columns {
            self.choosing_columns = true;
        }
        if reset_columns {
            self.reset_default_columns();
            self.persist_columns(env.settings);
            request_repaint = true;
        }
        if let Some(k) = clicked {
            self.selected = Some(k);
        }
        if let Some(cc) = new_context_col {
            self.context_col = Some(cc);
        } else if !row_menu_open {
            self.context_col = None;
        }

        let menu_open = header_menu_open || row_menu_open;
        let was_paused = self.sort_paused;
        let now_paused = env.settings.hold_sort_on_hover && (body_hovered || menu_open);
        self.sort_paused = now_paused;
        if was_paused != now_paused {
            request_repaint = true;
            if !now_paused && self.order_deferred {
                self.dirty = true;
            }
        }
        if request_repaint {
            ui.ctx().request_repaint();
        }
    }
}

/// `1234567` -> `1,234,567`
pub fn group_thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn context_menu(
    ui: &mut Ui,
    p: &Proc,
    columns: &[Col],
    clicked_col: Option<Col>,
    actions: &mut Vec<Action>,
    confirm: bool,
) {
    let me = vec![(p.pid, p.name.to_string())];
    let system = p.pid <= 4;
    if ui
        .add_enabled(!system, egui::Button::new(tr("End task")))
        .clicked()
    {
        actions.push(Action::EndProcesses {
            pids: me.clone(),
            tree: false,
            confirm,
        });
        ui.close();
    }
    if ui
        .add_enabled(!system, egui::Button::new(tr("End process tree")))
        .clicked()
    {
        actions.push(Action::EndProcesses {
            pids: me.clone(),
            tree: true,
            confirm: true,
        });
        ui.close();
    }
    if p.name.eq_ignore_ascii_case("explorer.exe") && ui.button(tr("Restart Explorer")).clicked() {
        actions.push(Action::RestartExplorer);
        ui.close();
    }
    ui.separator();
    if ui
        .add_enabled(
            !system,
            egui::Button::new(if p.efficiency {
                tr("Leave efficiency mode")
            } else {
                tr("Efficiency mode")
            }),
        )
        .clicked()
    {
        actions.push(Action::Efficiency {
            pids: me.clone(),
            on: !p.efficiency,
        });
        ui.close();
    }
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
    ui.separator();
    if ui
        .add_enabled(!system, egui::Button::new(tr("Create memory dump file")))
        .clicked()
    {
        actions.push(Action::Dump(p.pid, p.name.to_string()));
        ui.close();
    }
    ui.separator();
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
    if ui
        .add_enabled(
            !p.services.is_empty(),
            egui::Button::new(tr("Go to service(s)")),
        )
        .clicked()
    {
        actions.push(Action::GoToServices(p.pid));
        ui.close();
    }
    ui.menu_button(tr("Copy"), |ui| {
        if let Some(col) = clicked_col {
            let val = cell_value(p, col);
            if !val.is_empty() {
                if ui
                    .button(trf("Copy \"{0}\"", &[&tr(col.short())]))
                    .clicked()
                {
                    actions.push(Action::Copy(val));
                    ui.close();
                }
                ui.separator();
            }
        }
        if ui.button(tr("Name")).clicked() {
            actions.push(Action::Copy(p.name.to_string()));
            ui.close();
        }
        if ui.button("PID").clicked() {
            actions.push(Action::Copy(p.pid.to_string()));
            ui.close();
        }
        if ui
            .add_enabled(!p.exe.is_empty(), egui::Button::new(tr("Image path")))
            .clicked()
        {
            actions.push(Action::Copy(p.exe.to_string()));
            ui.close();
        }
        if ui
            .add_enabled(!p.cmdline.is_empty(), egui::Button::new(tr("Command line")))
            .clicked()
        {
            actions.push(Action::Copy(p.cmdline.to_string()));
            ui.close();
        }
        ui.separator();
        if ui.button(tr("Row details")).clicked() {
            actions.push(Action::Copy(format_row_details(p, columns)));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Snapshot;
    use crate::ui::icons::IconCache;
    use crate::ui::theme::Palette;
    use std::sync::Arc;

    fn make_proc(pid: u32, name: &str, cpu: f32) -> Proc {
        Proc {
            pid,
            name: Arc::from(name),
            cpu,
            mem: 1024 * 64,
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
    fn column_mask_distinguishes_same_length_sets_and_keeps_name() {
        let a = State::new(&["Name".into(), "PID".into(), "CPU".into()]);
        let b = State::new(&[
            "Name".into(),
            "PID".into(),
            "Memory (private working set)".into(),
        ]);
        assert_eq!(a.columns.len(), b.columns.len());
        assert_ne!(a.column_mask(), b.column_mask());

        let c = State::new(&["PID".into(), "PID".into()]);
        assert_eq!(c.columns, vec![Col::Name, Col::Pid]);
    }

    #[test]
    fn hide_column_and_reset_protect_name_and_reset_sort() {
        let mut state = State::new(&[]);
        assert!(!state.hide_column(Col::Name));
        assert!(state.columns.contains(&Col::Name));

        state.sort = (Col::Cpu, true);
        state.dirty = false;
        assert!(state.hide_column(Col::Cpu));
        assert!(!state.columns.contains(&Col::Cpu));
        assert_eq!(state.sort, (Col::Name, false));
        assert!(state.dirty);

        state.columns.push(Col::CommandLine);
        state.sort = (Col::CommandLine, true);
        state.dirty = false;
        state.reset_default_columns();
        assert_eq!(state.columns, Col::DEFAULT.to_vec());
        assert_eq!(state.sort, (Col::Name, false));
        assert!(state.dirty);
    }

    #[test]
    fn hold_sort_preserves_order_drops_exited_and_appends_new() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings::default();
        let mut actions = Vec::new();
        let mut state = State::new(&[]);
        state.sort = (Col::Cpu, true);

        let snap1 = Snapshot {
            seq: 1,
            procs: vec![
                make_proc(10, "alpha.exe", 10.0),
                make_proc(20, "beta.exe", 50.0),
                make_proc(30, "gamma.exe", 30.0),
            ],
            ..Default::default()
        };
        {
            let env1 = make_env(&snap1, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env1);
        }
        let pids = |st: &State, snap: &Snapshot| -> Vec<u32> {
            st.order.iter().map(|&i| snap.procs[i].pid).collect()
        };
        assert_eq!(pids(&state, &snap1), vec![20, 30, 10]);

        // Freeze sort while hovering/menu is open: PID 10 spikes above PID 20, PID 30 exits,
        // PID 40 spawns. Existing rows keep [20, 10] and new PID 40 appends at the end.
        state.sort_paused = true;
        assert!(state.is_sort_paused());
        let snap2 = Snapshot {
            seq: 2,
            procs: vec![
                make_proc(10, "alpha.exe", 95.0),
                make_proc(20, "beta.exe", 5.0),
                make_proc(40, "delta.exe", 60.0),
            ],
            ..Default::default()
        };
        {
            let env2 = make_env(&snap2, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env2);
        }
        assert_eq!(pids(&state, &snap2), vec![20, 10, 40]);
        assert!(state.order_deferred);

        // Disabling hold_sort_on_hover clears pause and restores true descending CPU order.
        settings.hold_sort_on_hover = false;
        {
            let env2 = make_env(&snap2, &mut icons, &mut settings, &mut actions);
            state.ensure_built(&env2);
        }
        assert!(!state.is_sort_paused());
        assert_eq!(pids(&state, &snap2), vec![10, 40, 20]);
    }

    #[test]
    fn selected_helpers_and_csv_export() {
        let ctx = egui::Context::default();
        let mut icons = IconCache::new(&ctx);
        let mut settings = Settings::default();
        let mut actions = Vec::new();
        let mut state = State::new(&["Name".into(), "PID".into(), "CPU".into()]);

        let snap = Snapshot {
            seq: 1,
            procs: vec![make_proc(42, "worker.exe", 12.5)],
            ..Default::default()
        };
        state.selected = Some((42, 0));

        let mut env = make_env(&snap, &mut icons, &mut settings, &mut actions);
        state.ensure_built(&env);

        assert_eq!(
            state.selected_copy_name(&env),
            Some("worker.exe".to_string())
        );
        let details = state.selected_copy_details(&env).expect("selected details");
        assert!(details.contains("worker.exe"));
        assert!(details.contains("42"));
        assert!(details.contains("12.5"));

        let csv = state.export_csv(&env);
        assert!(csv.starts_with('\u{FEFF}'));
        assert!(csv.contains("worker.exe,42,12.5\r\n"));

        state.end_selected_force(&mut env);
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::EndTaskForce(pids) => assert_eq!(pids, &vec![(42, "worker.exe".to_string())]),
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
