//! Internal crash-safe sibling `.tmp` staging and single-step atomic file replacement.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII handle to a flushed sibling `.tmp` file awaiting atomic commit onto its destination.
#[must_use = "commit the StagedFile or drop it explicitly to clean up the temporary file"]
#[derive(Debug)]
pub struct StagedFile {
    tmp_path: Option<PathBuf>,
    dst_path: PathBuf,
}

/// Error returned when [`StagedFile::commit`] fails to atomically replace the destination.
#[derive(Debug)]
pub struct CommitError {
    source: io::Error,
    staged: StagedFile,
}

/// Phase-tagged error returned by [`write_atomic`].
#[derive(Debug)]
pub enum AtomicWriteError {
    /// Failed while validating, creating, writing, or syncing the sibling temporary file.
    Stage(io::Error),
    /// Failed while renaming the staged temporary file over the destination (with `.tmp` deleted).
    Commit(io::Error),
}

impl AtomicWriteError {
    /// Returns the underlying [`io::Error`] regardless of whether staging or commit failed.
    pub fn io_error(&self) -> &io::Error {
        match self {
            Self::Stage(err) | Self::Commit(err) => err,
        }
    }
}

impl fmt::Display for AtomicWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.io_error().fmt(f)
    }
}

impl std::error::Error for AtomicWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.io_error())
    }
}

/// Phase-tagged error returned by [`probe_writable`].
#[derive(Debug)]
pub enum ProbeWriteError {
    /// Failed while validating the target directory or creating, writing, or syncing the probe temporary file.
    Write(io::Error),
    /// The probe temporary file was written and synced, but deleting it afterwards failed.
    Cleanup { path: PathBuf, source: io::Error },
}

impl ProbeWriteError {
    /// Returns the underlying [`io::Error`] regardless of whether writing or cleanup failed.
    pub fn io_error(&self) -> &io::Error {
        match self {
            Self::Write(err) | Self::Cleanup { source: err, .. } => err,
        }
    }
}

impl fmt::Display for ProbeWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write(err) => err.fmt(f),
            Self::Cleanup { path, source } => {
                write!(f, "could not delete temporary file {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for ProbeWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.io_error())
    }
}

impl CommitError {
    /// Borrows the underlying rename [`io::Error`].
    pub fn io_error(&self) -> &io::Error {
        &self.source
    }

    /// Consumes the error, dropping the staged `.tmp` handle to delete it, and returns the rename [`io::Error`].
    pub fn into_io_error(self) -> io::Error {
        let Self { source, staged } = self;
        drop(staged);
        source
    }

    /// Disarms automatic `.tmp` cleanup and returns the preserved temporary file path and rename [`io::Error`].
    pub fn retain_temp(mut self) -> (PathBuf, io::Error) {
        let tmp_path = self
            .staged
            .tmp_path
            .take()
            .expect("CommitError always holds an armed StagedFile");
        (tmp_path, self.source)
    }
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for CommitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl StagedFile {
    /// Creates an exclusive sibling `.tmp` file, writes and flushes `bytes` with `sync_all`,
    /// closes the open file handle, and returns an RAII handle ready to commit.
    pub fn stage(dst: impl AsRef<Path>, bytes: &[u8]) -> Result<Self, io::Error> {
        let dst = dst.as_ref();
        let Some(file_name) = dst.file_name() else {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("Destination path has no filename: {}", dst.display()),
            ));
        };
        let parent = dst
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let pid = std::process::id();

        let (tmp_path, mut file) = loop {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = sibling_temp_path(parent, file_name, pid, seq);
            match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(file) => break (candidate, file),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };

