//! Multi-tab desktop UI shell for KotOR Patcher Suite.

mod diagnostics;
mod pazaak;
mod stability;
pub mod theme;
mod widescreen;

use crate::diagnose;
use crate::display::{self, Mode};
use crate::folder_picker;
use crate::hud::{self, OverrideHudStatus};
use crate::ini::ScreenSettings;
use crate::install::{ApplyOutcome, ApplyRequest, GameInstall, HudOutcome, RestoreOutcome};
use crate::nvidia;
use crate::patch::{ExeReport, PatchId, PatchState};
use crate::prefs;
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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

pub(crate) struct ActiveHudPreview {
    pub key: ((u32, u32), PreviewMode),
    pub result: Result<hud::HudPreview, String>,
    pub caption: String,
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
    pub(crate) install: Option<GameInstall>,
    pub(crate) report: Option<Result<ExeReport, String>>,
    pub(crate) screen_in_ini: Option<ScreenSettings>,
    pub(crate) hud_in_screenshots: Option<bool>,
    pub(crate) exe_backup: Option<PathBuf>,
    pub(crate) ini_backup: Option<PathBuf>,
    pub(crate) modes: Vec<Mode>,
    pub(crate) desktop: Option<(u32, u32, u32)>,
    pub(crate) selected: (u32, u32),
    pub(crate) refresh: u32,
    pub(crate) fullscreen: bool,
    pub(crate) only_wide: bool,
    pub(crate) preview: PreviewMode,
    pub(crate) hud_preview: Option<ActiveHudPreview>,
    pub(crate) hud_status: OverrideHudStatus,
    pub(crate) play_with: Vec<String>,
    pub(crate) include_pazaak_in_suite: bool,
    pub(crate) nvidia_profile: nvidia::NvidiaProfile,
    pub(crate) nvidia_status: Option<Result<nvidia::NvidiaStatus, String>>,
    pub(crate) diagnostics: diagnose::DiagnosticsSnapshot,
    pub(crate) crash_reports: Option<Result<Vec<diagnose::CrashReport>, String>>,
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
        let detected_dirs: Vec<String> = GameInstall::detect_known()
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let game_dir = initial_game
            .filter(|s| !s.trim().is_empty())
            .or_else(|| prefs::load_last_game_dir().filter(|d| GameInstall::open(d).is_ok()))
            .or_else(|| detected_dirs.first().cloned())
            .unwrap_or_default();

        let modes = display::list_modes();
        let desktop = display::current_mode();
        let has_wide = modes.iter().any(|m| m.is_widescreen());

