//! Deep module owning a KotOR **Game Installation** (`swkotor.exe`, `Override/` HUD,
//! `swkotor.ini`, and optional **Patch History**).
//!
//! All multi-artifact workflows (CLI, GUI, and tests) cross this seam so path resolution,
//! pre-flight validation, `hud-routing` ↔ Override HUD synchronization, Full Undo, and
//! history recording have a single home.

use crate::atomic_fs;
use crate::display::ScreenSettings;
use crate::hud::{HudCommit, HudPlan, HudPreview, HudTemplate, OverrideHudStatus, OverrideStore};
use crate::ini::{GameIni, IniCommit, IniEdit, IniSnapshot};
use crate::patch::{ExeCommit, ExeEdit, ExePlan, ExeSnapshot, GameExe, PatchId, PatchState};
use crate::prefs::{PatchHistory, UserPrefs};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Common GOG, Steam, and retail installation paths scanned automatically.
const LIKELY_FOLDERS: &[&str] = &[
    r"E:\Games\KotOR REA",
    r"E:\Games\GOG\Star Wars - KotOR",
    r"C:\GOG Games\Star Wars - KotOR",
    r"C:\Program Files (x86)\GOG Galaxy\Games\Star Wars - KotOR",
    r"C:\Program Files (x86)\Steam\steamapps\common\swkotor",
    r"C:\Program Files (x86)\LucasArts\SWKotOR",
];

/// Validated handle to a KotOR **Game Installation**.
#[derive(Clone, Debug)]
pub struct GameInstall {
    root: PathBuf,
    exe: GameExe,
    ini: GameIni,
    override_store: OverrideStore,
    history: Option<PatchHistory>,
    hud_template: Arc<OnceLock<Result<Arc<HudTemplate>, String>>>,
}

/// Unified snapshot of a **Game Installation**'s executable, **Override HUD**, and `swkotor.ini` state.
#[derive(Clone, Debug)]
pub struct InstallStatus {
    pub exe: ExeSnapshot,
    pub hud_status: OverrideHudStatus,
    pub ini: IniSnapshot,
}

impl InstallStatus {
    /// Human-readable active-patch summary recorded to **Patch History**.
    pub fn history_summary(&self) -> String {
        format_history_summary(|id| self.exe.report.state(id), &self.hud_status)
    }
}

fn format_history_summary(
    state_of: impl Fn(PatchId) -> PatchState,
    hud_status: &OverrideHudStatus,
) -> String {
    let mut on: Vec<&str> = Vec::new();
    for &id in PatchId::ALL {
        if state_of(id).is_applied() {
            on.push(id.meta().name);
        }
    }
    match hud_status {
        OverrideHudStatus::Installed { .. } => on.push("Made-to-fit HUD files"),
        OverrideHudStatus::Incomplete { .. } => on.push("Made-to-fit HUD files (incomplete)"),
        OverrideHudStatus::None | OverrideHudStatus::ForeignConflict { .. } => {}
    }
    if on.is_empty() {
        "nothing on (original game)".to_string()
    } else {
        on.join("; ")
    }
}

/// Request for [`GameInstall::apply`].
#[derive(Clone, Debug)]
pub struct ApplyRequest {
    pub patches: Vec<PatchId>,
    pub hud_size: Option<(u32, u32)>,
    pub screen: Option<ScreenSettings>,
}

impl ApplyRequest {
    /// Applies only the requested binary patches without generating an Override HUD or editing `swkotor.ini`.
    pub fn patches(patches: impl Into<Vec<PatchId>>) -> Self {
        Self { patches: patches.into(), hud_size: None, screen: None }
    }

    /// Applies the requested binary patches and synchronizes the Override HUD for `(width, height)`
    /// (when `hud-routing` is included) without editing `swkotor.ini`.
    pub fn with_hud_size(patches: impl Into<Vec<PatchId>>, width: u32, height: u32) -> Self {
        Self { patches: patches.into(), hud_size: Some((width, height)), screen: None }
    }

    /// Applies the requested binary patches, synchronizes the Override HUD for `screen`'s size
    /// (when `hud-routing` is included), and writes `screen` to `swkotor.ini`.
    pub fn with_screen(patches: impl Into<Vec<PatchId>>, screen: ScreenSettings) -> Self {
        let size = (screen.width, screen.height);
        Self { patches: patches.into(), hud_size: Some(size), screen: Some(screen) }
    }
}

/// Structured outcome for the Override HUD step of [`GameInstall::apply`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudOutcome {
    Unchanged,
    Installed { width: u32, height: u32 },
    RemovedForBuiltin { width: u32, height: u32, removed_any: bool },
    SkippedNoResolution,
}

/// Structured outcome for the `swkotor.ini` display-settings step of [`GameInstall::apply`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenOutcome {
    NotRequested,
    Saved(ScreenSettings),
    AlreadySet(ScreenSettings),
}

impl ScreenOutcome {
    /// Human-readable summary shared by CLI and GUI when display settings were requested.
    pub fn status_message(self) -> Option<String> {
        match self {
            Self::Saved(s) => Some(format!("Saved {s} to swkotor.ini.")),
            Self::AlreadySet(s) => Some(format!("swkotor.ini already matches {s}.")),
            Self::NotRequested => None,
        }
    }
}

/// Structured outcome returned by [`GameInstall::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub patches_changed: Vec<PatchId>,
    pub hud: HudOutcome,
    pub screen: ScreenOutcome,
    pub history_warning: Option<String>,
}

/// Structured outcome returned by [`GameInstall::restore`] and [`GameInstall::undo_all`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub patches_restored: Vec<PatchId>,
    pub hud_removed: bool,
    pub history_warning: Option<String>,
}

/// Domain failure returned by [`GameInstall::check_writable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteProbeError {
    /// Creating, writing, or syncing a probe temporary file in the **Game Installation** failed.
    Write(String),
    /// A probe temporary file was written, but deleting it afterwards failed.
    Cleanup { path: PathBuf, reason: String },
}

