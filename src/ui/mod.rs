//! Thin multi-tab `egui` desktop shell for KotOR Patcher Suite.
//!
//! All domain workflows, **Game Installation** lifecycle, derived badges, and gating rules live in
//! [`crate::desktop::DesktopState`]; this module owns only `egui` rendering, the live path input
//! draft buffer, native OS folder picker invocation, and `--screenshot` viewport capture.

mod diagnostics;
mod pazaak;
mod stability;
pub mod theme;
mod widescreen;

pub use crate::desktop::Tab;

use crate::desktop::{DesktopState, QuickInstallSummary};
use crate::folder_picker;
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct SuiteApp {
    state: DesktopState,
    game_dir_input: String,
    screenshot: Option<(PathBuf, u64)>,
    frame: u64,
    captured: Arc<Mutex<Option<Arc<egui::ColorImage>>>>,
    requested: bool,
}

impl SuiteApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_game: Option<String>,
        initial_tab: Option<Tab>,
        screenshot: Option<(PathBuf, u64)>,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        let state = DesktopState::new(initial_game, initial_tab, screenshot.is_some());
        let game_dir_input = state.game_dir().to_string();
        Self {
            state,
            game_dir_input,
            screenshot,
            frame: 0,
            captured: Arc::new(Mutex::new(None)),
            requested: false,
        }
    }

    fn sync_game_dir_input(&mut self) {
        self.game_dir_input = self.state.game_dir().to_string();
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some((path, at)) = self.screenshot.clone() else { return };
        self.frame += 1;
        ctx.request_repaint();
        if self.frame >= at && !self.requested {
            self.requested = true;
            let slot = self.captured.clone();
            ctx.request_screenshot(move |img| {
                if let Ok(mut s) = slot.lock() {
                    *s = Some(img);
                }
            });
        }
        let taken = self.captured.lock().ok().and_then(|mut s| s.take());
        if let Some(img) = taken {
            if let Err(e) = save_png(&path, &img) {
                eprintln!("Couldn't save screenshot: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for SuiteApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.screenshot_step(&ctx);

        // --- Top header bar ---
        egui::Panel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                self.draw_header(ui);
            });

        // --- Persistent bottom activity banner (when messages exist) ---
        if !self.state.activity_notes().is_empty() {
            let mut dismiss = false;
            egui::Panel::bottom("activity")
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_SURFACE)
                        .stroke(Stroke::new(1.0, theme::BORDER))
                        .inner_margin(Margin::symmetric(16, 8)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            for n in self.state.activity_notes() {
                                theme::status_line(ui, n.ok, &n.text);
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.state.dismiss_notes();
            }
        }

        // --- Left navigation rail ---
        egui::Panel::left("nav")
            .exact_size(248.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::same(12)),
            )
            .show(ui, |ui| {
                self.draw_nav_rail(ui);
            });

        // --- Main content area ---
        let active_tab = self.state.active_tab();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG_DEEP).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt(("main_scroll", active_tab as u8)).show(ui, |ui| {
                    match active_tab {
                        Tab::Widescreen => widescreen::show(&mut self.state, ui),
                        Tab::Pazaak => pazaak::show(&mut self.state, ui),
                        Tab::Stability => stability::show(&mut self.state, ui),
                        Tab::Diagnostics => diagnostics::show(&mut self.state, ui),
                    }
                });
            });
    }
}