        let mut app = Self {
            active_tab: initial_tab.unwrap_or(Tab::Widescreen),
            game_dir,
            detected_dirs,
            install: None,
            report: None,
            screen_in_ini: None,
            hud_in_screenshots: None,
            exe_backup: None,
            ini_backup: None,
            modes,
            desktop,
            selected: (1920, 1080),
            refresh: display::SAFE_HZ,
            fullscreen: true,
            only_wide: has_wide,
            preview: PreviewMode::After,
            hud_preview: None,
            hud_status: OverrideHudStatus::None,
            play_with: prefs::load_play_with(),
            include_pazaak_in_suite: true,
            nvidia_profile: nvidia::NvidiaProfile::default_system(),
            nvidia_status: None,
            diagnostics: diagnose::DiagnosticsSnapshot::default(),
            crash_reports: None,
            activity_notes: Vec::new(),
            screenshot,
            frame: 0,
            captured: Arc::new(Mutex::new(None)),
            requested: false,
        };
        app.refresh_game();
        app.refresh_nvidia();
        app.pick_default_size();
        app
    }

    /// Full **Game Installation** re-open: opens a fresh `GameInstall` handle (discarding any
    /// cached **HUD Template** and active preview), inspects status, and refreshes diagnostics.
    pub(crate) fn refresh_game(&mut self) {
        self.hud_preview = None;
        let opened = GameInstall::open(self.game_dir.trim()).map(|inst| {
            if self.screenshot.is_none() {
                inst.with_default_history()
            } else {
                inst
            }
        });
        let inst = match opened {
            Ok(i) => i,
            Err(e) => {
                self.install = None;
                self.report = Some(Err(e));
                self.screen_in_ini = None;
                self.hud_in_screenshots = None;
                self.exe_backup = None;
                self.ini_backup = None;
                self.hud_status = OverrideHudStatus::None;
                self.refresh_diagnostics();
                return;
            }
        };
        if self.screenshot.is_none() {
            prefs::save_last_game_dir(&inst.root().to_string_lossy());
        }
        self.install = Some(inst);
        self.refresh_status_inner(true);
    }

    /// Post-mutation status refresh: re-runs `inspect()` on the existing `GameInstall` handle so
    /// the cached **HUD Template** and active preview survive patch toggles, applies, and undos.
    pub(crate) fn refresh_status(&mut self) {
        self.refresh_status_inner(false);
    }

    fn refresh_status_inner(&mut self, record_history: bool) {
        let Some(inst) = self.install.as_ref() else {
            self.refresh_diagnostics();
            return;
        };
        match inst.inspect() {
            Ok(status) => {
                if record_history {
                    let _ = inst.record_history(&status);
                }
                self.hud_status = status.hud_status;
                self.screen_in_ini = status.screen;
                self.hud_in_screenshots = status.hud_in_screenshots;
                self.exe_backup = status.exe_backup;
                self.ini_backup = status.ini_backup;
                self.report = Some(Ok(status.exe));
            }
            Err(e) => {
                self.hud_status = OverrideHudStatus::None;
                self.screen_in_ini = None;
                self.hud_in_screenshots = None;
                self.exe_backup = None;
                self.ini_backup = None;
                self.report = Some(Err(e));
            }
        }
        self.refresh_diagnostics();
    }

    pub(crate) fn refresh_diagnostics(&mut self) {
        let game = match (&self.install, &self.report) {
            (Some(inst), Some(Ok(r))) => Some(diagnose::GameDiagnosticsInput {
                ini_path: inst.ini_path(),
                large_address_aware: r.state(PatchId::LargeAddressAware).is_applied(),
                hud_in_screenshots: self.hud_in_screenshots,
                any_patch_applied: r.total_applied() > 0,
            }),
            _ => None,
        };
        self.diagnostics = diagnose::DiagnosticsSnapshot::capture(game.as_ref(), &diagnose::SystemHost);
        self.hud_in_screenshots = self.diagnostics.hud_in_screenshots;
    }

    pub(crate) fn inspect_crashes(&mut self) {
        let history = prefs::PatchHistory::default_user();
        self.crash_reports = Some(diagnose::inspect_crashes(5, history.as_ref(), &diagnose::SystemHost));
    }

    /// Re-reads the machine-wide `swkotor.exe` **NVIDIA Driver Profile** and
    /// **Driver Undo Snapshot** into the cached UI snapshot.
    pub(crate) fn refresh_nvidia(&mut self) {
        self.nvidia_status = Some(self.nvidia_profile.status());
    }

    pub(crate) fn apply_nvidia_safe(&mut self) {
        self.activity_notes.clear();
        match self.nvidia_profile.apply_safe() {
            Ok(out) => {
                let msg = if out.changed {
                    "NVIDIA Driver Profile updated: Threaded optimization = Off, Vulkan/OpenGL present method = Prefer native for swkotor.exe."
                } else {
                    "NVIDIA Driver Profile for swkotor.exe already has safe settings applied."
                };
                self.activity_notes.push(Note { ok: true, text: msg.into() });
                if let Some(w) = out.undo_warning {
                    self.activity_notes.push(Note { ok: false, text: format!("Warning: {w}") });
                }
            }
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_nvidia();
    }

    pub(crate) fn restore_nvidia(&mut self) {
        self.activity_notes.clear();
        match self.nvidia_profile.restore() {
            Ok(out) => {
                self.activity_notes.push(Note {
                    ok: true,
                    text: "Restored previous NVIDIA Driver Profile settings for swkotor.exe.".into(),
                });
                if let Some(w) = out.undo_warning {
                    self.activity_notes.push(Note { ok: false, text: format!("Warning: {w}") });
                }
            }
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_nvidia();
    }

    fn pick_default_size(&mut self) {
        if let Some(s) = self.screen_in_ini.clone() {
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

    pub(crate) fn active_hud_preview(&mut self) -> Option<&ActiveHudPreview> {
        let inst = self.install.as_ref()?;
        let key = (self.selected, self.preview);
        if self.hud_preview.as_ref().is_none_or(|active| active.key != key) {
            let (w, h) = self.selected;
            let patched = self.preview == PreviewMode::After;
            let result = inst.preview_hud(w, h, patched);
            let caption = match &result {
                Ok(hud_preview) => match hud_preview.kind {
                    hud::PreviewLayoutKind::OriginalFallback { requested: (rw, rh) } => {
                        format!("Original game rejects {rw}×{rh} and falls back to 800×600")
                    }
                    hud::PreviewLayoutKind::Builtin => {
                        let (cw, ch) = hud_preview.canvas;
                        match self.preview {
                            PreviewMode::Before => format!("Original game at {cw}×{ch} — Built-in HUD"),
                            PreviewMode::After => format!("{cw}×{ch} — Built-in HUD"),
                        }
                    }
                    hud::PreviewLayoutKind::Generated => {
                        let (cw, ch) = hud_preview.canvas;
                        format!(
                            "{cw}×{ch} ({}) — edge-anchored Override HUD (hover any element to inspect coordinates)",
                            display::aspect_name(cw, ch)
                        )
                    }
                },
                Err(_) => "Fix base game archives and click Refresh to retry.".to_string(),
            };
            self.hud_preview = Some(ActiveHudPreview { key, result, caption });
        }
        self.hud_preview.as_ref()
    }

    pub(crate) fn push_result(&mut self, res: Result<String, String>) {
        self.activity_notes = vec![note(res)];
    }

    pub(crate) fn toggle_single_patch(&mut self, id: PatchId, enable: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.install.clone() else {
            self.activity_notes.push(Note { ok: false, text: "Select a valid KotOR folder first.".into() });
            return;
        };
        let meta = id.meta();
        if enable {
            let (w, h) = self.selected;
            let req = if id == PatchId::HudRouting {
                ApplyRequest::with_hud_size(vec![id], w, h)
            } else {
                ApplyRequest::patches(vec![id])
            };
            match inst.apply(&req) {
                Ok(out) => {
                    let msg = if out.patches_changed.is_empty() {
                        format!("{}: already applied.", meta.name)
                    } else {
                        format!("{}: applied.", meta.name)
                    };
                    self.activity_notes.push(Note { ok: true, text: msg });
                    self.push_hud_outcome_note(out.hud);
                    if let Some(w) = out.history_warning {
                        self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
                    }
                }
                Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
            }
        } else {
            match inst.restore(&[id]) {
                Ok(out) => {
                    let msg = if out.patches_restored.is_empty() {
                        format!("{}: already stock.", meta.name)
                    } else {
                        format!("{}: restored to stock.", meta.name)
                    };
                    self.activity_notes.push(Note { ok: true, text: msg });
                    if out.hud_removed {
                        self.activity_notes.push(Note {
                            ok: true,
                            text: "Removed suite-owned Override HUD files from Override/.".into(),
                        });
                    }
                    if let Some(w) = out.history_warning {
                        self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
                    }
                }
                Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
            }
        }
        self.refresh_status();
    }

    /// Applies Widescreen patches, generates HUD, writes `swkotor.ini`, and optionally applies
    /// Pazaak and any stability patches opted into "Include in Apply Suite".
    pub(crate) fn apply_widescreen_workflow(&mut self, include_suite_extras: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.install.clone() else {
            self.activity_notes.push(Note { ok: false, text: "Select a valid KotOR folder first.".into() });
            return;
        };
        let (w, h) = self.selected;

        let mut batch: Vec<PatchId> = PatchId::WIDESCREEN.to_vec();
        if include_suite_extras {
            if self.include_pazaak_in_suite {
                batch.extend_from_slice(PatchId::PAZAAK);
            }
            for &id in PatchId::STABILITY {
                let slug = id.meta().slug;
                if self.play_with.iter().any(|s| s == slug) && !batch.contains(&id) {
                    batch.push(id);
                }
            }
        }

        let fullscreen = self.fullscreen || !self.windowed_ok();
        let settings = ScreenSettings { width: w, height: h, refresh: self.refresh, fullscreen };
        match inst.apply(&ApplyRequest::with_screen(batch, settings)) {
            Ok(out) => self.push_apply_outcome_notes(out),
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_status();
    }

    pub(crate) fn restore_widescreen_only(&mut self) {
        self.activity_notes.clear();
        let Some(inst) = self.install.clone() else {
            self.activity_notes.push(Note { ok: false, text: "Select a valid KotOR folder first.".into() });
            return;
        };
        match inst.restore(PatchId::WIDESCREEN) {
            Ok(out) => self.push_restore_outcome_notes(
                out,
                "Widescreen patches were already at stock.",
                "Restored original widescreen & HUD routing code.",
            ),
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_status();
    }

    pub(crate) fn apply_pazaak_all(&mut self, enable: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.install.clone() else {
            self.activity_notes.push(Note { ok: false, text: "Select a valid KotOR folder first.".into() });
            return;
        };
        if enable {
            match inst.apply(&ApplyRequest::patches(PatchId::PAZAAK)) {
                Ok(out) => {
                    let msg = if out.patches_changed.is_empty() {
                        "Pazaak patches are already applied."
                    } else {
                        "Applied Pazaak fixes (alternate first turn & RDTSC shuffle reseed)."
                    };
                    self.activity_notes.push(Note { ok: true, text: msg.into() });
                    if let Some(w) = out.history_warning {
                        self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
                    }
                }
                Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
            }
        } else {
            match inst.restore(PatchId::PAZAAK) {
                Ok(out) => self.push_restore_outcome_notes(
                    out,
                    "Pazaak patches are already at stock.",
                    "Restored original Pazaak code.",
                ),
                Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
            }
        }
        self.refresh_status();
    }

    pub(crate) fn undo_everything(&mut self) {
        self.activity_notes.clear();
        let Some(inst) = self.install.clone() else {
            self.activity_notes.push(Note { ok: false, text: "Select a valid KotOR folder first.".into() });
            return;
        };
        match inst.undo_all() {
            Ok(out) => {
                let exe_msg = if out.patches_restored.is_empty() {
                    "swkotor.exe was already at stock bytes.".into()
                } else {
                    format!("Restored {} binary patch(es) to stock swkotor.exe.", out.patches_restored.len())
                };
                self.activity_notes.push(Note { ok: true, text: exe_msg });
                if out.hud_removed {
                    self.activity_notes.push(Note {
                        ok: true,
                        text: "Removed suite-owned Override HUD files from Override/.".into(),
                    });
                }
                if let Some(w) = out.history_warning {
                    self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
                }
            }
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_status();
    }

    pub(crate) fn enable_hud_in_screenshots(&mut self) {
        let Some(inst) = self.install.clone() else {
            self.push_result(Err("Select a valid Game Installation first.".into()));
            return;
        };
        let r = inst.save_ini_key("Game Options", "GUIsInScreenShot", "1");
        self.push_result(r);
        self.refresh_status();
    }

    pub(crate) fn test_install_write_access(&mut self) {
        let Some(inst) = self.install.as_ref() else {
            self.push_result(Err("Select a valid Game Installation first.".into()));
            return;
        };
        let res = diagnose::folder_writable(inst.root())
            .map(|()| "Game Installation is writable — TGA screenshot saves are allowed.".to_string())
            .map_err(|e| {
                format!("Cannot write files in Game Installation ({e}); check Windows Controlled Folder Access.")
            });
        self.push_result(res);
    }

    fn push_apply_outcome_notes(&mut self, out: ApplyOutcome) {
        if out.patches_changed.is_empty() {
            self.activity_notes.push(Note {
                ok: true,
                text: "Executable patches were already up to date.".into(),
            });
        } else {
            let names: Vec<&str> = out
                .patches_changed
                .iter()
                .map(|id| id.meta().short_name)
                .collect();
            self.activity_notes.push(Note {
                ok: true,
                text: format!("Applied executable patches: {}.", names.join(", ")),
            });
        }
        self.push_hud_outcome_note(out.hud);
        if let Some(s) = out.screen_saved {
            self.activity_notes.push(Note {
                ok: true,
                text: format!(
                    "Saved {}x{} at {} Hz ({}) to swkotor.ini.",
                    s.width,
                    s.height,
                    s.refresh,
                    if s.fullscreen { "full screen" } else { "windowed" }
                ),
            });
        }
        if let Some(w) = out.history_warning {
            self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
        }
    }

    fn push_hud_outcome_note(&mut self, hud: HudOutcome) {
        match hud {
            HudOutcome::Installed { width, height } => self.activity_notes.push(Note {
                ok: true,
                text: format!("Installed {width}x{height} edge-anchored Override HUD in Override/."),
            }),
            HudOutcome::RemovedForBuiltin { width, height, .. } => self.activity_notes.push(Note {
                ok: true,
                text: format!("{width}x{height} uses a Built-in HUD, so no Override HUD files are needed."),
            }),
            HudOutcome::SkippedNoResolution => self.activity_notes.push(Note {
                ok: true,
                text: "No Override HUD installed (no target resolution provided).".into(),
            }),
            HudOutcome::Unchanged => {}
        }
    }

    fn push_restore_outcome_notes(&mut self, out: RestoreOutcome, already_stock: &str, restored_msg: &str) {
        let msg = if out.patches_restored.is_empty() { already_stock } else { restored_msg };
        self.activity_notes.push(Note { ok: true, text: msg.into() });
        if out.hud_removed {
            self.activity_notes.push(Note {
                ok: true,
                text: "Removed suite-owned Override HUD files from Override/.".into(),
            });
        }
        if let Some(w) = out.history_warning {
            self.activity_notes.push(Note { ok: false, text: format!("History warning: {w}") });
        }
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
                        Some(Ok(r)) if r.is_known_original() => {
                            theme::pill(ui, "GOG v1.03 Stock", theme::OK);
                        }
                        Some(Ok(r)) if r.states.iter().any(|(_, s)| *s == PatchState::Legacy) => {
                            theme::pill(ui, "Legacy Patch Detected", theme::CYAN);
                        }
                        Some(Ok(r)) if r.total_applied() > 0 => {
                            theme::pill(ui, &format!("GOG v1.03 · {} Active", r.total_applied()), theme::GOLD);
                        }
                        Some(Ok(r)) if r.all_widescreen_recognised() && r.all_pazaak_recognised() => {
                            theme::pill(ui, "v1.03 Recognised", theme::OK);
                        }
                        Some(Ok(_)) => {
                            theme::pill(ui, "Unrecognised Exe", theme::DANGER);
                        }
                        Some(Err(_)) | None => {
                            theme::pill(ui, "No Game Selected", theme::WARN);
                        }
                    }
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
                    self.refresh_game();
                    self.refresh_nvidia();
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
                let ws_c = r.applied_count(PatchId::WIDESCREEN);
                let pz_c = r.applied_count(PatchId::PAZAAK);
                let st_c = r.applied_count(PatchId::STABILITY);
                let total = r.total_applied();
                let (ws_txt, ws_col) = match &self.hud_status {
                    OverrideHudStatus::Installed { width, height } => (
                        format!("{width}x{height}"),
                        if ws_c == PatchId::WIDESCREEN.len() { theme::OK } else { theme::CYAN },
                    ),
                    OverrideHudStatus::Incomplete { width, height, .. } => {
                        (format!("{width}x{height}!"), theme::WARN)
                    }
                    OverrideHudStatus::ForeignConflict { .. } => ("Conflict".to_string(), theme::DANGER),
                    OverrideHudStatus::None => (
                        format!("{ws_c}/{}", PatchId::WIDESCREEN.len()),
                        if ws_c == PatchId::WIDESCREEN.len() { theme::OK } else { theme::MUTED },
                    ),
                };
                (
                    (ws_txt, ws_col),
                    (
                        format!("{pz_c}/{}", PatchId::PAZAAK.len()),
                        if pz_c == PatchId::PAZAAK.len() { theme::OK } else if pz_c > 0 { theme::CYAN } else { theme::MUTED },
                    ),
                    (
                        format!("{st_c}/{}", PatchId::STABILITY.len()),
                        if st_c > 0 { theme::CYAN } else { theme::MUTED },
                    ),
                    (
                        format!("{total}/{}", PatchId::ALL.len()),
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
                let entering_stability = self.active_tab != Tab::Stability && tab == Tab::Stability;
                let entering_diagnostics = self.active_tab != Tab::Diagnostics && tab == Tab::Diagnostics;
                self.active_tab = tab;
                if entering_stability {
                    self.refresh_nvidia();
                }
                if entering_diagnostics {
                    self.refresh_diagnostics();
                }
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
                    let can_undo = matches!(
                        &self.report,
                        Some(Ok(r)) if r.total_applied() > 0 || self.hud_status.has_suite_files()
                    );

                    match &self.report {
                        Some(Ok(r)) => {
                            let backup_txt = if self.exe_backup.is_some() {
                                "Exe backup: protected"
                            } else {
                                "Exe backup: created on first patch"
                            };
                            ui.label(RichText::new(backup_txt).size(11.5).color(theme::MUTED));
                            if self.ini_backup.is_some() {
                                ui.label(
                                    RichText::new("INI backup: preserved (kept on Undo)")
                                        .size(11.5)
                                        .color(theme::MUTED),
                                );
                            }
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
                        .on_hover_text("Applies Widescreen patches, Override HUD (or removes it for Built-in HUD sizes), swkotor.ini, plus Pazaak and opted-in stability patches.")
                        .clicked()
                    {
                        self.apply_widescreen_workflow(true);
                    }
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(can_undo, theme::danger_button("Undo Everything", ui.available_width()))
                        .on_hover_text("Restores all binary patches back to stock swkotor.exe and removes suite-owned Override HUD files.")
                        .clicked()
                    {
                        self.undo_everything();
                    }
                });
            });
        });
    }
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