impl fmt::Display for WriteProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write(reason) => f.write_str(reason),
            Self::Cleanup { path, reason } => {
                write!(f, "could not delete temporary file {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for WriteProbeError {}

impl GameInstall {
    /// Opens a KotOR **Game Installation** from either its directory or direct path to `swkotor.exe`.
    ///
    /// **Patch History** recording is disabled by default so tests and `--screenshot` runs never
    /// touch per-user config folders; opt in with [`Self::with_prefs`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let raw = path.as_ref();
        if raw.as_os_str().is_empty() {
            return Err("No swkotor.exe found in this folder.".into());
        }
        let root = if raw.file_name().is_some_and(|n| n.eq_ignore_ascii_case("swkotor.exe")) {
            raw.parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        } else {
            raw.to_path_buf()
        };
        let exe = GameExe::new(&root);
        if !exe.path().is_file() {
            return Err(format!(
                "{} not found; pass a KotOR installation folder or swkotor.exe.",
                exe.path().display()
            ));
        }
        let ini = GameIni::new(&root);
        let override_store = OverrideStore::new(&root);
        Ok(Self {
            root,
            exe,
            ini,
            override_store,
            history: None,
            hud_template: Arc::new(OnceLock::new()),
        })
    }

    /// Scans common GOG, Steam, and retail locations for valid **Game Installation**s.
    pub fn detect_known() -> Vec<PathBuf> {
        LIKELY_FOLDERS
            .iter()
            .map(PathBuf::from)
            .filter(|dir| dir.join("swkotor.exe").is_file())
            .collect()
    }

    /// Enables **Patch History** recording from `prefs` when a config directory is configured
    /// (no-op for ephemeral or unavailable [`UserPrefs`]).
    pub fn with_prefs(mut self, prefs: &UserPrefs) -> Self {
        if let Some(history) = prefs.patch_history() {
            self.history = Some(history);
        }
        self
    }

    /// Enables **Patch History** recording to an explicit store or file path (e.g. inside a temp dir for tests).
    #[cfg(test)]
    pub fn with_history(mut self, history: impl Into<PatchHistory>) -> Self {
        self.history = Some(history.into());
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn exe_path(&self) -> &Path {
        self.exe.path()
    }

    fn hud_template(&self) -> Result<Arc<HudTemplate>, String> {
        self.hud_template
            .get_or_init(|| HudTemplate::load(&self.root).map(Arc::new))
            .clone()
    }

    /// Computes a HUD layout preview for `(width, height)`, loading the **HUD Template**
    /// lazily on first call and caching both successes and archive errors across clones.
    pub fn preview_hud(&self, width: u32, height: u32, patched: bool) -> Result<HudPreview, String> {
        Ok(self.hud_template()?.preview(width, height, patched))
    }

    /// Inspects executable patches, **Override HUD** state, and **Stock Backup** / `swkotor.ini` state
    /// using a single read per artifact (non-fatal if `swkotor.ini` is unreadable).
    pub fn inspect(&self) -> Result<InstallStatus, String> {
        Ok(InstallStatus {
            exe: self.exe.inspect()?,
            hud_status: self.override_store.status(),
            ini: self.ini.inspect(),
        })
    }

    /// Re-reads only `swkotor.ini` and its **Stock Backup** in a single non-fatal pass.
    pub fn inspect_ini(&self) -> IniSnapshot {
        self.ini.inspect()
    }

    /// Records the active state from `status` to **Patch History** when history recording is enabled.
    pub fn record_history(&self, status: &InstallStatus) -> Result<(), String> {
        let Some(history) = &self.history else {
            return Ok(());
        };
        history.record(&status.history_summary())
    }

    /// Validates all preconditions in memory before writing any file, then applies binary patches,
    /// synchronizes the Override HUD (when `hud-routing` is requested), saves `swkotor.ini` (when
    /// `req.screen` is provided), and records **Patch History**.
    pub fn apply(&self, req: &ApplyRequest) -> Result<ApplyOutcome, String> {
        let ids = dedup_ids(&req.patches);

        // --- Pre-flight phase (zero disk writes) ---
        let exe_plan: ExePlan = self.exe.plan(ExeEdit::Apply(&ids))?;
        let includes_hud_routing = ids.contains(&PatchId::HudRouting);
        let target_hud_size = req.screen.map(|s| (s.width, s.height)).or(req.hud_size);

        let mut skipped_no_resolution = false;
        let hud_plan: Option<HudPlan> = if includes_hud_routing {
            match target_hud_size {
                Some((w, h)) => Some(self.override_store.plan_install(w, h, || {
                    self.hud_template()?.generate(w, h)
                })?),
                None => {
                    if !matches!(self.override_store.status(), OverrideHudStatus::Installed { .. }) {
                        skipped_no_resolution = true;
                    }
                    None
                }
            }
        } else {
            None
        };
        let ini_plan = req
            .screen
            .map(|s| Ok::<_, String>((s, self.ini.plan(IniEdit::Screen(s))?)))
            .transpose()?;

        // --- Commit phase ---
        let exe_commit = exe_plan.commit()?;
        let hud = match hud_plan {
            Some(plan) => match self.override_store.commit_install(&plan)? {
                HudCommit::Installed { width, height } => HudOutcome::Installed { width, height },
                HudCommit::RemovedForBuiltin { width, height, removed_any } => {
                    HudOutcome::RemovedForBuiltin { width, height, removed_any }
                }
            },
            None if skipped_no_resolution => HudOutcome::SkippedNoResolution,
            None => HudOutcome::Unchanged,
        };
        let screen = match ini_plan {
            Some((s, plan)) => match plan.commit()? {
                IniCommit::Written => ScreenOutcome::Saved(s),
                IniCommit::Unchanged => ScreenOutcome::AlreadySet(s),
            },
            None => ScreenOutcome::NotRequested,
        };

        let history_warning = self.record_after_mutation(&exe_commit);
        Ok(ApplyOutcome {
            patches_changed: exe_commit.changed,
            hud,
            screen,
            history_warning,
        })
    }

    /// Restores the selected binary patches back to stock bytes, removes any suite-owned Override
    /// HUD when `hud-routing` is included, and records **Patch History**.
    ///
    /// Leaves `swkotor.ini` untouched per ADR-0001.
    pub fn restore(&self, ids: &[PatchId]) -> Result<RestoreOutcome, String> {
        let ids = dedup_ids(ids);
        let exe_plan = self.exe.plan(ExeEdit::Restore(&ids))?;
        let exe_commit = exe_plan.commit()?;
        let hud_removed = if ids.contains(&PatchId::HudRouting) {
            self.override_store.remove_ours()?
        } else {
            false
        };
        let history_warning = self.record_after_mutation(&exe_commit);
        Ok(RestoreOutcome {
            patches_restored: exe_commit.changed,
            hud_removed,
            history_warning,
        })
    }

    /// **Full Undo**: restores every applied/partial/legacy suite patch back to stock bytes,
    /// removes any suite-owned Override HUD, and records **Patch History**.
    ///
    /// Leaves `swkotor.ini` untouched per ADR-0001.
    pub fn undo_all(&self) -> Result<RestoreOutcome, String> {
        let exe_plan = self.exe.plan(ExeEdit::RestoreAll)?;
        let exe_commit = exe_plan.commit()?;
        let hud_removed = self.override_store.remove_ours()?;
        let history_warning = self.record_after_mutation(&exe_commit);
        Ok(RestoreOutcome {
            patches_restored: exe_commit.changed,
            hud_removed,
            history_warning,
        })
    }

    /// Enables `GUIsInScreenShot=1` in `swkotor.ini` (creating a one-time **Stock Backup** if
    /// needed, or skipping writes when already set).
    pub fn enable_hud_in_screenshots(&self) -> Result<IniCommit, String> {
        self.ini.plan(IniEdit::EnableHudInScreenshots)?.commit()
    }

    /// Probes write and delete permissions in the **Game Installation** directory (where KotOR
    /// saves TGA screenshots) via an exclusive temporary file, without probing or creating
    /// `Override/`.
    pub fn check_writable(&self) -> Result<(), WriteProbeError> {
        atomic_fs::probe_writable(&self.root).map_err(|err| match err {
            atomic_fs::ProbeWriteError::Write(source) => {
                WriteProbeError::Write(source.to_string())
            }
            atomic_fs::ProbeWriteError::Cleanup { path, source } => WriteProbeError::Cleanup {
                path,
                reason: source.to_string(),
            },
        })
    }

    fn record_after_mutation(&self, exe: &ExeCommit) -> Option<String> {
        let history = self.history.as_ref()?;
        let hud_status = self.override_store.status();
        let summary = format_history_summary(|id| exe.state(id), &hud_status);
        history.record(&summary).err()
    }
}

fn dedup_ids(ids: &[PatchId]) -> Vec<PatchId> {
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud;
    use crate::patch;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-install-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_synthetic_install_without_archives(label: &str) -> (PathBuf, PathBuf) {
        let dir = temp_dir(label);
        patch::tests::fake_stock_exe(&dir);
        fs::write(
            dir.join("swkotor.ini"),
            "[Sound Options]\r\nMusic Volume=77\r\n\r\n[Graphics Options]\r\nWidth=800\r\nHeight=600\r\nFullScreen=1\r\n",
        )
        .unwrap();
        let history = dir.join("test-history.txt");
        (dir, history)
    }

    fn make_synthetic_install(label: &str) -> (PathBuf, PathBuf) {
        let (dir, history) = make_synthetic_install_without_archives(label);
        hud::tests::write_synthetic_gui_archives(&dir);
        (dir, history)
    }

    #[test]
    fn open_resolves_folder_and_exe_paths_consistently() {
        let (dir, _) = make_synthetic_install("open");
        let from_dir = GameInstall::open(&dir).unwrap();
        let from_exe = GameInstall::open(dir.join("swkotor.exe")).unwrap();
        assert_eq!(from_dir.root(), dir.as_path());
        assert_eq!(from_exe.root(), dir.as_path());
        assert_eq!(from_dir.exe_path(), from_exe.exe_path());
        assert!(GameInstall::open(dir.join("missing")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_suite_apply_native_cleanup_and_full_undo_preserve_ini() {
        let (dir, history) = make_synthetic_install("full-flow");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());

        let initial = install.inspect().unwrap();
        assert!(initial.exe.report.all_stock());
        assert_eq!(initial.hud_status, OverrideHudStatus::None);
        assert!(!initial.exe.has_backup());
        assert!(!initial.ini.has_backup());

        // Apply all patches + 2560x1440 HUD + INI
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let req = ApplyRequest::with_screen(PatchId::ALL, screen);
        let out = install.apply(&req).unwrap();
        assert_eq!(out.patches_changed.len(), PatchId::ALL.len());
        assert_eq!(out.hud, HudOutcome::Installed { width: 2560, height: 1440 });
        assert_eq!(out.screen, ScreenOutcome::Saved(screen));
        assert!(out.history_warning.is_none());

        let mid = install.inspect().unwrap();
        assert_eq!(mid.exe.report.total_applied(), PatchId::ALL.len());
        assert!(mid.exe.report.checksum_valid);
        assert_eq!(mid.hud_status, OverrideHudStatus::Installed { width: 2560, height: 1440 });
        assert_eq!(mid.exe.backup, Some(dir.join("swkotor.exe.suite-backup")));
        assert!(mid.ini.has_backup());
        assert!(dir.join("Override/mipc28x6.gui").is_file());
        assert!(dir.join("Override/tooltip6X4.gui").is_file());

        // Simulate player changing audio volume during gameplay after patching
        let ini_path = dir.join("swkotor.ini");
        let ini_after = fs::read_to_string(&ini_path)
            .unwrap()
            .replace("Music Volume=77", "Music Volume=42");
        fs::write(&ini_path, &ini_after).unwrap();

        // Switching to built-in 1024x768 removes generated Override HUD cleanly
        let native = ScreenSettings { width: 1024, height: 768, refresh: 60, fullscreen: true };
        let out_native = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, native)).unwrap();
        assert!(out_native.patches_changed.is_empty());
        assert_eq!(
            out_native.hud,
            HudOutcome::RemovedForBuiltin { width: 1024, height: 768, removed_any: true }
        );
        assert_eq!(out_native.screen, ScreenOutcome::Saved(native));
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        // Re-applying identical built-in screen reports AlreadySet with no unnecessary INI write
        let out_repeat = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, native)).unwrap();
        assert_eq!(out_repeat.screen, ScreenOutcome::AlreadySet(native));

        // Re-install custom HUD, then run Full Undo
        install
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::Installed { width: 1920, height: 1080 }
        );

        let undone = install.undo_all().unwrap();
        assert_eq!(undone.patches_restored.len(), PatchId::ALL.len());
        assert!(undone.hud_removed);
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        // Per ADR-0001, swkotor.ini preserves player edits on Full Undo while backups remain surfaced
        let final_ini = fs::read_to_string(&ini_path).unwrap();
        assert!(final_ini.contains("Music Volume=42"));
        let final_status = install.inspect().unwrap();
        assert_eq!(final_status.exe.backup, Some(dir.join("swkotor.exe.suite-backup")));
        assert!(final_status.ini.has_backup());

        // History file captured state transitions without touching %APPDATA%
        let hist_text = fs::read_to_string(&history).unwrap();
        assert!(hist_text.contains("Made-to-fit HUD files"));
        assert!(hist_text.contains("nothing on (original game)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_override_conflict_aborts_before_touching_exe_or_ini() {
        let (dir, history) = make_synthetic_install("conflict");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let stock_ini = fs::read(dir.join("swkotor.ini")).unwrap();

        // Plant a foreign-mod HUD file with no suite marker
        fs::create_dir_all(dir.join("Override")).unwrap();
        fs::write(dir.join("Override/mipc28x6.gui"), b"FOREIGN_MOD").unwrap();

        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());
        let pre = install.inspect().unwrap();
        assert_eq!(
            pre.hud_status,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert_eq!(pre.history_summary(), "nothing on (original game)");

        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let err = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, screen)).unwrap_err();
        assert!(err.contains("another mod"), "unexpected error: {err}");

        // Zero disk mutations across all artifacts
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(!install.inspect().unwrap().exe.has_backup());
        assert_eq!(fs::read(dir.join("swkotor.ini")).unwrap(), stock_ini);
        assert!(!dir.join("swkotor.ini.suite-backup").exists());
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"FOREIGN_MOD");
        assert!(!history.exists());

        // Built-in HUD apply still succeeds during pure ForeignConflict and leaves foreign mod untouched
        let builtin = ScreenSettings { width: 1024, height: 768, refresh: 60, fullscreen: true };
        let ok = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, builtin)).unwrap();
        assert_eq!(ok.patches_changed.len(), PatchId::WIDESCREEN.len());
        assert_eq!(
            ok.hud,
            HudOutcome::RemovedForBuiltin { width: 1024, height: 768, removed_any: false }
        );
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"FOREIGN_MOD");
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_mismatched_conflict_aborts_custom_apply_allows_builtin_and_preserves_foreign_on_full_undo() {
        let (dir, history) = make_synthetic_install("sha256-conflict");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());

        // Start with Widescreen + 1920x1080 Override HUD installed
        let initial_screen = ScreenSettings { width: 1920, height: 1080, refresh: 60, fullscreen: true };
        install
            .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, initial_screen))
            .unwrap();
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::Installed { width: 1920, height: 1080 }
        );

        // Player drops a third-party HUD mod over mipc28x6.gui while marker and tooltip6X4.gui stay
        fs::write(dir.join("Override/mipc28x6.gui"), b"THIRD_PARTY_HUD").unwrap();

        let conflict_status = install.inspect().unwrap();
        assert_eq!(
            conflict_status.hud_status,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: true,
            }
        );
        // Patch History omits HUD entry on ForeignConflict
        assert!(
            !conflict_status.history_summary().contains("Made-to-fit HUD files"),
            "unexpected HUD entry in history_summary: {}",
            conflict_status.history_summary()
        );

        // Snapshot exe, ini, and history before custom-resolution apply attempt
        let exe_before = fs::read(install.exe_path()).unwrap();
        let ini_before = fs::read(dir.join("swkotor.ini")).unwrap();
        let history_before = fs::read(&history).unwrap();

        let custom = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let err = install
            .apply(&ApplyRequest::with_screen(PatchId::ALL, custom))
            .unwrap_err();
        assert!(err.contains("mipc28x6.gui"), "error should name conflicting file: {err}");
        assert!(err.contains("another mod"), "unexpected error: {err}");

        // Zero writes to swkotor.exe, swkotor.ini, history, or Override/ files on pre-flight abort
        assert_eq!(fs::read(install.exe_path()).unwrap(), exe_before);
        assert_eq!(fs::read(dir.join("swkotor.ini")).unwrap(), ini_before);
        assert_eq!(fs::read(&history).unwrap(), history_before);
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"THIRD_PARTY_HUD");
        assert!(dir.join("Override/tooltip6X4.gui").is_file());

        // Built-in HUD apply during mixed ForeignConflict succeeds, removing only verified suite files + marker
        let builtin = ScreenSettings { width: 1280, height: 960, refresh: 60, fullscreen: true };
        let out = install
            .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, builtin))
            .unwrap();
        assert_eq!(
            out.hud,
            HudOutcome::RemovedForBuiltin { width: 1280, height: 960, removed_any: true }
        );
        assert_eq!(out.screen, ScreenOutcome::Saved(builtin));
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"THIRD_PARTY_HUD");
        assert!(!dir.join("Override/tooltip6X4.gui").exists());
        assert!(!dir.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );

        // Now test Full Undo from a mixed ForeignConflict state: restores stock exe & removes verified
        // suite tooltip + marker while preserving the foreign-modified mipc28x6.gui untouched
        fs::remove_file(dir.join("Override/mipc28x6.gui")).unwrap();
        install
            .apply(&ApplyRequest::with_hud_size(PatchId::ALL, 2560, 1440))
            .unwrap();
        fs::write(dir.join("Override/mipc28x6.gui"), b"PLAYER_CUSTOM_HUD").unwrap();

        let undone = install.undo_all().unwrap();
        assert_eq!(undone.patches_restored.len(), PatchId::ALL.len());
        assert!(undone.hud_removed);
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"PLAYER_CUSTOM_HUD");
        assert!(!dir.join("Override/tooltip6X4.gui").exists());
        assert!(!dir.join("Override/kotor-widescreen-files.txt").exists());
        assert!(dir.join("Override").is_dir());
        let final_st = install.inspect().unwrap();
        assert!(final_st.exe.report.all_stock());
        assert_eq!(
            final_st.hud_status,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert_eq!(final_st.history_summary(), "nothing on (original game)");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incomplete_override_hud_logs_history_repairs_on_apply_and_cleans_up_on_full_undo() {
        let (dir, history) = make_synthetic_install("incomplete-hud");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());

        install
            .apply(&ApplyRequest::with_hud_size(PatchId::WIDESCREEN, 1920, 1080))
            .unwrap();
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::Installed { width: 1920, height: 1080 }
        );
        assert!(install.inspect().unwrap().history_summary().contains("Made-to-fit HUD files"));
        assert!(
            !install
                .inspect()
                .unwrap()
                .history_summary()
                .contains("Made-to-fit HUD files (incomplete)")
        );

        // Delete tooltip6X4.gui to produce an Incomplete Override HUD
        fs::remove_file(dir.join("Override/tooltip6X4.gui")).unwrap();
        let incomplete = install.inspect().unwrap();
        assert_eq!(
            incomplete.hud_status,
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );
        assert!(incomplete.hud_status.has_suite_files());
        assert!(incomplete.history_summary().contains("Made-to-fit HUD files (incomplete)"));

        // Recording history (e.g. via an unrelated patch toggle) logs the incomplete HUD marker
        install.apply(&ApplyRequest::patches(PatchId::PAZAAK)).unwrap();
        let hist_text = fs::read_to_string(&history).unwrap();
        assert!(
            hist_text.contains("Made-to-fit HUD files (incomplete)"),
            "history missing incomplete HUD entry:\n{hist_text}"
        );

        // Re-applying repairs the Incomplete Override HUD cleanly
        let repaired = install
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 2560, 1440))
            .unwrap();
        assert_eq!(repaired.hud, HudOutcome::Installed { width: 2560, height: 1440 });
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::Installed { width: 2560, height: 1440 }
        );
        assert!(dir.join("Override/mipc28x6.gui").is_file());
        assert!(dir.join("Override/tooltip6X4.gui").is_file());

        // Make it Incomplete again and verify Full Undo cleans up remaining suite file + marker
        fs::remove_file(dir.join("Override/mipc28x6.gui")).unwrap();
        assert_eq!(
            install.inspect().unwrap().hud_status,
            OverrideHudStatus::Incomplete {
                width: 2560,
                height: 1440,
                missing: vec!["mipc28x6.gui".to_string()],
            }
        );
        let undone = install.undo_all().unwrap();
        assert!(undone.hud_removed);
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(!dir.join("Override/tooltip6X4.gui").exists());
        assert!(!dir.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(install.inspect().unwrap().hud_status, OverrideHudStatus::None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_surfaces_legacy_stock_backup_paths() {
        let (dir, _) = make_synthetic_install("legacy-backup");
        let legacy_stock_backup = dir.join("swkotor.exe.pazaak-backup");
        fs::write(&legacy_stock_backup, b"legacy").unwrap();
        let ini_stock_backup = dir.join("swkotor.ini.widescreen-backup");
        fs::write(&ini_stock_backup, b"ini").unwrap();

        let status = GameInstall::open(&dir).unwrap().inspect().unwrap();
        assert_eq!(status.exe.backup, Some(legacy_stock_backup));
        assert_eq!(status.ini.backup, Some(ini_stock_backup));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_only_hud_routing_reports_skipped_hud_and_restore_cleans_orphaned_hud() {
        let (dir, history) = make_synthetic_install("cli-notice");
        let install = GameInstall::open(&dir).unwrap().with_history(history);

        // Enabling hud-routing without a resolution reports SkippedNoResolution
        let out = install.apply(&ApplyRequest::patches(PatchId::WIDESCREEN)).unwrap();
        assert_eq!(out.patches_changed.len(), PatchId::WIDESCREEN.len());
        assert_eq!(out.hud, HudOutcome::SkippedNoResolution);
        assert_eq!(out.screen, ScreenOutcome::NotRequested);

        // Single-patch hud-routing enable with size installs Override HUD without touching swkotor.ini
        let stock_ini = fs::read(dir.join("swkotor.ini")).unwrap();
        let out2 = install
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert!(out2.patches_changed.is_empty());
        assert_eq!(out2.hud, HudOutcome::Installed { width: 1920, height: 1080 });
        assert_eq!(fs::read(dir.join("swkotor.ini")).unwrap(), stock_ini);

        // Restoring just ResolutionGate leaves Override HUD alone
        let r1 = install.restore(&[PatchId::ResolutionGate]).unwrap();
        assert_eq!(r1.patches_restored, vec![PatchId::ResolutionGate]);
        assert!(!r1.hud_removed);
        assert!(dir.join("Override/mipc28x6.gui").is_file());

        // Restoring HudRouting removes Override HUD
        let r2 = install.restore(&[PatchId::HudRouting]).unwrap();
        assert_eq!(r2.patches_restored, vec![PatchId::HudRouting]);
        assert!(r2.hud_removed);
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        // Even if swkotor.exe is already stock, restoring widescreen still cleans orphaned suite HUD
        let store = OverrideStore::new(install.root());
        let plan = store
            .plan_install(1920, 1080, || HudTemplate::load(install.root())?.generate(1920, 1080))
            .unwrap();
        store.commit_install(&plan).unwrap();
        let r3 = install.restore(PatchId::WIDESCREEN).unwrap();
        assert!(r3.hud_removed);
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_exe_bytes_abort_before_touching_override_or_ini() {
        let (dir, history) = make_synthetic_install("exe-conflict");
        let exe_path = dir.join("swkotor.exe");
        patch::tests::corrupt_patch_site(&exe_path, PatchId::ResolutionGate);
        let bad_exe = fs::read(&exe_path).unwrap();
        let stock_ini = fs::read(dir.join("swkotor.ini")).unwrap();

        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let err = install
            .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, screen))
            .unwrap_err();
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");

        // Zero disk mutations across exe, Override, INI, and history
        assert_eq!(fs::read(&exe_path).unwrap(), bad_exe);
        assert!(!install.inspect().unwrap().exe.has_backup());
        assert!(!dir.join("Override").exists());
        assert_eq!(fs::read(dir.join("swkotor.ini")).unwrap(), stock_ini);
        assert!(!dir.join("swkotor.ini.suite-backup").exists());
        assert!(!history.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_ini_aborts_apply_in_preflight_with_zero_disk_writes_while_inspect_stays_non_fatal() {
        let (dir, history) = make_synthetic_install("unreadable-ini-preflight");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let ini_path = dir.join("swkotor.ini");
        fs::remove_file(&ini_path).unwrap();
        fs::create_dir(&ini_path).unwrap();

        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());

        // Inspect succeeds for swkotor.exe and Override/ while surfacing unreadable swkotor.ini.
        let status = install.inspect().unwrap();
        assert!(status.exe.report.all_stock());
        assert_eq!(status.hud_status, OverrideHudStatus::None);
        assert!(status.ini.settings.is_err());
        assert!(install.inspect_ini().settings.is_err());

        // Apply with screen fails in pre-flight before touching swkotor.exe, Override/, or history.
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let err = install
            .apply(&ApplyRequest::with_screen(PatchId::ALL, screen))
            .unwrap_err();
        assert!(err.contains("swkotor.ini"), "unexpected error: {err}");

        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(!install.inspect().unwrap().exe.has_backup());
        assert!(!dir.join("Override").exists());
        assert!(!dir.join("swkotor.ini.suite-backup").exists());
        assert!(!history.exists());
        assert!(ini_path.is_dir());

        // Typed enable_hud_in_screenshots also fails closed while unreadable, then succeeds once fixed.
        assert!(install.enable_hud_in_screenshots().is_err());
        fs::remove_dir(&ini_path).unwrap();
        fs::write(&ini_path, "[Game Options]\r\nMouse Look=0\r\n").unwrap();
        assert_eq!(install.enable_hud_in_screenshots().unwrap(), IniCommit::Written);
        assert_eq!(install.enable_hud_in_screenshots().unwrap(), IniCommit::Unchanged);
        assert_eq!(install.inspect_ini().settings.unwrap().hud_in_screenshots, Some(true));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_hud_and_builtin_workflows_perform_zero_archive_io() {
        let (dir, history) = make_synthetic_install_without_archives("no-archives");
        assert!(!dir.join("chitin.key").exists());
        assert!(!dir.join("data/gui.bif").exists());

        let install = GameInstall::open(&dir).unwrap().with_history(history);
        assert!(install.inspect().unwrap().exe.report.all_stock());

        // Non-HUD apply (Pazaak + Stability) succeeds without base GUI archives
        let pazaak = install.apply(&ApplyRequest::patches(PatchId::PAZAAK)).unwrap();
        assert_eq!(pazaak.patches_changed.len(), PatchId::PAZAAK.len());
        assert_eq!(pazaak.hud, HudOutcome::Unchanged);

        // Built-in HUD apply succeeds without reading base GUI archives
        let builtin = ScreenSettings { width: 1024, height: 768, refresh: 60, fullscreen: true };
        let ws = install
            .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, builtin))
            .unwrap();
        assert_eq!(ws.patches_changed.len(), PatchId::WIDESCREEN.len());
        assert_eq!(
            ws.hud,
            HudOutcome::RemovedForBuiltin { width: 1024, height: 768, removed_any: false }
        );

        // Restore and Full Undo succeed without archives
        let restored = install.restore(PatchId::WIDESCREEN).unwrap();
        assert_eq!(restored.patches_restored.len(), PatchId::WIDESCREEN.len());
        let undone = install.undo_all().unwrap();
        assert_eq!(undone.patches_restored.len(), PatchId::PAZAAK.len());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hud_template_cache_is_shared_across_clones_and_survives_archive_removal() {
        let (dir, _) = make_synthetic_install("cache-reuse");
        let install = GameInstall::open(&dir).unwrap();
        let cloned = install.clone();

        // Populate cache lazily via preview_hud
        let preview = install.preview_hud(1920, 1080, true).unwrap();
        assert_eq!(preview.canvas, (1920, 1080));
        assert_eq!(preview.kind, hud::PreviewLayoutKind::Generated);

        // Remove archive files completely from disk
        fs::remove_file(dir.join("chitin.key")).unwrap();
        fs::remove_file(dir.join("data/gui.bif")).unwrap();

        // Subsequent previews on both original and cloned handle reuse the cached template
        let preview_wide = install.preview_hud(2560, 1440, true).unwrap();
        assert_eq!(preview_wide.canvas, (2560, 1440));
        let preview_builtin = cloned.preview_hud(1600, 1200, false).unwrap();
        assert_eq!(preview_builtin.canvas, (1600, 1200));
        assert_eq!(preview_builtin.kind, hud::PreviewLayoutKind::Builtin);

        // Custom-resolution apply on cloned handle reuses the exact same cached template
        let out = cloned
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 2560, 1440))
            .unwrap();
        assert_eq!(out.hud, HudOutcome::Installed { width: 2560, height: 1440 });
        assert!(dir.join("Override/mipc28x6.gui").is_file());
        assert!(dir.join("Override/tooltip6X4.gui").is_file());

        let _ = fs::remove_dir_all(&dir);

        // Reverse order: populate cache via custom apply first, then remove archives and preview
        let (dir2, _) = make_synthetic_install("cache-apply-first");
        let install2 = GameInstall::open(&dir2).unwrap();
        let cloned2 = install2.clone();
        let out2 = install2
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert_eq!(out2.hud, HudOutcome::Installed { width: 1920, height: 1080 });

        fs::remove_file(dir2.join("chitin.key")).unwrap();
        fs::remove_file(dir2.join("data/gui.bif")).unwrap();

        let p2 = cloned2.preview_hud(2560, 1440, true).unwrap();
        assert_eq!(p2.canvas, (2560, 1440));
        assert_eq!(p2.kind, hud::PreviewLayoutKind::Generated);

        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn archive_load_errors_stay_cached_until_fresh_open() {
        let (dir, _) = make_synthetic_install_without_archives("error-cache");
        let install = GameInstall::open(&dir).unwrap();
        let cloned = install.clone();

        // Exe inspection still succeeds when archives are absent
        assert!(install.inspect().unwrap().exe.report.all_stock());

        // First preview fails and caches the error
        let first_err = install.preview_hud(1920, 1080, true).unwrap_err();
        assert!(first_err.contains("chitin.key"), "unexpected error: {first_err}");

        // Restore valid archives on disk
        hud::tests::write_synthetic_gui_archives(&dir);

        // Existing handles keep returning the cached error without re-reading disk
        assert_eq!(install.preview_hud(2560, 1440, true).unwrap_err(), first_err);
        assert_eq!(cloned.preview_hud(1920, 1080, false).unwrap_err(), first_err);
        assert_eq!(
            install
                .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
                .unwrap_err(),
            first_err
        );

        // Re-opening GameInstall clears the cache and loads the newly available archives
        let reopened = GameInstall::open(&dir).unwrap();
        let preview = reopened.preview_hud(1920, 1080, true).unwrap();
        assert_eq!(preview.canvas, (1920, 1080));
        let out = reopened
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert_eq!(out.hud, HudOutcome::Installed { width: 1920, height: 1080 });

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_prefs_records_directory_history_skips_ephemeral_and_warns_non_fatally_on_read_error() {
        const CHILD_GAME_ENV: &str = "KOTOR_INSTALL_EPHEMERAL_GAME";

        if let Ok(game_dir) = std::env::var(CHILD_GAME_ENV) {
            let install = GameInstall::open(&game_dir)
                .unwrap()
                .with_prefs(&UserPrefs::ephemeral());
            let applied = install.apply(&ApplyRequest::patches(PatchId::PAZAAK)).unwrap();
            assert_eq!(applied.patches_changed.len(), PatchId::PAZAAK.len());
            assert_eq!(applied.history_warning, None);

            let undone = install.undo_all().unwrap();
            assert_eq!(undone.patches_restored.len(), PatchId::PAZAAK.len());
            assert_eq!(undone.history_warning, None);
            return;
        }

        let (dir, _) = make_synthetic_install_without_archives("with-prefs");
        let prefs_dir = dir.join("prefs");
        let history_path = prefs_dir.join("history.txt");

        // 1. Directory-backed UserPrefs records Patch History on apply and undo_all.
        let prefs = UserPrefs::in_dir(&prefs_dir);
        let install = GameInstall::open(&dir).unwrap().with_prefs(&prefs);
        let applied = install.apply(&ApplyRequest::patches(PatchId::PAZAAK)).unwrap();
        assert_eq!(applied.patches_changed.len(), PatchId::PAZAAK.len());
        assert_eq!(applied.history_warning, None);
        let hist_after_apply = fs::read_to_string(&history_path).unwrap();
        assert!(hist_after_apply.contains(PatchId::PazaakAlternateFirstTurn.meta().name));
        assert!(hist_after_apply.contains(PatchId::PazaakReseedShuffle.meta().name));

        let undone = install.undo_all().unwrap();
        assert_eq!(undone.patches_restored.len(), PatchId::PAZAAK.len());
        assert_eq!(undone.history_warning, None);
        let hist_after_undo = fs::read_to_string(&history_path).unwrap();
        assert!(hist_after_undo.contains("nothing on (original game)"));

        // 2. UserPrefs::ephemeral() skips Patch History writes and never touches APPDATA or CWD.
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let child = std::process::Command::new(exe)
            .args([
                "--exact",
                "install::tests::with_prefs_records_directory_history_skips_ephemeral_and_warns_non_fatally_on_read_error",
            ])
            .env(CHILD_GAME_ENV, &dir)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "ephemeral install child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
        assert_eq!(fs::read_dir(&appdata).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0);

        // 3. Fail-closed history.txt read errors (invalid UTF-8 and directory obstruction)
        // surface a non-fatal history_warning while completing binary patches and leaving
        // the unreadable history.txt untouched.
        let corrupt_bytes = [0xFFu8, 0xFE, b'\t', b'b', b'a', b'd'];
        fs::write(&history_path, corrupt_bytes).unwrap();

        let apply_warn = install
            .apply(&ApplyRequest::patches(vec![PatchId::LargeAddressAware]))
            .unwrap();
        assert_eq!(apply_warn.patches_changed, vec![PatchId::LargeAddressAware]);
        assert!(install.inspect().unwrap().exe.report.state(PatchId::LargeAddressAware).is_applied());
        let warn = apply_warn
            .history_warning
            .expect("invalid UTF-8 history.txt must surface non-fatal history_warning");
        assert!(warn.contains("history.txt"), "unexpected warning: {warn}");
        assert_eq!(fs::read(&history_path).unwrap(), corrupt_bytes);

        let restore_warn = install.restore(&[PatchId::LargeAddressAware]).unwrap();
        assert_eq!(restore_warn.patches_restored, vec![PatchId::LargeAddressAware]);
        assert!(!install.inspect().unwrap().exe.report.state(PatchId::LargeAddressAware).is_applied());
        let warn2 = restore_warn
            .history_warning
            .expect("invalid UTF-8 history.txt must surface non-fatal history_warning on restore");
        assert!(warn2.contains("history.txt"), "unexpected warning: {warn2}");
        assert_eq!(fs::read(&history_path).unwrap(), corrupt_bytes);

        fs::remove_file(&history_path).unwrap();
        fs::create_dir(&history_path).unwrap();
        let dir_apply = install
            .apply(&ApplyRequest::patches(vec![PatchId::LargeAddressAware]))
            .unwrap();
        assert_eq!(dir_apply.patches_changed, vec![PatchId::LargeAddressAware]);
        assert!(dir_apply.history_warning.as_deref().is_some_and(|w| w.contains("history.txt")));
        assert!(history_path.is_dir());

        let dir_undo = install.undo_all().unwrap();
        assert_eq!(dir_undo.patches_restored, vec![PatchId::LargeAddressAware]);
        assert!(dir_undo.history_warning.as_deref().is_some_and(|w| w.contains("history.txt")));
        assert!(history_path.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn obstructed_exe_stock_backup_aborts_apply_in_preflight_with_zero_disk_writes_while_undo_still_works() {
        let (dir, history) = make_synthetic_install("obstructed-exe-backup");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let stock_ini = fs::read(dir.join("swkotor.ini")).unwrap();
        let suite_backup = dir.join("swkotor.exe.suite-backup");
        let legacy_backup = dir.join("swkotor.exe.widescreen-backup");

        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };

        // 1. Directory obstructing swkotor.exe.suite-backup or a legacy slot aborts apply() in
        //    pre-flight before touching swkotor.exe, Override/, swkotor.ini, or Patch History,
        //    while inspect() stays non-fatal.
        for obstructed in [&suite_backup, &legacy_backup] {
            fs::create_dir(obstructed).unwrap();

            let snap = install.inspect().unwrap();
            assert!(snap.exe.report.all_stock());
            assert!(!snap.exe.has_backup());

            let err = install
                .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, screen))
                .unwrap_err();
            assert!(
                err.contains("not a regular file"),
                "unexpected pre-flight error for {}: {err}",
                obstructed.display()
            );
            assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
            assert!(!dir.join("Override").exists());
            assert_eq!(fs::read(dir.join("swkotor.ini")).unwrap(), stock_ini);
            assert!(!dir.join("swkotor.ini.suite-backup").exists());
            assert!(!history.exists());

            fs::remove_dir(obstructed).unwrap();
        }

        // 2. Once unobstructed, apply succeeds; if a directory later replaces the Stock Backup,
        //    selective restore and Full Undo still succeed and record Patch History cleanly.
        install
            .apply(&ApplyRequest::with_screen(PatchId::ALL, screen))
            .unwrap();
        fs::remove_file(&suite_backup).unwrap();
        fs::create_dir(&suite_backup).unwrap();

        let restored = install.restore(PatchId::PAZAAK).unwrap();
        assert_eq!(restored.patches_restored.len(), PatchId::PAZAAK.len());
        assert_eq!(restored.history_warning, None);

        let undone = install.undo_all().unwrap();
        assert_eq!(
            undone.patches_restored.len(),
            PatchId::ALL.len() - PatchId::PAZAAK.len()
        );
        assert!(undone.hud_removed);
        assert_eq!(undone.history_warning, None);
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(suite_backup.is_dir());

        let hist_text = fs::read_to_string(&history).unwrap();
        assert!(hist_text.contains("nothing on (original game)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_writable_probes_only_game_installation_preserves_existing_files_and_handles_missing_or_file_root() {
        let (dir, _) = make_synthetic_install_without_archives("check-writable");
        let existing_tmp = dir.join("kotor-suite-write-test.tmp");
        let existing_note = dir.join("notes.txt");
        fs::write(&existing_tmp, b"player-temp-bytes").unwrap();
        fs::write(&existing_note, b"keep-untouched").unwrap();
        assert!(!dir.join("Override").exists());

        let install = GameInstall::open(&dir).unwrap();
        let entries_before: Vec<PathBuf> = {
            let mut v: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            v.sort();
            v
        };

        // 1. Writable Game Installation succeeds with zero leftovers, no Override/ creation,
        //    and all pre-existing files (including kotor-suite-write-test.tmp) untouched.
        assert_eq!(install.check_writable(), Ok(()));
        assert!(!dir.join("Override").exists(), "check_writable must not create Override/");
        assert_eq!(fs::read(&existing_tmp).unwrap(), b"player-temp-bytes");
        assert_eq!(fs::read(&existing_note).unwrap(), b"keep-untouched");
        let entries_after: Vec<PathBuf> = {
            let mut v: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            v.sort();
            v
        };
        assert_eq!(entries_after, entries_before);

        // 2. Deleted installation root fails with WriteProbeError::Write.
        fs::remove_dir_all(&dir).unwrap();
        let missing_err = install.check_writable().unwrap_err();
        assert!(
            matches!(&missing_err, WriteProbeError::Write(msg) if !msg.is_empty()),
            "expected WriteProbeError::Write for deleted root, got {:?}",
            missing_err
        );
        assert_eq!(missing_err.to_string(), match &missing_err {
            WriteProbeError::Write(msg) => msg.clone(),
            WriteProbeError::Cleanup { .. } => unreachable!(),
        });

        // 3. Non-directory file at installation root fails with WriteProbeError::Write.
        fs::write(&dir, b"not-a-directory").unwrap();
        let file_err = install.check_writable().unwrap_err();
        assert!(
            matches!(&file_err, WriteProbeError::Write(msg) if !msg.is_empty()),
            "expected WriteProbeError::Write for file root, got {:?}",
            file_err
        );
        assert_eq!(fs::read(&dir).unwrap(), b"not-a-directory");

        // 4. Cleanup variant Display aligns with atomic_fs::ProbeWriteError punctuation and
        //    surfaces both the stranded temp file path and reason.
        let cleanup_err = WriteProbeError::Cleanup {
            path: PathBuf::from("C:/KotOR/.kotor-suite-write-test.1.0.tmp"),
            reason: "sharing violation".into(),
        };
        assert_eq!(
            cleanup_err.to_string(),
            "could not delete temporary file C:/KotOR/.kotor-suite-write-test.1.0.tmp: sharing violation"
        );

        let _ = fs::remove_file(&dir);
    }
}
