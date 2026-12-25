//! Scoped disk persistence for a **Game Installation**'s `swkotor.exe` and its one-time
//! **Stock Backup**, providing single-read inspection, fail-closed pre-flight planning, atomic
//! backup and executable writes via [`crate::atomic_fs`], and lightweight post-commit state.

use super::{lookup_patch_state, ExeImage, ExeReport, PatchId, PatchState};
use crate::atomic_fs::{self, AtomicWriteError};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const EXE_FILE_NAME: &str = "swkotor.exe";
const BACKUP_FILE_NAME: &str = "swkotor.exe.suite-backup";
const BACKUP_CANDIDATES: [&str; 3] = [
    BACKUP_FILE_NAME,
    "swkotor.exe.widescreen-backup",
    "swkotor.exe.pazaak-backup",
];

/// Single-read inspection snapshot of `swkotor.exe` and any existing regular **Stock Backup**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExeSnapshot {
    pub report: ExeReport,
    /// Existing regular **Stock Backup** (`swkotor.exe.suite-backup`,
    /// `swkotor.exe.widescreen-backup`, or `swkotor.exe.pazaak-backup`), verified via
    /// `symlink_metadata` so directories and symlinks never masquerade as protected backups.
    pub backup: Option<PathBuf>,
}

impl ExeSnapshot {
    /// Returns `true` when a regular **Stock Backup** of `swkotor.exe` exists on disk.
    pub fn has_backup(&self) -> bool {
        self.backup.is_some()
    }

    /// Returns the filename of the existing **Stock Backup**, if any.
    pub fn backup_file_name(&self) -> Option<&str> {
        self.backup
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
    }
}

/// Closed set of typed binary-patch mutations supported on `swkotor.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExeEdit<'a> {
    /// Applies the selected **Patch**es (upgrading any **Legacy Patch**es in the batch).
    Apply(&'a [PatchId]),
    /// Restores the selected **Patch**es back to stock bytes.
    Restore(&'a [PatchId]),
    /// **Full Undo**: restores every `Applied`, `Legacy`, and `Partial` **Patch** back to stock
    /// bytes while leaving stock and unrelated conflicting sites untouched.
    RestoreAll,
}

/// Lightweight post-commit state returned by [`ExePlan::commit`], capturing post-commit **Patch**
/// states in memory so callers (such as **Patch History**) never re-read `swkotor.exe`.
#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExeCommit {
    pub changed: Vec<PatchId>,
    states: [(PatchId, PatchState); PatchId::ALL.len()],
}

impl ExeCommit {
    /// Returns the post-commit byte-level state of `id` without re-reading disk.
    pub fn state(&self, id: PatchId) -> PatchState {
        lookup_patch_state(&self.states, id)
    }
}

/// Pre-validated, path-bound, one-shot `swkotor.exe` edit transaction returned by [`GameExe::plan`].
#[must_use = "call ExePlan::commit() to apply the planned swkotor.exe edit"]
#[derive(Debug)]
pub struct ExePlan {
    states: [(PatchId, PatchState); PatchId::ALL.len()],
    action: PlanAction,
}

#[derive(Debug)]
enum PlanAction {
    Unchanged,
    Write {
        exe_path: PathBuf,
        backup_bytes: Option<Vec<u8>>,
        patched_bytes: Vec<u8>,
        changed: Vec<PatchId>,
    },
}

impl ExePlan {
    /// Executes the planned `swkotor.exe` edit atomically, consuming `self`.
    ///
    /// On a no-op, performs zero disk writes and returns the in-memory post-commit state.
    /// Otherwise, re-verifies **Stock Backup** slots fail-closed when a backup is needed,
    /// atomically creates `swkotor.exe.suite-backup` from the captured stock bytes before
    /// atomically replacing `swkotor.exe`, and drops the executable buffers before returning.
    pub fn commit(self) -> Result<ExeCommit, String> {
        let Self { states, action } = self;
        match action {
            PlanAction::Unchanged => Ok(ExeCommit { changed: Vec::new(), states }),
            PlanAction::Write {
                exe_path,
                backup_bytes,
                patched_bytes,
                changed,
            } => {
                if let Some(orig) = backup_bytes
                    && existing_backup_for_write(&exe_path)?.is_none()
                {
                    let backup_dst = exe_path.with_file_name(BACKUP_FILE_NAME);
                    atomic_fs::write_atomic(&backup_dst, &orig).map_err(|err| {
                        format!(
                            "Couldn't create Stock Backup {}: {}",
                            backup_dst.display(),
                            err.io_error()
                        )
                    })?;
                }
                write_exe_atomic(&exe_path, &patched_bytes)?;
                Ok(ExeCommit { changed, states })
            }
        }
    }
}