        let write_res = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);

        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        Ok(Self {
            tmp_path: Some(tmp_path),
            dst_path: dst.to_path_buf(),
        })
    }

    /// Atomically replaces the destination path with the staged temporary file.
    pub fn commit(mut self) -> Result<(), CommitError> {
        let tmp_path = self
            .tmp_path
            .as_deref()
            .expect("live StagedFile always holds a temp path");
        match fs::rename(tmp_path, &self.dst_path) {
            Ok(()) => {
                self.tmp_path = None;
                Ok(())
            }
            Err(source) => Err(CommitError { source, staged: self }),
        }
    }

    /// Disarms automatic [`Drop`] cleanup and explicitly deletes the staged temporary file,
    /// returning the leftover path and [`io::Error`] if deletion fails.
    fn discard(mut self) -> Result<(), (PathBuf, io::Error)> {
        let tmp_path = self
            .tmp_path
            .take()
            .expect("live StagedFile always holds a temp path");
        match fs::remove_file(&tmp_path) {
            Ok(()) => Ok(()),
            Err(source) => Err((tmp_path, source)),
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(tmp_path) = self.tmp_path.take() {
            let _ = fs::remove_file(tmp_path);
        }
    }
}

fn sibling_temp_path(parent: &Path, file_name: &OsStr, pid: u32, seq: u64) -> PathBuf {
    let mut tmp_name = OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(".{pid}.{seq}.tmp"));
    parent.join(tmp_name)
}

/// Atomically writes `bytes` to `dst` via a flushed sibling temporary file and atomic rename.
pub fn write_atomic(dst: impl AsRef<Path>, bytes: &[u8]) -> Result<(), AtomicWriteError> {
    let staged = StagedFile::stage(dst, bytes).map_err(AtomicWriteError::Stage)?;
    staged
        .commit()
        .map_err(|err| AtomicWriteError::Commit(err.into_io_error()))
}

const WRITE_PROBE_STEM: &str = "kotor-suite-write-test";

fn finish_probe(staged: StagedFile) -> Result<(), ProbeWriteError> {
    staged
        .discard()
        .map_err(|(path, source)| ProbeWriteError::Cleanup { path, source })
}

