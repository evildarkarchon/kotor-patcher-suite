//! Deep module owning a KotOR **Game Installation** (`swkotor.exe`, `Override/` HUD,
//! `swkotor.ini`, and optional **Patch History**).
//!
//! All multi-artifact workflows (CLI, GUI, and tests) cross this seam so path resolution,
//! pre-flight validation, `hud-routing` ↔ Override HUD synchronization, Full Undo, and
//! history recording have a single home.

use crate::hud::{self, HudCommit};
use crate::ini::{self, ScreenSettings};
use crate::patch::{self, ExeReport, PatchId};
use crate::prefs::PatchHistory;
use std::path::{Path, PathBuf};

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
    exe: PathBuf,
    ini: PathBuf,
    history: Option<PatchHistory>,
}

/// Unified snapshot of a **Game Installation**'s executable, Override HUD, and INI state.
#[derive(Clone, Debug)]
pub struct InstallStatus {
    pub exe: ExeReport,
    pub hud_installed_for: Option<String>,
    pub screen: Option<ScreenSettings>,
    pub hud_in_screenshots: Option<bool>,
    pub exe_backup: Option<PathBuf>,
    pub ini_backup: Option<PathBuf>,
}

impl InstallStatus {
    /// Human-readable active-patch summary recorded to **Patch History**.
    pub fn history_summary(&self) -> String {
        let mut on: Vec<&str> = Vec::new();
        for &id in PatchId::ALL {
            if self.exe.state(id).is_applied() {
                on.push(id.meta().name);
            }
        }
        if self.hud_installed_for.is_some() {
            on.push("Made-to-fit HUD files");
        }
        if on.is_empty() {
            "nothing on (original game)".to_string()
        } else {
            on.join("; ")
        }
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

/// Structured outcome returned by [`GameInstall::apply`].
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyOutcome {
    pub patches_changed: Vec<PatchId>,
    pub hud: HudOutcome,
    pub screen_saved: Option<ScreenSettings>,
    pub history_warning: Option<String>,
}

/// Structured outcome returned by [`GameInstall::restore`] and [`GameInstall::undo_all`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub patches_restored: Vec<PatchId>,
    pub hud_removed: bool,
    pub history_warning: Option<String>,
}

impl GameInstall {
    /// Opens a KotOR **Game Installation** from either its directory or direct path to `swkotor.exe`.
    ///
    /// **Patch History** recording is disabled by default so tests and `--screenshot` runs never
    /// touch per-user config folders; opt in with [`Self::with_default_history`] or [`Self::with_history`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let raw = path.as_ref();
        if raw.as_os_str().is_empty() {
            return Err("No swkotor.exe found in this folder.".into());
        }
        let (root, exe) = if raw.file_name().is_some_and(|n| n.eq_ignore_ascii_case("swkotor.exe")) {
            let root = raw
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (root, raw.to_path_buf())
        } else {
            (raw.to_path_buf(), raw.join("swkotor.exe"))
        };
        if !exe.is_file() {
            return Err(format!(
                "{} not found; pass a KotOR installation folder or swkotor.exe.",
                exe.display()
            ));
        }
        let ini = root.join("swkotor.ini");
        Ok(Self { root, exe, ini, history: None })
    }

    /// Scans common GOG, Steam, and retail locations for valid **Game Installation**s.
    pub fn detect_known() -> Vec<PathBuf> {
        LIKELY_FOLDERS
            .iter()
            .map(PathBuf::from)
            .filter(|dir| dir.join("swkotor.exe").is_file())
            .collect()
    }

    /// Enables **Patch History** recording to an explicit store or file path (e.g. inside a temp dir for tests).
    pub fn with_history(mut self, history: impl Into<PatchHistory>) -> Self {
        self.history = Some(history.into());
        self
    }