/// Scoped handle to `<install_dir>/swkotor.exe` and its one-time **Stock Backup**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameExe {
    exe: PathBuf,
}

impl GameExe {
    /// Binds to `<install_dir>/swkotor.exe` with zero I/O.
    pub fn new(install_dir: impl AsRef<Path>) -> Self {
        Self { exe: install_dir.as_ref().join(EXE_FILE_NAME) }
    }

    /// Returns the bound path to `swkotor.exe`.
    pub fn path(&self) -> &Path {
        &self.exe
    }

    /// Inspects `swkotor.exe` in a single read with zero buffer cloning and checks for an
    /// existing regular **Stock Backup** non-fatally via `symlink_metadata`.
    pub fn inspect(&self) -> Result<ExeSnapshot, String> {
        let bytes = fs::read(&self.exe)
            .map_err(|e| format!("Couldn't read {}: {e}", self.exe.display()))?;
        let report = ExeImage::from_bytes(bytes)?.inspect();
        let backup = find_existing_backup_for(&self.exe);
        Ok(ExeSnapshot { report, backup })
    }

    /// Pre-flight phase: reads `swkotor.exe` once, validates and computes the requested edit
    /// in memory without writing to disk, and fails closed on obstructed **Stock Backup**
    /// slots whenever a **Stock Backup** would be created (non-empty `Apply` from all-stock).
    pub fn plan(&self, edit: ExeEdit<'_>) -> Result<ExePlan, String> {
        let bytes = fs::read(&self.exe)
            .map_err(|e| format!("Couldn't read {}: {e}", self.exe.display()))?;
        let mut image = ExeImage::from_bytes(bytes)?;

        let backup_bytes = match edit {
            ExeEdit::Apply(ids)
                if !ids.is_empty()
                    && PatchId::ALL.iter().all(|&id| image.state(id) == PatchState::Stock) =>
            {
                if existing_backup_for_write(&self.exe)?.is_none() {
                    Some(image.as_bytes().to_vec())
                } else {
                    None
                }
            }
            _ => None,
        };

        let changed = match edit {
            ExeEdit::Apply(ids) => image.apply(ids)?,
            ExeEdit::Restore(ids) => image.restore(ids)?,
            ExeEdit::RestoreAll => image.restore_all()?,
        };
        let states = collect_states(&image);

        if changed.is_empty() {
            return Ok(ExePlan { states, action: PlanAction::Unchanged });
        }

        Ok(ExePlan {
            states,
            action: PlanAction::Write {
                exe_path: self.exe.clone(),
                backup_bytes,
                patched_bytes: image.into_bytes(),
                changed,
            },
        })
    }
}

fn collect_states(image: &ExeImage) -> [(PatchId, PatchState); PatchId::ALL.len()] {
    std::array::from_fn(|i| {
        let id = PatchId::ALL[i];
        (id, image.state(id))
    })
}

/// Non-fatal **Stock Backup** lookup used by [`GameExe::inspect`].
///
/// Uses `symlink_metadata` so directories and symlinks never masquerade as a valid
/// **Stock Backup**, while keeping inspection non-fatal so players can always inspect
/// `swkotor.exe` or run **Full Undo**.
fn find_existing_backup_for(exe_path: &Path) -> Option<PathBuf> {
    for name in BACKUP_CANDIDATES {
        let p = exe_path.with_file_name(name);
        if fs::symlink_metadata(&p).is_ok_and(|meta| meta.is_file()) {
            return Some(p);
        }
    }
    None
}

