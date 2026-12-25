//! Headless desktop application state for KotOR Patcher Suite.
//!
//! Zero `egui` dependency: owns **Game Installation** lifecycle, display selection, **Apply Suite**
//! and **Full Undo** workflows, derived badges and gating state, diagnostics, and **NVIDIA Driver
//! Profile** integration beneath the thin `ui` shell.

use crate::diagnose::{self, CrashReport, DiagnosticsSnapshot, HostEnv, SystemHost};
pub use crate::display::RefreshSafety;
use crate::display::{self, DisplaySelection};
use crate::hud::{self, OverrideHudStatus};
use crate::ini::IniCommit;
use crate::install::{
    ApplyOutcome, ApplyRequest, GameInstall, HudOutcome, InstallStatus, RestoreOutcome,
    WriteProbeError,
};
use crate::nvidia::{DrsBackend, NvapiAdapter, NvidiaProfile, NvidiaStatus, UndoState};
use crate::patch::{ExeBuildStatus, ExeReport, PatchId, PatchState};
use crate::prefs::UserPrefs;
use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

const NO_INSTALL_ERROR: &str = "Select a valid Game Installation first.";
const LEGACY_PAZAAK_RESEED_BANNER: &str = "Detected standalone Python pazaak_patcher.py cave at 0x73cf00. Click Upgrade & Apply Pazaak Fixes to relocate its helper to 0x73cfa0 so it coexists cleanly with Stability patches.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Widescreen,
    Pazaak,
    Stability,
    Diagnostics,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::Widescreen, Self::Pazaak, Self::Stability, Self::Diagnostics];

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

/// `egui`-free semantic color tone mapped to palette colors by the UI theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Cyan,
    Gold,
    Warn,
    Danger,
    Muted,
}

/// Text + semantic tone for a derived header or navigation-rail badge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub text: String,
    pub tone: Tone,
}

/// Summary of the opened **Game Installation** shown in the navigation-rail quick-actions card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickInstallSummary {
    Ready {
        exe_backup_protected: bool,
        ini_backup_preserved: bool,
        checksum_valid: bool,
    },
    Unavailable(String),
}

/// Derived view model for the navigation-rail **Apply Suite** / **Full Undo** quick-actions card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickActions {
    pub summary: QuickInstallSummary,
    pub include_pazaak_in_suite: bool,
    pub selected_size: (u32, u32),
    pub can_apply_suite: bool,
    pub can_undo: bool,
}

/// Derived display for the **Override HUD** status badge, hover tooltip, and optional conflict banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverrideHudDisplay {
    pub badge: Badge,
    pub tooltip: String,
    pub conflict_banner: Option<String>,
}

/// Derived view model for the Widescreen & HUD tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidescreenView<'a> {
    pub display: &'a DisplaySelection,
    pub preview_mode: PreviewMode,
    pub override_hud: OverrideHudDisplay,
    pub patches: Option<[(PatchId, PatchState); 3]>,
    pub can_apply: bool,
    pub can_restore: bool,
}

/// Derived view model for the Pazaak Fixes tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PazaakView {
    pub patches: Option<[(PatchId, PatchState); 2]>,
    pub applied_count: usize,
    pub applied_tone: Tone,
    pub legacy_reseed_banner: Option<&'static str>,
    pub can_apply: bool,
    pub can_restore: bool,
    pub apply_label: &'static str,
}

/// Derived status badge, corrupt-snapshot banner, button gating, and tooltips for the
/// **NVIDIA Driver Profile** card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NvidiaControls {
    pub badge: Badge,
    pub corrupt_banner: Option<String>,
    pub can_apply: bool,
    pub can_restore: bool,
    pub apply_hover: Option<&'static str>,
    pub apply_disabled_hover: Option<String>,
    pub restore_hover: Option<&'static str>,
    pub restore_disabled_hover: Option<String>,
}

/// Paired **NVIDIA Driver Profile** status and derived UI controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NvidiaView<'a> {
    pub status: &'a NvidiaStatus,
    pub controls: NvidiaControls,
}

/// Derived row for one optional Stability **Patch** on the Stability & Driver tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StabilityPatch {
    pub id: PatchId,
    pub state: PatchState,
    pub included_in_suite: bool,
}

/// Derived view model for the Stability & Driver tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StabilityView<'a> {
    pub nvidia: Result<NvidiaView<'a>, &'a str>,
    pub patches: Option<[StabilityPatch; 3]>,
}

/// Derived executable summary and 8-patch table for the Diagnostics & Patches tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExeInspectorView<'a> {
    pub sha256: &'a str,
    pub patches: [(PatchId, PatchState); 8],
}

/// Derived view model for the Diagnostics & Patches tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticsView<'a> {
    pub exe: Option<ExeInspectorView<'a>>,
    pub diagnostics: &'a DiagnosticsSnapshot,
    pub can_run_install_checks: bool,
    pub crash_reports: Option<&'a Result<Vec<CrashReport>, String>>,
}

/// Activity banner entry emitted by desktop workflows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub ok: bool,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewMode {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveHudPreview {
    pub result: Result<hud::HudPreview, String>,
    pub caption: String,
}

type HudPreviewKey = ((u32, u32), PreviewMode);

/// Coherent **Game Installation** handle and last inspected status.
enum OpenedInstall {
    Unavailable(String),
    Ready {
        install: GameInstall,
        status: Box<InstallStatus>,
    },
}

/// Plain startup environment data passed to [`DesktopState::with_env`].
#[derive(Clone, Debug, Default)]
struct DesktopStartup {
    detected_dirs: Vec<String>,
    display: DisplaySelection,
    initial_game: Option<String>,
    initial_tab: Option<Tab>,
}

/// Headless desktop controller shared by the thin `egui` shell and automated tests.
pub struct DesktopState<H = SystemHost, B = NvapiAdapter> {
    active_tab: Tab,
    game_dir: String,
    detected_dirs: Vec<String>,
    install: OpenedInstall,
    prefs: UserPrefs,
    host: H,
    nvidia_profile: NvidiaProfile<B>,
    nvidia_status: Result<NvidiaStatus, String>,
    diagnostics: DiagnosticsSnapshot,
    crash_reports: Option<Result<Vec<CrashReport>, String>>,
    activity_notes: Vec<Note>,
    include_pazaak_in_suite: bool,
    suite_stability_patches: Vec<PatchId>,
    display: DisplaySelection,
    preview: PreviewMode,
    hud_preview: RefCell<Option<(HudPreviewKey, Arc<ActiveHudPreview>)>>,
}

impl DesktopState<SystemHost, NvapiAdapter> {
    /// Production constructor wiring real OS/system defaults (using [`UserPrefs::ephemeral`]
    /// when `ephemeral` is `true`, e.g. for `--screenshot` runs).
    pub fn new(initial_game: Option<String>, initial_tab: Option<Tab>, ephemeral: bool) -> Self {
        let detected_dirs = GameInstall::detect_known()
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let startup = DesktopStartup {
            detected_dirs,
            display: DisplaySelection::detect(),
            initial_game,
            initial_tab,
        };
        let prefs = if ephemeral {
            UserPrefs::ephemeral()
        } else {
            UserPrefs::default_user()
        };
        Self::with_env(startup, prefs, SystemHost, NvapiAdapter)
    }
}

impl<H: HostEnv, B: DrsBackend> DesktopState<H, B> {
    fn with_env(
        startup: DesktopStartup,
        prefs: UserPrefs,
        host: H,
        drs_backend: B,
    ) -> Self {
        let initial_path = startup
            .initial_game
            .and_then(|s| {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            })
            .or_else(|| prefs.load_last_game_dir().filter(|d| GameInstall::open(d).is_ok()))
            .or_else(|| startup.detected_dirs.first().cloned())
            .unwrap_or_default();

        let suite_stability_patches = prefs.load_suite_stability_patches();
        let nvidia_profile = NvidiaProfile::with_prefs(drs_backend, &prefs);
        let nvidia_status = nvidia_profile.status();

        let mut state = Self {
            active_tab: startup.initial_tab.unwrap_or(Tab::Widescreen),
            game_dir: String::new(),
            detected_dirs: startup.detected_dirs,
            install: OpenedInstall::Unavailable(String::new()),
            prefs,
            host,
            nvidia_profile,
            nvidia_status,
            diagnostics: DiagnosticsSnapshot::default(),
            crash_reports: None,
            activity_notes: Vec::new(),
            include_pazaak_in_suite: true,
            suite_stability_patches,
            display: startup.display,
            preview: PreviewMode::After,
            hud_preview: RefCell::new(None),
        };
        state.open_install(&initial_path);
        state.apply_display_defaults();
        state
    }

    fn open_install(&mut self, raw_path: &str) {
        *self.hud_preview.borrow_mut() = None;
        let trimmed = raw_path.trim();
        let opened = GameInstall::open(trimmed).map(|inst| inst.with_prefs(&self.prefs));
        let inst = match opened {
            Ok(inst) => inst,
            Err(err) => {
                self.game_dir = trimmed.to_string();
                self.install = OpenedInstall::Unavailable(err);
                self.capture_diagnostics();
                return;
            }
        };
        let root_str = inst.root().to_string_lossy().to_string();
        self.game_dir = root_str.clone();
        match inst.inspect().map(Box::new) {
            Ok(status) => {
                self.prefs.save_last_game_dir(&root_str);
                let _ = inst.record_history(&status);
                self.install = OpenedInstall::Ready { install: inst, status };
            }
            Err(err) => {
                self.install = OpenedInstall::Unavailable(err);
            }
        }
        self.capture_diagnostics();
    }

    fn capture_diagnostics(&mut self) {
        let game = match &self.install {
            OpenedInstall::Ready { status: st, .. } => Some(diagnose::GameDiagnosticsInput {
                ini: &st.ini,
                large_address_aware: st.exe.report.state(PatchId::LargeAddressAware).is_applied(),
                any_patch_applied: st.exe.report.total_applied() > 0,
            }),
            OpenedInstall::Unavailable(_) => None,
        };
        self.diagnostics = DiagnosticsSnapshot::capture(game.as_ref(), &self.host);
    }

    fn refresh_nvidia(&mut self) {
        self.nvidia_status = self.nvidia_profile.status();
    }

    fn ready_install(&self) -> Option<&GameInstall> {
        match &self.install {
            OpenedInstall::Ready { install, .. } => Some(install),
            OpenedInstall::Unavailable(_) => None,
        }
    }

    fn install_root(&self) -> Option<&Path> {
        self.ready_install().map(GameInstall::root)
    }

    fn apply_display_defaults(&mut self) {
        let ini_screen = self.install_status().and_then(|st| st.ini.screen());
        self.display.apply_defaults(ini_screen);
    }

    /// Opens a **Game Installation** explicitly (Browse, Detected dropdown, or pressing Enter),
    /// discarding cached **HUD Template** / preview state and picking default display settings.
    pub fn open_game_dir(&mut self, path: &str) {
        self.open_install(path);
        self.apply_display_defaults();
    }

    /// Re-reads the **Game Installation** (reloading base GUI archives and **HUD Template**) and
    /// **NVIDIA Driver Profile**. Re-picks default display settings when transitioning from
    /// unavailable to ready or when an edited `draft_path` resolves to a different root;
    /// otherwise preserves current display selections.
    pub fn refresh_all(&mut self, draft_path: &str) {
        let prev_root = self.install_root().map(Path::to_path_buf);
        let trimmed = draft_path.trim();
        let edited = trimmed != self.game_dir;
        let target = if edited {
            trimmed.to_string()
        } else {
            self.game_dir.clone()
        };
        self.open_install(&target);
        let should_apply_defaults = match (prev_root.as_deref(), self.install_root()) {
            (None, Some(_)) => true,
            (Some(prev), Some(next)) if edited => !same_install_root(prev, next),
            _ => false,
        };
        if should_apply_defaults {
            self.apply_display_defaults();
        }
        self.refresh_nvidia();
    }

    /// Post-mutation status refresh: re-runs `inspect()` on the existing `GameInstall` handle so
    /// the cached **HUD Template** and active preview survive patch toggles, applies, and undos,
    /// without re-recording **Patch History**. Transitions to unavailable and clears the cached
    /// preview if `inspect()` fails.
    fn refresh_status(&mut self) {
        let failure = match &mut self.install {
            OpenedInstall::Ready { install, status } => match install.inspect().map(Box::new) {
                Ok(new_status) => {
                    *status = new_status;
                    None
                }
                Err(err) => Some(err),
            },
            OpenedInstall::Unavailable(_) => None,
        };
        if let Some(err) = failure {
            *self.hud_preview.borrow_mut() = None;
            self.install = OpenedInstall::Unavailable(err);
        }
        self.capture_diagnostics();
    }

    pub fn hud_preview(&self) -> Option<Arc<ActiveHudPreview>> {
        let inst = self.ready_install()?;
        let selected = self.display.selected_size();
        let key = (selected, self.preview);
        if let Some((cached_key, cached)) = self.hud_preview.borrow().as_ref()
            && *cached_key == key
        {
            return Some(Arc::clone(cached));
        }
        let (w, h) = selected;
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
        let built = Arc::new(ActiveHudPreview { result, caption });
        *self.hud_preview.borrow_mut() = Some((key, Arc::clone(&built)));
        Some(built)
    }