    /// Enables **Patch History** recording to the platform's per-user settings folder.
    pub fn with_default_history(self) -> Self {
        match PatchHistory::default_user() {
            Some(history) => self.with_history(history),
            None => self,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn exe_path(&self) -> &Path {
        &self.exe
    }

    pub fn ini_path(&self) -> &Path {
        &self.ini
    }

    /// Inspects executable patches, Override HUD state, and **Stock Backup** / `swkotor.ini` state.
    pub fn inspect(&self) -> Result<InstallStatus, String> {
        Ok(InstallStatus {
            exe: patch::inspect(&self.exe)?,
            hud_installed_for: hud::installed_for(&self.root),
            screen: ini::read_screen(&self.ini),
            hud_in_screenshots: ini::hud_in_screenshots(&self.ini),
            exe_backup: patch::find_backup(&self.exe),
            ini_backup: ini::find_existing_backup(&self.ini),
        })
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
        let patch_plan = patch::plan_patches(&self.exe, &ids, true)?;
        let includes_hud_routing = ids.contains(&PatchId::HudRouting);
        let target_hud_size = req.screen.as_ref().map(|s| (s.width, s.height)).or(req.hud_size);

        let mut skipped_no_resolution = false;
        let hud_plan = if includes_hud_routing {
            match target_hud_size {
                Some((w, h)) => Some(hud::plan_install(&self.root, w, h)?),
                None => {
                    if hud::installed_for(&self.root).is_none() {
                        skipped_no_resolution = true;
                    }
                    None
                }
            }
        } else {
            None
        };

        // --- Commit phase ---
        let patches_changed = patch::commit_patches(&self.exe, patch_plan)?;
        let hud = match hud_plan {
            Some(plan) => match hud::commit_install(&self.root, &plan)? {
                HudCommit::Installed { width, height } => HudOutcome::Installed { width, height },
                HudCommit::RemovedForBuiltin { width, height, removed_any } => {
                    HudOutcome::RemovedForBuiltin { width, height, removed_any }
                }
            },
            None if skipped_no_resolution => HudOutcome::SkippedNoResolution,
            None => HudOutcome::Unchanged,
        };
        let screen_saved = if let Some(s) = &req.screen {
            ini::save_screen(&self.ini, s)?;
            Some(s.clone())
        } else {
            None
        };

        let history_warning = self.record_after_mutation();
        Ok(ApplyOutcome { patches_changed, hud, screen_saved, history_warning })
    }

    /// Restores the selected binary patches back to stock bytes, removes any suite-owned Override
    /// HUD when `hud-routing` is included, and records **Patch History**.
    ///
    /// Leaves `swkotor.ini` untouched per ADR-0001.
    pub fn restore(&self, ids: &[PatchId]) -> Result<RestoreOutcome, String> {
        let ids = dedup_ids(ids);
        let patch_plan = patch::plan_patches(&self.exe, &ids, false)?;
        let patches_restored = patch::commit_patches(&self.exe, patch_plan)?;
        let hud_removed = if ids.contains(&PatchId::HudRouting) {
            hud::remove_ours(&self.root)?
        } else {
            false
        };
        let history_warning = self.record_after_mutation();
        Ok(RestoreOutcome { patches_restored, hud_removed, history_warning })
    }

    /// **Full Undo**: restores every applied/partial/legacy suite patch back to stock bytes,
    /// removes any suite-owned Override HUD, and records **Patch History**.
    ///
    /// Leaves `swkotor.ini` untouched per ADR-0001.
    pub fn undo_all(&self) -> Result<RestoreOutcome, String> {
        let patches_restored = patch::restore_all(&self.exe)?;
        let hud_removed = hud::remove_ours(&self.root)?;
        let history_warning = self.record_after_mutation();
        Ok(RestoreOutcome { patches_restored, hud_removed, history_warning })
    }

    /// Saves a single key inside `swkotor.ini` (backing up first if needed).
    pub fn save_ini_key(&self, section: &str, key: &str, value: &str) -> Result<String, String> {
        ini::save_key(&self.ini, section, key, value)
    }

    fn record_after_mutation(&self) -> Option<String> {
        if self.history.is_none() {
            return None;
        }
        match self.inspect().and_then(|st| self.record_history(&st)) {
            Ok(()) => None,
            Err(e) => Some(e),
        }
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

    /// Builds a minimal valid GFF V3.2 `GUI ` buffer with root `EXTENT` and optional `CONTROLS`.
    fn minimal_gui_gff(root_rect: [i32; 4], controls: &[(&str, [i32; 4])]) -> Vec<u8> {
        const GFF_INT: u32 = 5;
        const GFF_CEXOSTRING: u32 = 10;
        const GFF_STRUCT: u32 = 14;
        const GFF_LIST: u32 = 15;

        let labels: [&str; 7] = ["EXTENT", "LEFT", "TOP", "WIDTH", "HEIGHT", "CONTROLS", "TAG"];
        let mut structs: Vec<(u32, u32, u32)> = Vec::new();
        let mut fields: Vec<(u32, u32, u32)> = Vec::new();
        let mut field_data: Vec<u8> = Vec::new();
        let mut field_indices: Vec<u32> = Vec::new();
        let mut list_indices: Vec<u32> = Vec::new();

        let push_extent_struct = |rect: [i32; 4],
                                  structs: &mut Vec<(u32, u32, u32)>,
                                  fields: &mut Vec<(u32, u32, u32)>,
                                  field_indices: &mut Vec<u32>|
         -> u32 {
            let si = structs.len() as u32;
            let idx_byte_off = (field_indices.len() * 4) as u32;
            for (i, val) in rect.iter().enumerate() {
                let fi = fields.len() as u32;
                fields.push((GFF_INT, (i + 1) as u32, *val as u32));
                field_indices.push(fi);
            }
            structs.push((0, idx_byte_off, 4));
            si
        };

        // Reserve slot 0 for the root struct.
        structs.push((0xFFFF_FFFF, 0, 0));
        let root_ext_si = push_extent_struct(root_rect, &mut structs, &mut fields, &mut field_indices);

        if controls.is_empty() {
            let fi = fields.len() as u32;
            fields.push((GFF_STRUCT, 0, root_ext_si));
            structs[0] = (0xFFFF_FFFF, fi, 1);
        } else {
            let mut child_sis = Vec::with_capacity(controls.len());
            for &(tag, rect) in controls {
                let child_si = structs.len() as u32;
                structs.push((0, 0, 0));
                let ext_si = push_extent_struct(rect, &mut structs, &mut fields, &mut field_indices);

                let str_off = field_data.len() as u32;
                field_data.extend_from_slice(&(tag.len() as u32).to_le_bytes());
                field_data.extend_from_slice(tag.as_bytes());

                let idx_byte_off = (field_indices.len() * 4) as u32;
                let fi_tag = fields.len() as u32;
                fields.push((GFF_CEXOSTRING, 6, str_off));
                field_indices.push(fi_tag);
                let fi_ext = fields.len() as u32;
                fields.push((GFF_STRUCT, 0, ext_si));
                field_indices.push(fi_ext);
                structs[child_si as usize] = (0, idx_byte_off, 2);
                child_sis.push(child_si);
            }

            let list_off = (list_indices.len() * 4) as u32;
            list_indices.push(child_sis.len() as u32);
            list_indices.extend(child_sis);

            let root_idx_off = (field_indices.len() * 4) as u32;
            let fi_ext = fields.len() as u32;
            fields.push((GFF_STRUCT, 0, root_ext_si));
            field_indices.push(fi_ext);
            let fi_ctrls = fields.len() as u32;
            fields.push((GFF_LIST, 5, list_off));
            field_indices.push(fi_ctrls);
            structs[0] = (0xFFFF_FFFF, root_idx_off, 2);
        }

        let struct_off = 56u32;
        let field_off = struct_off + (structs.len() * 12) as u32;
        let label_off = field_off + (fields.len() * 12) as u32;
        let field_data_off = label_off + (labels.len() * 16) as u32;
        let field_idx_off = field_data_off + field_data.len() as u32;
        let list_idx_off = field_idx_off + (field_indices.len() * 4) as u32;

        let mut out = Vec::new();
        out.extend_from_slice(b"GUI V3.2");
        for v in [
            struct_off,
            structs.len() as u32,
            field_off,
            fields.len() as u32,
            label_off,
            labels.len() as u32,
            field_data_off,
            field_data.len() as u32,
            field_idx_off,
            (field_indices.len() * 4) as u32,
            list_idx_off,
            (list_indices.len() * 4) as u32,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for (ty, data, cnt) in structs {
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&data.to_le_bytes());
            out.extend_from_slice(&cnt.to_le_bytes());
        }
        for (ty, lbl, data) in fields {
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&lbl.to_le_bytes());
            out.extend_from_slice(&data.to_le_bytes());
        }
        for lbl in labels {
            let mut buf = [0u8; 16];
            buf[..lbl.len()].copy_from_slice(lbl.as_bytes());
            out.extend_from_slice(&buf);
        }
        out.extend_from_slice(&field_data);
        for i in field_indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        for i in list_indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        out
    }

    /// Writes minimal valid `chitin.key` and `data/gui.bif` containing `mipc28x6`, `mipc216x12`, and `tooltip6X4`.
    fn write_synthetic_gui_archives(game: &Path) {
        let base = minimal_gui_gff(
            [0, 0, 800, 600],
            &[("LBL_PORTRAIT", [10, 10, 80, 80]), ("BTN_ACTION", [700, 520, 80, 60])],
        );
        let wide = minimal_gui_gff(
            [0, 0, 1600, 1200],
            &[("LBL_PORTRAIT", [10, 10, 80, 80]), ("BTN_ACTION", [1500, 1120, 80, 60])],
        );
        let tooltip = minimal_gui_gff([0, 0, 800, 600], &[]);
        let resources: [(&str, Vec<u8>); 3] = [
            (hud::HUD_BASE, base),
            (hud::HUD_WIDE_REFERENCE, wide),
            (hud::TOOLTIP_BASE, tooltip),
        ];

        // BIFFV1
        let var_off = 20u32;
        let mut data_off = var_off + (resources.len() * 16) as u32;
        let mut bif = Vec::new();
        bif.extend_from_slice(b"BIFFV1  ");
        bif.extend_from_slice(&(resources.len() as u32).to_le_bytes());
        bif.extend_from_slice(&0u32.to_le_bytes());
        bif.extend_from_slice(&var_off.to_le_bytes());
        for (i, (_, blob)) in resources.iter().enumerate() {
            bif.extend_from_slice(&(i as u32).to_le_bytes());
            bif.extend_from_slice(&data_off.to_le_bytes());
            bif.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            bif.extend_from_slice(&2047u32.to_le_bytes());
            data_off += blob.len() as u32;
        }
        for (_, blob) in &resources {
            bif.extend_from_slice(blob);
        }
        fs::create_dir_all(game.join("data")).unwrap();
        fs::write(game.join("data/gui.bif"), &bif).unwrap();

        // KEY V1
        let bif_name = b"data\\gui.bif\0";
        let file_off = 24u32;
        let name_off = file_off + 12;
        let key_off = name_off + bif_name.len() as u32;
        let mut key = Vec::new();
        key.extend_from_slice(b"KEY V1  ");
        key.extend_from_slice(&1u32.to_le_bytes()); // bif_count
        key.extend_from_slice(&(resources.len() as u32).to_le_bytes()); // key_count
        key.extend_from_slice(&file_off.to_le_bytes());
        key.extend_from_slice(&key_off.to_le_bytes());
        // File entry
        key.extend_from_slice(&(bif.len() as u32).to_le_bytes());
        key.extend_from_slice(&name_off.to_le_bytes());
        key.extend_from_slice(&(bif_name.len() as u16).to_le_bytes());
        key.extend_from_slice(&1u16.to_le_bytes());
        key.extend_from_slice(bif_name);
        // Key entries
        for (i, (resref, _)) in resources.iter().enumerate() {
            let mut raw = [0u8; 16];
            raw[..resref.len()].copy_from_slice(resref.as_bytes());
            key.extend_from_slice(&raw);
            key.extend_from_slice(&2047u16.to_le_bytes());
            key.extend_from_slice(&(i as u32).to_le_bytes());
        }
        fs::write(game.join("chitin.key"), &key).unwrap();
    }

    fn make_synthetic_install(label: &str) -> (PathBuf, PathBuf) {
        let dir = temp_dir(label);
        patch::tests::fake_stock_exe(&dir);
        write_synthetic_gui_archives(&dir);
        fs::write(
            dir.join("swkotor.ini"),
            "[Sound Options]\r\nMusic Volume=77\r\n\r\n[Graphics Options]\r\nWidth=800\r\nHeight=600\r\nFullScreen=1\r\n",
        )
        .unwrap();
        let history = dir.join("test-history.txt");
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
        assert_eq!(from_dir.ini_path(), dir.join("swkotor.ini"));
        assert!(GameInstall::open(dir.join("missing")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_suite_apply_native_cleanup_and_full_undo_preserve_ini() {
        let (dir, history) = make_synthetic_install("full-flow");
        let stock_exe = fs::read(dir.join("swkotor.exe")).unwrap();
        let install = GameInstall::open(&dir).unwrap().with_history(history.clone());

        let initial = install.inspect().unwrap();
        assert!(initial.exe.all_stock());
        assert!(initial.hud_installed_for.is_none());
        assert!(initial.exe_backup.is_none());
        assert!(initial.ini_backup.is_none());

        // Apply all patches + 2560x1440 HUD + INI
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let req = ApplyRequest::with_screen(PatchId::ALL, screen.clone());
        let out = install.apply(&req).unwrap();
        assert_eq!(out.patches_changed.len(), PatchId::ALL.len());
        assert_eq!(out.hud, HudOutcome::Installed { width: 2560, height: 1440 });
        assert_eq!(out.screen_saved, Some(screen));
        assert!(out.history_warning.is_none());

        let mid = install.inspect().unwrap();
        assert_eq!(mid.exe.total_applied(), PatchId::ALL.len());
        assert!(mid.exe.checksum_valid);
        assert_eq!(mid.hud_installed_for.as_deref(), Some("2560x1440"));
        assert_eq!(mid.exe_backup, Some(dir.join("swkotor.exe.suite-backup")));
        assert!(mid.ini_backup.is_some());
        assert!(dir.join("Override/mipc28x6.gui").is_file());
        assert!(dir.join("Override/tooltip6X4.gui").is_file());

        // Simulate player changing audio volume during gameplay after patching
        let ini_after = ini::set(&fs::read_to_string(install.ini_path()).unwrap(), "Sound Options", "Music Volume", "42");
        fs::write(install.ini_path(), &ini_after).unwrap();

        // Switching to built-in 1024x768 removes generated Override HUD cleanly
        let native = ScreenSettings { width: 1024, height: 768, refresh: 60, fullscreen: true };
        let out_native = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, native)).unwrap();
        assert!(out_native.patches_changed.is_empty());
        assert_eq!(
            out_native.hud,
            HudOutcome::RemovedForBuiltin { width: 1024, height: 768, removed_any: true }
        );
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        // Re-install custom HUD, then run Full Undo
        install
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert_eq!(install.inspect().unwrap().hud_installed_for.as_deref(), Some("1920x1080"));

        let undone = install.undo_all().unwrap();
        assert_eq!(undone.patches_restored.len(), PatchId::ALL.len());
        assert!(undone.hud_removed);
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(!dir.join("Override/mipc28x6.gui").exists());

        // Per ADR-0001, swkotor.ini preserves player edits on Full Undo while backups remain surfaced
        let final_ini = fs::read_to_string(install.ini_path()).unwrap();
        assert_eq!(ini::get(&final_ini, "Sound Options", "Music Volume").as_deref(), Some("42"));
        let final_status = install.inspect().unwrap();
        assert_eq!(final_status.exe_backup, Some(dir.join("swkotor.exe.suite-backup")));
        assert!(final_status.ini_backup.is_some());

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
        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let err = install.apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, screen)).unwrap_err();
        assert!(err.contains("another mod"), "unexpected error: {err}");

        // Zero disk mutations across all artifacts
        assert_eq!(fs::read(install.exe_path()).unwrap(), stock_exe);
        assert!(install.inspect().unwrap().exe_backup.is_none());
        assert_eq!(fs::read(install.ini_path()).unwrap(), stock_ini);
        assert!(!ini::backup_path(install.ini_path()).exists());
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), b"FOREIGN_MOD");
        assert!(!history.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_surfaces_legacy_stock_backup_paths() {
        let (dir, _) = make_synthetic_install("legacy-backup");
        let legacy_stock_backup = dir.join("swkotor.exe.pazaak-backup");
        fs::write(&legacy_stock_backup, b"legacy").unwrap();
        let ini_stock_backup = ini::backup_path(&dir.join("swkotor.ini"));
        fs::write(&ini_stock_backup, b"ini").unwrap();

        let status = GameInstall::open(&dir).unwrap().inspect().unwrap();
        assert_eq!(status.exe_backup, Some(legacy_stock_backup));
        assert_eq!(status.ini_backup, Some(ini_stock_backup));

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
        assert!(out.screen_saved.is_none());

        // Single-patch hud-routing enable with size installs Override HUD without touching swkotor.ini
        let stock_ini = fs::read(install.ini_path()).unwrap();
        let out2 = install
            .apply(&ApplyRequest::with_hud_size(vec![PatchId::HudRouting], 1920, 1080))
            .unwrap();
        assert!(out2.patches_changed.is_empty());
        assert_eq!(out2.hud, HudOutcome::Installed { width: 1920, height: 1080 });
        assert_eq!(fs::read(install.ini_path()).unwrap(), stock_ini);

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
        let plan = hud::plan_install(install.root(), 1920, 1080).unwrap();
        hud::commit_install(install.root(), &plan).unwrap();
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
        assert!(install.inspect().unwrap().exe_backup.is_none());
        assert!(patch::find_backup(&exe_path).is_none());
        assert!(!dir.join("Override").exists());
        assert_eq!(fs::read(install.ini_path()).unwrap(), stock_ini);
        assert!(!ini::backup_path(install.ini_path()).exists());
        assert!(!history.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
