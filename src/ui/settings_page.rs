//! Settings page, and everything that invites the user to make this their Task Manager:
//! the card on top of the page, the first-run card and the one-line reminder.
//!
//! The page is built from cards of rows: what a setting is on the left, its switch or choice
//! on the right. Explanations live behind a small "?" instead of in paragraphs.

use super::theme::Palette;
use super::widgets::{chevron, help_mark, primary_button, step_mark, strong, switch};
use super::{Action, Env};
use crate::i18n::{Language, tr, trf};
use crate::settings::{
    DEFAULT_FONT_FAMILY, FontWeight, TASKBAR_FONT_SIZES, Tab, TaskbarClickAction, TaskbarDock,
    TaskbarStyle, ThemePref, UpdateSpeed,
};
use crate::taskbar::FontSpec;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use std::time::{Duration, Instant};

/// UI frames drawn per second (x10), averaged over five seconds.
pub static FRAMES_PER_SEC: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const ROW_HEIGHT: f32 = 42.0;
const CONTROL_WIDTH: f32 = 200.0;
const PAGE_WIDTH: f32 = 640.0;

/// How far this copy is from being the Task Manager that Windows opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Running as a loose file, and Ctrl+Shift+Esc opens something else.
    NotInstalled,
    /// Installed, but Ctrl+Shift+Esc still opens something else.
    Installed,
    /// Ctrl+Shift+Esc opens Rust Task Manager.
    Done,
}

#[derive(PartialEq, Eq)]
struct PreviewKey {
    seq: u64,
    style: TaskbarStyle,
    metrics: u8,
    font: FontSpec,
    light_tb: bool,
    hovered: bool,
    scale_x100: u32,
}

#[derive(Default)]
pub struct State {
    /// Program registered for taskmgr.exe, if any (re-read at most every few seconds).
    pub replacement: Option<String>,
    /// This very file is the registered program.
    pub replacing: bool,
    /// Ctrl+Shift+Esc opens Rust Task Manager: this file or the installed copy.
    pub ours: bool,
    pub autostart: bool,
    pub installed: bool,
    pub installed_copy: bool,
    checked: Option<Instant>,
    /// A change handed to the elevated helper that has not shown up yet: the wanted value of
    /// `ours`, and when to stop waiting for it.
    expecting: Option<(bool, Instant)>,
    advanced_open: bool,
    timings_open: bool,
    explain_open: bool,
    /// Taskbar style to return to when the taskbar status bar is switched back on.
    last_taskbar: Option<TaskbarStyle>,
    /// Live preview texture rendered directly by `crate::taskbar::render_preview_rgba`.
    preview_tex: Option<TextureHandle>,
    preview_key: Option<PreviewKey>,
}

impl State {
    pub fn invalidate(&mut self) {
        self.checked = None;
    }

    /// Re-read what Windows has registered (cheap, and at most every few seconds).
    pub fn refresh(&mut self) {
        let every = if self.expecting.is_some() {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(4)
        };
        if self.checked.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        self.replacement = crate::sys::shell::task_manager_replacement();
        self.replacing = crate::sys::shell::is_replacing_task_manager();
        self.ours = self.replacing
            || crate::sys::shell::replacement_is(
                &crate::install::installed_exe().to_string_lossy(),
            );
        self.autostart = crate::sys::shell::autostart_enabled();
        self.installed = crate::install::is_installed();
        self.installed_copy = crate::install::running_installed_copy();
        self.checked = Some(Instant::now());
    }

    pub fn stage(&self) -> Stage {
        if self.ours {
            Stage::Done
        } else if self.installed {
            Stage::Installed
        } else {
            Stage::NotInstalled
        }
    }

    /// The elevated helper was asked to make Ctrl+Shift+Esc ours (`true`) or to give it back.
    pub fn expect(&mut self, ours: bool) {
        self.expecting = Some((ours, Instant::now() + Duration::from_secs(12)));
        self.checked = None;
    }

    pub fn is_expecting(&self) -> bool {
        self.expecting.is_some()
    }

    /// While a change by the helper is awaited: `Some(Ok(value))` once Windows shows it,
    /// `Some(Err(()))` when it did not happen in time, `None` to keep waiting.
    pub fn poll_expected(&mut self) -> Option<Result<bool, ()>> {
        let (want, deadline) = self.expecting?;
        self.refresh();
        if self.ours == want {
            self.expecting = None;
            Some(Ok(want))
        } else if Instant::now() > deadline {
            self.expecting = None;
            Some(Err(()))
        } else {
            None
        }
    }

    // -----------------------------------------------------------------------------------------
    // "Use as my Task Manager": Settings card, first-run card, reminder
    // -----------------------------------------------------------------------------------------

