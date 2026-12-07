//! Multi-tab desktop UI shell for KotOR Patcher Suite.

mod diagnostics;
mod pazaak;
mod stability;
pub mod theme;
mod widescreen;

use crate::diagnose;
use crate::display::{self, Mode};
use crate::folder_picker;
use crate::hud;
use crate::ini::{self, ScreenSettings};
use crate::nvidia;
use crate::patch::{self, ExeReport, PatchId};
use crate::prefs;
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Common GOG, Steam, and retail installation paths scanned automatically.
const LIKELY_FOLDERS: &[&str] = &[
    r"E:\Games\KotOR REA",
    r"E:\Games\GOG\Star Wars - KotOR",
    r"C:\GOG Games\Star Wars - KotOR",
    r"C:\Program Files (x86)\GOG Galaxy\Games\Star Wars - KotOR",
    r"C:\Program Files (x86)\Steam\steamapps\common\swkotor",
    r"C:\Program Files (x86)\LucasArts\SWKotOR",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Widescreen,
    Pazaak,
    Stability,
    Diagnostics,
}

impl Tab {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "widescreen" | "hud" => Some(Self::Widescreen),
            "pazaak" => Some(Self::Pazaak),
            "stability" | "driver" | "nvidia" => Some(Self::Stability),
            "diagnostics" | "patches" | "crash" => Some(Self::Diagnostics),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Widescreen => "Widescreen & HUD",
            Self::Pazaak => "Pazaak Fixes",
            Self::Stability => "Stability & Driver",
            Self::Diagnostics => "Diagnostics & Patches",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Widescreen => "Resolution, refresh rate & dynamic HUD",
            Self::Pazaak => "Fair turn order & fresh RNG seeding",
            Self::Stability => "NVIDIA OpenGL, 4 GB LAA & focus fixes",
            Self::Diagnostics => "Full patch map, input & crash log",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewMode {
    Before,
    After,
}

#[derive(Clone)]
pub(crate) struct Note {
    pub ok: bool,
    pub text: String,
}

pub struct SuiteApp {
    pub(crate) active_tab: Tab,
    pub(crate) game_dir: String,
    pub(crate) detected_dirs: Vec<String>,
    pub(crate) report: Option<Result<ExeReport, String>>,
    pub(crate) modes: Vec<Mode>,
    pub(crate) desktop: Option<(u32, u32, u32)>,
    pub(crate) selected: (u32, u32),
    pub(crate) refresh: u32,
    pub(crate) fullscreen: bool,
    pub(crate) only_wide: bool,
    pub(crate) preview: PreviewMode,
    pub(crate) base_rects: Option<Result<Vec<(String, [i32; 4])>, String>>,
    pub(crate) fitted: Option<((u32, u32), Result<Vec<(String, [i32; 4])>, String>)>,
    pub(crate) hud_installed_for: Option<String>,
    pub(crate) play_with: Vec<String>,
    pub(crate) include_pazaak_in_suite: bool,
    pub(crate) nvidia: Option<Result<nvidia::Status, String>>,
    pub(crate) crash_items: Vec<diagnose::Item>,
    pub(crate) crash_notes: Vec<Note>,
    pub(crate) activity_notes: Vec<Note>,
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
        let detected_dirs = detect_installs();
        let game_dir = initial_game
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                prefs::load_last_game_dir().filter(|d| Path::new(d).join("swkotor.exe").exists())
            })
            .or_else(|| detected_dirs.first().cloned())
            .unwrap_or_default();

        let modes = display::list_modes();
        let desktop = display::current_mode();
        let has_wide = modes.iter().any(|m| m.is_widescreen());

        let mut app = Self {
            active_tab: initial_tab.unwrap_or(Tab::Widescreen),
            game_dir,
            detected_dirs,
            report: None,
            modes,
            desktop,
            selected: (1920, 1080),
            refresh: display::SAFE_HZ,
            fullscreen: true,
            only_wide: has_wide,
            preview: PreviewMode::After,
            base_rects: None,
            fitted: None,
            hud_installed_for: None,
            play_with: prefs::load_play_with(),
            include_pazaak_in_suite: true,
            nvidia: Some(nvidia::read_status()),
            crash_items: Vec::new(),
            crash_notes: Vec::new(),
            activity_notes: Vec::new(),
            screenshot,
            frame: 0,
            captured: Arc::new(Mutex::new(None)),
            requested: false,
        };
        app.refresh_game();
        app.pick_default_size();
        app
    }

    pub(crate) fn exe_path(&self) -> PathBuf {
        let p = PathBuf::from(self.game_dir.trim());
        if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("swkotor.exe")) {
            p
        } else {
            p.join("swkotor.exe")
        }
    }

    pub(crate) fn game_root(&self) -> PathBuf {
        let p = PathBuf::from(self.game_dir.trim());
        if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("swkotor.exe")) {
            p.parent().map(Path::to_path_buf).unwrap_or(p)
        } else {
            p
        }
    }

    pub(crate) fn ini_path(&self) -> PathBuf {
        self.game_root().join("swkotor.ini")
    }

    pub(crate) fn refresh_game(&mut self) {
        let exe = self.exe_path();
        let root = self.game_root();
        if self.game_dir.trim().is_empty() || !exe.is_file() {
            self.report = Some(Err("No swkotor.exe found in this folder.".into()));
            self.base_rects = None;
            self.fitted = None;
            self.hud_installed_for = None;
            return;
        }
        if self.screenshot.is_none() {
            prefs::save_last_game_dir(&root.to_string_lossy());
        }
        self.report = Some(patch::inspect(&exe));
        self.base_rects = Some(hud::base_rects(&root));
        self.fitted = None;
        self.hud_installed_for = hud::installed_for(&root);
        self.run_quick_check();
        self.record_history();
    }

    pub(crate) fn run_quick_check(&mut self) {
        let (large, any_patched) = match &self.report {
            Some(Ok(r)) => (
                r.state(PatchId::LargeAddressAware).is_applied(),
                r.total_applied() > 0,
            ),
            _ => (false, false),
        };
        self.crash_items = diagnose::quick_check(large, ini::hud_in_screenshots(&self.ini_path()), any_patched);
    }

    fn record_history(&self) {
        if self.screenshot.is_some() {
            return;
        }
        let Some(Ok(r)) = &self.report else { return };
        let mut on: Vec<&str> = Vec::new();
        for &id in patch::ALL_PATCH_IDS {
            if r.state(id).is_applied() {
                on.push(patch::definition(id).name);
            }
        }
        if self.hud_installed_for.is_some() {
            on.push("Made-to-fit HUD files");
        }
        let summary = if on.is_empty() {
            "nothing on (original game)".to_string()
        } else {
            on.join("; ")
        };
        let _ = prefs::record_state(&summary);
    }

    fn pick_default_size(&mut self) {
        if let Some(s) = ini::read_screen(&self.ini_path()) {
            if self.modes.iter().any(|m| (m.width, m.height) == (s.width, s.height)) {
                self.selected = (s.width, s.height);
                self.refresh = s.refresh;
                self.fullscreen = s.fullscreen;
                if !display::aspect_name(s.width, s.height).contains(':') || (s.width as f32 / s.height as f32) <= 1.4 {
                    self.only_wide = false;
                }
                self.fix_refresh();
                return;
            }
        }
        if let Some((w, h, _)) = self.desktop {
            self.selected = (w, h);
            self.refresh = display::SAFE_HZ;
        } else if let Some(m) = self.modes.iter().find(|m| m.is_widescreen()) {
            self.selected = (m.width, m.height);
        }
        self.fix_refresh();
    }

    pub(crate) fn fix_refresh(&mut self) {
        if let Some(m) = self.mode(self.selected) {
            if !m.refresh_rates.contains(&self.refresh) {
                self.refresh = if m.refresh_rates.contains(&display::SAFE_HZ) {
                    display::SAFE_HZ
                } else {
                    m.refresh_rates
                        .iter()
                        .copied()
                        .filter(|r| *r <= display::SAFE_HZ)
                        .max()
                        .or(m.refresh_rates.last().copied())
                        .unwrap_or(60)
                };
            }
        }
    }

    pub(crate) fn windowed_ok(&self) -> bool {
        display::windowed_possible(self.selected, self.desktop.map(|(w, h, _)| (w, h)))
    }

    pub(crate) fn mode(&self, size: (u32, u32)) -> Option<&Mode> {
        self.modes.iter().find(|m| (m.width, m.height) == size)
    }

    pub(crate) fn fitted_rects(&mut self) -> Option<&Result<Vec<(String, [i32; 4])>, String>> {
        if !matches!(self.report, Some(Ok(_))) {
            return None;
        }
        if self.fitted.as_ref().map(|f| f.0) != Some(self.selected) {
            let (w, h) = self.selected;
            let r = hud::generate(&self.game_root(), w, h).map(|g| g.rects);
            self.fitted = Some((self.selected, r));
        }
        self.fitted.as_ref().map(|f| &f.1)
    }

    pub(crate) fn push_result(&mut self, res: Result<String, String>) {
        self.activity_notes = vec![note(res)];
    }

    pub(crate) fn toggle_single_patch(&mut self, id: PatchId, enable: bool) {
        self.activity_notes.clear();
        let exe = self.exe_path();
        let root = self.game_root();
        self.activity_notes.push(note(patch::toggle_one(&exe, id, enable)));
        if id == PatchId::HudRouting {
            let r = if enable {
                let (w, h) = self.selected;
                hud::install(&root, w, h)
            } else {
                hud::remove_ours(&root.join("Override")).map(|()| "Removed generated HUD files from Override/.".into())
            };
            self.activity_notes.push(note(r));
        }
        self.refresh_game();
    }

    /// Applies Widescreen patches, generates HUD, writes `swkotor.ini`, and optionally applies
    /// Pazaak and any stability patches opted into "Include in Apply Suite".
    pub(crate) fn apply_widescreen_workflow(&mut self, include_suite_extras: bool) {
        self.activity_notes.clear();
        let exe = self.exe_path();
        let root = self.game_root();
        let (w, h) = self.selected;

        let mut batch: Vec<PatchId> = patch::WIDESCREEN_PATCH_IDS.to_vec();
        if include_suite_extras {
            if self.include_pazaak_in_suite {
                batch.extend_from_slice(patch::PAZAAK_PATCH_IDS);
            }
            for &id in patch::STABILITY_PATCH_IDS {
                let slug = patch::definition(id).slug;
                if self.play_with.iter().any(|s| s == slug) && !batch.contains(&id) {
                    batch.push(id);
                }
            }
        }

        match patch::apply_patches(&exe, &batch, true) {
            Ok(changed) => {
                if changed.is_empty() {
                    self.activity_notes.push(Note {
                        ok: true,
                        text: "Executable patches were already up to date.".into(),
                    });
                } else {
                    let names: Vec<&str> = changed.iter().map(|id| patch::definition(*id).short_name).collect();
                    self.activity_notes.push(Note {
                        ok: true,
                        text: format!("Applied executable patches: {}.", names.join(", ")),
                    });
                }
            }
            Err(e) => {
                self.activity_notes.push(Note { ok: false, text: e });
                self.refresh_game();
                return;
            }
        }

        match hud::install(&root, w, h) {
            Ok(msg) => self.activity_notes.push(Note { ok: true, text: msg }),
            Err(e) => {
                self.activity_notes.push(Note { ok: false, text: e });
                self.refresh_game();
                return;
            }
        }

        let fullscreen = self.fullscreen || !self.windowed_ok();
        let settings = ScreenSettings { width: w, height: h, refresh: self.refresh, fullscreen };
        self.activity_notes.push(note(ini::save_screen(&self.ini_path(), &settings)));
        self.refresh_game();
    }

    pub(crate) fn apply_pazaak_all(&mut self, enable: bool) {
        self.activity_notes.clear();
        self.activity_notes.push(note(patch::apply_pazaak(&self.exe_path(), enable)));
        self.refresh_game();
    }

    pub(crate) fn undo_everything(&mut self) {
        self.activity_notes.clear();
        match patch::restore_all(&self.exe_path()) {
            Ok(restored) if restored.is_empty() => self.activity_notes.push(Note {
                ok: true,
                text: "swkotor.exe was already at stock bytes.".into(),
            }),
            Ok(restored) => self.activity_notes.push(Note {
                ok: true,
                text: format!("Restored {} binary patch(es) to stock swkotor.exe.", restored.len()),
            }),
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        match hud::remove_ours(&self.game_root().join("Override")) {
            Ok(()) => self.activity_notes.push(Note {
                ok: true,
                text: "Removed generated HUD/tooltip files from Override/.".into(),
            }),
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_game();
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
        if !self.activity_notes.is_empty() {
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
                            for n in &self.activity_notes {
                                theme::status_line(ui, n.ok, &n.text);
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                self.activity_notes.clear();
                            }
                        });
                    });
                });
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
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG_DEEP).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt(("main_scroll", self.active_tab as u8)).show(ui, |ui| {
                    match self.active_tab {
                        Tab::Widescreen => widescreen::show(self, ui),
                        Tab::Pazaak => pazaak::show(self, ui),
                        Tab::Stability => stability::show(self, ui),
                        Tab::Diagnostics => diagnostics::show(self, ui),
                    }
                });
            });
    }
}