impl SuiteApp {
    fn draw_header(&mut self, ui: &mut egui::Ui) {
        let header_badge = self.state.header_badge();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("KotOR Patcher Suite").size(20.0).strong().color(theme::GOLD));
                    ui.add_space(6.0);
                    theme::pill(ui, &header_badge.text, theme::tone_color(header_badge.tone));
                });
                ui.label(
                    RichText::new("Widescreen, Edge-Anchored HUD, Pazaak & OpenGL Stability for swkotor.exe v1.03")
                        .size(12.0)
                        .color(theme::MUTED),
                );
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Refresh")
                    .on_hover_text("Re-read swkotor.exe, base GUI archives, Override/, swkotor.ini, and NVIDIA Driver Profile")
                    .clicked()
                {
                    self.state.refresh_all(&self.game_dir_input);
                    self.sync_game_dir_input();
                }
                if ui
                    .button("Browse…")
                    .on_hover_text("Select your Star Wars: Knights of the Old Republic folder")
                    .clicked()
                    && let Some(folder) = folder_picker::pick_folder("Select KotOR game folder (containing swkotor.exe)")
                {
                    self.state.open_game_dir(&folder.to_string_lossy());
                    self.sync_game_dir_input();
                }
                if self.state.detected_dirs().len() > 1 {
                    let mut chosen: Option<String> = None;
                    egui::ComboBox::from_id_salt("detected_installs")
                        .selected_text("Detected")
                        .width(92.0)
                        .show_ui(ui, |ui| {
                            let current = self.state.game_dir();
                            for d in self.state.detected_dirs() {
                                if ui.selectable_label(current.eq_ignore_ascii_case(d), d).clicked() {
                                    chosen = Some(d.clone());
                                }
                            }
                        });
                    if let Some(dir) = chosen {
                        self.state.open_game_dir(&dir);
                        self.sync_game_dir_input();
                    }
                }
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.game_dir_input)
                        .hint_text(r"Path to KotOR folder (e.g. E:\Games\KotOR)")
                        .desired_width(290.0),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.state.open_game_dir(&self.game_dir_input);
                    self.sync_game_dir_input();
                }
                ui.label(RichText::new("Game folder").size(12.5).color(theme::MUTED));
            });
        });
    }

    fn draw_nav_rail(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("MODULES").size(11.0).strong().color(theme::MUTED));
        ui.add_space(4.0);

        let active_tab = self.state.active_tab();
        let nav_items = self.state.nav_badges();
        let mut clicked_tab: Option<Tab> = None;

        for (tab, badge) in nav_items {
            let selected = active_tab == tab;
            let fill = if selected { theme::BG_CARD_ALT } else { egui::Color32::TRANSPARENT };
            let stroke = if selected {
                Stroke::new(1.0, theme::GOLD_DIM)
            } else {
                Stroke::new(1.0, egui::Color32::TRANSPARENT)
            };
            let frame = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 9));

            let resp = frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tab.title())
                                .size(13.5)
                                .strong()
                                .color(if selected { theme::GOLD } else { theme::TEXT }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::pill(ui, &badge.text, theme::tone_color(badge.tone));
                        });
                    });
                    ui.label(RichText::new(tab.subtitle()).size(11.5).color(theme::MUTED));
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                clicked_tab = Some(tab);
            }
            ui.add_space(4.0);
        }
        if let Some(tab) = clicked_tab {
            self.state.select_tab(tab);
        }

        let quick = self.state.quick_actions();
        let mut toggled_pazaak: Option<bool> = None;
        let mut trigger_apply_suite = false;
        let mut trigger_full_undo = false;

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            theme::sub_card().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("SUITE QUICK ACTIONS").size(11.0).strong().color(theme::MUTED));
                    ui.add_space(4.0);

                    match &quick.summary {
                        QuickInstallSummary::Ready {
                            exe_backup_protected,
                            ini_backup_preserved,
                            checksum_valid,
                        } => {
                            let backup_txt = if *exe_backup_protected {
                                "Exe backup: protected"
                            } else {
                                "Exe backup: created on first patch"
                            };
                            ui.label(RichText::new(backup_txt).size(11.5).color(theme::MUTED));
                            if *ini_backup_preserved {
                                ui.label(
                                    RichText::new("INI backup: preserved (kept on Undo)")
                                        .size(11.5)
                                        .color(theme::MUTED),
                                );
                            }
                            ui.label(
                                RichText::new(format!(
                                    "PE checksum: {}",
                                    if *checksum_valid { "valid" } else { "needs update" }
                                ))
                                .size(11.5)
                                .color(if *checksum_valid { theme::OK } else { theme::WARN }),
                            );
                        }
                        QuickInstallSummary::Unavailable(e) => {
                            ui.label(RichText::new(e).size(11.5).color(theme::WARN));
                        }
                    }

                    ui.add_space(4.0);
                    let mut include_pazaak = quick.include_pazaak_in_suite;
                    if ui
                        .checkbox(&mut include_pazaak, "Include Pazaak in Apply Suite")
                        .on_hover_text("When checked, Apply Suite enables both Widescreen and Pazaak patches together.")
                        .changed()
                    {
                        toggled_pazaak = Some(include_pazaak);
                    }
                    ui.add_space(6.0);

                    let (w, h) = quick.selected_size;
                    if ui
                        .add_enabled(
                            quick.can_apply_suite,
                            theme::primary_button(&format!("Apply Suite ({w}×{h})"), ui.available_width()),
                        )
                        .on_hover_text("Applies Widescreen patches, Override HUD (or removes it for Built-in HUD sizes), swkotor.ini, plus Pazaak and opted-in stability patches.")
                        .clicked()
                    {
                        trigger_apply_suite = true;
                    }
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(quick.can_undo, theme::danger_button("Undo Everything", ui.available_width()))
                        .on_hover_text("Restores all binary patches back to stock swkotor.exe and removes suite-owned Override HUD files.")
                        .clicked()
                    {
                        trigger_full_undo = true;
                    }
                });
            });
        });

        if let Some(include) = toggled_pazaak {
            self.state.set_include_pazaak_in_suite(include);
        }
        if trigger_apply_suite {
            self.state.apply_suite();
        }
        if trigger_full_undo {
            self.state.full_undo();
        }
    }
}

fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let [w, h] = img.size;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for p in &img.pixels {
        rgba.extend_from_slice(&p.to_array());
    }
    image::save_buffer(path, &rgba, w as u32, h as u32, image::ColorType::Rgba8).map_err(|e| e.to_string())
}