/// Fail-closed **Stock Backup** lookup used by [`GameExe::plan`] and [`ExePlan::commit`].
///
/// Checks suite and legacy backup slots in precedence order, returning `Ok(Some(path))` on the
/// first regular file, treating only `ErrorKind::NotFound` as absent, and failing closed on
/// directories, symlinks, or metadata I/O errors.
fn existing_backup_for_write(exe_path: &Path) -> Result<Option<PathBuf>, String> {
    for name in BACKUP_CANDIDATES {
        let p = exe_path.with_file_name(name);
        match fs::symlink_metadata(&p) {
            Ok(meta) if meta.is_file() => return Ok(Some(p)),
            Ok(_) => {
                return Err(format!(
                    "Couldn't create Stock Backup for {EXE_FILE_NAME}: {} exists and is not a regular file.",
                    p.display()
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "Couldn't inspect {EXE_FILE_NAME} Stock Backup {}: {e}",
                    p.display()
                ));
            }
        }
    }
    Ok(None)
}

fn write_exe_atomic(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_fs::write_atomic(exe, bytes).map_err(|err| match err {
        AtomicWriteError::Stage(e) => {
            format!("Couldn't write temporary file for {}: {e}", exe.display())
        }
        AtomicWriteError::Commit(e) => format!(
            "Couldn't update {} (is the game still running, or is the folder read-only?): {e}",
            exe.display()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::tests::{
        corrupt_patch_site, fake_stock_exe, plant_legacy_python_reseed, synthetic_stock_pe,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kotor-game-exe-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_files_in(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "tmp"))
            .collect()
    }

    fn try_create_file_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            match std::os::windows::fs::symlink_file(target, link) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::PermissionDenied => false,
                Err(e) if e.raw_os_error() == Some(1314) => false,
                Err(e) => panic!("unexpected symlink_file error: {e}"),
            }
        }
    }

    #[test]
    fn inspect_fails_fast_on_non_pe_and_truncated_files() {
        let dir = temp_dir("inspect-invalid");
        let exe_path = dir.join(EXE_FILE_NAME);
        let game_exe = GameExe::new(&dir);
        assert_eq!(game_exe.path(), exe_path.as_path());

        fs::write(&exe_path, b"not a valid pe executable").unwrap();
        let err = game_exe.inspect().unwrap_err();
        assert!(err.contains("Not a PE executable"), "unexpected error: {err}");

        fs::write(&exe_path, &synthetic_stock_pe()[..0xB0]).unwrap();
        let err = game_exe.inspect().unwrap_err();
        assert!(err.contains("truncated"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_recognizes_suite_and_legacy_stock_backups_in_precedence_order_and_ignores_non_regular() {
        let dir = temp_dir("inspect-backup");
        fake_stock_exe(&dir);
        let game_exe = GameExe::new(&dir);

        let snap0 = game_exe.inspect().unwrap();
        assert!(snap0.report.all_stock());
        assert!(!snap0.has_backup());
        assert_eq!(snap0.backup, None);
        assert_eq!(snap0.backup_file_name(), None);

        // Directory at primary backup slot is ignored on non-fatal inspect (never reported as protected).
        let suite = dir.join(BACKUP_FILE_NAME);
        fs::create_dir(&suite).unwrap();
        let snap_dir = game_exe.inspect().unwrap();
        assert!(!snap_dir.has_backup());
        assert_eq!(snap_dir.backup, None);
        fs::remove_dir(&suite).unwrap();

        // Symlink to a regular file at primary backup slot is also ignored on inspect when symlinks are permitted.
        let decoys = dir.join("decoy-backup.bin");
        fs::write(&decoys, b"decoy").unwrap();
        if try_create_file_symlink(&decoys, &suite) {
            let snap_sym = game_exe.inspect().unwrap();
            assert!(!snap_sym.has_backup());
            assert_eq!(snap_sym.backup, None);
            fs::remove_file(&suite).unwrap();
        }
        fs::remove_file(&decoys).unwrap();

        // Regular files resolve in strict precedence order: suite > widescreen > pazaak.
        let pz = dir.join("swkotor.exe.pazaak-backup");
        fs::write(&pz, b"pz").unwrap();
        let snap_pz = game_exe.inspect().unwrap();
        assert_eq!(snap_pz.backup, Some(pz));
        assert_eq!(snap_pz.backup_file_name(), Some("swkotor.exe.pazaak-backup"));

        let ws = dir.join("swkotor.exe.widescreen-backup");
        fs::write(&ws, b"ws").unwrap();
        let snap_ws = game_exe.inspect().unwrap();
        assert_eq!(snap_ws.backup, Some(ws));
        assert_eq!(snap_ws.backup_file_name(), Some("swkotor.exe.widescreen-backup"));

        fs::write(&suite, b"suite").unwrap();
        let snap_suite = game_exe.inspect().unwrap();
        assert!(snap_suite.has_backup());
        assert_eq!(snap_suite.backup, Some(suite));
        assert_eq!(snap_suite.backup_file_name(), Some(BACKUP_FILE_NAME));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_and_commit_replace_atomically_create_stock_backup_once_and_return_post_commit_state() {
        let dir = temp_dir("commit-backup");
        let exe_path = fake_stock_exe(&dir);
        let stock = fs::read(&exe_path).unwrap();
        let game_exe = GameExe::new(&dir);

        // Empty diff on stock (with stale checksum) skips backup creation and disk writes while
        // returning accurate post-commit in-memory state.
        let mut stale = stock.clone();
        for b in &mut stale[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        fs::write(&exe_path, &stale).unwrap();
        let noop_commit = game_exe
            .plan(ExeEdit::Restore(&[PatchId::ResolutionGate]))
            .unwrap()
            .commit()
            .unwrap();
        assert!(noop_commit.changed.is_empty());
        assert_eq!(noop_commit.state(PatchId::ResolutionGate), PatchState::Stock);
        let noop_snap = game_exe.inspect().unwrap();
        assert!(!noop_snap.has_backup());
        assert!(!noop_snap.report.checksum_valid);
        assert_eq!(fs::read(&exe_path).unwrap(), stale);

        // Error path 1: corrupted patch site aborts plan() with zero disk writes, no .tmp, and no Stock Backup.
        fs::write(&exe_path, &stock).unwrap();
        corrupt_patch_site(&exe_path, PatchId::HudRouting);
        let corrupted = fs::read(&exe_path).unwrap();
        let err = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate, PatchId::HudRouting]))
            .unwrap_err();
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");
        assert_eq!(fs::read(&exe_path).unwrap(), corrupted);
        assert!(!game_exe.inspect().unwrap().has_backup());
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![EXE_FILE_NAME]);

        // Error path 2: single-patch ReleaseHeldKeys against Legacy Patch reseed-shuffle leaves disk untouched.
        let mut legacy_reseed = stock.clone();
        plant_legacy_python_reseed(&mut legacy_reseed);
        fs::write(&exe_path, &legacy_reseed).unwrap();
        let err = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ReleaseHeldKeys]))
            .unwrap_err();
        assert!(err.contains("reseed-shuffle"), "missing reseed-shuffle hint: {err}");
        assert!(err.contains("0x73cf00"), "missing 0x73cf00 hint: {err}");
        assert_eq!(fs::read(&exe_path).unwrap(), legacy_reseed);
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![EXE_FILE_NAME]);

        // First actual diff from stock creates swkotor.exe.suite-backup atomically with zero .tmp leftovers.
        fs::write(&exe_path, &stock).unwrap();
        let commit = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap()
            .commit()
            .unwrap();
        let bpath = dir.join(BACKUP_FILE_NAME);
        assert_eq!(commit.changed, vec![PatchId::ResolutionGate]);
        assert_eq!(commit.state(PatchId::ResolutionGate), PatchState::Applied);
        assert_eq!(commit.state(PatchId::TooltipRouting), PatchState::Stock);
        assert_eq!(fs::read(&bpath).unwrap(), stock);
        let snap = game_exe.inspect().unwrap();
        assert!(snap.report.checksum_valid);
        assert_eq!(snap.backup, Some(bpath.clone()));
        assert_eq!(snap.report.state(PatchId::ResolutionGate), PatchState::Applied);
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "expected only exe and suite-backup, got {entries:?}");

        // Already-patched exe without a backup does NOT create a misleading Stock Backup on later edits.
        fs::remove_file(&bpath).unwrap();
        let commit2 = game_exe
            .plan(ExeEdit::Apply(&[PatchId::TooltipRouting]))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(commit2.changed, vec![PatchId::TooltipRouting]);
        assert_eq!(commit2.state(PatchId::ResolutionGate), PatchState::Applied);
        assert_eq!(commit2.state(PatchId::TooltipRouting), PatchState::Applied);
        assert!(!game_exe.inspect().unwrap().has_backup());

        // Existing legacy backup prevents creating a redundant .suite-backup from stock.
        fs::write(&exe_path, &stock).unwrap();
        let legacy_backup = dir.join("swkotor.exe.widescreen-backup");
        fs::write(&legacy_backup, &stock).unwrap();
        let commit3 = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(commit3.changed, vec![PatchId::ResolutionGate]);
        assert!(!bpath.exists());
        assert_eq!(game_exe.inspect().unwrap().backup, Some(legacy_backup));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_all_plans_commits_atomically_and_is_no_op_when_already_stock() {
        let dir = temp_dir("restore-all");
        let exe_path = fake_stock_exe(&dir);
        let stock = fs::read(&exe_path).unwrap();
        let game_exe = GameExe::new(&dir);

        let applied = game_exe
            .plan(ExeEdit::Apply(PatchId::ALL))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(applied.changed.len(), PatchId::ALL.len());
        assert_ne!(fs::read(&exe_path).unwrap(), stock);

        let restored = game_exe.plan(ExeEdit::RestoreAll).unwrap().commit().unwrap();
        assert_eq!(restored.changed.len(), PatchId::ALL.len());
        for &id in PatchId::ALL {
            assert_eq!(restored.state(id), PatchState::Stock);
        }
        assert!(game_exe.inspect().unwrap().report.checksum_valid);
        assert_eq!(fs::read(&exe_path).unwrap(), stock);
        assert!(tmp_files_in(&dir).is_empty());

        // No-op RestoreAll on stock with stale checksum leaves bytes untouched.
        let mut stale = stock;
        for b in &mut stale[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        fs::write(&exe_path, &stale).unwrap();
        let noop = game_exe.plan(ExeEdit::RestoreAll).unwrap().commit().unwrap();
        assert!(noop.changed.is_empty());
        assert!(!game_exe.inspect().unwrap().report.checksum_valid);
        assert_eq!(fs::read(&exe_path).unwrap(), stale);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn obstructed_stock_backup_paths_fail_closed_only_when_creating_backup_and_allow_restore_undo_and_noop() {
        let dir = temp_dir("obstructed-backup");
        let exe_path = fake_stock_exe(&dir);
        let stock = fs::read(&exe_path).unwrap();
        let game_exe = GameExe::new(&dir);

        // 1. Directory occupying each Stock Backup candidate fails closed in plan() with zero disk writes.
        for candidate in BACKUP_CANDIDATES {
            let obstructed = dir.join(candidate);
            fs::create_dir(&obstructed).unwrap();

            let err = game_exe
                .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
                .unwrap_err();
            assert!(err.contains(candidate), "error should name {candidate}: {err}");
            assert!(err.contains("not a regular file"), "unexpected error: {err}");
            assert_eq!(fs::read(&exe_path).unwrap(), stock);
            assert!(tmp_files_in(&dir).is_empty());

            // Non-empty Apply is blocked, but empty Apply(&[]) no-op and RestoreAll still succeed.
            let noop = game_exe.plan(ExeEdit::Apply(&[])).unwrap().commit().unwrap();
            assert!(noop.changed.is_empty());
            let undo_noop = game_exe.plan(ExeEdit::RestoreAll).unwrap().commit().unwrap();
            assert!(undo_noop.changed.is_empty());

            // Non-fatal inspect() still works and does not report the obstructing directory as a backup.
            let snap = game_exe.inspect().unwrap();
            assert!(snap.report.all_stock());
            assert_eq!(snap.backup, None);

            fs::remove_dir(&obstructed).unwrap();
        }

        // 2. Symlink occupying any Stock Backup slot (suite or legacy) fails closed in plan()
        //    and is ignored by non-fatal inspect() when symlinks are permitted.
        let decoy = dir.join("symlink-target.bin");
        fs::write(&decoy, b"not-a-real-backup").unwrap();
        for candidate in BACKUP_CANDIDATES {
            let link_path = dir.join(candidate);
            if try_create_file_symlink(&decoy, &link_path) {
                let snap = game_exe.inspect().unwrap();
                assert!(!snap.has_backup());
                assert_eq!(snap.backup, None);

                let err = game_exe
                    .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
                    .unwrap_err();
                assert!(err.contains(candidate), "unexpected symlink error for {candidate}: {err}");
                assert!(err.contains("not a regular file"), "unexpected symlink error: {err}");
                assert_eq!(fs::read(&exe_path).unwrap(), stock);
                assert!(tmp_files_in(&dir).is_empty());
                fs::remove_file(&link_path).unwrap();
            }
        }
        fs::remove_file(&decoy).unwrap();

        // 3. Valid regular .suite-backup short-circuits even when an older legacy slot is obstructed.
        let suite = dir.join(BACKUP_FILE_NAME);
        let legacy_dir = dir.join("swkotor.exe.widescreen-backup");
        fs::write(&suite, &stock).unwrap();
        fs::create_dir(&legacy_dir).unwrap();
        let short_circuit = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(short_circuit.changed, vec![PatchId::ResolutionGate]);
        assert!(legacy_dir.is_dir());

        // 4. Obstructed .suite-backup does NOT block Restore, RestoreAll (Full Undo), or edits on an
        //    already-patched swkotor.exe (none of which create a Stock Backup).
        fs::remove_dir(&legacy_dir).unwrap();
        fs::remove_file(&suite).unwrap();
        fs::create_dir(&suite).unwrap();

        let patched_apply = game_exe
            .plan(ExeEdit::Apply(&[PatchId::TooltipRouting]))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(patched_apply.changed, vec![PatchId::TooltipRouting]);

        let selective_restore = game_exe
            .plan(ExeEdit::Restore(&[PatchId::TooltipRouting]))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(selective_restore.changed, vec![PatchId::TooltipRouting]);
        assert_eq!(selective_restore.state(PatchId::TooltipRouting), PatchState::Stock);

        let full_undo = game_exe.plan(ExeEdit::RestoreAll).unwrap().commit().unwrap();
        assert_eq!(full_undo.changed, vec![PatchId::ResolutionGate]);
        assert_eq!(fs::read(&exe_path).unwrap(), stock);
        assert!(suite.is_dir());
        fs::remove_dir(&suite).unwrap();

        // 5. TOCTOU obstruction between plan() and commit() fails closed in commit() before touching exe.
        let plan = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap();
        fs::create_dir(&suite).unwrap();
        let toctou_err = plan.commit().unwrap_err();
        assert!(toctou_err.contains(BACKUP_FILE_NAME), "unexpected TOCTOU error: {toctou_err}");
        assert_eq!(fs::read(&exe_path).unwrap(), stock);
        assert!(tmp_files_in(&dir).is_empty());
        fs::remove_dir(&suite).unwrap();

        // 6. Regular backup appearing between plan() and commit() is preserved without overwriting.
        let plan2 = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap();
        fs::write(&suite, b"PREEXISTING_BACKUP").unwrap();
        let commit2 = plan2.commit().unwrap();
        assert_eq!(commit2.changed, vec![PatchId::ResolutionGate]);
        assert_eq!(fs::read(&suite).unwrap(), b"PREEXISTING_BACKUP");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_preserves_stage_vs_commit_error_copy_and_retains_valid_backup_on_exe_rename_failure() {
        let dir = temp_dir("error-copy");
        let exe_path = fake_stock_exe(&dir);
        let stock = fs::read(&exe_path).unwrap();
        let game_exe = GameExe::new(&dir);
        let bpath = dir.join(BACKUP_FILE_NAME);

        // 1. If Stock Backup creation succeeds and swkotor.exe rename fails (obstructed target),
        //    keep the valid Stock Backup on disk, clean up .tmp, and surface the commit hint.
        let plan_obstructed = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap();
        fs::remove_file(&exe_path).unwrap();
        fs::create_dir(&exe_path).unwrap();
        let commit_err = plan_obstructed.commit().unwrap_err();
        assert!(
            commit_err.contains("Couldn't update")
                && commit_err.contains("is the game still running, or is the folder read-only?"),
            "unexpected commit error: {commit_err}"
        );
        assert_eq!(
            fs::read(&bpath).unwrap(),
            stock,
            "newly written Stock Backup must be preserved with exact stock bytes on exe rename failure"
        );
        assert!(tmp_files_in(&dir).is_empty());

        // 2. Stage error (missing parent directory) preserves temporary-file copy without recreating dir.
        fs::remove_dir(&exe_path).unwrap();
        fake_stock_exe(&dir);
        let plan_missing_dir = game_exe
            .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let stage_err = plan_missing_dir.commit().unwrap_err();
        assert!(
            stage_err.contains("Couldn't write temporary file for"),
            "unexpected stage error: {stage_err}"
        );
        assert!(!dir.exists(), "failed commit must not recreate a deleted Game Installation dir");

        // 3. On Windows, first-time Apply from stock against a read-only-shared open swkotor.exe
        //    retains the newly written valid Stock Backup, leaves swkotor.exe untouched with zero
        //    .tmp files, and surfaces the commit hint; RestoreAll against a locked exe does the same.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let lock_dir = temp_dir("restore-locked");
            let lock_exe_path = fake_stock_exe(&lock_dir);
            let lock_stock = fs::read(&lock_exe_path).unwrap();
            let lock_backup = lock_dir.join(BACKUP_FILE_NAME);
            let lock_game_exe = GameExe::new(&lock_dir);

            // Hold stock swkotor.exe open with FILE_SHARE_READ (1) only so fs::read succeeds while rename fails.
            let running_handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&lock_exe_path)
                .unwrap();
            let apply_err = lock_game_exe
                .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
                .unwrap()
                .commit()
                .unwrap_err();
            assert!(
                apply_err.contains("Couldn't update")
                    && apply_err.contains("is the game still running, or is the folder read-only?"),
                "unexpected locked Apply commit error: {apply_err}"
            );
            assert_eq!(
                fs::read(&lock_backup).unwrap(),
                lock_stock,
                "valid Stock Backup must be retained after locked-exe rename failure"
            );
            assert_eq!(fs::read(&lock_exe_path).unwrap(), lock_stock);
            assert!(tmp_files_in(&lock_dir).is_empty());
            drop(running_handle);

            // Retry Apply after closing the lock succeeds idempotently using the retained Stock Backup.
            let applied = lock_game_exe
                .plan(ExeEdit::Apply(&[PatchId::ResolutionGate]))
                .unwrap()
                .commit()
                .unwrap();
            assert_eq!(applied.changed, vec![PatchId::ResolutionGate]);
            assert_eq!(fs::read(&lock_backup).unwrap(), lock_stock);

            // Hold patched swkotor.exe open with FILE_SHARE_READ (1) and verify RestoreAll error copy.
            let _running_handle2 = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&lock_exe_path)
                .unwrap();
            let err = lock_game_exe
                .plan(ExeEdit::RestoreAll)
                .unwrap()
                .commit()
                .unwrap_err();
            assert!(
                err.contains("Couldn't update")
                    && err.contains("is the game still running, or is the folder read-only?"),
                "unexpected RestoreAll commit error: {err}"
            );
            assert!(tmp_files_in(&lock_dir).is_empty());
            drop(_running_handle2);
            let _ = fs::remove_dir_all(&lock_dir);
        }
    }
}