    /// Switches the active tab; no-op when already on `tab`. Transitioning into Stability
    /// refreshes the **NVIDIA Driver Profile** and transitioning into Diagnostics refreshes
    /// `swkotor.ini` and host diagnostics.
    pub fn select_tab(&mut self, tab: Tab) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        match tab {
            Tab::Stability => self.refresh_nvidia(),
            Tab::Diagnostics => self.refresh_diagnostics(),
            Tab::Widescreen | Tab::Pazaak => {}
        }
    }

    /// Re-reads only `swkotor.ini` (when a valid **Game Installation** is open) and re-captures
    /// host diagnostics without re-reading `swkotor.exe` or discarding the cached **HUD Template**.
    pub fn refresh_diagnostics(&mut self) {
        if let OpenedInstall::Ready { install, status: st } = &mut self.install {
            st.ini = install.inspect_ini();
        }
        self.capture_diagnostics();
    }

    #[cfg(test)]
    fn host(&self) -> &H {
        &self.host
    }

    #[cfg(test)]
    fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn header_badge(&self) -> Badge {
        let Some(st) = self.install_status() else {
            return Badge { text: "No Game Selected".into(), tone: Tone::Warn };
        };
        match st.exe.report.build_status() {
            ExeBuildStatus::StockOriginal => {
                Badge { text: "GOG v1.03 Stock".into(), tone: Tone::Ok }
            }
            ExeBuildStatus::LegacyPatched { .. } => {
                Badge { text: "Legacy Patch Detected".into(), tone: Tone::Cyan }
            }
            ExeBuildStatus::PartiallyPatched { .. } => {
                Badge { text: "Partial Patch Detected".into(), tone: Tone::Warn }
            }
            ExeBuildStatus::Patched { applied } => {
                Badge { text: format!("GOG v1.03 · {applied} Active"), tone: Tone::Gold }
            }
            ExeBuildStatus::Recognised => {
                Badge { text: "v1.03 Recognised".into(), tone: Tone::Ok }
            }
            ExeBuildStatus::Unrecognised => {
                Badge { text: "Unrecognised Exe".into(), tone: Tone::Danger }
            }
        }
    }

    fn tab_badge(&self, tab: Tab) -> Badge {
        let Some(st) = self.install_status() else {
            return Badge { text: "—".into(), tone: Tone::Muted };
        };
        let r = &st.exe.report;
        match tab {
            Tab::Widescreen => {
                let ws_c = r.applied_count(PatchId::WIDESCREEN);
                match &st.hud_status {
                    OverrideHudStatus::Installed { width, height } => Badge {
                        text: format!("{width}x{height}"),
                        tone: if ws_c == PatchId::WIDESCREEN.len() { Tone::Ok } else { Tone::Cyan },
                    },
                    OverrideHudStatus::Incomplete { width, height, .. } => {
                        Badge { text: format!("{width}x{height}!"), tone: Tone::Warn }
                    }
                    OverrideHudStatus::ForeignConflict { .. } => {
                        Badge { text: "Conflict".into(), tone: Tone::Danger }
                    }
                    OverrideHudStatus::None => Badge {
                        text: format!("{ws_c}/{}", PatchId::WIDESCREEN.len()),
                        tone: if ws_c == PatchId::WIDESCREEN.len() { Tone::Ok } else { Tone::Muted },
                    },
                }
            }
            Tab::Pazaak => {
                let pz_c = r.applied_count(PatchId::PAZAAK);
                Badge {
                    text: format!("{pz_c}/{}", PatchId::PAZAAK.len()),
                    tone: if pz_c == PatchId::PAZAAK.len() {
                        Tone::Ok
                    } else if pz_c > 0 {
                        Tone::Cyan
                    } else {
                        Tone::Muted
                    },
                }
            }
            Tab::Stability => {
                let st_c = r.applied_count(PatchId::STABILITY);
                Badge {
                    text: format!("{st_c}/{}", PatchId::STABILITY.len()),
                    tone: if st_c > 0 { Tone::Cyan } else { Tone::Muted },
                }
            }
            Tab::Diagnostics => {
                let total = r.total_applied();
                Badge {
                    text: format!("{total}/{}", PatchId::ALL.len()),
                    tone: if total > 0 { Tone::Gold } else { Tone::Muted },
                }
            }
        }
    }

    pub fn nav_badges(&self) -> [(Tab, Badge); 4] {
        Tab::ALL.map(|tab| (tab, self.tab_badge(tab)))
    }

    pub fn quick_actions(&self) -> QuickActions {
        let (summary, can_apply_suite, can_undo) = match &self.install {
            OpenedInstall::Ready { status: st, .. } => (
                QuickInstallSummary::Ready {
                    exe_backup_protected: st.exe.has_backup(),
                    ini_backup_preserved: st.ini.has_backup(),
                    checksum_valid: st.exe.report.checksum_valid,
                },
                st.exe.report.all_widescreen_recognised(),
                st.exe.report.has_removable_patches() || st.hud_status.has_suite_files(),
            ),
            OpenedInstall::Unavailable(err) => {
                (QuickInstallSummary::Unavailable(err.clone()), false, false)
            }
        };
        QuickActions {
            summary,
            include_pazaak_in_suite: self.include_pazaak_in_suite,
            selected_size: self.display.selected_size(),
            can_apply_suite,
            can_undo,
        }
    }

    pub fn set_include_pazaak_in_suite(&mut self, include: bool) {
        self.include_pazaak_in_suite = include;
    }

    /// Includes or excludes an optional Stability **Patch** in **Apply Suite** using
    /// persist-before-commit: writes the candidate canonical list via [`UserPrefs`] first and
    /// updates in-memory state only on success. Rejects non-stability [`PatchId`] values.
    pub fn set_stability_in_suite(&mut self, id: PatchId, include: bool) {
        if !PatchId::STABILITY.contains(&id) {
            self.set_single_result(Err(format!(
                "{} is not a Stability Patch and cannot be configured for Apply Suite.",
                id.meta().name
            )));
            return;
        }
        let candidate: Vec<PatchId> = PatchId::STABILITY
            .iter()
            .copied()
            .filter(|&p| if p == id { include } else { self.suite_stability_patches.contains(&p) })
            .collect();
        match self.prefs.save_suite_stability_patches(&candidate) {
            Ok(()) => {
                self.suite_stability_patches = candidate;
                let msg = if self.suite_stability_patches.is_empty() {
                    "Apply Suite will leave optional stability patches as currently set.".to_string()
                } else {
                    let slugs: Vec<&str> = self
                        .suite_stability_patches
                        .iter()
                        .map(|p| p.meta().slug)
                        .collect();
                    format!("Apply Suite will also enable: {}.", slugs.join(", "))
                };
                self.set_single_result(Ok(msg));
            }
            Err(err) => self.set_single_result(Err(err)),
        }
    }

    pub fn activity_notes(&self) -> &[Note] {
        &self.activity_notes
    }

    pub fn dismiss_notes(&mut self) {
        self.activity_notes.clear();
    }

    pub fn apply_suite(&mut self) {
        self.apply_widescreen_workflow(true);
    }

    pub fn apply_widescreen(&mut self) {
        self.apply_widescreen_workflow(false);
    }

    /// Applies Widescreen **Patch**es, synchronizes the **Override HUD** (or removes it for a
    /// **Built-in HUD** size), updates `swkotor.ini`, and when `include_apply_suite_patches` is
    /// set also applies Pazaak (when enabled) and opted-in Stability **Patch**es.
    fn apply_widescreen_workflow(&mut self, include_apply_suite_patches: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.ready_install().cloned() else {
            self.activity_notes.push(Note { ok: false, text: NO_INSTALL_ERROR.into() });
            return;
        };

        let mut batch: Vec<PatchId> = PatchId::WIDESCREEN.to_vec();
        if include_apply_suite_patches {
            if self.include_pazaak_in_suite {
                batch.extend_from_slice(PatchId::PAZAAK);
            }
            for &id in PatchId::STABILITY {
                if self.suite_stability_patches.contains(&id) && !batch.contains(&id) {
                    batch.push(id);
                }
            }
        }

        let settings = self.display.screen_settings();
        match inst.apply(&ApplyRequest::with_screen(batch, settings)) {
            Ok(out) => self.push_apply_outcome_notes(out),
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_status();
    }

    pub fn restore_widescreen_only(&mut self) {
        self.activity_notes.clear();
        let Some(inst) = self.ready_install().cloned() else {
            self.activity_notes.push(Note { ok: false, text: NO_INSTALL_ERROR.into() });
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

    pub fn apply_pazaak_all(&mut self, enable: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.ready_install().cloned() else {
            self.activity_notes.push(Note { ok: false, text: NO_INSTALL_ERROR.into() });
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
                        self.activity_notes
                            .push(Note { ok: false, text: format!("Patch History warning: {w}") });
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

    /// **Full Undo**: restores every applied **Patch** to stock `swkotor.exe` bytes and removes
    /// suite-owned **Override HUD** files while preserving `swkotor.ini` (ADR-0001).
    pub fn full_undo(&mut self) {
        self.activity_notes.clear();
        let Some(inst) = self.ready_install().cloned() else {
            self.activity_notes.push(Note { ok: false, text: NO_INSTALL_ERROR.into() });
            return;
        };
        match inst.undo_all() {
            Ok(out) => {
                let exe_msg = if out.patches_restored.is_empty() {
                    "swkotor.exe was already at stock bytes.".into()
                } else {
                    format!(
                        "Restored {} binary patch(es) to stock swkotor.exe.",
                        out.patches_restored.len()
                    )
                };
                self.activity_notes.push(Note { ok: true, text: exe_msg });
                self.push_restore_outcome_tail(out.hud_removed, out.history_warning);
            }
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_status();
    }

    /// Toggles a single binary **Patch**; toggling `hud-routing` also synchronizes the
    /// **Override HUD** for the currently selected resolution (or removes it on disable).
    pub fn toggle_single_patch(&mut self, id: PatchId, enable: bool) {
        self.activity_notes.clear();
        let Some(inst) = self.ready_install().cloned() else {
            self.activity_notes.push(Note { ok: false, text: NO_INSTALL_ERROR.into() });
            return;
        };
        let meta = id.meta();
        if enable {
            let (w, h) = self.display.selected_size();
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
                        self.activity_notes
                            .push(Note { ok: false, text: format!("Patch History warning: {w}") });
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
                    self.push_restore_outcome_tail(out.hud_removed, out.history_warning);
                }
                Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
            }
        }
        self.refresh_status();
    }

    pub fn apply_nvidia_safe(&mut self) {
        let res = self.nvidia_profile.apply_safe().map(|out| {
            let msg = if out.changed {
                "NVIDIA Driver Profile updated: Threaded optimization = Off, Vulkan/OpenGL present method = Prefer native for swkotor.exe."
            } else {
                "NVIDIA Driver Profile for swkotor.exe already has safe settings applied."
            };
            (msg, out.undo_warning)
        });
        self.record_nvidia_outcome(res);
    }

    pub fn restore_nvidia(&mut self) {
        let res = self.nvidia_profile.restore().map(|out| {
            (
                "Restored previous NVIDIA Driver Profile settings for swkotor.exe.",
                out.undo_warning,
            )
        });
        self.record_nvidia_outcome(res);
    }

    fn record_nvidia_outcome(&mut self, res: Result<(&'static str, Option<String>), String>) {
        self.activity_notes.clear();
        match res {
            Ok((msg, undo_warning)) => {
                self.activity_notes.push(Note { ok: true, text: msg.into() });
                if let Some(w) = undo_warning {
                    self.activity_notes.push(Note { ok: false, text: format!("Warning: {w}") });
                }
            }
            Err(e) => self.activity_notes.push(Note { ok: false, text: e }),
        }
        self.refresh_nvidia();
    }

    pub fn open_keyboard_settings(&mut self) {
        let res = self
            .host
            .open_keyboard_settings()
            .map(|()| "Opened Windows Keyboard Settings.".to_string());
        self.set_single_result(res);
    }

    pub fn enable_hud_in_screenshots(&mut self) {
        let Some(inst) = self.ready_install().cloned() else {
            self.set_single_result(Err(NO_INSTALL_ERROR.into()));
            return;
        };
        let r = inst.enable_hud_in_screenshots().map(|commit| match commit {
            IniCommit::Written => "Saved GUIsInScreenShot=1 in swkotor.ini.".to_string(),
            IniCommit::Unchanged => "GUIsInScreenShot=1 is already set in swkotor.ini.".to_string(),
        });
        self.set_single_result(r);
        self.refresh_diagnostics();
    }

    pub fn test_install_write_access(&mut self) {
        let Some(inst) = self.ready_install() else {
            self.set_single_result(Err(NO_INSTALL_ERROR.into()));
            return;
        };
        let res = format_write_probe_result(inst.check_writable());
        self.set_single_result(res);
    }

    pub fn inspect_crashes(&mut self) {
        let history = self.prefs.patch_history();
        self.crash_reports = Some(diagnose::inspect_crashes(5, history.as_ref(), &self.host));
    }

    fn set_single_result(&mut self, res: Result<String, String>) {
        let note = match res {
            Ok(text) => Note { ok: true, text },
            Err(text) => Note { ok: false, text },
        };
        self.activity_notes = vec![note];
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
        if let Some(msg) = out.screen.status_message() {
            self.activity_notes.push(Note { ok: true, text: msg });
        }
        if let Some(w) = out.history_warning {
            self.activity_notes
                .push(Note { ok: false, text: format!("Patch History warning: {w}") });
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

    fn push_restore_outcome_notes(
        &mut self,
        out: RestoreOutcome,
        already_stock: &str,
        restored_msg: &str,
    ) {
        let msg = if out.patches_restored.is_empty() { already_stock } else { restored_msg };
        self.activity_notes.push(Note { ok: true, text: msg.into() });
        self.push_restore_outcome_tail(out.hud_removed, out.history_warning);
    }

    fn push_restore_outcome_tail(&mut self, hud_removed: bool, history_warning: Option<String>) {
        if hud_removed {
            self.activity_notes.push(Note {
                ok: true,
                text: "Removed suite-owned Override HUD files from Override/.".into(),
            });
        }
        if let Some(w) = history_warning {
            self.activity_notes
                .push(Note { ok: false, text: format!("Patch History warning: {w}") });
        }
    }

    pub fn widescreen_view(&self) -> WidescreenView<'_> {
        let report = self.exe_report();
        let can_modify = report.is_some_and(ExeReport::all_widescreen_recognised);
        let patches = report.map(|r| {
            [
                (PatchId::ResolutionGate, r.state(PatchId::ResolutionGate)),
                (PatchId::HudRouting, r.state(PatchId::HudRouting)),
                (PatchId::TooltipRouting, r.state(PatchId::TooltipRouting)),
            ]
        });
        WidescreenView {
            display: &self.display,
            preview_mode: self.preview,
            override_hud: override_hud_display(self.hud_status()),
            patches,
            can_apply: can_modify,
            can_restore: can_modify,
        }
    }

    pub fn pazaak_view(&self) -> PazaakView {
        let report = self.exe_report();
        let patches = report.map(|r| {
            [
                (PatchId::PazaakAlternateFirstTurn, r.state(PatchId::PazaakAlternateFirstTurn)),
                (PatchId::PazaakReseedShuffle, r.state(PatchId::PazaakReseedShuffle)),
            ]
        });
        let applied_count = report.map_or(0, |r| r.applied_count(PatchId::PAZAAK));
        let applied_tone = if applied_count == PatchId::PAZAAK.len() { Tone::Ok } else { Tone::Muted };
        let has_legacy_reseed =
            report.is_some_and(|r| r.state(PatchId::PazaakReseedShuffle) == PatchState::Legacy);
        let can_modify = report.is_some_and(ExeReport::all_pazaak_recognised);
        PazaakView {
            patches,
            applied_count,
            applied_tone,
            legacy_reseed_banner: has_legacy_reseed.then_some(LEGACY_PAZAAK_RESEED_BANNER),
            can_apply: can_modify,
            can_restore: can_modify,
            apply_label: if has_legacy_reseed {
                "Upgrade & Apply Pazaak Fixes"
            } else {
                "Apply All Pazaak Fixes"
            },
        }
    }

    pub fn stability_view(&self) -> StabilityView<'_> {
        const _: () = assert!(PatchId::STABILITY.len() == 3);
        let nvidia = match &self.nvidia_status {
            Ok(status) => Ok(NvidiaView { status, controls: derive_nvidia_controls(status) }),
            Err(err) => Err(err.as_str()),
        };
        let patches = self.exe_report().map(|r| {
            std::array::from_fn(|i| {
                let id = PatchId::STABILITY[i];
                StabilityPatch {
                    id,
                    state: r.state(id),
                    included_in_suite: self.suite_stability_patches.contains(&id),
                }
            })
        });
        StabilityView { nvidia, patches }
    }

    pub fn diagnostics_view(&self) -> DiagnosticsView<'_> {
        const _: () = assert!(PatchId::ALL.len() == 8);
        let exe = self.exe_report().map(|r| ExeInspectorView {
            sha256: &r.sha256,
            patches: std::array::from_fn(|i| {
                let id = PatchId::ALL[i];
                (id, r.state(id))
            }),
        });
        DiagnosticsView {
            can_run_install_checks: exe.is_some(),
            exe,
            diagnostics: &self.diagnostics,
            crash_reports: self.crash_reports.as_ref(),
        }
    }

    pub fn select_resolution(&mut self, width: u32, height: u32) {
        self.display.select_resolution(width, height);
    }

    pub fn set_refresh(&mut self, hz: u32) {
        self.display.set_refresh(hz);
    }

    pub fn reset_safe_refresh(&mut self) {
        self.display.reset_safe_refresh();
    }

    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.display.set_fullscreen(fullscreen);
    }

    pub fn set_only_wide(&mut self, only_wide: bool) {
        self.display.set_only_wide(only_wide);
    }

    pub fn set_preview_mode(&mut self, mode: PreviewMode) {
        self.preview = mode;
    }

    fn exe_report(&self) -> Option<&ExeReport> {
        self.install_status().map(|st| &st.exe.report)
    }

    fn hud_status(&self) -> &OverrideHudStatus {
        match self.install_status() {
            Some(st) => &st.hud_status,
            None => &OverrideHudStatus::None,
        }
    }

    pub fn active_tab(&self) -> Tab {
        self.active_tab
    }

    pub fn game_dir(&self) -> &str {
        &self.game_dir
    }

    pub fn detected_dirs(&self) -> &[String] {
        &self.detected_dirs
    }

    fn install_status(&self) -> Option<&InstallStatus> {
        match &self.install {
            OpenedInstall::Ready { status, .. } => Some(status.as_ref()),
            OpenedInstall::Unavailable(_) => None,
        }
    }
}

fn derive_nvidia_controls(st: &NvidiaStatus) -> NvidiaControls {
    let is_safe = st.is_safe();
    let badge = if is_safe {
        Badge { text: "Old-Game Safe".into(), tone: Tone::Ok }
    } else {
        Badge { text: "Needs Tuning".into(), tone: Tone::Warn }
    };
    match &st.undo {
        UndoState::None => NvidiaControls {
            badge,
            corrupt_banner: None,
            can_apply: !is_safe,
            can_restore: false,
            apply_hover: Some(
                "Applies old-game-safe OpenGL settings for swkotor.exe and saves a Driver Undo Snapshot first.",
            ),
            apply_disabled_hover: is_safe.then(|| {
                "NVIDIA Driver Profile already has old-game-safe settings applied.".to_string()
            }),
            restore_hover: None,
            restore_disabled_hover: Some(
                "No Driver Undo Snapshot is saved yet. Apply safe settings first to capture your current values."
                    .to_string(),
            ),
        },
        UndoState::Available => NvidiaControls {
            badge,
            corrupt_banner: None,
            can_apply: !is_safe,
            can_restore: true,
            apply_hover: Some(
                "Applies old-game-safe OpenGL settings for swkotor.exe while preserving your existing Driver Undo Snapshot.",
            ),
            apply_disabled_hover: is_safe.then(|| {
                "NVIDIA Driver Profile already has old-game-safe settings applied.".to_string()
            }),
            restore_hover: Some(
                "Restores your prior swkotor.exe NVIDIA Driver Profile settings from the saved Driver Undo Snapshot.",
            ),
            restore_disabled_hover: None,
        },
        UndoState::Corrupt { path, reason } => NvidiaControls {
            badge,
            corrupt_banner: Some(format!(
                "Corrupt Driver Undo Snapshot at {} ({reason}). Inspect or remove this file, then click Refresh or re-open this tab before applying or restoring NVIDIA settings.",
                path.display()
            )),
            can_apply: false,
            can_restore: false,
            apply_hover: None,
            apply_disabled_hover: Some(format!(
                "Disabled because the Driver Undo Snapshot at {} is corrupt. Inspect or remove it before applying NVIDIA settings.",
                path.display()
            )),
            restore_hover: None,
            restore_disabled_hover: Some(format!(
                "Disabled because the Driver Undo Snapshot at {} is corrupt. Inspect or remove it before restoring NVIDIA settings.",
                path.display()
            )),
        },
    }
}

fn override_hud_display(status: &OverrideHudStatus) -> OverrideHudDisplay {
    match status {
        OverrideHudStatus::None => OverrideHudDisplay {
            badge: Badge { text: "Override HUD: none".into(), tone: Tone::Muted },
            tooltip: "No Override HUD files installed in Override/.".into(),
            conflict_banner: None,
        },
        OverrideHudStatus::Installed { width, height } => OverrideHudDisplay {
            badge: Badge { text: format!("Override HUD: {width}x{height}"), tone: Tone::Ok },
            tooltip: "Suite-owned Override HUD files in Override/ are verified.".into(),
            conflict_banner: None,
        },
        OverrideHudStatus::Incomplete { width, height, missing } => OverrideHudDisplay {
            badge: Badge {
                text: format!("Override HUD: {width}x{height} (incomplete)"),
                tone: Tone::Warn,
            },
            tooltip: format!(
                "Missing or outdated Override HUD file(s): {}.\nApply to repair, or use Undo Everything to clean up remaining suite files.",
                missing.join(", ")
            ),
            conflict_banner: None,
        },
        OverrideHudStatus::ForeignConflict { files, has_suite_files } => {
            let extra = if *has_suite_files {
                "\nUndo Everything removes only verified suite files and preserves foreign files."
            } else {
                ""
            };
            let detail = if *has_suite_files {
                "Built-in HUD sizes and Undo Everything stay safe — foreign files are never overwritten or deleted."
            } else {
                "Move or back up the conflicting file(s) before applying a custom resolution; Built-in HUD sizes can still be applied."
            };
            OverrideHudDisplay {
                badge: Badge { text: "Override HUD: foreign mod conflict".into(), tone: Tone::Danger },
                tooltip: format!(
                    "Conflicting file(s) in Override/: {}.\nMove or back up these files before applying a custom-resolution Override HUD.{extra}",
                    files.join(", ")
                ),
                conflict_banner: Some(format!(
                    "Foreign HUD mod conflict in Override/ ({}). {detail}",
                    files.join(", ")
                )),
            }
        }
    }
}

fn format_write_probe_result(res: Result<(), WriteProbeError>) -> Result<String, String> {
    match res {
        Ok(()) => Ok("Game Installation is writable — TGA screenshot saves are allowed.".to_string()),
        Err(WriteProbeError::Write(err)) => Err(format!(
            "Cannot write files in Game Installation ({err}); check Windows Controlled Folder Access."
        )),
        Err(WriteProbeError::Cleanup { path, reason }) => Err(format!(
            "Game Installation accepted a write probe, but could not delete temporary file {} ({reason}); remove it manually and check folder permissions.",
            path.display()
        )),
    }
}

fn same_install_root(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnose::MockHost;
    use crate::display::Mode;
    use crate::hud;
    use crate::nvidia::MockDrsAdapter;
    use crate::patch;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-desktop-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_game_dir(root: &Path) -> PathBuf {
        fs::create_dir_all(root).unwrap();
        patch::tests::fake_stock_exe(root);
        hud::tests::write_synthetic_gui_archives(root);
        fs::write(
            root.join("swkotor.ini"),
            "[Sound Options]\r\nMusic Volume=77\r\n\r\n[Graphics Options]\r\nWidth=1920\r\nHeight=1080\r\nRefreshRate=60\r\nFullScreen=1\r\n",
        )
        .unwrap();
        root.to_path_buf()
    }

    fn standard_display() -> DisplaySelection {
        DisplaySelection::new(
            vec![
                Mode { width: 2560, height: 1440, refresh_rates: vec![144, 60] },
                Mode { width: 1920, height: 1080, refresh_rates: vec![144, 60] },
                Mode { width: 1280, height: 720, refresh_rates: vec![60] },
                Mode { width: 1024, height: 768, refresh_rates: vec![60] },
                Mode { width: 800, height: 600, refresh_rates: vec![60] },
            ],
            Some((2560, 1440, 60)),
        )
    }

    fn test_drs() -> MockDrsAdapter {
        MockDrsAdapter::without_profile()
    }

    fn tab_badge<H: HostEnv, B: DrsBackend>(state: &DesktopState<H, B>, tab: Tab) -> Badge {
        state
            .nav_badges()
            .into_iter()
            .find_map(|(t, b)| (t == tab).then_some(b))
            .expect("tab present in nav_badges")
    }

    fn patch_state<H: HostEnv, B: DrsBackend>(state: &DesktopState<H, B>, id: PatchId) -> PatchState {
        state
            .diagnostics_view()
            .exe
            .expect("valid exe in diagnostics_view")
            .patches
            .into_iter()
            .find_map(|(p, st)| (p == id).then_some(st))
            .expect("patch present in diagnostics_view")
    }

    fn applied_count<H: HostEnv, B: DrsBackend>(state: &DesktopState<H, B>, ids: &[PatchId]) -> usize {
        ids.iter().filter(|&&id| patch_state(state, id).is_applied()).count()
    }

    fn suite_stability_opt_ins<H: HostEnv, B: DrsBackend>(state: &DesktopState<H, B>) -> Vec<PatchId> {
        state
            .stability_view()
            .patches
            .expect("valid stability patches")
            .into_iter()
            .filter(|p| p.included_in_suite)
            .map(|p| p.id)
            .collect()
    }

    fn read_ini_screen(game_dir: &Path) -> Option<crate::display::ScreenSettings> {
        crate::ini::GameIni::new(game_dir).inspect().screen()
    }

    #[test]
    fn startup_precedence_resolves_explicit_remembered_detected_and_empty_without_fallback_on_invalid_explicit() {
        let dir = temp_dir("startup-precedence");
        let explicit_dir = make_game_dir(&dir.join("explicit"));
        let remembered_dir = make_game_dir(&dir.join("remembered"));
        let detected_dir = make_game_dir(&dir.join("detected"));
        let prefs_dir = dir.join("prefs");

        let prefs = UserPrefs::in_dir(&prefs_dir);
        prefs.save_last_game_dir(&remembered_dir.to_string_lossy());

        // 1. Explicit valid launch path beats remembered and detected.
        let s1 = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![detected_dir.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: Some(explicit_dir.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Pazaak),
            },
            prefs.clone(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(s1.active_tab(), Tab::Pazaak);
        assert_eq!(s1.game_dir(), explicit_dir.to_string_lossy());
        assert!(s1.diagnostics_view().can_run_install_checks, "explicit valid path must open cleanly");

        // 2. Explicit invalid launch path reports an error and NEVER silently falls back.
        prefs.save_last_game_dir(&remembered_dir.to_string_lossy());
        let missing_dir = dir.join("does-not-exist");
        let s2 = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![detected_dir.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: Some(missing_dir.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            prefs.clone(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(s2.active_tab(), Tab::Widescreen);
        assert_eq!(s2.game_dir(), missing_dir.to_string_lossy());
        assert!(!s2.diagnostics_view().can_run_install_checks);
        match s2.quick_actions().summary {
            QuickInstallSummary::Unavailable(err) => {
                assert!(err.contains("swkotor.exe"), "unexpected error: {err}");
            }
            QuickInstallSummary::Ready { .. } => panic!("explicit invalid path must not open"),
        }

        // 3. Remembered valid last-game-dir.txt beats detected list when no explicit arg is given.
        let s3 = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![detected_dir.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            prefs.clone(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(s3.game_dir(), remembered_dir.to_string_lossy());
        assert!(s3.diagnostics_view().can_run_install_checks);

        // 4. Stale/deleted last-game-dir.txt falls back to first detected installation.
        prefs.save_last_game_dir(&dir.join("deleted-install").to_string_lossy());
        let s4 = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![detected_dir.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            prefs.clone(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(s4.game_dir(), detected_dir.to_string_lossy());
        assert!(s4.diagnostics_view().can_run_install_checks);

        // 5. Empty when explicit, remembered, and detected are all absent.
        let empty_prefs = UserPrefs::in_dir(dir.join("empty-prefs"));
        let s5 = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            empty_prefs,
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(s5.game_dir(), "");
        assert!(!s5.diagnostics_view().can_run_install_checks);
        assert!(matches!(s5.quick_actions().summary, QuickInstallSummary::Unavailable(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefs_persistence_remembers_opened_install_tolerates_unwritable_dir_and_ephemeral_writes_nothing() {
        const CHILD_ENV: &str = "KOTOR_DESKTOP_EPHEMERAL_CHILD";

        if let Ok(game_dir) = std::env::var(CHILD_ENV) {
            let mut state = DesktopState::with_env(
                DesktopStartup {
                    detected_dirs: Vec::new(),
                    display: standard_display(),
                    initial_game: None,
                    initial_tab: None,
                },
                UserPrefs::ephemeral(),
                MockHost::default(),
                test_drs(),
            );
            state.open_game_dir(&game_dir);
            assert!(state.diagnostics_view().can_run_install_checks);
            assert_eq!(state.game_dir(), game_dir);
            state.apply_suite();
            assert!(applied_count(&state, PatchId::ALL) > 0);
            state.toggle_single_patch(PatchId::LargeAddressAware, true);
            state.full_undo();
            assert_eq!(applied_count(&state, PatchId::ALL), 0);
            return;
        }

        let dir = temp_dir("prefs-isolation");
        let game_a = make_game_dir(&dir.join("game-a"));
        let game_b = make_game_dir(&dir.join("game-b"));
        let prefs_dir = dir.join("prefs");

        // Directory-backed prefs persist last-game-dir.txt and initial Patch History on open_game_dir.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game_a.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("last-game-dir.txt")).unwrap(),
            game_a.to_string_lossy()
        );
        assert!(prefs_dir.join("history.txt").is_file());

        state.open_game_dir(&game_b.to_string_lossy());
        assert_eq!(state.game_dir(), game_b.to_string_lossy());
        assert_eq!(
            fs::read_to_string(prefs_dir.join("last-game-dir.txt")).unwrap(),
            game_b.to_string_lossy()
        );

        // Unwritable prefs dir never blocks opening a valid Game Installation.
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, "blocker").unwrap();
        let blocked_state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game_a.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::in_dir(blocker.join("suite")),
            MockHost::default(),
            test_drs(),
        );
        assert!(blocked_state.diagnostics_view().can_run_install_checks);
        assert_eq!(blocked_state.game_dir(), game_a.to_string_lossy());

        // Ephemeral mode writes zero files to APPDATA or CWD even when opening a valid Game Installation.
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "desktop::tests::prefs_persistence_remembers_opened_install_tolerates_unwritable_dir_and_ephemeral_writes_nothing",
            ])
            .env(CHILD_ENV, &game_a)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "ephemeral child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert_eq!(fs::read_dir(&appdata).unwrap().count(), 0, "ephemeral mode must not touch APPDATA");
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0, "ephemeral mode must not touch CWD");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_game_dir_and_refresh_all_distinguish_same_root_from_changed_root_and_preserve_or_reload_hud_template() {
        let dir = temp_dir("refresh-and-hud-template");
        let game_a = make_game_dir(&dir.join("game-a"));
        let game_b = make_game_dir(&dir.join("game-b"));
        fs::write(
            game_b.join("swkotor.ini"),
            "[Graphics Options]\r\nWidth=2560\r\nHeight=1440\r\nRefreshRate=144\r\nFullScreen=1\r\n",
        )
        .unwrap();

        let prefs_dir = dir.join("prefs");
        let adapter = MockDrsAdapter::without_profile();
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game_a.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            adapter.clone(),
        );
        assert_eq!(state.widescreen_view().display.selected_size(), (1920, 1080));
        assert!(!state.stability_view().nvidia.unwrap().status.is_safe());

        // Populate HUD Template + preview cache for 1920x1080.
        assert!(state.hud_preview().expect("preview available").result.is_ok());

        // Remove base GUI archive on disk, then mutate resolution and run a no-op workflow
        // (`restore_widescreen_only` on a stock exe) whose internal status refresh must keep the
        // cached HUD Template alive without re-recording Patch History.
        fs::remove_file(game_a.join("chitin.key")).unwrap();
        let history_before = fs::read_to_string(prefs_dir.join("history.txt")).unwrap();
        state.select_resolution(2560, 1440);
        state.restore_widescreen_only();
        assert!(
            state.hud_preview().expect("preview available").result.is_ok(),
            "post-mutation refresh must keep cached HUD Template alive"
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("history.txt")).unwrap(),
            history_before,
            "no-op post-mutation refresh must not re-record Patch History"
        );

        // Customize display choices and mutate NVIDIA profile externally; refresh_all on the same path
        // must preserve display choices, discard cached HUD Template (observing missing chitin.key),
        // and refresh the NVIDIA Driver Profile.
        state.select_resolution(1280, 720);
        state.set_refresh(60);
        state.set_fullscreen(false);
        adapter.write_settings(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]).unwrap();

        state.refresh_all(&game_a.to_string_lossy());
        assert_eq!(state.widescreen_view().display.selected_size(), (1280, 720));
        assert!(!state.widescreen_view().display.effective_fullscreen());
        assert!(
            state.hud_preview().expect("preview error cached").result.is_err(),
            "refresh_all must discard cached HUD Template and reload archives"
        );
        assert!(
            state.stability_view().nvidia.unwrap().status.is_safe(),
            "refresh_all must refresh NVIDIA Driver Profile"
        );

        // Restore archives and pass an edited draft path resolving to the SAME root (swkotor.exe);
        // display choices stay preserved while freshly restored archives load cleanly.
        hud::tests::write_synthetic_gui_archives(&game_a);
        state.refresh_all(&game_a.join("swkotor.exe").to_string_lossy());
        assert_eq!(state.game_dir(), game_a.to_string_lossy());
        assert_eq!(state.widescreen_view().display.selected_size(), (1280, 720));
        assert!(!state.widescreen_view().display.effective_fullscreen());
        assert!(state.hud_preview().expect("preview reloaded").result.is_ok());

        // Edited draft path pointing to a DIFFERENT Game Installation root must re-pick defaults.
        state.refresh_all(&game_b.to_string_lossy());
        assert_eq!(state.game_dir(), game_b.to_string_lossy());
        let b_view = state.widescreen_view();
        assert_eq!(b_view.display.selected_size(), (2560, 1440));
        assert_eq!(b_view.display.refresh_hz(), 144);
        assert!(b_view.display.effective_fullscreen());

        // Explicit open_game_dir always re-picks default display settings even for the same root.
        state.select_resolution(1280, 720);
        state.open_game_dir(&game_b.to_string_lossy());
        let reopened_view = state.widescreen_view();
        assert_eq!(reopened_view.display.selected_size(), (2560, 1440));
        assert_eq!(reopened_view.display.refresh_hz(), 144);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_tab_refreshes_nvidia_on_stability_and_diagnostics_on_diagnostics_and_is_noop_when_unchanged() {
        let dir = temp_dir("select-tab");
        let game = make_game_dir(&dir.join("game"));
        let adapter = MockDrsAdapter::without_profile();

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Widescreen),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            adapter.clone(),
        );
        // Warm cached HUD Template, then delete chitin.key to verify tab switch does not discard it.
        assert!(state.hud_preview().unwrap().result.is_ok());
        fs::remove_file(game.join("chitin.key")).unwrap();

        let initial_scans = state.host().process_names_call_count();
        assert_eq!(initial_scans, 1);

        // Externally enable GUIsInScreenShot=1 in swkotor.ini; switching to Diagnostics must re-read
        // swkotor.ini and run exactly one process scan without discarding the cached HUD Template.
        fs::write(
            game.join("swkotor.ini"),
            "[Game Options]\r\nGUIsInScreenShot=1\r\n[Graphics Options]\r\nWidth=1920\r\nHeight=1080\r\n",
        )
        .unwrap();
        state.select_tab(Tab::Diagnostics);
        assert_eq!(state.active_tab(), Tab::Diagnostics);
        assert_eq!(state.host().process_names_call_count(), initial_scans + 1);
        assert!(
            state
                .diagnostics_view()
                .diagnostics
                .screenshot_checks
                .iter()
                .any(|item| item.ok && item.text.contains("GUIsInScreenShot=1")),
            "switching to Diagnostics must refresh swkotor.ini checks"
        );
        state.select_resolution(2560, 1440);
        assert!(
            state.hud_preview().unwrap().result.is_ok(),
            "Diagnostics refresh must keep cached HUD Template alive"
        );

        // Selecting Diagnostics again is a no-op (zero extra process scans).
        state.select_tab(Tab::Diagnostics);
        assert_eq!(state.host().process_names_call_count(), initial_scans + 1);

        // Externally update NVIDIA profile; switching to Stability refreshes nvidia_status,
        // while re-selecting Stability is a no-op.
        assert!(!state.stability_view().nvidia.unwrap().status.is_safe());
        adapter.write_settings(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]).unwrap();
        state.select_tab(Tab::Stability);
        assert_eq!(state.active_tab(), Tab::Stability);
        assert!(state.stability_view().nvidia.unwrap().status.is_safe());

        // Revert adapter back to unsafe; clicking Stability again must NOT re-query because it's a no-op.
        adapter.write_settings(&[(0x20C1_221E, 0), (0x20D6_90F8, 2)]).unwrap();
        state.select_tab(Tab::Stability);
        assert!(
            state.stability_view().nvidia.unwrap().status.is_safe(),
            "selecting already-active Stability tab must be a no-op"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_badge_tab_badges_and_quick_actions_reflect_coherent_install_states() {
        use crate::display::ScreenSettings;
        use crate::install::ApplyRequest;

        let dir = temp_dir("badges-and-gating");

        // 1. Missing / unopened installation.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(
            state.header_badge(),
            Badge { text: "No Game Selected".into(), tone: Tone::Warn }
        );
        for (_, badge) in state.nav_badges() {
            assert_eq!(badge, Badge { text: "—".into(), tone: Tone::Muted });
        }
        let qa = state.quick_actions();
        assert!(!qa.can_apply_suite);
        assert!(!qa.can_undo);
        assert!(qa.include_pazaak_in_suite);
        assert!(matches!(qa.summary, QuickInstallSummary::Unavailable(_)));

        // 2. Valid stock synthetic installation.
        let game = make_game_dir(&dir.join("stock"));
        state.open_game_dir(&game.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "v1.03 Recognised".into(), tone: Tone::Ok }
        );
        assert_eq!(tab_badge(&state, Tab::Widescreen), Badge { text: "0/3".into(), tone: Tone::Muted });
        assert_eq!(tab_badge(&state, Tab::Pazaak), Badge { text: "0/2".into(), tone: Tone::Muted });
        assert_eq!(tab_badge(&state, Tab::Stability), Badge { text: "0/3".into(), tone: Tone::Muted });
        assert_eq!(tab_badge(&state, Tab::Diagnostics), Badge { text: "0/8".into(), tone: Tone::Muted });
        let qa = state.quick_actions();
        assert!(qa.can_apply_suite);
        assert!(!qa.can_undo);
        assert_eq!(
            qa.summary,
            QuickInstallSummary::Ready {
                exe_backup_protected: false,
                ini_backup_preserved: false,
                checksum_valid: true,
            }
        );

        // 3. Patched install with installed Override HUD + partial Pazaak + Stability.
        let direct = GameInstall::open(&game).unwrap();
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        direct
            .apply(&ApplyRequest::with_screen(
                vec![
                    PatchId::ResolutionGate,
                    PatchId::HudRouting,
                    PatchId::TooltipRouting,
                    PatchId::PazaakAlternateFirstTurn,
                    PatchId::LargeAddressAware,
                ],
                screen,
            ))
            .unwrap();
        state.refresh_all(&game.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "GOG v1.03 · 5 Active".into(), tone: Tone::Gold }
        );
        assert_eq!(
            tab_badge(&state, Tab::Widescreen),
            Badge { text: "2560x1440".into(), tone: Tone::Ok }
        );
        assert_eq!(tab_badge(&state, Tab::Pazaak), Badge { text: "1/2".into(), tone: Tone::Cyan });
        assert_eq!(tab_badge(&state, Tab::Stability), Badge { text: "1/3".into(), tone: Tone::Cyan });
        assert_eq!(tab_badge(&state, Tab::Diagnostics), Badge { text: "5/8".into(), tone: Tone::Gold });
        let qa = state.quick_actions();
        assert!(qa.can_apply_suite);
        assert!(qa.can_undo);
        assert_eq!(
            qa.summary,
            QuickInstallSummary::Ready {
                exe_backup_protected: true,
                ini_backup_preserved: true,
                checksum_valid: true,
            }
        );

        // 4. Incomplete Override HUD (missing tooltip6X4.gui) -> warning badge & still undoable.
        fs::remove_file(game.join("Override/tooltip6X4.gui")).unwrap();
        state.refresh_all(&game.to_string_lossy());
        assert_eq!(
            tab_badge(&state, Tab::Widescreen),
            Badge { text: "2560x1440!".into(), tone: Tone::Warn }
        );
        assert!(state.quick_actions().can_undo);

        // 5. Foreign conflict Override HUD -> danger badge.
        fs::write(game.join("Override/mipc28x6.gui"), b"FOREIGN_HUD").unwrap();
        state.refresh_all(&game.to_string_lossy());
        assert_eq!(
            tab_badge(&state, Tab::Widescreen),
            Badge { text: "Conflict".into(), tone: Tone::Danger }
        );

        // 6. Legacy patch detected -> cyan header badge.
        let legacy_dir = dir.join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        patch::tests::write_legacy_pazaak_reseed_exe(&legacy_dir);
        state.open_game_dir(&legacy_dir.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "Legacy Patch Detected".into(), tone: Tone::Cyan }
        );
        assert!(state.quick_actions().can_undo);

        // 7. Unrecognised exe (corrupted widescreen site) -> danger header badge, apply disabled.
        let corrupt_dir = dir.join("corrupt");
        fs::create_dir_all(&corrupt_dir).unwrap();
        let corrupt_exe = patch::tests::fake_stock_exe(&corrupt_dir);
        patch::tests::corrupt_patch_site(&corrupt_exe, PatchId::ResolutionGate);
        state.open_game_dir(&corrupt_dir.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "Unrecognised Exe".into(), tone: Tone::Danger }
        );
        assert!(!state.quick_actions().can_apply_suite);
        assert!(!state.quick_actions().can_undo);

        // 8. Non-PE swkotor.exe (Unavailable) degrades coherently.
        let bad_pe_dir = dir.join("bad-pe");
        fs::create_dir_all(&bad_pe_dir).unwrap();
        fs::write(bad_pe_dir.join("swkotor.exe"), b"not a valid PE").unwrap();
        state.open_game_dir(&bad_pe_dir.to_string_lossy());
        assert!(!state.diagnostics_view().can_run_install_checks);
        assert_eq!(
            state.header_badge(),
            Badge { text: "No Game Selected".into(), tone: Tone::Warn }
        );
        assert_eq!(tab_badge(&state, Tab::Widescreen), Badge { text: "—".into(), tone: Tone::Muted });
        let qa_bad = state.quick_actions();
        assert!(!qa_bad.can_apply_suite);
        assert!(!qa_bad.can_undo);
        assert!(matches!(qa_bad.summary, QuickInstallSummary::Unavailable(ref msg) if msg.contains("PE")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_patch_executable_surfaces_warning_badge_enables_full_undo_and_recovers_cleanly() {
        use crate::install::ApplyRequest;

        let dir = temp_dir("partial-badge-and-undo");
        let game = make_game_dir(&dir.join("partial-only"));
        let exe = game.join("swkotor.exe");
        let stock_exe = fs::read(&exe).unwrap();
        let original_ini = fs::read(game.join("swkotor.ini")).unwrap();
        patch::tests::make_partial_patch_site(&exe, PatchId::PazaakAlternateFirstTurn);

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );

        // Partial-only executable with no Override HUD: warning badge + Full Undo enabled.
        assert_eq!(patch_state(&state, PatchId::PazaakAlternateFirstTurn), PatchState::Partial);
        assert_eq!(applied_count(&state, PatchId::ALL), 0);
        assert_eq!(
            state.header_badge(),
            Badge { text: "Partial Patch Detected".into(), tone: Tone::Warn }
        );
        let qa = state.quick_actions();
        assert!(qa.can_apply_suite);
        assert!(qa.can_undo, "Full Undo must be enabled for Partial-only executables");

        // Full Undo recovers cleanly back to stock bytes while preserving swkotor.ini (ADR-0001).
        state.full_undo();
        assert_eq!(fs::read(&exe).unwrap(), stock_exe);
        assert_eq!(fs::read(game.join("swkotor.ini")).unwrap(), original_ini);
        assert!(state.activity_notes().iter().all(|n| n.ok));
        assert!(
            state.activity_notes().iter().any(|n| n.text.contains("Restored 1 binary patch")),
            "unexpected activity notes: {:?}",
            state.activity_notes()
        );
        assert_eq!(
            state.header_badge(),
            Badge { text: "v1.03 Recognised".into(), tone: Tone::Ok }
        );
        assert!(!state.quick_actions().can_undo);

        // Applied + Partial executable still warns with Partial Patch Detected (precedence over Active)
        // and Full Undo restores both patches cleanly.
        let direct = GameInstall::open(&game).unwrap();
        direct.apply(&ApplyRequest::patches(vec![PatchId::ResolutionGate])).unwrap();
        patch::tests::make_partial_patch_site(&exe, PatchId::PazaakAlternateFirstTurn);
        state.refresh_all(&game.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "Partial Patch Detected".into(), tone: Tone::Warn }
        );
        assert!(state.quick_actions().can_undo);
        state.full_undo();
        assert_eq!(fs::read(&exe).unwrap(), stock_exe);
        assert_eq!(
            state.header_badge(),
            Badge { text: "v1.03 Recognised".into(), tone: Tone::Ok }
        );
        assert!(!state.quick_actions().can_undo);

        // Legacy + Partial executable keeps Legacy Patch Detected precedence.
        let legacy_partial_dir = dir.join("legacy-plus-partial");
        fs::create_dir_all(&legacy_partial_dir).unwrap();
        let legacy_exe = patch::tests::write_legacy_pazaak_reseed_exe(&legacy_partial_dir);
        patch::tests::make_partial_patch_site(&legacy_exe, PatchId::PazaakAlternateFirstTurn);
        state.open_game_dir(&legacy_partial_dir.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "Legacy Patch Detected".into(), tone: Tone::Cyan }
        );
        assert!(state.quick_actions().can_undo);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_suite_composes_widescreen_optional_pazaak_and_stability_opt_ins_and_full_undo_preserves_ini() {
        let dir = temp_dir("apply-suite-and-undo");
        let game = make_game_dir(&dir.join("game"));
        let stock_exe = fs::read(game.join("swkotor.exe")).unwrap();
        let prefs_dir = dir.join("prefs");
        fs::create_dir_all(&prefs_dir).unwrap();
        // Seed play-with.txt with valid, duplicate, non-stability, and unknown slugs.
        fs::write(
            prefs_dir.join("play-with.txt"),
            "large-address-aware\nunknown-slug\nresolution-gate\nlarge-address-aware\n",
        )
        .unwrap();

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            test_drs(),
        );
        assert!(state.quick_actions().include_pazaak_in_suite);
        state.select_resolution(2560, 1440);
        state.set_refresh(60);
        state.set_fullscreen(true);

        // Warm cached HUD Template, then remove chitin.key after Apply Suite to verify Full Undo
        // preserves the cached HUD Template via refresh_status.
        assert!(state.hud_preview().unwrap().result.is_ok());

        // Apply Suite: Widescreen (3) + Pazaak (2) + LargeAddressAware (1) = 6 patches + 2560x1440 HUD + INI.
        state.apply_suite();
        assert_eq!(applied_count(&state, PatchId::WIDESCREEN), 3);
        assert_eq!(applied_count(&state, PatchId::PAZAAK), 2);
        assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(patch_state(&state, PatchId::ReleaseHeldKeys), PatchState::Stock);
        assert_eq!(patch_state(&state, PatchId::MoviesKeepScreen), PatchState::Stock);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: 2560x1440".into(), tone: Tone::Ok }
        );
        assert_eq!(read_ini_screen(&game).map(|s| (s.width, s.height)), Some((2560, 1440)));
        assert!(!state.activity_notes().is_empty());
        assert!(state.activity_notes().iter().all(|n| n.ok));
        assert!(fs::read_to_string(prefs_dir.join("history.txt")).unwrap().contains("Made-to-fit HUD files"));

        // Player edits audio volume in swkotor.ini during gameplay (ADR-0001 preservation check).
        let ini_path = game.join("swkotor.ini");
        let edited_ini = fs::read_to_string(&ini_path).unwrap().replace("Music Volume=77", "Music Volume=42");
        fs::write(&ini_path, edited_ini).unwrap();
        fs::remove_file(game.join("chitin.key")).unwrap();

        // Full Undo restores exact stock exe & removes Override HUD while preserving swkotor.ini & HUD Template.
        state.full_undo();
        assert_eq!(fs::read(game.join("swkotor.exe")).unwrap(), stock_exe);
        assert!(!game.join("Override/mipc28x6.gui").exists());
        assert!(fs::read_to_string(&ini_path).unwrap().contains("Music Volume=42"));
        assert_eq!(applied_count(&state, PatchId::ALL), 0);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );
        assert_eq!(
            state.quick_actions().summary,
            QuickInstallSummary::Ready {
                exe_backup_protected: true,
                ini_backup_preserved: true,
                checksum_valid: true,
            }
        );
        assert!(state.activity_notes().iter().all(|n| n.ok));
        state.select_resolution(1920, 1080);
        assert!(
            state.hud_preview().unwrap().result.is_ok(),
            "Full Undo must preserve cached HUD Template"
        );

        state.dismiss_notes();
        assert!(state.activity_notes().is_empty());

        // Disabling include_pazaak_in_suite excludes Pazaak from Apply Suite while keeping Widescreen + Stability opt-ins.
        hud::tests::write_synthetic_gui_archives(&game);
        state.set_include_pazaak_in_suite(false);
        assert!(!state.quick_actions().include_pazaak_in_suite);
        state.select_resolution(1024, 768); // Built-in HUD size
        state.apply_suite();
        assert_eq!(applied_count(&state, PatchId::WIDESCREEN), 3);
        assert_eq!(applied_count(&state, PatchId::PAZAAK), 0);
        assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_single_patch_handles_hud_routing_sync_other_patches_and_unopened_errors() {
        let dir = temp_dir("single-patch-toggle");

        // Unopened install surfaces glossary-aligned error notes on workflow commands.
        let mut empty = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        empty.toggle_single_patch(PatchId::LargeAddressAware, true);
        assert_eq!(
            empty.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );
        empty.apply_suite();
        assert_eq!(
            empty.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );
        empty.full_undo();
        assert_eq!(
            empty.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );

        // Valid install: toggling hud-routing on synchronizes Override HUD without editing swkotor.ini.
        let game = make_game_dir(&dir.join("game"));
        let ini_before = fs::read(game.join("swkotor.ini")).unwrap();
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        state.select_resolution(2560, 1440);
        state.toggle_single_patch(PatchId::HudRouting, true);
        assert_eq!(patch_state(&state, PatchId::HudRouting), PatchState::Applied);
        assert_eq!(patch_state(&state, PatchId::ResolutionGate), PatchState::Stock);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: 2560x1440".into(), tone: Tone::Ok }
        );
        assert_eq!(fs::read(game.join("swkotor.ini")).unwrap(), ini_before);
        assert!(state.activity_notes().iter().all(|n| n.ok));

        // Toggling hud-routing off restores only hud-routing and removes suite Override HUD.
        state.toggle_single_patch(PatchId::HudRouting, false);
        assert_eq!(patch_state(&state, PatchId::HudRouting), PatchState::Stock);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );
        assert!(!game.join("Override/mipc28x6.gui").exists());

        // Toggling a non-HUD patch affects only that patch.
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(applied_count(&state, PatchId::ALL), 1);
        state.toggle_single_patch(PatchId::LargeAddressAware, false);
        assert_eq!(applied_count(&state, PatchId::ALL), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nvidia_controls_derives_gating_banners_badges_and_tooltips_across_undo_and_safety_states() {
        let dir = temp_dir("nvidia-controls");
        let undo_path = dir.join("nvidia-undo.txt");

        let make_state = |adapter: MockDrsAdapter, prefs: UserPrefs| {
            DesktopState::with_env(
                DesktopStartup::default(),
                prefs,
                MockHost::default(),
                adapter,
            )
        };

        // 1. NVAPI read error -> stability_view().nvidia is Err.
        let err_state = make_state(
            MockDrsAdapter::without_profile().with_read_error("No NVIDIA driver API detected."),
            UserPrefs::in_dir(&dir),
        );
        assert_eq!(err_state.stability_view().nvidia, Err("No NVIDIA driver API detected."));

        // 2. Absent snapshot + Needs Tuning -> Apply enabled, Restore disabled.
        let absent_unsafe = make_state(MockDrsAdapter::without_profile(), UserPrefs::in_dir(&dir));
        assert_eq!(
            absent_unsafe.stability_view().nvidia.unwrap().controls,
            NvidiaControls {
                badge: Badge { text: "Needs Tuning".into(), tone: Tone::Warn },
                corrupt_banner: None,
                can_apply: true,
                can_restore: false,
                apply_hover: Some(
                    "Applies old-game-safe OpenGL settings for swkotor.exe and saves a Driver Undo Snapshot first.",
                ),
                apply_disabled_hover: None,
                restore_hover: None,
                restore_disabled_hover: Some(
                    "No Driver Undo Snapshot is saved yet. Apply safe settings first to capture your current values."
                        .into(),
                ),
            }
        );

        // 3. Absent snapshot + Old-Game Safe -> both disabled with distinct disabled-hover reasons.
        let absent_safe = make_state(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            UserPrefs::in_dir(&dir),
        );
        assert_eq!(
            absent_safe.stability_view().nvidia.unwrap().controls,
            NvidiaControls {
                badge: Badge { text: "Old-Game Safe".into(), tone: Tone::Ok },
                corrupt_banner: None,
                can_apply: false,
                can_restore: false,
                apply_hover: Some(
                    "Applies old-game-safe OpenGL settings for swkotor.exe and saves a Driver Undo Snapshot first.",
                ),
                apply_disabled_hover: Some(
                    "NVIDIA Driver Profile already has old-game-safe settings applied.".into(),
                ),
                restore_hover: None,
                restore_disabled_hover: Some(
                    "No Driver Undo Snapshot is saved yet. Apply safe settings first to capture your current values."
                        .into(),
                ),
            }
        );

        // 4. Available snapshot + Needs Tuning -> both Apply and Restore enabled; Apply preserves snapshot.
        fs::write(&undo_path, "20c1221e=default\n20d690f8=default\n").unwrap();
        let available_unsafe = make_state(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 1), (0x20D6_90F8, 2)]),
            UserPrefs::in_dir(&dir),
        );
        assert_eq!(
            available_unsafe.stability_view().nvidia.unwrap().controls,
            NvidiaControls {
                badge: Badge { text: "Needs Tuning".into(), tone: Tone::Warn },
                corrupt_banner: None,
                can_apply: true,
                can_restore: true,
                apply_hover: Some(
                    "Applies old-game-safe OpenGL settings for swkotor.exe while preserving your existing Driver Undo Snapshot.",
                ),
                apply_disabled_hover: None,
                restore_hover: Some(
                    "Restores your prior swkotor.exe NVIDIA Driver Profile settings from the saved Driver Undo Snapshot.",
                ),
                restore_disabled_hover: None,
            }
        );

        // 5. Available snapshot + Old-Game Safe -> Apply disabled, Restore enabled (also via legacy fallback).
        let available_safe = make_state(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            UserPrefs::in_dir(dir.join("empty-primary")).with_legacy_dir(&dir),
        );
        assert_eq!(
            available_safe.stability_view().nvidia.unwrap().controls,
            NvidiaControls {
                badge: Badge { text: "Old-Game Safe".into(), tone: Tone::Ok },
                corrupt_banner: None,
                can_apply: false,
                can_restore: true,
                apply_hover: Some(
                    "Applies old-game-safe OpenGL settings for swkotor.exe while preserving your existing Driver Undo Snapshot.",
                ),
                apply_disabled_hover: Some(
                    "NVIDIA Driver Profile already has old-game-safe settings applied.".into(),
                ),
                restore_hover: Some(
                    "Restores your prior swkotor.exe NVIDIA Driver Profile settings from the saved Driver Undo Snapshot.",
                ),
                restore_disabled_hover: None,
            }
        );

        // 6. Corrupt snapshot fails closed (ADR-0004) for BOTH Needs Tuning and Old-Game Safe profiles.
        fs::write(&undo_path, "not-a-valid-line\n").unwrap();
        let path_str = undo_path.display().to_string();
        for (adapter, expected_badge) in [
            (
                MockDrsAdapter::without_profile(),
                Badge { text: "Needs Tuning".into(), tone: Tone::Warn },
            ),
            (
                MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
                Badge { text: "Old-Game Safe".into(), tone: Tone::Ok },
            ),
        ] {
            let state = make_state(adapter, UserPrefs::in_dir(&dir));
            let controls = state.stability_view().nvidia.expect("corrupt snapshot still yields controls").controls;
            assert_eq!(controls.badge, expected_badge);
            assert!(!controls.can_apply);
            assert!(!controls.can_restore);
            assert_eq!(controls.apply_hover, None);
            assert_eq!(controls.restore_hover, None);
            let banner = controls.corrupt_banner.as_deref().expect("corrupt banner required");
            assert!(banner.contains(&path_str), "banner should name path: {banner}");
            assert!(banner.contains("line 1"), "banner should include parse reason: {banner}");
            let apply_tip = controls.apply_disabled_hover.as_deref().expect("apply disabled hover required");
            assert!(apply_tip.contains(&path_str), "apply tip should name path: {apply_tip}");
            let restore_tip = controls.restore_disabled_hover.as_deref().expect("restore disabled hover required");
            assert!(restore_tip.contains(&path_str), "restore tip should name path: {restore_tip}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nvidia_apply_and_restore_workflows_surface_notes_non_fatal_warnings_errors_and_refresh_status() {
        let dir = temp_dir("nvidia-workflows");

        // 1. Happy-path apply -> already-safe no-op -> restore -> missing-snapshot error.
        let happy_dir = dir.join("happy");
        let primary = happy_dir.join("nvidia-undo.txt");
        let adapter = MockDrsAdapter::without_profile();
        let mut state = DesktopState::with_env(
            DesktopStartup::default(),
            UserPrefs::in_dir(&happy_dir),
            MockHost::default(),
            adapter.clone(),
        );
        assert!(state.stability_view().nvidia.unwrap().controls.can_apply);
        assert!(!state.stability_view().nvidia.unwrap().controls.can_restore);

        state.apply_nvidia_safe();
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "NVIDIA Driver Profile updated: Threaded optimization = Off, Vulkan/OpenGL present method = Prefer native for swkotor.exe."
                    .into(),
            }]
        );
        {
            let nv = state.stability_view().nvidia.unwrap();
            assert!(nv.status.is_safe());
            assert_eq!(nv.status.undo, UndoState::Available);
            assert!(!nv.controls.can_apply);
            assert!(nv.controls.can_restore);
        }
        assert_eq!(adapter.write_calls().len(), 1);

        // Applying again when already safe is a no-op with clear activity note.
        state.apply_nvidia_safe();
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "NVIDIA Driver Profile for swkotor.exe already has safe settings applied.".into(),
            }]
        );
        assert_eq!(adapter.write_calls().len(), 1);

        // Restoring writes explicit Auto values, removes snapshot, emits ok note, and refreshes controls.
        state.restore_nvidia();
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Restored previous NVIDIA Driver Profile settings for swkotor.exe.".into(),
            }]
        );
        {
            let nv = state.stability_view().nvidia.unwrap();
            assert!(!nv.status.is_safe());
            assert_eq!(nv.status.undo, UndoState::None);
            assert!(nv.controls.can_apply);
            assert!(!nv.controls.can_restore);
        }
        assert!(!primary.exists());

        // Restoring again without a snapshot surfaces an error note.
        state.restore_nvidia();
        assert_eq!(state.activity_notes().len(), 1);
        assert!(!state.activity_notes()[0].ok);
        assert!(state.activity_notes()[0].text.contains("No saved previous NVIDIA settings"));

        // 2. Apply non-fatal undo warning (post-write rename fails) + Stability tab-switch recovery.
        let warn_dir = dir.join("apply-warn");
        fs::create_dir_all(&warn_dir).unwrap();
        let warn_primary = warn_dir.join("nvidia-undo.txt");
        let warn_primary_hook = warn_primary.clone();
        let warn_adapter = MockDrsAdapter::with_profile(&[(0x20C1_221E, 1)]).with_on_write(move |_| {
            fs::create_dir(&warn_primary_hook).unwrap();
        });
        let mut warn_state = DesktopState::with_env(
            DesktopStartup { initial_tab: Some(Tab::Stability), ..Default::default() },
            UserPrefs::in_dir(&warn_dir),
            MockHost::default(),
            warn_adapter,
        );
        warn_state.apply_nvidia_safe();
        assert_eq!(warn_state.activity_notes().len(), 2);
        assert!(warn_state.activity_notes()[0].ok);
        assert!(warn_state.activity_notes()[0].text.contains("NVIDIA Driver Profile updated"));
        assert!(!warn_state.activity_notes()[1].ok);
        assert!(warn_state.activity_notes()[1].text.starts_with("Warning: "));
        assert!(warn_state.activity_notes()[1].text.contains(".tmp"));
        // Post-apply refresh detects the directory at primary as corrupt and fails closed.
        {
            let after_warn = warn_state.stability_view().nvidia.unwrap();
            assert!(after_warn.status.is_safe());
            assert!(after_warn.controls.corrupt_banner.is_some());
            assert!(!after_warn.controls.can_apply);
            assert!(!after_warn.controls.can_restore);
        }

        // User removes the obstructing directory; re-clicking Stability is a no-op,
        // while transitioning from another tab into Stability refreshes and clears the banner.
        fs::remove_dir(&warn_primary).unwrap();
        warn_state.select_tab(Tab::Stability);
        assert!(
            warn_state.stability_view().nvidia.unwrap().controls.corrupt_banner.is_some(),
            "selecting already-active Stability tab must remain a no-op"
        );
        warn_state.select_tab(Tab::Widescreen);
        warn_state.select_tab(Tab::Stability);
        assert_eq!(warn_state.stability_view().nvidia.unwrap().controls.corrupt_banner, None);

        // 3. Restore non-fatal undo warning (valid primary cleaned up, corrupt legacy preserved).
        let restore_dir = dir.join("restore-warn");
        let restore_primary_dir = restore_dir.join("primary");
        let restore_legacy_dir = restore_dir.join("legacy");
        let restore_primary = restore_primary_dir.join("nvidia-undo.txt");
        let restore_legacy = restore_legacy_dir.join("nvidia-undo.txt");
        fs::create_dir_all(&restore_primary_dir).unwrap();
        fs::create_dir_all(&restore_legacy_dir).unwrap();
        fs::write(&restore_primary, "20c1221e=1\n20d690f8=default\n").unwrap();
        fs::write(&restore_legacy, "corrupt-legacy\n").unwrap();

        let mut restore_state = DesktopState::with_env(
            DesktopStartup::default(),
            UserPrefs::in_dir(&restore_primary_dir).with_legacy_dir(&restore_legacy_dir),
            MockHost::default(),
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
        );
        restore_state.restore_nvidia();
        assert_eq!(restore_state.activity_notes().len(), 2);
        assert!(restore_state.activity_notes()[0].ok);
        assert!(restore_state.activity_notes()[0].text.contains("Restored previous NVIDIA Driver Profile"));
        assert!(!restore_state.activity_notes()[1].ok);
        assert!(restore_state.activity_notes()[1].text.starts_with("Warning: "));
        assert!(restore_state.activity_notes()[1].text.contains(&restore_legacy.display().to_string()));
        assert!(!restore_primary.exists());
        assert!(restore_legacy.exists(), "corrupt legacy snapshot must remain untouched");
        // Post-restore refresh surfaces the remaining corrupt legacy snapshot in controls.
        let restore_controls = restore_state.stability_view().nvidia.unwrap().controls;
        assert!(restore_controls.corrupt_banner.as_deref().unwrap().contains(&restore_legacy.display().to_string()));
        assert!(!restore_controls.can_apply);
        assert!(!restore_controls.can_restore);

        // 4. Driver write error surfaces an error note and refreshes status afterward.
        let err_dir = dir.join("write-err");
        let mut err_state = DesktopState::with_env(
            DesktopStartup::default(),
            UserPrefs::in_dir(&err_dir),
            MockHost::default(),
            MockDrsAdapter::without_profile().with_write_error("NVAPI save denied"),
        );
        err_state.apply_nvidia_safe();
        assert_eq!(
            err_state.activity_notes(),
            &[Note { ok: false, text: "NVAPI save denied".into() }]
        );
        assert!(!err_state.stability_view().nvidia.unwrap().status.is_safe());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ephemeral_screenshot_mode_isolates_nvidia_profile_with_zero_disk_io_and_fail_closed_apply() {
        const CHILD_GAME_ENV: &str = "KOTOR_DESKTOP_SCREENSHOT_NVIDIA_GAME";
        const CHILD_LEGACY_ENV: &str = "KOTOR_DESKTOP_SCREENSHOT_NVIDIA_LEGACY";

        if let Ok(game_dir) = std::env::var(CHILD_GAME_ENV) {
            let legacy_dir = PathBuf::from(std::env::var_os(CHILD_LEGACY_ENV).unwrap());
            let adapter = MockDrsAdapter::without_profile();
            let mut state = DesktopState::with_env(
                DesktopStartup {
                    detected_dirs: Vec::new(),
                    display: standard_display(),
                    initial_game: Some(game_dir),
                    initial_tab: Some(Tab::Stability),
                },
                UserPrefs::ephemeral().with_legacy_dir(&legacy_dir),
                MockHost::default(),
                adapter.clone(),
            );

            // Must ignore both APPDATA primary and legacy nvidia-undo.txt files.
            {
                let nv = state.stability_view().nvidia.expect("mock read succeeds");
                assert!(!nv.status.is_safe());
                assert_eq!(nv.status.undo, UndoState::None);
                assert_eq!(nv.controls.corrupt_banner, None);
                assert!(nv.controls.can_apply);
                assert!(!nv.controls.can_restore);
            }

            // Applying safe NVIDIA settings in ephemeral (--screenshot) mode must fail closed
            // without touching NVAPI or writing any Driver Undo Snapshot.
            state.apply_nvidia_safe();
            assert!(adapter.write_calls().is_empty(), "ephemeral apply must not invoke NVAPI writes");
            assert_eq!(state.activity_notes().len(), 1);
            assert!(!state.activity_notes()[0].ok);
            assert!(
                state.activity_notes()[0].text.contains("Driver Undo Snapshot"),
                "unexpected error note: {}",
                state.activity_notes()[0].text
            );
            {
                let nv = state.stability_view().nvidia.unwrap();
                assert!(!nv.status.is_safe());
                assert_eq!(nv.status.undo, UndoState::None);
            }

            // Restoring also fails closed with zero NVAPI writes.
            state.restore_nvidia();
            assert!(adapter.write_calls().is_empty(), "ephemeral restore must not invoke NVAPI writes");
            assert_eq!(state.activity_notes().len(), 1);
            assert!(!state.activity_notes()[0].ok);

            return;
        }

        let dir = temp_dir("screenshot-nvidia-isolation");
        let game = make_game_dir(&dir.join("game"));
        let appdata = dir.join("appdata");
        let appdata_primary = appdata.join("kotor-patcher-suite");
        let appdata_legacy = appdata.join("kotor-widescreen");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata_primary).unwrap();
        fs::create_dir_all(&appdata_legacy).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let host_undo = "20c1221e=1\n20d690f8=1\n";
        let host_legacy_corrupt = "corrupt-legacy-snapshot\n";
        let host_last_dir = game.to_string_lossy().into_owned();
        let host_stability = "large-address-aware";
        let host_history = "2024-11-25T20:00:00Z\tHost history\n";
        fs::write(appdata_primary.join("nvidia-undo.txt"), host_undo).unwrap();
        fs::write(appdata_legacy.join("nvidia-undo.txt"), host_legacy_corrupt).unwrap();
        fs::write(appdata_primary.join("last-game-dir.txt"), &host_last_dir).unwrap();
        fs::write(appdata_primary.join("play-with.txt"), host_stability).unwrap();
        fs::write(appdata_primary.join("history.txt"), host_history).unwrap();

        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "desktop::tests::ephemeral_screenshot_mode_isolates_nvidia_profile_with_zero_disk_io_and_fail_closed_apply",
            ])
            .env(CHILD_GAME_ENV, &game)
            .env(CHILD_LEGACY_ENV, &appdata_legacy)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ephemeral screenshot NVIDIA isolation child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );

        // Zero disk writes or mutations anywhere in APPDATA or CWD.
        assert_eq!(fs::read_to_string(appdata_primary.join("nvidia-undo.txt")).unwrap(), host_undo);
        assert_eq!(
            fs::read_to_string(appdata_legacy.join("nvidia-undo.txt")).unwrap(),
            host_legacy_corrupt
        );
        assert_eq!(
            fs::read_to_string(appdata_primary.join("last-game-dir.txt")).unwrap(),
            host_last_dir
        );
        assert_eq!(
            fs::read_to_string(appdata_primary.join("play-with.txt")).unwrap(),
            host_stability
        );
        assert_eq!(
            fs::read_to_string(appdata_primary.join("history.txt")).unwrap(),
            host_history
        );
        assert_eq!(fs::read_dir(&appdata_primary).unwrap().count(), 4);
        assert_eq!(fs::read_dir(&appdata_legacy).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_stability_in_suite_validates_ids_canonicalizes_persists_and_drives_apply_suite() {
        let dir = temp_dir("stability-opt-in");
        let game = make_game_dir(&dir.join("game"));
        let prefs_dir = dir.join("prefs");

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Stability),
            },
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(suite_stability_opt_ins(&state), Vec::<PatchId>::new());

        // Rejects non-stability PatchIds without mutating memory or touching play-with.txt.
        for (bad_id, include) in [
            (PatchId::ResolutionGate, true),
            (PatchId::PazaakAlternateFirstTurn, false),
        ] {
            state.set_stability_in_suite(bad_id, include);
            assert_eq!(suite_stability_opt_ins(&state), Vec::<PatchId>::new());
            assert!(!prefs_dir.join("play-with.txt").exists());
            assert_eq!(state.activity_notes().len(), 1);
            assert!(!state.activity_notes()[0].ok);
        }

        // Enabling out of order persists and stores in canonical PatchId::STABILITY order.
        state.set_stability_in_suite(PatchId::MoviesKeepScreen, true);
        assert_eq!(suite_stability_opt_ins(&state), vec![PatchId::MoviesKeepScreen]);
        assert_eq!(
            fs::read_to_string(prefs_dir.join("play-with.txt")).unwrap(),
            "movies-keep-screen"
        );
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Apply Suite will also enable: movies-keep-screen.".into(),
            }]
        );

        state.set_stability_in_suite(PatchId::LargeAddressAware, true);
        assert_eq!(
            suite_stability_opt_ins(&state),
            vec![PatchId::LargeAddressAware, PatchId::MoviesKeepScreen]
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("play-with.txt")).unwrap(),
            "large-address-aware\nmovies-keep-screen"
        );
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Apply Suite will also enable: large-address-aware, movies-keep-screen.".into(),
            }]
        );

        // Re-enabling an already-opted-in stability patch stays deduplicated.
        state.set_stability_in_suite(PatchId::LargeAddressAware, true);
        assert_eq!(
            suite_stability_opt_ins(&state),
            vec![PatchId::LargeAddressAware, PatchId::MoviesKeepScreen]
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("play-with.txt")).unwrap(),
            "large-address-aware\nmovies-keep-screen"
        );

        // Apply Suite honors the persisted opt-ins.
        state.apply_suite();
        assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(patch_state(&state, PatchId::MoviesKeepScreen), PatchState::Applied);
        assert_eq!(patch_state(&state, PatchId::ReleaseHeldKeys), PatchState::Stock);

        // Disabling both clears play-with.txt and reports the empty-opt-ins note.
        state.set_stability_in_suite(PatchId::MoviesKeepScreen, false);
        state.set_stability_in_suite(PatchId::LargeAddressAware, false);
        assert_eq!(suite_stability_opt_ins(&state), Vec::<PatchId>::new());
        assert_eq!(fs::read_to_string(prefs_dir.join("play-with.txt")).unwrap(), "");
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Apply Suite will leave optional stability patches as currently set.".into(),
            }]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_stability_in_suite_rolls_back_on_unwritable_prefs_and_succeeds_in_memory_in_ephemeral_mode() {
        const CHILD_ENV: &str = "KOTOR_DESKTOP_STABILITY_EPHEMERAL_CHILD";

        if let Ok(game_dir) = std::env::var(CHILD_ENV) {
            let mut state = DesktopState::with_env(
                DesktopStartup {
                    detected_dirs: Vec::new(),
                    display: standard_display(),
                    initial_game: Some(game_dir),
                    initial_tab: Some(Tab::Stability),
                },
                UserPrefs::ephemeral(),
                MockHost::default(),
                test_drs(),
            );
            state.set_stability_in_suite(PatchId::LargeAddressAware, true);
            assert_eq!(suite_stability_opt_ins(&state), vec![PatchId::LargeAddressAware]);
            assert_eq!(
                state.activity_notes(),
                &[Note {
                    ok: true,
                    text: "Apply Suite will also enable: large-address-aware.".into(),
                }]
            );
            state.apply_suite();
            assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
            state.set_stability_in_suite(PatchId::LargeAddressAware, false);
            assert_eq!(suite_stability_opt_ins(&state), Vec::<PatchId>::new());
            assert!(state.activity_notes().iter().all(|n| n.ok));
            return;
        }

        let dir = temp_dir("stability-rollback");
        let game = make_game_dir(&dir.join("game"));

        // Case A: Unwritable prefs directory (blocked by regular file) rolls back enable attempt.
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, "blocker").unwrap();
        let mut blocked = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Stability),
            },
            UserPrefs::in_dir(blocker.join("suite")),
            MockHost::default(),
            test_drs(),
        );
        blocked.set_stability_in_suite(PatchId::LargeAddressAware, true);
        assert_eq!(
            suite_stability_opt_ins(&blocked),
            Vec::<PatchId>::new(),
            "failed persist must leave in-memory opt-ins unchanged"
        );
        assert_eq!(blocked.activity_notes().len(), 1);
        assert!(!blocked.activity_notes()[0].ok);
        blocked.apply_suite();
        assert_eq!(
            patch_state(&blocked, PatchId::LargeAddressAware),
            PatchState::Stock,
            "rolled-back opt-in must not be applied by Apply Suite"
        );
        blocked.full_undo();

        // Case B: Existing valid opt-in loaded from disk, then play-with.txt becomes unwritable
        // (replaced by a directory). Both add and remove attempts roll back to [LargeAddressAware].
        let cfg = dir.join("cfg");
        fs::create_dir_all(&cfg).unwrap();
        fs::write(cfg.join("play-with.txt"), "large-address-aware\n").unwrap();
        let mut existing = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Stability),
            },
            UserPrefs::in_dir(&cfg),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(suite_stability_opt_ins(&existing), vec![PatchId::LargeAddressAware]);

        fs::remove_file(cfg.join("play-with.txt")).unwrap();
        fs::create_dir(cfg.join("play-with.txt")).unwrap();

        existing.set_stability_in_suite(PatchId::ReleaseHeldKeys, true);
        assert_eq!(suite_stability_opt_ins(&existing), vec![PatchId::LargeAddressAware]);
        assert_eq!(existing.activity_notes().len(), 1);
        assert!(!existing.activity_notes()[0].ok);

        existing.set_stability_in_suite(PatchId::LargeAddressAware, false);
        assert_eq!(suite_stability_opt_ins(&existing), vec![PatchId::LargeAddressAware]);
        assert_eq!(existing.activity_notes().len(), 1);
        assert!(!existing.activity_notes()[0].ok);

        existing.apply_suite();
        assert_eq!(patch_state(&existing, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(patch_state(&existing, PatchId::ReleaseHeldKeys), PatchState::Stock);
        existing.full_undo();

        // Case C: Ephemeral mode succeeds in memory and writes zero files to APPDATA or CWD.
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "desktop::tests::set_stability_in_suite_rolls_back_on_unwritable_prefs_and_succeeds_in_memory_in_ephemeral_mode",
            ])
            .env(CHILD_ENV, &game)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "ephemeral stability child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert_eq!(fs::read_dir(&appdata).unwrap().count(), 0, "ephemeral toggle must not touch APPDATA");
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0, "ephemeral toggle must not touch CWD");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_view_can_run_install_checks_gates_valid_error_and_unopened_states_consistently() {
        let dir = temp_dir("valid-install-gating");

        // 1. Unopened installation -> false, and diagnostics install commands refuse safely.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        assert!(!state.diagnostics_view().can_run_install_checks);
        state.enable_hud_in_screenshots();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );
        state.test_install_write_access();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );

        // 2. Valid Game Installation -> true.
        let valid_game = make_game_dir(&dir.join("valid"));
        state.open_game_dir(&valid_game.to_string_lossy());
        assert!(state.diagnostics_view().can_run_install_checks);

        // 3. Valid Game Installation with unreadable swkotor.ini -> still true (ADR-0005 non-fatal).
        fs::remove_file(valid_game.join("swkotor.ini")).unwrap();
        fs::create_dir(valid_game.join("swkotor.ini")).unwrap();
        state.refresh_all(&valid_game.to_string_lossy());
        assert!(state.diagnostics_view().can_run_install_checks);

        // 4. Error state (folder with non-PE swkotor.exe) -> false, and commands do not touch disk.
        let bad_pe = dir.join("bad-pe");
        fs::create_dir_all(&bad_pe).unwrap();
        fs::write(bad_pe.join("swkotor.exe"), b"not a PE executable").unwrap();
        state.open_game_dir(&bad_pe.to_string_lossy());
        assert!(!state.diagnostics_view().can_run_install_checks);

        state.enable_hud_in_screenshots();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );
        assert!(!bad_pe.join("swkotor.ini").exists(), "error-state install must not create swkotor.ini");

        state.test_install_write_access();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: false, text: "Select a valid Game Installation first.".into() }]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_diagnostics_and_tab_switch_reload_only_ini_and_host_in_single_scan_without_rereading_exe_or_hud_template() {
        let dir = temp_dir("refresh-diagnostics");
        let game = make_game_dir(&dir.join("game"));

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Widescreen),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        let original_sha = state.diagnostics_view().exe.expect("valid exe inspector").sha256.to_string();
        assert_eq!(state.host().process_names_call_count(), 1);
        assert!(
            state
                .diagnostics_view()
                .diagnostics
                .screenshot_checks
                .iter()
                .any(|item| !item.ok && item.text.contains("GUIsInScreenShot is off"))
        );
        assert!(
            state
                .diagnostics_view()
                .diagnostics
                .input_checks
                .iter()
                .any(|item| item.ok && item.text.contains("No interfering overlays detected"))
        );

        // Warm cached HUD Template, then delete chitin.key AND corrupt swkotor.exe on disk.
        // Diagnostics refreshes must neither re-read swkotor.exe nor discard the cached HUD Template.
        assert!(state.hud_preview().unwrap().result.is_ok());
        fs::remove_file(game.join("chitin.key")).unwrap();
        fs::write(game.join("swkotor.exe"), b"corrupted-not-a-pe").unwrap();

        // Externally edit swkotor.ini and simulate a newly launched Interfering Overlay + Filter Keys.
        fs::write(
            game.join("swkotor.ini"),
            concat!(
                "[Game Options]\r\nMouse Look=1\r\nGUIsInScreenShot=1\r\n",
                "[Keymapping]\r\nAction219=42\r\nAction220=54\r\n",
            ),
        )
        .unwrap();
        state.host_mut().processes.push("OBS64.exe".into());
        state.host_mut().filter_keys_flags = Some(1);

        // Transition into Diagnostics -> single process scan, updates swkotor.ini & host checks,
        // keeps original exe SHA-256 (zero swkotor.exe re-reads) and keeps cached HUD Template.
        state.select_tab(Tab::Diagnostics);
        assert_eq!(state.active_tab(), Tab::Diagnostics);
        assert_eq!(state.host().process_names_call_count(), 2);
        {
            let dv = state.diagnostics_view();
            assert!(dv.can_run_install_checks);
            assert_eq!(dv.exe.unwrap().sha256, original_sha);
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| !item.ok && item.text.contains("Mouse Look is ON"))
            );
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| !item.ok && item.text.contains("Action219=42, Action220=54"))
            );
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| !item.ok && item.text.contains("Filter Keys is ON"))
            );
            assert_eq!(dv.diagnostics.interfering_overlays, vec!["OBS Studio".to_string()]);
            assert!(
                dv.diagnostics
                    .screenshot_checks
                    .iter()
                    .any(|item| item.ok && item.text.contains("GUIsInScreenShot=1"))
            );
        }
        state.select_resolution(2560, 1440);
        assert!(
            state.hud_preview().unwrap().result.is_ok(),
            "Diagnostics tab switch must preserve cached HUD Template"
        );

        // Re-selecting already-active Diagnostics tab is a no-op (zero extra scans).
        state.select_tab(Tab::Diagnostics);
        assert_eq!(state.host().process_names_call_count(), 2);

        // Manual "Re-run Checks" (`refresh_diagnostics`): revert INI & host overlay, verify single scan,
        // updated checks, zero swkotor.exe re-reads, and preserved HUD Template.
        fs::write(
            game.join("swkotor.ini"),
            "[Game Options]\r\nMouse Look=0\r\nGUIsInScreenShot=0\r\n",
        )
        .unwrap();
        state.host_mut().processes.clear();
        state.host_mut().filter_keys_flags = Some(0);

        state.refresh_diagnostics();
        assert_eq!(state.host().process_names_call_count(), 3);
        {
            let dv = state.diagnostics_view();
            assert!(dv.can_run_install_checks);
            assert_eq!(dv.exe.unwrap().sha256, original_sha);
            assert!(dv.diagnostics.interfering_overlays.is_empty());
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| item.ok && item.text.contains("Mouse Look is off"))
            );
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| item.ok && item.text.contains("Filter Keys is off"))
            );
            assert!(
                dv.diagnostics
                    .screenshot_checks
                    .iter()
                    .any(|item| !item.ok && item.text.contains("GUIsInScreenShot is off"))
            );
        }
        state.select_resolution(1280, 720);
        assert!(
            state.hud_preview().unwrap().result.is_ok(),
            "manual refresh_diagnostics must preserve cached HUD Template"
        );

        // Manual refresh_diagnostics without an open Game Installation still runs a single host scan.
        let mut unopened = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(unopened.host().process_names_call_count(), 1);
        unopened.host_mut().processes.push("Discord.exe".into());
        unopened.refresh_diagnostics();
        assert_eq!(unopened.host().process_names_call_count(), 2);
        {
            let dv = unopened.diagnostics_view();
            assert_eq!(
                dv.diagnostics.interfering_overlays,
                vec!["Discord (in-game overlay)".to_string()]
            );
            assert!(
                dv.diagnostics
                    .input_checks
                    .iter()
                    .any(|item| !item.ok && item.text.contains("Game Installation"))
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_commands_enable_hud_screenshots_probe_write_access_and_manage_notes() {
        let dir = temp_dir("diagnostics-commands");
        let game = make_game_dir(&dir.join("game"));

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Diagnostics),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        let original_sha = state.diagnostics_view().exe.unwrap().sha256.to_string();
        assert_eq!(
            state.quick_actions().summary,
            QuickInstallSummary::Ready {
                exe_backup_protected: false,
                ini_backup_preserved: false,
                checksum_valid: true,
            }
        );

        // Warm cached HUD Template, then remove chitin.key and overwrite swkotor.exe on disk:
        // enabling GUIsInScreenShot=1 only edits swkotor.ini, so its refresh must reload swkotor.ini
        // and diagnostics without re-reading swkotor.exe or discarding the cached HUD Template.
        assert!(state.hud_preview().unwrap().result.is_ok());
        fs::remove_file(game.join("chitin.key")).unwrap();
        fs::write(game.join("swkotor.exe"), b"corrupted-not-a-pe").unwrap();
        let scans_before = state.host().process_names_call_count();

        // 1. First enable_hud_in_screenshots writes GUIsInScreenShot=1 and creates swkotor.ini.suite-backup.
        state.enable_hud_in_screenshots();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Saved GUIsInScreenShot=1 in swkotor.ini.".into() }]
        );
        assert_eq!(state.host().process_names_call_count(), scans_before + 1);
        {
            let dv = state.diagnostics_view();
            assert!(dv.can_run_install_checks);
            assert_eq!(dv.exe.unwrap().sha256, original_sha);
            assert!(
                dv.diagnostics
                    .screenshot_checks
                    .iter()
                    .any(|item| item.ok && item.text.contains("GUIsInScreenShot=1"))
            );
        }
        assert!(
            fs::read_to_string(game.join("swkotor.ini"))
                .unwrap()
                .contains("GUIsInScreenShot=1")
        );
        assert!(game.join("swkotor.ini.suite-backup").is_file());
        assert_eq!(
            state.quick_actions().summary,
            QuickInstallSummary::Ready {
                exe_backup_protected: false,
                ini_backup_preserved: true,
                checksum_valid: true,
            }
        );
        state.select_resolution(2560, 1440);
        assert!(state.hud_preview().unwrap().result.is_ok());

        // 2. Second enable_hud_in_screenshots is a byte-identical no-op with the unchanged note.
        let ini_bytes_before = fs::read(game.join("swkotor.ini")).unwrap();
        state.enable_hud_in_screenshots();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "GUIsInScreenShot=1 is already set in swkotor.ini.".into() }]
        );
        assert_eq!(fs::read(game.join("swkotor.ini")).unwrap(), ini_bytes_before);

        // 3. Unreadable swkotor.ini fails closed and surfaces an error note + unreadable check.
        fs::remove_file(game.join("swkotor.ini")).unwrap();
        fs::create_dir(game.join("swkotor.ini")).unwrap();
        state.enable_hud_in_screenshots();
        assert_eq!(state.activity_notes().len(), 1);
        assert!(!state.activity_notes()[0].ok);
        assert!(state.activity_notes()[0].text.contains("swkotor.ini"));
        assert!(
            state
                .diagnostics_view()
                .diagnostics
                .screenshot_checks
                .iter()
                .any(|item| !item.ok && item.text.contains("Could not read swkotor.ini"))
        );

        // 4. test_install_write_access probes a writable Game Installation cleanly with no leftover
        //    files, preserving any pre-existing kotor-suite-write-test.tmp and not creating Override/.
        let pre_existing_probe = game.join("kotor-suite-write-test.tmp");
        fs::write(&pre_existing_probe, b"keep-player-tmp").unwrap();
        assert!(!game.join("Override").exists());
        let entries_before = fs::read_dir(&game).unwrap().count();
        let scans_before_probe = state.host().process_names_call_count();
        state.test_install_write_access();
        assert_eq!(state.host().process_names_call_count(), scans_before_probe);
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Game Installation is writable — TGA screenshot saves are allowed.".into(),
            }]
        );
        assert_eq!(fs::read_dir(&game).unwrap().count(), entries_before);
        assert_eq!(fs::read(&pre_existing_probe).unwrap(), b"keep-player-tmp");
        assert!(!game.join("Override").exists());

        // 5. test_install_write_access surfaces Controlled Folder Access guidance on write failure
        //    without tearing down the open Game Installation state or rescanning host processes.
        fs::remove_dir_all(&game).unwrap();
        state.test_install_write_access();
        assert_eq!(state.host().process_names_call_count(), scans_before_probe);
        assert_eq!(state.activity_notes().len(), 1);
        assert!(!state.activity_notes()[0].ok);
        assert!(state.activity_notes()[0].text.contains("Cannot write files in Game Installation"));
        assert!(state.activity_notes()[0].text.contains("Controlled Folder Access"));
        assert!(state.diagnostics_view().can_run_install_checks);
        assert_eq!(state.diagnostics_view().exe.unwrap().sha256, original_sha);

        // 5b. WriteProbeError::Cleanup formats a distinct banner naming the stranded temporary file.
        let stranded = PathBuf::from(r"E:\Games\KotOR\.kotor-suite-write-test.42.0.tmp");
        assert_eq!(
            format_write_probe_result(Err(WriteProbeError::Cleanup {
                path: stranded.clone(),
                reason: "access denied".into(),
            })),
            Err(format!(
                "Game Installation accepted a write probe, but could not delete temporary file {} (access denied); remove it manually and check folder permissions.",
                stranded.display()
            ))
        );

        // 6. open_keyboard_settings routes through HostEnv for Ok and Err without rescanning
        //    processes (both with and without an open Game Installation), replaces prior notes,
        //    and dismiss_notes clears them.
        let scans_before_kb = state.host().process_names_call_count();
        assert_eq!(state.host().open_keyboard_settings_call_count(), 0);
        state.open_keyboard_settings();
        assert_eq!(state.host().open_keyboard_settings_call_count(), 1);
        assert_eq!(state.host().process_names_call_count(), scans_before_kb);
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Opened Windows Keyboard Settings.".into() }]
        );

        state.host_mut().open_keyboard_settings_result =
            Err("Couldn't open Windows Settings: blocked".into());
        state.open_keyboard_settings();
        assert_eq!(state.host().open_keyboard_settings_call_count(), 2);
        assert_eq!(state.host().process_names_call_count(), scans_before_kb);
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: false, text: "Couldn't open Windows Settings: blocked".into() }]
        );
        state.dismiss_notes();
        assert!(state.activity_notes().is_empty());

        // 7. open_keyboard_settings also works with no Game Installation selected and triggers
        //    zero extra host process scans.
        let mut unopened = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: Some(Tab::Diagnostics),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        let unopened_scans = unopened.host().process_names_call_count();
        unopened.open_keyboard_settings();
        assert_eq!(unopened.host().open_keyboard_settings_call_count(), 1);
        assert_eq!(unopened.host().process_names_call_count(), unopened_scans);
        assert_eq!(
            unopened.activity_notes(),
            &[Note { ok: true, text: "Opened Windows Keyboard Settings.".into() }]
        );
        unopened.host_mut().open_keyboard_settings_result =
            Err("Windows Keyboard Settings is only available on Windows.".into());
        unopened.open_keyboard_settings();
        assert_eq!(unopened.host().open_keyboard_settings_call_count(), 2);
        assert_eq!(unopened.host().process_names_call_count(), unopened_scans);
        assert_eq!(
            unopened.activity_notes(),
            &[Note {
                ok: false,
                text: "Windows Keyboard Settings is only available on Windows.".into(),
            }]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_crashes_correlates_scoped_primary_and_legacy_history_and_handles_empty_errors_and_ephemeral() {
        use crate::diagnose::FaultModuleKind;

        let dir = temp_dir("inspect-crashes");
        let game = make_game_dir(&dir.join("game"));
        let primary_prefs = dir.join("prefs-primary");
        let legacy_prefs = dir.join("prefs-legacy");
        fs::create_dir_all(&primary_prefs).unwrap();
        fs::create_dir_all(&legacy_prefs).unwrap();

        // Seed legacy untagged local entry (2024-11-25 10:00:00 local == 2024-11-25T18:00:00Z in UTC-8)
        // and primary canonical UTC entry (2024-11-25T20:00:00Z).
        fs::write(
            legacy_prefs.join("history.txt"),
            "2024-11-25 10:00:00\tLegacy widescreen only\n",
        )
        .unwrap();
        fs::write(
            primary_prefs.join("history.txt"),
            "2024-11-25T20:00:00Z\tPrimary suite history\n",
        )
        .unwrap();

        let xml = concat!(
            // Non-swkotor.exe event must be ignored.
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2099-01-01T02:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>notepad.exe</Data><Data Name='ModuleName'>ntdll.dll</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>00001000</Data></EventData></Event>",
            // Crash 1: after live DesktopState mutation (matches Crash 2's module + offset).
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2099-01-01T01:30:00.1234567Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0089cd2c</Data></EventData></Event>",
            // Crash 2: after primary UTC entry (20:00Z), before live mutation.
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2024-11-25T21:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>NVOGLV32.DLL</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0x0089CD2C</Data></EventData></Event>",
            // Crash 3: after legacy local entry (18:00Z in UTC-8), before primary UTC entry (20:00Z).
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2024-11-25T19:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>KERNELBASE.dll</Data>",
            "<Data Name='ExceptionCode'>e0434352</Data><Data Name='FaultingOffset'>0016d444</Data></EventData></Event>",
            // Crash 4: before all recorded history (< 18:00Z in UTC-8), fault inside swkotor.exe.
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2024-11-25T17:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>swkotor.exe</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0012ab34</Data></EventData></Event>",
        );

        let prefs = UserPrefs::in_dir(&primary_prefs).with_legacy_dir(&legacy_prefs);
        let host = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(-480), // UTC-8
            ..MockHost::default()
        };

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Diagnostics),
            },
            prefs,
            host,
            test_drs(),
        );
        assert!(
            state.diagnostics_view().crash_reports.is_none(),
            "crashes should not be queried until requested"
        );

        // Trigger a live patch mutation so DesktopState appends a canonical UTC entry to primary history.
        state.toggle_single_patch(PatchId::LargeAddressAware, true);

        state.inspect_crashes();
        {
            let dv = state.diagnostics_view();
            let reports = dv
                .crash_reports
                .expect("crash_reports populated")
                .as_ref()
                .expect("XML parsed cleanly");
            assert_eq!(reports.len(), 4);

            assert_eq!(reports[0].timestamp_utc, "2099-01-01T01:30:00Z");
            assert_eq!(reports[0].display_time, "2098-12-31 17:30:00");
            assert_eq!(reports[0].module_kind, FaultModuleKind::NvidiaOpenGlDriver);
            assert!(reports[0].is_external_fault());
            assert_eq!(reports[0].duplicate_matches, 1);
            assert_eq!(
                reports[0].active_state.as_deref(),
                Some(PatchId::LargeAddressAware.meta().name)
            );

            assert_eq!(reports[1].timestamp_utc, "2024-11-25T21:00:00Z");
            assert_eq!(reports[1].display_time, "2024-11-25 13:00:00");
            assert_eq!(reports[1].duplicate_matches, 1);
            assert_eq!(reports[1].active_state.as_deref(), Some("Primary suite history"));

            assert_eq!(reports[2].timestamp_utc, "2024-11-25T19:00:00Z");
            assert_eq!(reports[2].display_time, "2024-11-25 11:00:00");
            assert_eq!(reports[2].module_kind, FaultModuleKind::Other);
            assert!(reports[2].is_external_fault());
            assert_eq!(reports[2].active_state.as_deref(), Some("Legacy widescreen only"));

            assert_eq!(reports[3].timestamp_utc, "2024-11-25T17:00:00Z");
            assert_eq!(reports[3].display_time, "2024-11-25 09:00:00");
            assert_eq!(reports[3].module_kind, FaultModuleKind::GameExecutable);
            assert!(!reports[3].is_external_fault());
            assert_eq!(reports[3].active_state, None);
            assert!(reports[3].display_line().contains("Prior to suite history"));
        }

        // Unavailable local conversion falls back to labeled UTC while canonical UTC history still correlates.
        state.host_mut().utc_offset_minutes = None;
        state.inspect_crashes();
        {
            let dv = state.diagnostics_view();
            let fallback = dv.crash_reports.unwrap().as_ref().unwrap();
            assert_eq!(fallback[0].display_time, "2099-01-01 01:30:00 UTC");
            assert_eq!(
                fallback[0].active_state.as_deref(),
                Some(PatchId::LargeAddressAware.meta().name)
            );
            assert_eq!(fallback[1].display_time, "2024-11-25 21:00:00 UTC");
            assert_eq!(fallback[1].active_state.as_deref(), Some("Primary suite history"));
        }

        // Empty Event Log XML yields Ok(empty).
        state.host_mut().event_log_xml = Ok(String::new());
        state.inspect_crashes();
        assert_eq!(state.diagnostics_view().crash_reports, Some(&Ok(Vec::new())));

        // Event Log query failure propagates as Err.
        state.host_mut().event_log_xml =
            Err("Windows Event Log query failed: Access is denied.".into());
        state.inspect_crashes();
        assert_eq!(
            state.diagnostics_view().crash_reports,
            Some(&Err("Windows Event Log query failed: Access is denied.".into()))
        );

        // Ephemeral UserPrefs correlates against no Patch History without touching %APPDATA%.
        let mut ephemeral = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: Some(Tab::Diagnostics),
            },
            UserPrefs::ephemeral(),
            MockHost {
                event_log_xml: Ok(xml.to_string()),
                utc_offset_minutes: Some(0),
                ..MockHost::default()
            },
            test_drs(),
        );
        ephemeral.inspect_crashes();
        let dv = ephemeral.diagnostics_view();
        let eph_reports = dv.crash_reports.unwrap().as_ref().unwrap();
        assert_eq!(eph_reports.len(), 4);
        assert!(eph_reports.iter().all(|r| r.active_state.is_none()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_widescreen_wires_display_selection_and_persists_effective_fullscreen_to_swkotor_ini() {
        let dir = temp_dir("display-selection-apply");
        let game = make_game_dir(&dir.join("game"));

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );

        // Choose Windowed on 1920x1080, then visit desktop-sized 2560x1440 where DisplaySelection
        // enforces FullScreen=1 in swkotor.ini.
        state.select_resolution(1920, 1080);
        state.set_fullscreen(false);
        state.select_resolution(2560, 1440);
        assert_eq!(state.quick_actions().selected_size, (2560, 1440));
        assert!(state.widescreen_view().display.effective_fullscreen());

        state.apply_widescreen();
        let ini_desktop = read_ini_screen(&game).unwrap();
        assert_eq!((ini_desktop.width, ini_desktop.height), (2560, 1440));
        assert!(ini_desktop.fullscreen, "desktop-sized resolution must write FullScreen=1");

        // Returning to 1920x1080 restores preserved Windowed intent and persists FullScreen=0.
        state.select_resolution(1920, 1080);
        assert_eq!(state.quick_actions().selected_size, (1920, 1080));
        assert!(!state.widescreen_view().display.effective_fullscreen());

        state.apply_widescreen();
        let ini_windowed = read_ini_screen(&game).unwrap();
        assert_eq!((ini_windowed.width, ini_windowed.height), (1920, 1080));
        assert!(!ini_windowed.fullscreen, "smaller resolution must write FullScreen=0 with preserved Windowed intent");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hud_preview_caches_layouts_and_captions_across_workflows_and_reloads_on_reopen() {
        let dir = temp_dir("hud-preview-cache");

        // 1. Unopened installation returns None.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        assert!(state.hud_preview().is_none());

        // 2. Open installation missing base GUI archives -> caches Err + retry caption.
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        patch::tests::fake_stock_exe(&game);
        state.open_game_dir(&game.to_string_lossy());
        state.select_resolution(2560, 1440);
        state.set_preview_mode(PreviewMode::After);
        {
            let err_preview = state.hud_preview().expect("error preview cached");
            assert!(err_preview.result.is_err());
            assert_eq!(err_preview.caption, "Fix base game archives and click Refresh to retry.");
        }

        // Write valid base GUI archives to disk: cache hit + post-mutation workflow refresh must keep
        // returning the cached error without re-reading disk until a full re-open.
        hud::tests::write_synthetic_gui_archives(&game);
        assert!(
            state.hud_preview().expect("cache hit").result.is_err(),
            "repeated hud_preview for same key must hit cache"
        );
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        assert!(
            state.hud_preview().expect("survives patch workflow").result.is_err(),
            "post-mutation workflow refresh must preserve cached preview and HUD Template"
        );

        // Full re-open via refresh_all discards cached error and reloads the valid archives.
        state.refresh_all(&game.to_string_lossy());
        {
            let generated = state.hud_preview().expect("reloaded generated preview");
            let layout = generated.result.as_ref().expect("valid generated layout");
            assert_eq!(layout.kind, hud::PreviewLayoutKind::Generated);
            assert_eq!(layout.canvas, (2560, 1440));
            assert_eq!(
                generated.caption,
                "2560×1440 (16:9) — edge-anchored Override HUD (hover any element to inspect coordinates)"
            );
        }

        // 3. Before mode on custom size -> OriginalFallback (800x600 canvas) + fallback caption.
        state.set_preview_mode(PreviewMode::Before);
        {
            let fallback = state.hud_preview().expect("fallback preview");
            let layout = fallback.result.as_ref().expect("valid fallback layout");
            assert_eq!(layout.kind, hud::PreviewLayoutKind::OriginalFallback { requested: (2560, 1440) });
            assert_eq!(layout.canvas, (800, 600));
            assert_eq!(fallback.caption, "Original game rejects 2560×1440 and falls back to 800×600");
        }

        // 4. Built-in HUD size (1024x768) in Before and After modes -> Builtin captions.
        state.select_resolution(1024, 768);
        {
            let builtin_before = state.hud_preview().expect("builtin before preview");
            let layout = builtin_before.result.as_ref().expect("valid builtin layout");
            assert_eq!(layout.kind, hud::PreviewLayoutKind::Builtin);
            assert_eq!(layout.canvas, (1024, 768));
            assert_eq!(builtin_before.caption, "Original game at 1024×768 — Built-in HUD");
        }
        state.set_preview_mode(PreviewMode::After);
        {
            let builtin_after = state.hud_preview().expect("builtin after preview");
            let layout = builtin_after.result.as_ref().expect("valid builtin layout");
            assert_eq!(layout.kind, hud::PreviewLayoutKind::Builtin);
            assert_eq!(builtin_after.caption, "1024×768 — Built-in HUD");
        }

        // 5. Delete chitin.key: repeated call & post-mutation workflows still serve cached HUD preview,
        //    whereas open_game_dir reloads from disk and observes the missing archive error.
        fs::remove_file(game.join("chitin.key")).unwrap();
        assert!(state.hud_preview().expect("cached ok").result.is_ok());
        state.toggle_single_patch(PatchId::LargeAddressAware, false);
        assert!(state.hud_preview().expect("ok survives patch toggle").result.is_ok());
        state.full_undo();
        assert!(state.hud_preview().expect("ok survives full_undo").result.is_ok());

        state.open_game_dir(&game.to_string_lossy());
        let after_reopen = state.hud_preview().expect("reopen observes missing archive");
        assert!(after_reopen.result.is_err());
        assert_eq!(after_reopen.caption, "Fix base game archives and click Refresh to retry.");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn widescreen_view_and_workflows_derive_override_hud_states_cleanup_builtin_hud_and_restore_widescreen_only() {
        let dir = temp_dir("widescreen-view-and-workflows");

        // 1. Unopened installation.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        let empty_view = state.widescreen_view();
        assert!(!empty_view.can_apply);
        assert!(!empty_view.can_restore);
        assert!(empty_view.patches.is_none());
        assert_eq!(
            empty_view.override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );
        assert!(empty_view.override_hud.conflict_banner.is_none());

        // 2. Stock installation + apply_widescreen at custom 2560x1440.
        let game = make_game_dir(&dir.join("game"));
        state.open_game_dir(&game.to_string_lossy());
        let stock_view = state.widescreen_view();
        assert!(stock_view.can_apply);
        assert!(stock_view.can_restore);
        assert_eq!(
            stock_view.patches,
            Some([
                (PatchId::ResolutionGate, PatchState::Stock),
                (PatchId::HudRouting, PatchState::Stock),
                (PatchId::TooltipRouting, PatchState::Stock),
            ])
        );

        state.select_resolution(2560, 1440);
        state.set_refresh(60);
        state.apply_widescreen();
        let applied_view = state.widescreen_view();
        assert_eq!(
            applied_view.patches,
            Some([
                (PatchId::ResolutionGate, PatchState::Applied),
                (PatchId::HudRouting, PatchState::Applied),
                (PatchId::TooltipRouting, PatchState::Applied),
            ])
        );
        assert_eq!(
            applied_view.override_hud.badge,
            Badge { text: "Override HUD: 2560x1440".into(), tone: Tone::Ok }
        );
        assert!(applied_view.override_hud.conflict_banner.is_none());
        // apply_widescreen touches ONLY Widescreen patches (leaves Pazaak and Stability at Stock).
        assert_eq!(applied_count(&state, PatchId::PAZAAK), 0);
        assert_eq!(applied_count(&state, PatchId::STABILITY), 0);
        assert_eq!(read_ini_screen(&game).map(|s| (s.width, s.height)), Some((2560, 1440)));
        assert!(state.activity_notes().iter().all(|n| n.ok));

        // 3. Incomplete Override HUD (missing tooltip6X4.gui).
        fs::remove_file(game.join("Override/tooltip6X4.gui")).unwrap();
        state.refresh_all(&game.to_string_lossy());
        let incomplete_view = state.widescreen_view();
        assert_eq!(
            incomplete_view.override_hud.badge,
            Badge { text: "Override HUD: 2560x1440 (incomplete)".into(), tone: Tone::Warn }
        );
        assert!(incomplete_view.override_hud.tooltip.contains("tooltip6X4.gui"));
        assert!(incomplete_view.override_hud.conflict_banner.is_none());

        // 4. Foreign conflict WITH remaining suite marker/files.
        fs::write(game.join("Override/mipc28x6.gui"), b"FOREIGN_HUD").unwrap();
        state.refresh_all(&game.to_string_lossy());
        let conflict_with_suite = state.widescreen_view();
        assert_eq!(
            conflict_with_suite.override_hud.badge,
            Badge { text: "Override HUD: foreign mod conflict".into(), tone: Tone::Danger }
        );
        assert!(conflict_with_suite.override_hud.tooltip.contains("mipc28x6.gui"));
        assert!(conflict_with_suite.override_hud.tooltip.contains("Undo Everything"));
        let banner = conflict_with_suite
            .override_hud
            .conflict_banner
            .as_deref()
            .expect("foreign conflict banner shown");
        assert!(banner.contains("mipc28x6.gui"));
        assert!(banner.contains("Built-in HUD sizes and Undo Everything stay safe"));

        // 5. Foreign conflict WITHOUT suite files (fresh game with unmarked foreign .gui).
        let foreign_only_dir = make_game_dir(&dir.join("foreign-only"));
        fs::create_dir_all(foreign_only_dir.join("Override")).unwrap();
        fs::write(foreign_only_dir.join("Override/mipc28x6.gui"), b"FOREIGN_ONLY").unwrap();
        state.open_game_dir(&foreign_only_dir.to_string_lossy());
        let conflict_no_suite = state.widescreen_view();
        assert_eq!(
            conflict_no_suite.override_hud.badge,
            Badge { text: "Override HUD: foreign mod conflict".into(), tone: Tone::Danger }
        );
        assert!(!conflict_no_suite.override_hud.tooltip.contains("Undo Everything"));
        let banner_no_suite = conflict_no_suite
            .override_hud
            .conflict_banner
            .as_deref()
            .expect("foreign conflict banner shown");
        assert!(banner_no_suite.contains("Move or back up"));

        // 6. Clean game: custom Override HUD -> Built-in HUD (1024x768) cleans up suite Override HUD.
        let clean_game = make_game_dir(&dir.join("clean"));
        state.open_game_dir(&clean_game.to_string_lossy());
        state.select_resolution(2560, 1440);
        state.apply_widescreen();
        assert!(clean_game.join("Override/mipc28x6.gui").is_file());

        state.select_resolution(1024, 768);
        state.apply_widescreen();
        assert!(!clean_game.join("Override/mipc28x6.gui").exists());
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );
        assert_eq!(
            read_ini_screen(&clean_game).map(|s| (s.width, s.height)),
            Some((1024, 768))
        );
        assert!(state
            .activity_notes()
            .iter()
            .any(|n| n.ok && n.text.contains("1024x768 uses a Built-in HUD")));

        // 7. restore_widescreen_only removes Widescreen + Override HUD while keeping Pazaak, LAA, and swkotor.ini.
        state.select_resolution(2560, 1440);
        state.apply_widescreen();
        state.apply_pazaak_all(true);
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        let ini_before_restore = fs::read(clean_game.join("swkotor.ini")).unwrap();

        state.restore_widescreen_only();
        assert_eq!(applied_count(&state, PatchId::WIDESCREEN), 0);
        assert_eq!(applied_count(&state, PatchId::PAZAAK), 2);
        assert_eq!(patch_state(&state, PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(
            state.widescreen_view().override_hud.badge,
            Badge { text: "Override HUD: none".into(), tone: Tone::Muted }
        );
        assert!(!clean_game.join("Override/mipc28x6.gui").exists());
        assert_eq!(fs::read(clean_game.join("swkotor.ini")).unwrap(), ini_before_restore);
        assert!(state
            .activity_notes()
            .iter()
            .any(|n| n.ok && n.text.contains("Restored original widescreen")));

        // Second restore_widescreen_only reports already stock.
        state.restore_widescreen_only();
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Widescreen patches were already at stock.".into() }]
        );

        // 8. Corrupted widescreen site disables Apply & Restore.
        let corrupt_dir = make_game_dir(&dir.join("corrupt"));
        patch::tests::corrupt_patch_site(&corrupt_dir.join("swkotor.exe"), PatchId::ResolutionGate);
        state.open_game_dir(&corrupt_dir.to_string_lossy());
        let corrupt_view = state.widescreen_view();
        assert!(!corrupt_view.can_apply);
        assert!(!corrupt_view.can_restore);
        assert_eq!(corrupt_view.patches.unwrap()[0], (PatchId::ResolutionGate, PatchState::Conflict));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pazaak_view_and_workflows_handle_stock_apply_legacy_upgrade_restore_and_conflicts() {
        let dir = temp_dir("pazaak-view-and-workflows");

        // 1. Unopened installation.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: Some(Tab::Pazaak),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        let empty = state.pazaak_view();
        assert!(empty.patches.is_none());
        assert_eq!(empty.applied_count, 0);
        assert_eq!(empty.applied_tone, Tone::Muted);
        assert!(empty.legacy_reseed_banner.is_none());
        assert!(!empty.can_apply);
        assert!(!empty.can_restore);
        assert_eq!(empty.apply_label, "Apply All Pazaak Fixes");

        // 2. Stock installation -> apply_pazaak_all(true) -> idempotent -> restore.
        let game = make_game_dir(&dir.join("stock"));
        state.open_game_dir(&game.to_string_lossy());
        let stock = state.pazaak_view();
        assert_eq!(
            stock.patches,
            Some([
                (PatchId::PazaakAlternateFirstTurn, PatchState::Stock),
                (PatchId::PazaakReseedShuffle, PatchState::Stock),
            ])
        );
        assert_eq!(stock.applied_count, 0);
        assert_eq!(stock.applied_tone, Tone::Muted);
        assert!(stock.legacy_reseed_banner.is_none());
        assert!(stock.can_apply);
        assert!(stock.can_restore);
        assert_eq!(stock.apply_label, "Apply All Pazaak Fixes");

        state.apply_pazaak_all(true);
        let applied = state.pazaak_view();
        assert_eq!(
            applied.patches,
            Some([
                (PatchId::PazaakAlternateFirstTurn, PatchState::Applied),
                (PatchId::PazaakReseedShuffle, PatchState::Applied),
            ])
        );
        assert_eq!(applied.applied_count, 2);
        assert_eq!(applied.applied_tone, Tone::Ok);
        assert!(applied.legacy_reseed_banner.is_none());
        assert_eq!(applied.apply_label, "Apply All Pazaak Fixes");
        assert_eq!(applied_count(&state, PatchId::WIDESCREEN), 0);
        assert_eq!(
            state.activity_notes(),
            &[Note {
                ok: true,
                text: "Applied Pazaak fixes (alternate first turn & RDTSC shuffle reseed).".into(),
            }]
        );

        // Idempotent re-apply.
        state.apply_pazaak_all(true);
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Pazaak patches are already applied.".into() }]
        );

        // Restore Pazaak Only leaves Widescreen untouched.
        state.toggle_single_patch(PatchId::ResolutionGate, true);
        state.apply_pazaak_all(false);
        let restored = state.pazaak_view();
        assert_eq!(restored.applied_count, 0);
        assert_eq!(restored.applied_tone, Tone::Muted);
        assert_eq!(
            patch_state(&state, PatchId::ResolutionGate),
            PatchState::Applied
        );
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Restored original Pazaak code.".into() }]
        );

        // Second restore reports already stock.
        state.apply_pazaak_all(false);
        assert_eq!(
            state.activity_notes(),
            &[Note { ok: true, text: "Pazaak patches are already at stock.".into() }]
        );

        // 3. Standalone Python pazaak_patcher.py Legacy Patch (reseed-shuffle at 0x73cf00).
        let legacy_dir = dir.join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        patch::tests::write_legacy_pazaak_reseed_exe(&legacy_dir);
        state.open_game_dir(&legacy_dir.to_string_lossy());
        let legacy_view = state.pazaak_view();
        assert_eq!(
            legacy_view.patches,
            Some([
                (PatchId::PazaakAlternateFirstTurn, PatchState::Stock),
                (PatchId::PazaakReseedShuffle, PatchState::Legacy),
            ])
        );
        assert_eq!(legacy_view.applied_count, 1);
        assert_eq!(legacy_view.applied_tone, Tone::Muted);
        let banner = legacy_view
            .legacy_reseed_banner
            .expect("legacy reseed-shuffle at 0x73cf00 must surface relocation banner");
        assert!(banner.contains("0x73cf00"));
        assert!(banner.contains("0x73cfa0"));
        assert_eq!(legacy_view.apply_label, "Upgrade & Apply Pazaak Fixes");
        assert!(legacy_view.can_apply);
        assert!(legacy_view.can_restore);

        // Upgrade & Apply relocates helper from 0x73cf00 to 0x73cfa0, clearing banner and freeing
        // 0x73cf00 for ReleaseHeldKeys.
        state.apply_pazaak_all(true);
        let upgraded = state.pazaak_view();
        assert_eq!(
            upgraded.patches,
            Some([
                (PatchId::PazaakAlternateFirstTurn, PatchState::Applied),
                (PatchId::PazaakReseedShuffle, PatchState::Applied),
            ])
        );
        assert_eq!(upgraded.applied_count, 2);
        assert_eq!(upgraded.applied_tone, Tone::Ok);
        assert!(upgraded.legacy_reseed_banner.is_none());
        assert_eq!(upgraded.apply_label, "Apply All Pazaak Fixes");

        state.toggle_single_patch(PatchId::ReleaseHeldKeys, true);
        assert_eq!(
            patch_state(&state, PatchId::ReleaseHeldKeys),
            PatchState::Applied,
            "upgrading legacy reseed-shuffle must free 0x73cf00 for ReleaseHeldKeys"
        );

        // 4. Corrupted Pazaak site disables Pazaak Apply & Restore.
        let corrupt_dir = make_game_dir(&dir.join("corrupt-pazaak"));
        patch::tests::corrupt_patch_site(
            &corrupt_dir.join("swkotor.exe"),
            PatchId::PazaakAlternateFirstTurn,
        );
        state.open_game_dir(&corrupt_dir.to_string_lossy());
        let corrupt = state.pazaak_view();
        assert!(!corrupt.can_apply);
        assert!(!corrupt.can_restore);
        assert_eq!(
            corrupt.patches.unwrap()[0],
            (PatchId::PazaakAlternateFirstTurn, PatchState::Conflict)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_exe_is_uniformly_unavailable_preserves_last_game_dir_and_recovers_on_refresh() {
        let dir = temp_dir("corrupt-exe-invariant");
        let good = make_game_dir(&dir.join("good"));
        let bad = dir.join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("swkotor.exe"), b"not a valid PE").unwrap();
        hud::tests::write_synthetic_gui_archives(&bad);
        fs::write(
            bad.join("swkotor.ini"),
            "[Graphics Options]\r\nWidth=1280\r\nHeight=720\r\nRefreshRate=60\r\nFullScreen=0\r\n",
        )
        .unwrap();

        let prefs_dir = dir.join("prefs");
        let prefs = UserPrefs::in_dir(&prefs_dir);

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![good.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: Some(good.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            prefs.clone(),
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("last-game-dir.txt")).unwrap(),
            good.to_string_lossy()
        );

        // Open corrupt PE via direct swkotor.exe path: path normalizes to folder,
        // last-game-dir.txt stays on the prior valid Game Installation, preview is None,
        // and every workflow refuses uniformly with NO_INSTALL_ERROR.
        state.open_game_dir(&bad.join("swkotor.exe").to_string_lossy());
        assert_eq!(state.game_dir(), bad.to_string_lossy());
        assert_eq!(
            fs::read_to_string(prefs_dir.join("last-game-dir.txt")).unwrap(),
            good.to_string_lossy(),
            "corrupt swkotor.exe must not overwrite remembered valid Game Installation"
        );
        assert_eq!(
            state.header_badge(),
            Badge { text: "No Game Selected".into(), tone: Tone::Warn }
        );
        assert!(matches!(
            state.quick_actions().summary,
            QuickInstallSummary::Unavailable(ref msg) if msg.contains("PE")
        ));
        assert!(
            state.hud_preview().is_none(),
            "corrupt swkotor.exe must not render a HUD preview even when GUI archives exist"
        );
        {
            let ws = state.widescreen_view();
            assert_eq!(ws.patches, None);
            assert!(!ws.can_apply);
            assert!(!ws.can_restore);
        }
        {
            let pz = state.pazaak_view();
            assert_eq!(pz.patches, None);
            assert!(!pz.can_apply);
            assert!(!pz.can_restore);
        }
        assert_eq!(state.stability_view().patches, None);
        {
            let dv = state.diagnostics_view();
            assert_eq!(dv.exe, None);
            assert!(!dv.can_run_install_checks);
        }

        let expected_err = [Note {
            ok: false,
            text: "Select a valid Game Installation first.".into(),
        }];
        state.apply_suite();
        assert_eq!(state.activity_notes(), &expected_err);
        state.apply_widescreen();
        assert_eq!(state.activity_notes(), &expected_err);
        state.restore_widescreen_only();
        assert_eq!(state.activity_notes(), &expected_err);
        state.apply_pazaak_all(true);
        assert_eq!(state.activity_notes(), &expected_err);
        state.apply_pazaak_all(false);
        assert_eq!(state.activity_notes(), &expected_err);
        state.full_undo();
        assert_eq!(state.activity_notes(), &expected_err);
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        assert_eq!(state.activity_notes(), &expected_err);
        state.enable_hud_in_screenshots();
        assert_eq!(state.activity_notes(), &expected_err);
        state.test_install_write_access();
        assert_eq!(state.activity_notes(), &expected_err);

        // Repair swkotor.exe on disk and click Refresh without editing the input path:
        // Unavailable -> Ready transitions cleanly, saves last-game-dir.txt, and loads swkotor.ini defaults.
        patch::tests::fake_stock_exe(&bad);
        state.refresh_all(&bad.to_string_lossy());
        assert_eq!(
            state.header_badge(),
            Badge { text: "v1.03 Recognised".into(), tone: Tone::Ok }
        );
        assert_eq!(
            fs::read_to_string(prefs_dir.join("last-game-dir.txt")).unwrap(),
            bad.to_string_lossy()
        );
        assert_eq!(state.widescreen_view().display.selected_size(), (1280, 720));
        assert!(!state.widescreen_view().display.effective_fullscreen());
        assert!(state.hud_preview().expect("preview available after recovery").result.is_ok());

        // If the remembered Game Installation later becomes corrupt on disk, startup must open it
        // and surface the PE error rather than silently jumping to another detected installation.
        fs::write(bad.join("swkotor.exe"), b"corrupted-after-save").unwrap();
        let restarted = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: vec![good.to_string_lossy().into_owned()],
                display: standard_display(),
                initial_game: None,
                initial_tab: None,
            },
            prefs,
            MockHost::default(),
            test_drs(),
        );
        assert_eq!(restarted.game_dir(), bad.to_string_lossy());
        assert!(matches!(
            restarted.quick_actions().summary,
            QuickInstallSummary::Unavailable(ref msg) if msg.contains("PE")
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_mutation_inspect_failure_transitions_to_unavailable_and_clears_hud_preview() {
        let dir = temp_dir("post-mutation-inspect-err");
        let game = make_game_dir(&dir.join("game"));

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: None,
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        assert!(state.hud_preview().expect("warm preview").result.is_ok());

        // Corrupt swkotor.exe on disk before triggering a patch workflow: the workflow reports
        // an error and its post-mutation inspect failure transitions cleanly to Unavailable and
        // clears the stale cached HUD preview.
        fs::write(game.join("swkotor.exe"), b"corrupted-mid-session").unwrap();
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        assert_eq!(state.activity_notes().len(), 1);
        assert!(!state.activity_notes()[0].ok);
        assert_eq!(
            state.header_badge(),
            Badge { text: "No Game Selected".into(), tone: Tone::Warn }
        );
        assert!(matches!(
            state.quick_actions().summary,
            QuickInstallSummary::Unavailable(ref msg) if msg.contains("PE")
        ));
        assert!(
            state.hud_preview().is_none(),
            "stale HUD preview must be cleared when install becomes Unavailable"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn widescreen_view_borrows_display_without_loading_archives_and_hud_preview_caches_behind_shared_ref() {
        let dir = temp_dir("hud-preview-shared-ref");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        patch::tests::fake_stock_exe(&game);

        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Widescreen),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );

        // Inspecting widescreen_view() reads display & patch state without loading GUI archives.
        {
            let view = state.widescreen_view();
            assert_eq!(view.display.selected_size(), (2560, 1440));
            assert!(view.can_apply);
        }

        // Write archives after widescreen_view(): lazy hud_preview(&self) must succeed via shared &self
        // and return the same cached Arc on repeated calls.
        hud::tests::write_synthetic_gui_archives(&game);
        let shared: &DesktopState<MockHost, MockDrsAdapter> = &state;
        let p1 = shared.hud_preview().expect("preview available via &self");
        let p2 = shared.hud_preview().expect("cached preview hit via &self");
        assert!(p1.result.is_ok());
        assert!(std::sync::Arc::ptr_eq(&p1, &p2), "repeated &self hud_preview must return cached Arc");

        // Changing preview mode invalidates the cached key and returns a distinct Arc.
        state.set_preview_mode(PreviewMode::Before);
        let p3 = state.hud_preview().expect("preview recomputed for Before mode");
        assert!(!std::sync::Arc::ptr_eq(&p1, &p3));
        assert!(p3.caption.contains("Original game rejects 2560×1440"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stability_view_pairs_always_populated_nvidia_view_and_suite_opt_in_patch_rows() {
        let dir = temp_dir("stability-view");
        let prefs_dir = dir.join("prefs");

        // 1. Unopened installation + NVAPI read error -> Err(&str) + None patches.
        let err_state = DesktopState::with_env(
            DesktopStartup::default(),
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            MockDrsAdapter::without_profile().with_read_error("No NVIDIA driver API detected."),
        );
        let err_view = err_state.stability_view();
        assert_eq!(err_view.nvidia, Err("No NVIDIA driver API detected."));
        assert_eq!(err_view.patches, None);

        // 2. Valid installation + NVIDIA profile + one applied & opted-in Stability patch.
        let game = make_game_dir(&dir.join("game"));
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: Some(game.to_string_lossy().into_owned()),
                initial_tab: Some(Tab::Stability),
            },
            UserPrefs::in_dir(&prefs_dir),
            MockHost::default(),
            MockDrsAdapter::without_profile(),
        );
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        state.set_stability_in_suite(PatchId::LargeAddressAware, true);

        let view = state.stability_view();
        let nv = view.nvidia.expect("always-populated Ok NvidiaView");
        assert!(!nv.status.is_safe());
        assert!(nv.controls.can_apply);
        assert!(!nv.controls.can_restore);
        assert_eq!(
            view.patches,
            Some([
                StabilityPatch {
                    id: PatchId::LargeAddressAware,
                    state: PatchState::Applied,
                    included_in_suite: true,
                },
                StabilityPatch {
                    id: PatchId::ReleaseHeldKeys,
                    state: PatchState::Stock,
                    included_in_suite: false,
                },
                StabilityPatch {
                    id: PatchId::MoviesKeepScreen,
                    state: PatchState::Stock,
                    included_in_suite: false,
                },
            ])
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_view_bundles_exe_inspector_checks_gating_and_crash_reports() {
        let dir = temp_dir("diagnostics-view");

        // 1. Unopened installation.
        let mut state = DesktopState::with_env(
            DesktopStartup {
                detected_dirs: Vec::new(),
                display: standard_display(),
                initial_game: None,
                initial_tab: Some(Tab::Diagnostics),
            },
            UserPrefs::ephemeral(),
            MockHost::default(),
            test_drs(),
        );
        {
            let view = state.diagnostics_view();
            assert_eq!(view.exe, None);
            assert!(!view.can_run_install_checks);
            assert!(view.crash_reports.is_none());
            assert!(!view.diagnostics.input_checks.is_empty());
        }

        // 2. Valid installation with one patch applied and crash reports inspected.
        let game = make_game_dir(&dir.join("game"));
        state.open_game_dir(&game.to_string_lossy());
        state.toggle_single_patch(PatchId::LargeAddressAware, true);
        state.inspect_crashes();
        {
            let view = state.diagnostics_view();
            let exe = view.exe.expect("exe inspector available");
            assert_eq!(exe.sha256.len(), 64);
            assert_eq!(exe.patches.len(), 8);
            assert!(exe.patches.contains(&(PatchId::LargeAddressAware, PatchState::Applied)));
            assert!(view.can_run_install_checks);
            assert_eq!(view.crash_reports, Some(&Ok(Vec::new())));
        }

        // 3. Corrupt PE installation degrades DiagnosticsView consistently.
        let bad = dir.join("bad-pe");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("swkotor.exe"), b"not a valid PE").unwrap();
        state.open_game_dir(&bad.to_string_lossy());
        {
            let view = state.diagnostics_view();
            assert_eq!(view.exe, None);
            assert!(!view.can_run_install_checks);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