    /// Where Ctrl+Shift+Esc goes right now, in one short sentence.
    fn where_it_goes(&self) -> String {
        match (&self.replacement, self.stage()) {
            (_, Stage::Done) if self.replacing && !self.installed_copy => {
                tr("Ctrl+Shift+Esc opens this rtm.exe. Keep the file where it is.").to_string()
            }
            (_, Stage::Done) => tr("Ctrl+Shift+Esc opens it.").to_string(),
            (Some(other), _) => trf("Ctrl+Shift+Esc opens another program: {0}", &[&other]),
            (None, Stage::Installed) => {
                tr("Ctrl+Shift+Esc still opens Windows Task Manager.").to_string()
            }
            (None, _) => tr("Ctrl+Shift+Esc will open Rust Task Manager.").to_string(),
        }
    }

    /// What "Use as my Task Manager" has to do from here.
    fn takeover_action(&self) -> Action {
        if self.installed_copy {
            // Already installed and running from there: only Ctrl+Shift+Esc is missing.
            Action::ReplaceTaskManager(true)
        } else {
            // Setup copies the program, registers it and takes over Ctrl+Shift+Esc.
            Action::Install
        }
    }

    /// The two things that make up "done", ticked or open.
    fn steps(&self, ui: &mut Ui, pal: &Palette) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            step_mark(ui, pal, self.installed);
            ui.label(tr("Installed"));
            ui.add_space(12.0);
            step_mark(ui, pal, self.ours);
            ui.label(tr("Opens with Ctrl+Shift+Esc"));
        });
    }

    /// The main button, plus "What happens?" with the honest small print behind it.
    fn offer(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        actions: &mut Vec<Action>,
        decline: Option<Action>,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if primary_button(ui, pal, tr("Use as my Task Manager")).clicked() {
                actions.push(self.takeover_action());
            }
            if let Some(decline) = decline
                && ui.button(tr("Not now")).clicked()
            {
                actions.push(decline);
            }
            if ui.link(tr("What happens?")).clicked() {
                self.explain_open = !self.explain_open;
            }
        });
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(tr(
                    "Windows asks for permission first. You can undo this at any time.",
                ))
                .color(pal.text_dim),
            )
            .wrap(),
        );
        if self.explain_open {
            ui.add_space(4.0);
            let lines = [
                tr(
                    "The app is not signed yet, so the permission prompt says \u{201c}Unknown publisher\u{201d}.",
                ),
                tr("The program is copied to Program Files and added to the Start menu."),
                tr("Windows Task Manager itself is not changed."),
                tr("To undo, use Undo in Settings or uninstall."),
            ];
            for (i, line) in lines.into_iter().enumerate() {
                if i == 1 && self.installed {
                    continue; // already there
                }
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 2.0, pal.text_dim);
                    ui.add(egui::Label::new(RichText::new(line).color(pal.text)).wrap());
                });
            }
        }
    }

    /// Quiet confirmation once Ctrl+Shift+Esc is ours, with the way back next to it.
    fn confirmed(&self, ui: &mut Ui, pal: &Palette, actions: &mut Vec<Action>, got_it: bool) {
        split(
            ui,
            40.0,
            |ui| {
                if got_it {
                    // The welcome card only confirms; the way back is in Settings.
                    if primary_button(ui, pal, tr("Got it")).clicked() {
                        actions.push(Action::DismissWelcome);
                    }
                    return;
                }
                if ui
                    .button(tr("Undo"))
                    .on_hover_text(tr("Give Ctrl+Shift+Esc back to Windows Task Manager"))
                    .clicked()
                {
                    actions.push(Action::ReplaceTaskManager(false));
                }
                if !self.installed && ui.button(tr("Install")).clicked() {
                    actions.push(Action::Install);
                }
            },
            |ui| {
                step_mark(ui, pal, true);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(
                            strong(tr("Rust Task Manager is your Task Manager"), 14.5)
                                .color(pal.text),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(self.where_it_goes()).color(pal.text_dim))
                            .truncate(),
                    );
                });
            },
        );
    }

    /// Card on top of the Settings page.
    fn takeover_card(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let done = self.stage() == Stage::Done;
        egui::Frame::new()
            .fill(if done { pal.surface_alt } else { pal.selected })
            .stroke(Stroke::new(
                1.0,
                if done { pal.border } else { pal.selected },
            ))
            .corner_radius(8)
            .inner_margin(if done {
                egui::Margin::symmetric(14, 6)
            } else {
                egui::Margin::symmetric(16, 14)
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                on_card(ui, &pal);
                if done {
                    self.confirmed(ui, &pal, env.actions, false);
                    return;
                }
                let title = if self.stage() == Stage::Installed {
                    tr("One step left")
                } else {
                    tr("Make this your Task Manager")
                };
                ui.label(strong(title, 16.0).color(pal.text));
                ui.add(
                    egui::Label::new(RichText::new(self.where_it_goes()).color(pal.text)).wrap(),
                );
                ui.add_space(4.0);
                self.steps(ui, &pal);
                ui.add_space(8.0);
                self.offer(ui, &pal, env.actions, None);
            });
    }

    /// First-run card on the Processes page: the invitation, and the two things worth knowing.
    pub fn welcome_card(&mut self, ui: &mut Ui, pal: &Palette, actions: &mut Vec<Action>) {
        self.refresh();
        let done = self.stage() == Stage::Done;
        egui::Frame::new()
            .fill(pal.surface_alt)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(16, 12))
            .outer_margin(egui::Margin { left: 6, right: 10, top: 2, bottom: 8 })
            .show(ui, |ui| {
                // Exactly as wide as the page: text wraps instead of pushing the table aside.
                ui.set_width(ui.available_width());
                on_card(ui, pal);
                ui.label(strong(tr("Welcome to Rust Task Manager"), 16.0).color(pal.text));
                if done {
                    self.confirmed(ui, pal, actions, true);
                } else {
                    let line = if self.stage() == Stage::Installed {
                        self.where_it_goes()
                    } else {
                        tr("Make it the Task Manager that opens with Ctrl+Shift+Esc.").to_string()
                    };
                    ui.add(egui::Label::new(RichText::new(line).color(pal.text)).wrap());
                    ui.add_space(6.0);
                    self.offer(ui, pal, actions, Some(Action::DismissWelcome));
                }

                ui.add_space(8.0);
                let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(line.x_range(), line.center().y, Stroke::new(1.0, pal.border));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut on = self.autostart;
                    let toggled = switch(ui, &mut on, pal).changed();
                    let label = ui.add(egui::Label::new(tr("Start with Windows")).sense(Sense::click()));
                    if toggled || label.clicked() {
                        self.autostart = !self.autostart;
                        actions.push(Action::SetAutostart(self.autostart));
                    }
                });
                let dim = |t: &str| egui::Label::new(RichText::new(t).color(pal.text_dim)).wrap();
                ui.add(dim(tr(
                    "The meter sits by the clock. Hidden? Open the ^ menu at the end of the taskbar and drag it onto the taskbar.",
                )));
                ui.add(dim(tr("F1 shows the keyboard shortcuts.")));
            });
    }

    /// One slim line above a page while this is not the Task Manager yet. "Not now" ends it
    /// for good. Returns false when there is nothing to show.
    pub fn reminder(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        actions: &mut Vec<Action>,
        margin: egui::Margin,
    ) -> bool {
        self.refresh();
        if self.stage() == Stage::Done || self.is_expecting() {
            return false;
        }
        egui::Frame::new()
            .fill(pal.selected)
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(12, 5))
            .outer_margin(margin)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                on_card(ui, pal);
                split(
                    ui,
                    30.0,
                    |ui| {
                        if ui.button(tr("Not now")).clicked() {
                            actions.push(Action::DismissTakeoverPrompt);
                        }
                        if primary_button(ui, pal, tr("Use as my Task Manager")).clicked() {
                            actions.push(self.takeover_action());
                        }
                    },
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(tr("Open Rust Task Manager with Ctrl+Shift+Esc?"))
                                    .color(pal.text),
                            )
                            .truncate(),
                        )
                        .on_hover_text(tr(
                            "Windows asks for permission first. You can undo this at any time.",
                        ));
                    },
                );
            });
        true
    }

    // -----------------------------------------------------------------------------------------
    // The page
    // -----------------------------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut Ui, env: &mut Env) {
        self.refresh();
        let pal = env.pal;
        let mut changed = false;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Leave room for the scroll bar, and keep lines short on a wide window.
            ui.set_max_width((ui.available_width() - 14.0).min(PAGE_WIDTH));
            ui.add_space(2.0);
            self.takeover_card(ui, env);

            heading(ui, &pal, tr("General"));
            card(ui, &pal, |rows| {
                let name = |l: Language| if l == Language::System { tr(l.label()) } else { l.label() };
                changed |= rows.choice("language", tr("Language"), &mut env.settings.language, &Language::ALL, name);
                changed |= rows.choice("theme", tr("Theme"), &mut env.settings.theme, &ThemePref::ALL, |t| tr(t.label()));
                changed |= rows.choice("start-page", tr("Start page"), &mut env.settings.default_tab, &Tab::PAGES, |t| {
                    tr(t.title())
                });
                changed |= rows.choice("speed", tr("Update speed"), &mut env.settings.update_speed, &UpdateSpeed::ALL, |s| {
                    tr(s.label())
                });
            });

            heading(ui, &pal, tr("Taskbar meter"));
            let mut taskbar_on = env.settings.taskbar != TaskbarStyle::Off;
            card(ui, &pal, |rows| {
                if rows.toggle(
                    tr("Show live status on the taskbar"),
                    Some(tr("Animated graphs or level bars right on the taskbar. Drag horizontally to reposition, right-click for options.")),
                    &mut taskbar_on,
                ) {
                    if taskbar_on {
                        env.settings.taskbar = self.last_taskbar.unwrap_or(TaskbarStyle::Graph);
                    } else {
                        self.last_taskbar = Some(env.settings.taskbar);
                        env.settings.taskbar = TaskbarStyle::Off;
                    }
                    changed = true;
                }
                rows.enabled = taskbar_on;
                let mut tb_style = if taskbar_on {
                    env.settings.taskbar
                } else {
                    self.last_taskbar.unwrap_or(TaskbarStyle::Graph)
                };
                let tb_styles: Vec<TaskbarStyle> = TaskbarStyle::ALL
                    .into_iter()
                    .filter(|s| *s != TaskbarStyle::Off)
                    .collect();
                if rows.choice("taskbar-style", tr("Taskbar style"), &mut tb_style, &tb_styles, |t| tr(t.label())) {
                    env.settings.taskbar = tb_style;
                    changed = true;
                }
                rows.enabled = true;
                rows.row(
                    tr("Open RTM with"),
                    Some(tr("Choose whether a single click or double click on the taskbar meter or tray icon opens the window.")),
                    false,
                    |ui| {
                        egui::ComboBox::from_id_salt("taskbar-click")
                            .width(CONTROL_WIDTH)
                            .selected_text(tr(env.settings.taskbar_click.label()))
                            .show_ui(ui, |ui| {
                                for opt in TaskbarClickAction::ALL {
                                    changed |= ui
                                        .selectable_value(
                                            &mut env.settings.taskbar_click,
                                            opt,
                                            tr(opt.label()),
                                        )
                                        .changed();
                                }
                            });
                    },
                );
                rows.enabled = taskbar_on;
                rows.row(
                    tr("Taskbar position"),
                    Some(tr(
                        "Dock on the far right (next to the system tray) or far left of the taskbar. Drag horizontally to fine-tune.",
                    )),
                    false,
                    |ui| {
                        let prev_dock = env.settings.taskbar_dock;
                        egui::ComboBox::from_id_salt("taskbar-dock")
                            .width(CONTROL_WIDTH)
                            .selected_text(tr(env.settings.taskbar_dock.label()))
                            .show_ui(ui, |ui| {
                                for opt in TaskbarDock::ALL {
                                    if ui
                                        .selectable_value(
                                            &mut env.settings.taskbar_dock,
                                            opt,
                                            tr(opt.label()),
                                        )
                                        .changed()
                                    {
                                        if env.settings.taskbar_dock != prev_dock {
                                            env.settings.taskbar_offset_x = 0;
                                        }
                                        changed = true;
                                    }
                                }
                            });
                        if env.settings.taskbar_offset_x != 0 && ui.button(tr("Reset")).clicked() {
                            env.settings.taskbar_offset_x = 0;
                            changed = true;
                        }
                    },
                );

                rows.row(
                    tr("Displayed metrics"),
                    Some(tr("Choose which resources appear on the taskbar status bar.")),
                    false,
                    |ui| {
                        // `rows.row` lays controls out right-to-left, so emit chips in reverse
                        // order to keep visual order Network -> CPU -> GPU -> Memory -> Disk
                        // cleanly right-aligned without colliding with the left label.
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let m = &mut env.settings.meter_metrics;
                        changed |= metric_chip(ui, &pal, tr("Disk"), pal.disk, &mut m.disk);
                        changed |= metric_chip(ui, &pal, tr("Memory"), pal.memory, &mut m.memory);
                        changed |= metric_chip(ui, &pal, "GPU", pal.gpu, &mut m.gpu);
                        changed |= metric_chip(ui, &pal, "CPU", pal.cpu, &mut m.cpu);
                        changed |= metric_chip(ui, &pal, tr("Network"), pal.network, &mut m.network);
                    },
                );

                rows.enabled = true;
                rows.row(
                    tr("Regular font"),
                    Some(tr("Font family for body text and taskbar labels. Defaults to Microsoft YaHei UI.")),
                    false,
                    |ui| {
                        let current =
                            crate::taskbar::canonical_gdi_face(&env.settings.font_family)
                                .to_string();
                        egui::ComboBox::from_id_salt("font-family")
                            .width(CONTROL_WIDTH)
                            .selected_text(&current)
                            .height(260.0)
                            .show_ui(ui, |ui| {
                                for face in crate::taskbar::available_fonts() {
                                    if ui
                                        .selectable_label(current.eq_ignore_ascii_case(face), face)
                                        .clicked()
                                    {
                                        env.settings.font_family = face.clone();
                                        changed = true;
                                    }
                                }
                            });
                        if !current.eq_ignore_ascii_case(DEFAULT_FONT_FAMILY)
                            && ui.button(tr("Reset")).clicked()
                        {
                            env.settings.font_family = DEFAULT_FONT_FAMILY.to_string();
                            changed = true;
                        }
                    },
                );
                changed |= rows.choice(
                    "font-weight",
                    tr("Regular font weight"),
                    &mut env.settings.font_weight,
                    &FontWeight::ALL,
                    |w| tr(w.label()),
                );
                rows.row(
                    tr("Bold font"),
                    Some(tr("Font family for headings, emphasis, and taskbar values. Defaults to following the regular font.")),
                    false,
                    |ui| {
                        let has_custom_bold = !env.settings.bold_font_family.trim().is_empty();
                        let current_bold = if has_custom_bold {
                            crate::taskbar::canonical_gdi_face(&env.settings.bold_font_family)
                                .to_string()
                        } else {
                            tr("Same as regular font").to_string()
                        };
                        egui::ComboBox::from_id_salt("bold-font-family")
                            .width(CONTROL_WIDTH)
                            .selected_text(&current_bold)
                            .height(260.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(!has_custom_bold, tr("Same as regular font"))
                                    .clicked()
                                {
                                    env.settings.bold_font_family.clear();
                                    changed = true;
                                }
                                for face in crate::taskbar::available_fonts() {
                                    if ui
                                        .selectable_label(
                                            has_custom_bold
                                                && current_bold.eq_ignore_ascii_case(face),
                                            face,
                                        )
                                        .clicked()
                                    {
                                        env.settings.bold_font_family = face.clone();
                                        changed = true;
                                    }
                                }
                            });
                        if has_custom_bold && ui.button(tr("Reset")).clicked() {
                            env.settings.bold_font_family.clear();
                            changed = true;
                        }
                    },
                );
                const BOLD_WEIGHT_OPTS: [Option<FontWeight>; 6] = [
                    None,
                    Some(FontWeight::Light),
                    Some(FontWeight::Regular),
                    Some(FontWeight::Medium),
                    Some(FontWeight::Semibold),
                    Some(FontWeight::Bold),
                ];
                changed |= rows.choice(
                    "bold-font-weight",
                    tr("Bold font weight"),
                    &mut env.settings.bold_font_weight,
                    &BOLD_WEIGHT_OPTS,
                    |w| match w {
                        None => tr("Auto"),
                        Some(weight) => tr(weight.label()),
                    },
                );
                rows.enabled = taskbar_on;
                rows.row(tr("Font size"), None, false, |ui| {
                    let cur_sz = env.settings.taskbar_font_size.clamp(10, 15);
                    egui::ComboBox::from_id_salt("taskbar-font-size")
                        .width(CONTROL_WIDTH)
                        .selected_text(format!("{cur_sz} px"))
                        .show_ui(ui, |ui| {
                            for sz in TASKBAR_FONT_SIZES {
                                if ui
                                    .selectable_value(
                                        &mut env.settings.taskbar_font_size,
                                        sz,
                                        format!("{sz} px"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });

                let preview_font = FontSpec::from_settings(env.settings);
                rows.line();
                self.taskbar_preview(
                    rows.ui,
                    &pal,
                    env.snap,
                    tb_style,
                    env.settings.meter_metrics,
                    &preview_font,
                    taskbar_on,
                );
            });

            heading(ui, &pal, tr("Behavior"));
            card(ui, &pal, |rows| {
                let mut autostart = self.autostart;
                if rows.toggle(tr("Start with Windows"), None, &mut autostart) {
                    self.autostart = autostart;
                    env.actions.push(Action::SetAutostart(autostart));
                }
                changed |= rows.toggle(
                    tr("Keep running when the window is closed"),
                    Some(tr("The window reopens instantly from the meter. Ctrl+Q quits completely.")),
                    &mut env.settings.close_to_tray,
                );
                changed |= rows.toggle(tr("Always on top"), None, &mut env.settings.always_on_top);
                changed |= rows.toggle(
                    tr("Confirm before ending a process"),
                    Some(tr("Applies to \u{201c}End process\u{201d} on the Details page.")),
                    &mut env.settings.confirm_end_process,
                );
            });

            ui.add_space(16.0);
            let toggled = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let arrow = chevron(ui, self.advanced_open, &pal);
                    let label = ui.add(egui::Label::new(strong(tr("Advanced"), 13.5).color(pal.text)).sense(Sense::click()));
                    arrow || label.clicked()
                })
                .inner;
            if toggled {
                self.advanced_open = !self.advanced_open;
            }
            ui.add_space(2.0);
            if self.advanced_open {
                changed |= self.advanced(ui, env);
            }

            heading(ui, &pal, tr("About"));
            card(ui, &pal, |rows| {
                rows.value(&trf("Rust Task Manager {0}", &[&env!("CARGO_PKG_VERSION")]), "");
                rows.line();
                let ui = &mut *rows.ui;
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    if ui.button(tr("Keyboard shortcuts")).on_hover_text("F1").clicked() {
                        env.actions.push(Action::ShowShortcuts);
                    }
                    if ui.button(tr("Show tips again")).clicked() {
                        env.actions.push(Action::ShowWelcome);
                    }
                    if ui.button(tr("Quit")).on_hover_text(tr("Close the window and the taskbar meter (Ctrl+Q)")).clicked() {
                        env.actions.push(Action::Quit);
                    }
                });
                ui.add_space(8.0);
            });
            ui.add_space(16.0);
        });

        if changed {
            env.actions.push(Action::SettingsChanged);
        }
    }

    /// Live preview that renders directly via the taskbar overlay's own pixel renderer.
    #[allow(clippy::too_many_arguments)]
    fn taskbar_preview(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        snap: &crate::model::Snapshot,
        style: TaskbarStyle,
        metrics: crate::settings::MeterMetrics,
        font: &FontSpec,
        enabled: bool,
    ) {
        ui.add_space(8.0);
        ui.label(RichText::new(tr("Preview")).size(12.0).color(pal.text_dim));
        ui.add_space(5.0);

        let light_tb = crate::taskbar::is_light_taskbar();
        let (strip_bg, strip_border, strip_top) = if light_tb {
            (
                Color32::from_rgb(0xe8, 0xec, 0xf2),
                Color32::from_rgb(0xcd, 0xd4, 0xde),
                Color32::from_rgb(0xf6, 0xf8, 0xfb),
            )
        } else {
            (
                Color32::from_rgb(0x1b, 0x1e, 0x24),
                Color32::from_rgb(0x31, 0x36, 0x40),
                Color32::from_rgb(0x2a, 0x2f, 0x38),
            )
        };

        let strip_w = ui.available_width().max(120.0);
        let strip_h = 52.0;
        let (strip_rect, _resp) = ui.allocate_exact_size(vec2(strip_w, strip_h), Sense::hover());
        let p = ui.painter();
        p.rect_filled(strip_rect, CornerRadius::same(6), strip_bg);
        p.hline(
            (strip_rect.left() + 6.0)..=(strip_rect.right() - 6.0),
            strip_rect.top() + 1.0,
            Stroke::new(1.0, strip_top),
        );
        p.rect_stroke(
            strip_rect,
            CornerRadius::same(6),
            Stroke::new(1.0, strip_border),
            StrokeKind::Inside,
        );

        if !metrics.any() {
            let msg_col = if light_tb {
                Color32::from_rgb(0x50, 0x56, 0x60)
            } else {
                Color32::from_rgb(0x9a, 0xa2, 0xae)
            };
            p.text(
                strip_rect.center(),
                Align2::CENTER_CENTER,
                tr("Select at least one metric to display."),
                FontId::proportional(12.0),
                msg_col,
            );
            ui.add_space(10.0);
            return;
        }

        let scale = ui.ctx().pixels_per_point().clamp(1.0, 3.0);
        let scale_x100 = (scale * 100.0).round() as u32;
        let hovered = enabled && ui.rect_contains_pointer(strip_rect);
        let key = PreviewKey {
            seq: snap.seq,
            style,
            metrics: metrics.to_bits(),
            font: font.clone(),
            light_tb,
            hovered,
            scale_x100,
        };
        if self.preview_key.as_ref() != Some(&key) || self.preview_tex.is_none() {
            let (w, h, rgba) = crate::taskbar::render_preview_rgba(
                style, metrics, font, snap, light_tb, hovered, scale,
            );
            let image = egui::ColorImage::from_rgba_premultiplied([w, h], &rgba);
            match &mut self.preview_tex {
                Some(tex) => tex.set(image, TextureOptions::LINEAR),
                None => {
                    self.preview_tex = Some(ui.ctx().load_texture(
                        "taskbar-live-preview",
                        image,
                        TextureOptions::LINEAR,
                    ));
                }
            }
            self.preview_key = Some(key);
        }

        if let Some(tex) = &self.preview_tex {
            let [px_w, px_h] = tex.size();
            let mut draw_size = vec2(px_w as f32 / scale, px_h as f32 / scale);
            let max_w = (strip_rect.width() - 16.0).max(32.0);
            let max_h = (strip_rect.height() - 6.0).max(20.0);
            if draw_size.x > max_w || draw_size.y > max_h {
                let fit = (max_w / draw_size.x).min(max_h / draw_size.y);
                draw_size *= fit;
            }
            let img_rect = Rect::from_center_size(strip_rect.center(), draw_size);
            let tint = if enabled {
                Color32::WHITE
            } else {
                Color32::from_white_alpha(120)
            };
            p.image(
                tex.id(),
                img_rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                tint,
            );
        }
        ui.add_space(10.0);
    }

    /// Things most people never need: what the program costs, and the installation details.
    fn advanced(&mut self, ui: &mut Ui, env: &mut Env) -> bool {
        let pal = env.pal;
        let mut changed = false;
        card(ui, &pal, |rows| {
            changed |= rows.toggle(
                tr("Monitor GPU usage"),
                Some(tr(
                    "The most expensive counters. Switch off to save a little more.",
                )),
                &mut env.settings.monitor_gpu,
            );
            changed |= rows.toggle(
                tr("Hardware acceleration"),
                Some(tr(
                    "Use GPU rendering for the window. Turn off to use software rendering (takes effect after restart).",
                )),
                &mut env.settings.hardware_acceleration,
            );
            if let Some(renderer) = crate::graphics::active_renderer() {
                rows.value(tr("Graphics renderer"), &renderer);
            }

            let snap = env.snap;
            let t = &snap.timings;
            let cost = trf(
                "{0} ms, average {1} ms",
                &[&format!("{:.2}", t.total_ms), &format!("{:.2}", t.avg_ms)],
            );
            let mut open = self.timings_open;
            let label = rows.row(
                tr("Refresh cost"),
                Some(tr("How long one refresh of all data takes.")),
                true,
                |ui| {
                    if chevron(ui, open, &pal) {
                        open = !open;
                    }
                    ui.label(RichText::new(cost).color(pal.text_dim));
                },
            );
            if label.clicked() {
                open = !open;
            }
            self.timings_open = open;
            if open {
                let ui = &mut *rows.ui;
                let small = |text: String, color| RichText::new(text).color(color).size(12.5);
                egui::Grid::new("timings")
                    .num_columns(2)
                    .spacing([24.0, 3.0])
                    .show(ui, |ui| {
                        for (name, ms) in &t.parts {
                            ui.label(small(name.to_string(), pal.text_dim));
                            ui.label(small(format!("{ms:.3} ms"), pal.text));
                            ui.end_row();
                        }
                        ui.label(small(tr("Redraws").to_string(), pal.text_dim));
                        let fps =
                            FRAMES_PER_SEC.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0;
                        ui.label(small(
                            trf("{0} per second", &[&format!("{fps:.1}")]),
                            pal.text,
                        ));
                        ui.end_row();
                        if let Some(me) = snap.procs.iter().find(|p| p.pid == std::process::id()) {
                            ui.label(small(tr("This program").to_string(), pal.text_dim));
                            ui.label(small(
                                trf(
                                    "{0}% CPU, {1} MB, {2} threads",
                                    &[
                                        &format!("{:.1}", me.cpu),
                                        &format!("{:.1}", me.mem as f64 / 1048576.0),
                                        &me.threads,
                                    ],
                                ),
                                pal.text,
                            ));
                            ui.end_row();
                        }
                        if t.pending_details > 0 {
                            ui.label(small(
                                tr("Details still being read").to_string(),
                                pal.text_dim,
                            ));
                            ui.label(small(trf("{0} processes", &[&t.pending_details]), pal.text));
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
            }

            if env.elevated {
                rows.value(tr("Running as administrator"), tr("Yes"));
            } else if rows.action(
                tr("Administrator rights"),
                Some(tr("Needed for per-process network use, ending protected processes and changing services.")),
                tr("Restart as administrator"),
            ) {
                env.actions.push(Action::RestartElevated);
            }

            // Registering a loose rtm.exe is only offered where it cannot clash with an
            // installed copy.
            if !self.ours
                && (self.installed_copy || !self.installed)
                && rows.action(
                    tr("Ctrl+Shift+Esc without installing"),
                    Some(tr(
                        "Opens this rtm.exe. Keep the file where it is afterwards.",
                    )),
                    tr("Take over"),
                )
            {
                env.actions.push(Action::ReplaceTaskManager(true));
            }
            if self.installed
                && rows.action(
                    tr("Remove from this PC"),
                    Some(tr("Windows Task Manager becomes the Task Manager again.")),
                    tr("Uninstall"),
                )
            {
                env.actions.push(Action::Uninstall);
            }
        });
        changed
    }
}

// ---------------------------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------------------------

/// Controls on a tinted card need a fill that differs from the card.
fn on_card(ui: &mut Ui, pal: &Palette) {
    let w = &mut ui.visuals_mut().widgets;
    w.inactive.weak_bg_fill = pal.surface;
    w.inactive.bg_fill = pal.surface;
}

/// Toggle chip with a coloured resource dot for selecting displayed taskbar metrics.
/// Uses an exact self-contained allocation so it aligns cleanly in both LTR and RTL rows.
fn metric_chip(ui: &mut Ui, pal: &Palette, label: &str, color: Color32, on: &mut bool) -> bool {
    let text_col = if *on { pal.text } else { pal.text_dim };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), text_col);
    let pad_x = 8.0;
    let dot_r = 3.2;
    let dot_d = dot_r * 2.0;
    let gap = 5.0;
    let chip_w = (pad_x + dot_d + gap + galley.size().x + pad_x).ceil();
    let chip_h = 24.0;

    let (rect, resp) = ui.allocate_exact_size(vec2(chip_w, chip_h), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if *on {
            color.gamma_multiply(if pal.dark {
                if resp.hovered() { 0.32 } else { 0.24 }
            } else if resp.hovered() {
                0.22
            } else {
                0.16
            })
        } else if resp.hovered() {
            pal.hover
        } else {
            pal.surface
        };
        let border = if *on { color } else { pal.border };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(12), fill);
        p.rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        p.circle_filled(
            pos2(rect.left() + pad_x + dot_r, rect.center().y),
            dot_r,
            if *on { color } else { pal.axis },
        );
        p.galley(
            pos2(
                rect.left() + pad_x + dot_d + gap,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            text_col,
        );
    }
    if resp.clicked() {
        *on = !*on;
        true
    } else {
        false
    }
}