/// Verifies that `dir` permits creating, syncing, and deleting an exclusive temporary file.
pub fn probe_writable(dir: impl AsRef<Path>) -> Result<(), ProbeWriteError> {
    let dir = dir.as_ref();
    if dir.as_os_str().is_empty() {
        return Err(ProbeWriteError::Write(io::Error::new(
            ErrorKind::InvalidInput,
            "Target directory path is empty",
        )));
    }
    let staged =
        StagedFile::stage(dir.join(WRITE_PROBE_STEM), b"test").map_err(ProbeWriteError::Write)?;
    finish_probe(staged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kotor-atomic-fs-{label}-{}-{n}",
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

    #[test]
    fn write_atomic_creates_and_replaces_files_with_zero_tmp_leftovers() {
        let dir = temp_dir("create-replace");
        let dst = dir.join("payload.bin");

        // Create new file with arbitrary binary bytes
        let initial = [0x00, 0xFF, 0x4B, 0x6F, 0x74, 0x4F, 0x52, 0x0A];
        write_atomic(&dst, &initial).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), initial);
        assert!(tmp_files_in(&dir).is_empty());

        // Replace existing file atomically with shorter bytes
        let updated = b"short";
        write_atomic(&dst, updated).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), updated);
        assert!(tmp_files_in(&dir).is_empty());

        // Replace with empty payload
        write_atomic(&dst, &[]).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_and_write_atomic_reject_filenameless_paths_and_missing_parent_without_creating_dirs() {
        let dir = temp_dir("invalid-and-missing");
        let nested_parent_traversal = dir.join("..");
        let invalid_paths: [&Path; 5] = [
            Path::new(""),
            Path::new("."),
            Path::new(".."),
            Path::new("nested/.."),
            nested_parent_traversal.as_path(),
        ];

        for bad in invalid_paths {
            let stage_err = StagedFile::stage(bad, b"data").unwrap_err();
            assert_eq!(
                stage_err.kind(),
                ErrorKind::InvalidInput,
                "expected InvalidInput from StagedFile::stage for {:?}",
                bad
            );

            let write_err = write_atomic(bad, b"data").unwrap_err();
            assert_eq!(write_err.io_error().kind(), ErrorKind::InvalidInput);
            assert!(
                matches!(&write_err, AtomicWriteError::Stage(e) if e.kind() == ErrorKind::InvalidInput),
                "expected Stage(InvalidInput) from write_atomic for {:?}, got {:?}",
                bad,
                write_err
            );
        }
        assert!(tmp_files_in(&dir).is_empty());

        // Missing parent directory fails in Stage with NotFound and never calls create_dir_all.
        let missing_root = dir.join("missing-parent");
        let missing_target = missing_root.join("nested").join("file.txt");

        let stage_err = StagedFile::stage(&missing_target, b"data").unwrap_err();
        assert_eq!(stage_err.kind(), ErrorKind::NotFound);
        assert!(!missing_root.exists());

        let write_err = write_atomic(&missing_target, b"data").unwrap_err();
        assert_eq!(write_err.io_error().kind(), ErrorKind::NotFound);
        assert!(
            matches!(&write_err, AtomicWriteError::Stage(e) if e.kind() == ErrorKind::NotFound),
            "expected Stage(NotFound), got {:?}",
            write_err
        );
        assert!(!missing_root.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_file_stages_sibling_tmp_before_commit_and_auto_deletes_on_drop() {
        let dir = temp_dir("two-phase-drop");
        let dst = dir.join("target.dat");
        let expected_prefix = format!(".target.dat.{}.", std::process::id());

        // Uncommitted StagedFile holds staged bytes in a sibling .tmp and deletes it on Drop.
        {
            let staged = StagedFile::stage(&dst, b"uncommitted-bytes").unwrap();
            assert!(!dst.exists(), "target must not exist before commit");

            let tmps = tmp_files_in(&dir);
            assert_eq!(tmps.len(), 1, "expected exactly one sibling .tmp, got {tmps:?}");
            let tmp_name = tmps[0].file_name().unwrap().to_str().unwrap();
            assert!(
                tmp_name.starts_with(&expected_prefix) && tmp_name.ends_with(".tmp"),
                "unexpected sibling temp filename: {tmp_name}"
            );
            assert_eq!(fs::read(&tmps[0]).unwrap(), b"uncommitted-bytes");

            drop(staged);
        }
        assert!(!dst.exists());
        assert!(
            tmp_files_in(&dir).is_empty(),
            "dropping uncommitted StagedFile must remove sibling .tmp"
        );

        // Two-phase replacement preserves existing target until commit, then swaps atomically.
        fs::write(&dst, b"before-commit").unwrap();
        let staged = StagedFile::stage(&dst, b"after-commit").unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"before-commit");
        let tmps = tmp_files_in(&dir);
        assert_eq!(tmps.len(), 1);
        assert_eq!(fs::read(&tmps[0]).unwrap(), b"after-commit");

        staged.commit().unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"after-commit");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_error_deletes_tmp_by_default_and_retain_temp_preserves_staged_file() {
        use std::error::Error;

        let dir = temp_dir("commit-error-cleanup-vs-retain");
        let obstructed = dir.join("obstructed-target");
        fs::create_dir(&obstructed).unwrap();

        // 1. Dropping CommitError deletes the sibling .tmp automatically.
        {
            let staged = StagedFile::stage(&obstructed, b"drop-me").unwrap();
            assert_eq!(tmp_files_in(&dir).len(), 1);
            let err = staged.commit().unwrap_err();
            // While CommitError is still alive, .tmp is still staged until dropped or converted.
            assert_eq!(tmp_files_in(&dir).len(), 1);
            assert!(!err.io_error().to_string().is_empty());
            assert_eq!(err.to_string(), err.io_error().to_string());
            assert!(err.source().is_some());
            drop(err);
        }
        assert!(obstructed.is_dir());
        assert!(tmp_files_in(&dir).is_empty());

        // 2. into_io_error() deletes the sibling .tmp and returns the rename io::Error.
        let staged = StagedFile::stage(&obstructed, b"into-io").unwrap();
        let err = staged.commit().unwrap_err();
        let io_err = err.into_io_error();
        assert!(!io_err.to_string().is_empty());
        assert!(tmp_files_in(&dir).is_empty());

        // 3. write_atomic() returns AtomicWriteError::Commit with .tmp already deleted.
        let write_err = write_atomic(&obstructed, b"single-step-obstructed").unwrap_err();
        assert!(
            matches!(&write_err, AtomicWriteError::Commit(_)),
            "expected AtomicWriteError::Commit, got {:?}",
            write_err
        );
        assert_eq!(write_err.to_string(), write_err.io_error().to_string());
        assert!(write_err.source().is_some());
        assert!(tmp_files_in(&dir).is_empty());

        // 4. retain_temp() disarms Drop cleanup and returns the preserved .tmp path and error.
        let staged = StagedFile::stage(&obstructed, b"preserve-me").unwrap();
        let err = staged.commit().unwrap_err();
        let (retained_path, retain_io_err) = err.retain_temp();
        assert!(!retain_io_err.to_string().is_empty());
        assert!(retained_path.is_file(), "retained .tmp must remain on disk");
        assert_eq!(retained_path.parent(), Some(dir.as_path()));
        assert_eq!(fs::read(&retained_path).unwrap(), b"preserve-me");
        assert_eq!(tmp_files_in(&dir), vec![retained_path]);
        assert!(obstructed.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bare_relative_filenames_and_already_exists_collisions_skip_without_clobbering() {
        const CHILD_ENV: &str = "KOTOR_ATOMIC_FS_BARE_COLLISION_CHILD";

        if std::env::var_os(CHILD_ENV).is_some() {
            let pid = std::process::id();

            // Fresh process starts at TMP_SEQ = 0: pre-create seq 0 and seq 1 temp names.
            let collide_0 = PathBuf::from(format!(".bare.txt.{pid}.0.tmp"));
            let collide_1 = PathBuf::from(format!(".bare.txt.{pid}.1.tmp"));
            fs::write(&collide_0, b"pre-existing-0").unwrap();
            fs::write(&collide_1, b"pre-existing-1").unwrap();

            write_atomic("bare.txt", b"bare-write-payload").unwrap();
            assert_eq!(fs::read("bare.txt").unwrap(), b"bare-write-payload");
            assert_eq!(fs::read(&collide_0).unwrap(), b"pre-existing-0");
            assert_eq!(fs::read(&collide_1).unwrap(), b"pre-existing-1");

            // Next seq is 3: pre-create .staged.txt.{pid}.3.tmp and verify two-phase skip to seq 4.
            let collide_3 = PathBuf::from(format!(".staged.txt.{pid}.3.tmp"));
            let expected_4 = PathBuf::from(format!(".staged.txt.{pid}.4.tmp"));
            fs::write(&collide_3, b"pre-existing-3").unwrap();

            let staged = StagedFile::stage("staged.txt", b"staged-bare-payload").unwrap();
            assert!(!Path::new("staged.txt").exists());
            assert_eq!(fs::read(&collide_3).unwrap(), b"pre-existing-3");
            assert_eq!(fs::read(&expected_4).unwrap(), b"staged-bare-payload");

            staged.commit().unwrap();
            assert_eq!(fs::read("staged.txt").unwrap(), b"staged-bare-payload");
            assert_eq!(fs::read(&collide_3).unwrap(), b"pre-existing-3");
            assert!(!expected_4.exists());

            // Only the three pre-existing colliding .tmp files should remain in CWD.
            let mut remaining_tmps = tmp_files_in(Path::new("."));
            remaining_tmps.sort();
            let mut expected_tmps = vec![
                Path::new(".").join(&collide_0),
                Path::new(".").join(&collide_1),
                Path::new(".").join(&collide_3),
            ];
            expected_tmps.sort();
            assert_eq!(remaining_tmps, expected_tmps);
            return;
        }

        let dir = temp_dir("bare-collision");
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "atomic_fs::tests::bare_relative_filenames_and_already_exists_collisions_skip_without_clobbering",
            ])
            .env(CHILD_ENV, "1")
            .current_dir(&dir)
            .output()
            .unwrap();

        let bare_bytes = fs::read(dir.join("bare.txt")).ok();
        let staged_bytes = fs::read(dir.join("staged.txt")).ok();
        let _ = fs::remove_dir_all(&dir);

        assert!(
            output.status.success(),
            "isolated bare-relative collision child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(bare_bytes.as_deref(), Some(b"bare-write-payload".as_slice()));
        assert_eq!(staged_bytes.as_deref(), Some(b"staged-bare-payload".as_slice()));
    }

    #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
    #[test]
    fn non_utf8_os_string_filenames_preserve_raw_os_units_without_lossy_conversion() {
        let dir = temp_dir("non-utf8-osstr");

        #[cfg(windows)]
        let (file_name, expected_needle_units) = {
            use std::os::windows::ffi::OsStringExt;
            let units: [u16; 8] = [
                b'n' as u16,
                b'o' as u16,
                b'n' as u16,
                0xD800, // unpaired UTF-16 surrogate -> invalid UTF-8
                b'.' as u16,
                b'b' as u16,
                b'i' as u16,
                b'n' as u16,
            ];
            (OsString::from_wide(&units), units)
        };

        #[cfg(all(unix, not(target_os = "macos")))]
        let (file_name, expected_needle_bytes) = {
            use std::os::unix::ffi::OsStringExt;
            let bytes = vec![b'n', b'o', b'n', 0xFF, b'.', b'b', b'i', b'n'];
            (OsString::from_vec(bytes.clone()), bytes)
        };

        assert!(file_name.to_str().is_none(), "fixture filename must be non-UTF-8");
        let dst = dir.join(&file_name);

        let staged = StagedFile::stage(&dst, b"osstr-payload").unwrap();
        let tmps = tmp_files_in(&dir);
        assert_eq!(tmps.len(), 1);
        let tmp_name = tmps[0].file_name().unwrap();
        assert!(tmp_name.to_str().is_none(), "sibling .tmp must preserve non-UTF-8 OS units");

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = tmp_name.encode_wide().collect();
            assert!(
                wide.windows(expected_needle_units.len())
                    .any(|w| w == expected_needle_units),
                "sibling .tmp lost raw UTF-16 units: {wide:?}"
            );
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = tmp_name.as_bytes();
            assert!(
                raw.windows(expected_needle_bytes.len())
                    .any(|w| w == expected_needle_bytes.as_slice()),
                "sibling .tmp lost raw OS bytes: {raw:?}"
            );
        }

        staged.commit().unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"osstr-payload");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_writable_succeeds_in_writable_dir_and_rejects_empty_missing_and_file_paths() {
        use std::error::Error;

        let dir = temp_dir("probe-basic");

        // 1. Writable directory succeeds with zero .tmp leftovers.
        probe_writable(&dir).unwrap();
        assert!(
            fs::read_dir(&dir).unwrap().next().is_none(),
            "probe_writable must leave zero files behind"
        );

        // 2. Empty path fails with ProbeWriteError::Write(InvalidInput).
        let empty_err = probe_writable(Path::new("")).unwrap_err();
        assert!(
            matches!(&empty_err, ProbeWriteError::Write(e) if e.kind() == ErrorKind::InvalidInput),
            "expected Write(InvalidInput) for empty path, got {:?}",
            empty_err
        );
        assert_eq!(empty_err.io_error().kind(), ErrorKind::InvalidInput);
        assert_eq!(empty_err.to_string(), empty_err.io_error().to_string());
        assert!(empty_err.source().is_some());

        // 3. Missing directory fails with ProbeWriteError::Write(NotFound) without creating dirs.
        let missing_root = dir.join("does-not-exist");
        let missing_nested = missing_root.join("nested");
        let missing_err = probe_writable(&missing_nested).unwrap_err();
        assert!(
            matches!(&missing_err, ProbeWriteError::Write(e) if e.kind() == ErrorKind::NotFound),
            "expected Write(NotFound) for missing dir, got {:?}",
            missing_err
        );
        assert_eq!(missing_err.io_error().kind(), ErrorKind::NotFound);
        assert!(!missing_root.exists(), "probe_writable must never create missing directories");

        // 4. Non-directory file path fails with ProbeWriteError::Write and leaves file untouched.
        let regular_file = dir.join("not-a-dir.txt");
        fs::write(&regular_file, b"keep-me").unwrap();
        let file_err = probe_writable(&regular_file).unwrap_err();
        assert!(
            matches!(&file_err, ProbeWriteError::Write(_)),
            "expected Write error for non-directory path, got {:?}",
            file_err
        );
        assert_eq!(fs::read(&regular_file).unwrap(), b"keep-me");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_writable_skips_tmp_collisions_and_empty_path_never_touches_cwd() {
        const CHILD_ENV: &str = "KOTOR_ATOMIC_FS_PROBE_COLLISION_CHILD";

        if std::env::var_os(CHILD_ENV).is_some() {
            // 1. Empty path must fail before touching CWD (which starts completely empty).
            let empty_err = probe_writable(Path::new("")).unwrap_err();
            assert!(matches!(&empty_err, ProbeWriteError::Write(e) if e.kind() == ErrorKind::InvalidInput));
            assert!(
                fs::read_dir(".").unwrap().next().is_none(),
                "empty path probe must not touch CWD"
            );

            // 2. Fresh child starts at TMP_SEQ = 0: pre-create seq 0 and seq 1 collisions plus
            //    the legacy fixed probe filename; probe_writable must skip them via create_new(true)
            //    and leave every pre-existing file byte-identically intact.
            let pid = std::process::id();
            let collide_0 = PathBuf::from(format!(".{WRITE_PROBE_STEM}.{pid}.0.tmp"));
            let collide_1 = PathBuf::from(format!(".{WRITE_PROBE_STEM}.{pid}.1.tmp"));
            let legacy_probe = PathBuf::from("kotor-suite-write-test.tmp");
            fs::write(&collide_0, b"pre-existing-probe-0").unwrap();
            fs::write(&collide_1, b"pre-existing-probe-1").unwrap();
            fs::write(&legacy_probe, b"user-file-do-not-clobber").unwrap();

            probe_writable(Path::new(".")).unwrap();

            assert_eq!(fs::read(&collide_0).unwrap(), b"pre-existing-probe-0");
            assert_eq!(fs::read(&collide_1).unwrap(), b"pre-existing-probe-1");
            assert_eq!(fs::read(&legacy_probe).unwrap(), b"user-file-do-not-clobber");
            let mut remaining = tmp_files_in(Path::new("."));
            remaining.sort();
            let mut expected = vec![
                Path::new(".").join(&collide_0),
                Path::new(".").join(&collide_1),
                Path::new(".").join(&legacy_probe),
            ];
            expected.sort();
            assert_eq!(remaining, expected);
            return;
        }

        let dir = temp_dir("probe-collision");
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "atomic_fs::tests::probe_writable_skips_tmp_collisions_and_empty_path_never_touches_cwd",
            ])
            .env(CHILD_ENV, "1")
            .current_dir(&dir)
            .output()
            .unwrap();

        let _ = fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "isolated probe collision child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn discard_delete_failure_propagates_probe_cleanup_error_with_exact_tmp_path() {
        use std::error::Error;

        let dir = temp_dir("probe-cleanup-err");
        let staged = StagedFile::stage(dir.join(WRITE_PROBE_STEM), b"test").unwrap();
        let tmps = tmp_files_in(&dir);
        assert_eq!(tmps.len(), 1, "expected exactly one staged probe .tmp, got {tmps:?}");
        let expected_tmp = tmps[0].clone();

        #[cfg(windows)]
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&expected_tmp)
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        }

        let res = finish_probe(staged);
        let still_exists = expected_tmp.is_file();

        // Release lock / restore permissions before asserting so cleanup always succeeds.
        #[cfg(windows)]
        drop(lock);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o755));
        }

        let err = res.expect_err("locked or read-only directory must fail probe cleanup");
        assert!(still_exists, "failed cleanup must leave the staged .tmp on disk");
        let display = err.to_string();
        let io_kind = err.io_error().kind();
        let io_msg = err.io_error().to_string();
        assert!(err.source().is_some());
        match err {
            ProbeWriteError::Cleanup { path, source } => {
                assert_eq!(path, expected_tmp);
                assert_eq!(source.kind(), io_kind);
                assert!(
                    display.contains(&expected_tmp.to_string_lossy().into_owned()),
                    "Display should include leftover temp path: {display}"
                );
                assert!(
                    display.contains(&io_msg),
                    "Display should include underlying IO error: {display}"
                );
            }
            ProbeWriteError::Write(other) => {
                panic!("expected ProbeWriteError::Cleanup, got Write({other:?})");
            }
        }

        fs::remove_file(&expected_tmp).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