impl SuiteApp {
    fn draw_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("KotOR Patcher Suite").size(20.0).strong().color(theme::GOLD));
                    ui.add_space(6.0);
                    match &self.report {
                        Some(Ok(r)) if r.is_known_original() => theme::pill(ui, "GOG v1.03 Stock", theme::OK),
                        Some(Ok(r)) if r.any_legacy() => theme::pill(ui, "Legacy Patch Detected", theme::CYAN),
                        Some(Ok(r)) if r.total_applied() > 0 => {
                            theme::pill(ui, &format!("GOG v1.03 · {} Active", r.total_applied()), theme::GOLD);
                        }
                        Some(Ok(r)) if r.all_widescreen_recognised() && r.all_pazaak_recognised() => {
                            theme::pill(ui, "v1.03 Recognised", theme::OK);
                        }
                        Some(Ok(_)) => theme::pill(ui, "Unrecognised Exe", theme::DANGER),
                        Some(Err(_)) | None => theme::pill(ui, "No Game Selected", theme::WARN),
                    }
                });
                ui.label(
                    RichText::new("Widescreen, Edge-Anchored HUD, Pazaak & OpenGL Stability for swkotor.exe v1.03")
                        .size(12.0)
                        .color(theme::MUTED),
                );
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Refresh").on_hover_text("Re-read swkotor.exe, Override/, and swkotor.ini").clicked() {
                    self.refresh_game();
                    self.nvidia = Some(nvidia::read_status());
                }
                if ui
                    .button("Browse…")
                    .on_hover_text("Select your Star Wars: Knights of the Old Republic folder")
                    .clicked()
                {
                    if let Some(folder) = folder_picker::pick_folder("Select KotOR game folder (containing swkotor.exe)") {
                        self.game_dir = folder.to_string_lossy().to_string();
                        self.refresh_game();
                        self.pick_default_size();
                    }
                }
                if self.detected_dirs.len() > 1 {
                    let mut chosen: Option<String> = None;
                    egui::ComboBox::from_id_salt("detected_installs")
                        .selected_text("Detected")
                        .width(92.0)
                        .show_ui(ui, |ui| {
                            for d in &self.detected_dirs {
                                if ui.selectable_label(self.game_dir.eq_ignore_ascii_case(d), d).clicked() {
                                    chosen = Some(d.clone());
                                }
                            }
                        });
                    if let Some(dir) = chosen {
                        self.game_dir = dir;
                        self.refresh_game();
                        self.pick_default_size();
                    }
                }
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.game_dir)
                        .hint_text(r"Path to KotOR folder (e.g. E:\Games\KotOR)")
                        .desired_width(290.0),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.refresh_game();
                    self.pick_default_size();
                }
                ui.label(RichText::new("Game folder").size(12.5).color(theme::MUTED));
            });
        });
    }

    fn draw_nav_rail(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("MODULES").size(11.0).strong().color(theme::MUTED));
        ui.add_space(4.0);

        let (ws_badge, pz_badge, st_badge, diag_badge) = match &self.report {
            Some(Ok(r)) => {
                let ws_c = r.applied_count(patch::WIDESCREEN_PATCH_IDS);
                let pz_c = r.applied_count(patch::PAZAAK_PATCH_IDS);
                let st_c = r.applied_count(patch::STABILITY_PATCH_IDS);
                let total = r.total_applied();
                let ws_txt = self
                    .hud_installed_for
                    .clone()
                    .unwrap_or_else(|| format!("{ws_c}/{}", patch::WIDESCREEN_PATCH_IDS.len()));
                (
                    (ws_txt, if ws_c == patch::WIDESCREEN_PATCH_IDS.len() { theme::OK } else { theme::MUTED }),
                    (
                        format!("{pz_c}/{}", patch::PAZAAK_PATCH_IDS.len()),
                        if pz_c == patch::PAZAAK_PATCH_IDS.len() { theme::OK } else if pz_c > 0 { theme::CYAN } else { theme::MUTED },
                    ),
                    (
                        format!("{st_c}/{}", patch::STABILITY_PATCH_IDS.len()),
                        if st_c > 0 { theme::CYAN } else { theme::MUTED },
                    ),
                    (
                        format!("{total}/{}", patch::ALL_PATCH_IDS.len()),
                        if total > 0 { theme::GOLD } else { theme::MUTED },
                    ),
                )
            }
            _ => (
                ("—".into(), theme::MUTED),
                ("—".into(), theme::MUTED),
                ("—".into(), theme::MUTED),
                ("—".into(), theme::MUTED),
            ),
        };

        let items = [
            (Tab::Widescreen, ws_badge),
            (Tab::Pazaak, pz_badge),
            (Tab::Stability, st_badge),
            (Tab::Diagnostics, diag_badge),
        ];

        for (tab, (badge, badge_col)) in items {
            let selected = self.active_tab == tab;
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
                            theme::pill(ui, &badge, badge_col);
                        });
                    });
                    ui.label(RichText::new(tab.subtitle()).size(11.5).color(theme::MUTED));
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                self.active_tab = tab;
            }
            ui.add_space(4.0);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            theme::sub_card().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("SUITE QUICK ACTIONS").size(11.0).strong().color(theme::MUTED));
                    ui.add_space(4.0);
                    let can_apply_ws = matches!(&self.report, Some(Ok(r)) if r.all_widescreen_recognised());
                    let can_undo = matches!(&self.report, Some(Ok(r)) if r.total_applied() > 0 || self.hud_installed_for.is_some());

                    match &self.report {
                        Some(Ok(r)) => {
                            let backup_txt = if r.backup_path.is_some() {
                                "Backup: protected"
                            } else {
                                "Backup: created on first patch"
                            };
                            ui.label(RichText::new(backup_txt).size(11.5).color(theme::MUTED));
                            ui.label(
                                RichText::new(format!(
                                    "PE checksum: {}",
                                    if r.checksum_valid { "valid" } else { "needs update" }
                                ))
                                .size(11.5)
                                .color(if r.checksum_valid { theme::OK } else { theme::WARN }),
                            );
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new(e).size(11.5).color(theme::WARN));
                        }
                        None => {}
                    }

                    ui.add_space(4.0);
                    ui.checkbox(&mut self.include_pazaak_in_suite, "Include Pazaak in Apply Suite")
                        .on_hover_text("When checked, Apply Suite enables both Widescreen and Pazaak patches together.");
                    ui.add_space(6.0);

                    let (w, h) = self.selected;
                    if ui
                        .add_enabled(
                            can_apply_ws,
                            theme::primary_button(&format!("Apply Suite ({w}×{h})"), ui.available_width()),
                        )
                        .on_hover_text("Applies Widescreen, HUD, swkotor.ini, plus Pazaak and opted-in stability fixes.")
                        .clicked()
                    {
                        self.apply_widescreen_workflow(true);
                    }
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(can_undo, theme::danger_button("Undo Everything", ui.available_width()))
                        .on_hover_text("Restores all binary patches back to stock swkotor.exe and removes generated HUD files.")
                        .clicked()
                    {
                        self.undo_everything();
                    }
                });
            });
        });
    }
}

fn detect_installs() -> Vec<String> {
    LIKELY_FOLDERS
        .iter()
        .filter(|f| Path::new(f).join("swkotor.exe").is_file())
        .map(|s| (*s).to_string())
        .collect()
}

pub(crate) fn note(r: Result<String, String>) -> Note {
    match r {
        Ok(text) => Note { ok: true, text },
        Err(text) => Note { ok: false, text },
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