fn heading(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.add_space(16.0);
    ui.label(strong(text, 13.5).color(pal.text));
    ui.add_space(6.0);
}

/// Lay `right` out against the right edge and give `left` whatever width remains, so that a
/// long text is cut short instead of pushing the controls out of the card.
fn split(ui: &mut Ui, height: f32, right: impl FnOnce(&mut Ui), left: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), height),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_height(height);
            right(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), left);
        },
    );
}

/// A group of settings on one rounded surface.
fn card(ui: &mut Ui, pal: &Palette, add: impl FnOnce(&mut Rows)) {
    egui::Frame::new()
        .fill(pal.surface_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(14, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            on_card(ui, pal);
            add(&mut Rows {
                ui,
                pal: *pal,
                first: true,
                enabled: true,
            });
        });
}

/// The rows of a card, separated by hairlines.
struct Rows<'a> {
    ui: &'a mut Ui,
    pal: Palette,
    first: bool,
    /// Rows added while this is false are shown greyed out.
    enabled: bool,
}

impl Rows<'_> {
    /// Hairline between two rows.
    fn line(&mut self) {
        if !self.first {
            let (rect, _) = self
                .ui
                .allocate_exact_size(vec2(self.ui.available_width(), 1.0), Sense::hover());
            self.ui.painter().hline(
                rect.x_range(),
                rect.center().y,
                Stroke::new(1.0, self.pal.border),
            );
        }
        self.first = false;
    }

    /// One setting: its name (and "?" explanation) on the left, `control` on the right.
    /// Returns the response of the name, which is clickable when `clickable`.
    fn row(
        &mut self,
        label: &str,
        help: Option<&str>,
        clickable: bool,
        control: impl FnOnce(&mut Ui),
    ) -> Response {
        self.line();
        let pal = self.pal;
        let enabled = self.enabled;
        let mut name = None;
        split(
            self.ui,
            ROW_HEIGHT,
            |ui| {
                ui.add_enabled_ui(enabled, control);
            },
            |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    let room = ui.available_width() - if help.is_some() { 30.0 } else { 6.0 };
                    let sense = if clickable {
                        Sense::click()
                    } else {
                        Sense::hover()
                    };
                    name = Some(
                        ui.scope(|ui| {
                            ui.set_max_width(room.max(40.0));
                            ui.add(
                                egui::Label::new(RichText::new(label).color(pal.text))
                                    .truncate()
                                    .sense(sense),
                            )
                        })
                        .inner,
                    );
                });
                if let Some(help) = help {
                    help_mark(ui, &pal, help);
                }
            },
        );
        name.expect("the row was laid out")
    }

    /// On / off. Returns true when it was switched.
    fn toggle(&mut self, label: &str, help: Option<&str>, on: &mut bool) -> bool {
        let pal = self.pal;
        let mut changed = false;
        let mut value = *on;
        let name = self.row(label, help, true, |ui| {
            changed = switch(ui, &mut value, &pal).changed();
        });
        if name.clicked() && !changed {
            value = !value;
            changed = true;
        }
        *on = value;
        changed
    }

    /// One of a few named options. Returns true when another one was picked.
    fn choice<T: Copy + PartialEq>(
        &mut self,
        id: &str,
        label: &str,
        value: &mut T,
        options: &[T],
        name: impl Fn(T) -> &'static str,
    ) -> bool {
        let mut changed = false;
        self.row(label, None, false, |ui| {
            egui::ComboBox::from_id_salt(id)
                .width(CONTROL_WIDTH)
                .selected_text(name(*value))
                .show_ui(ui, |ui| {
                    for option in options {
                        changed |= ui.selectable_value(value, *option, name(*option)).changed();
                    }
                });
        });
        changed
    }

    /// Something to read, not to change.
    fn value(&mut self, label: &str, text: &str) {
        let pal = self.pal;
        self.row(label, None, false, |ui| {
            ui.label(RichText::new(text).color(pal.text_dim));
        });
    }

    /// A row whose control is a button. Returns true when it was pressed.
    fn action(&mut self, label: &str, help: Option<&str>, button: &str) -> bool {
        let mut clicked = false;
        self.row(label, help, false, |ui| {
            clicked = ui.button(button).clicked();
        });
        clicked
    }
}
