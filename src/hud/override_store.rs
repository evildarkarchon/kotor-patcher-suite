//! Crash-safe `Override/` store scoped to a **Game Installation**, owning structured SHA-256
//! marker persistence, legacy prose marker compatibility, and atomic `.gui` replacement (ADR-0003).

use super::{has_builtin_hud, GeneratedHud};
use crate::atomic_fs::{self, AtomicWriteError, StagedFile};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Component, Path, PathBuf};

const HUD_FILE: &str = "mipc28x6.gui";
const TOOLTIP_FILE: &str = "tooltip6X4.gui";
const OVERRIDE_GUI_FILENAMES: [&str; 2] = [HUD_FILE, TOOLTIP_FILE];
/// Marker file placed in `Override/` so **Full Undo** only deletes files created by this suite.
/// Kept compatible with the legacy `kotor-widescreen-files.txt` marker name so upgrades are seamless.
const MARKER_FILE: &str = "kotor-widescreen-files.txt";

/// Disk-verified status of the **Override HUD** in a **Game Installation**'s `Override/` folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OverrideHudStatus {
    /// No suite marker and no conflicting managed `.gui` files in `Override/`.
    #[default]
    None,
    /// All suite-managed `.gui` files exist on disk and match their recorded target hashes
    /// (or are listed in a valid legacy prose marker).
    Installed { width: u32, height: u32 },
    /// A valid suite marker exists, no foreign conflict is present, and one or more managed
    /// `.gui` files are missing or still hold a prior hash from an interrupted update.
    Incomplete {
        width: u32,
        height: u32,
        /// Managed `.gui` filenames that are missing from `Override/` or still hold a prior-version
        /// hash from an interrupted transitional update.
        missing: Vec<String>,
    },
    /// One or more managed `.gui` files on disk are not verified as suite-owned.
    ForeignConflict { files: Vec<String>, has_suite_files: bool },
}

impl OverrideHudStatus {
    /// Returns `true` when `Override/` contains suite-owned files (verified `.gui` files and/or a
    /// valid suite marker) that **Full Undo** can remove.
    pub fn has_suite_files(&self) -> bool {
        match self {
            Self::None => false,
            Self::Installed { .. } | Self::Incomplete { .. } => true,
            Self::ForeignConflict { has_suite_files, .. } => *has_suite_files,
        }
    }
}

/// Pre-validated in-memory **Override HUD** transaction ready to commit via
/// [`OverrideStore::commit_install`].
pub struct HudPlan {
    kind: HudPlanKind,
}

struct PriorSuiteInstall {
    prev_files: Vec<V1FileEntry>,
}

enum HudPlanKind {
    RemoveBuiltin {
        width: u32,
        height: u32,
    },
    Install {
        width: u32,
        height: u32,
        generated: GeneratedHud,
        prior: Option<PriorSuiteInstall>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudCommit {
    Installed { width: u32, height: u32 },
    RemovedForBuiltin { width: u32, height: u32, removed_any: bool },
}

/// Scoped to a **Game Installation**: crash-safe store owning `Override/` path resolution,
/// structured SHA-256 marker persistence, and atomic `.gui` replacement (ADR-0003).
#[derive(Clone, Debug)]
pub struct OverrideStore {
    override_dir: PathBuf,
}

#[derive(Clone, Debug)]
struct V1FileEntry {
    name: String,
    hash: String,
}

#[derive(Clone, Debug)]
struct V1Marker {
    width: u32,
    height: u32,
    files: Vec<V1FileEntry>,
    prev_files: Vec<V1FileEntry>,
}

impl V1Marker {
    fn matches_prev_hash(&self, name: &str, hash: &str) -> bool {
        self.prev_files
            .iter()
            .any(|prev| prev.name.eq_ignore_ascii_case(name) && prev.hash == hash)
    }

    fn matches_any_hash(&self, name: &str, hash: &str) -> bool {
        self.files
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(name) && f.hash == hash)
            || self.matches_prev_hash(name, hash)
    }
}

#[derive(Clone, Debug)]
struct LegacyMarker {
    width: u32,
    height: u32,
    files: Vec<String>,
}

#[derive(Clone, Debug)]
enum MarkerState {
    Absent,
    Corrupt,
    Legacy(LegacyMarker),
    V1(V1Marker),
}

impl OverrideStore {
    /// Creates an [`OverrideStore`] scoped to a **Game Installation** directory.
    pub fn new(install_dir: impl AsRef<Path>) -> Self {
        Self { override_dir: install_dir.as_ref().join("Override") }
    }

    fn marker_path(&self) -> PathBuf {
        self.override_dir.join(MARKER_FILE)
    }

    fn resolve_existing_file(&self, name: &str) -> Option<PathBuf> {
        let exact = self.override_dir.join(name);
        if fs::symlink_metadata(&exact).is_ok() {
            return Some(exact);
        }
        let entries = fs::read_dir(&self.override_dir).ok()?;
        for entry in entries.flatten() {
            if let Some(fname) = entry.file_name().to_str() {
                if fname.eq_ignore_ascii_case(name) {
                    return Some(entry.path());
                }
            }
        }
        None
    }

    fn read_marker(&self) -> MarkerState {
        let path = self.marker_path();
        if fs::symlink_metadata(&path).is_err() {
            return MarkerState::Absent;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            return MarkerState::Corrupt;
        };
        parse_marker(&text)
    }

    /// Inspects `Override/` on disk, verifying file existence and SHA-256 hashes.
    pub fn status(&self) -> OverrideHudStatus {
        let marker = self.read_marker();
        self.status_for_marker(&marker)
    }

    fn status_for_marker(&self, marker: &MarkerState) -> OverrideHudStatus {
        match marker {
            MarkerState::Absent | MarkerState::Corrupt => {
                let foreign = self.existing_managed_files();
                if foreign.is_empty() {
                    OverrideHudStatus::None
                } else {
                    OverrideHudStatus::ForeignConflict { files: foreign, has_suite_files: false }
                }
            }
            MarkerState::Legacy(m) => self.legacy_status(m),
            MarkerState::V1(m) => self.v1_status(m),
        }
    }

    fn legacy_status(&self, m: &LegacyMarker) -> OverrideHudStatus {
        let mut missing = Vec::new();
        let mut conflicts = Vec::new();
        for f in &m.files {
            match self.resolve_existing_file(f) {
                None => missing.push(f.clone()),
                Some(path) if !path.is_file() => conflicts.push(f.clone()),
                Some(_) => {}
            }
        }
        for &managed in &OVERRIDE_GUI_FILENAMES {
            if !m.files.iter().any(|f| f.eq_ignore_ascii_case(managed))
                && self.resolve_existing_file(managed).is_some()
            {
                conflicts.push(managed.to_string());
            }
        }
        if !conflicts.is_empty() {
            OverrideHudStatus::ForeignConflict { files: conflicts, has_suite_files: true }
        } else if !missing.is_empty() {
            OverrideHudStatus::Incomplete { width: m.width, height: m.height, missing }
        } else {
            OverrideHudStatus::Installed { width: m.width, height: m.height }
        }
    }

    fn existing_managed_files(&self) -> Vec<String> {
        OVERRIDE_GUI_FILENAMES
            .iter()
            .filter(|name| self.resolve_existing_file(name).is_some())
            .map(|name| (*name).to_string())
            .collect()
    }

    fn v1_status(&self, m: &V1Marker) -> OverrideHudStatus {
        let mut missing = Vec::new();
        let mut conflicts = Vec::new();
        for f in &m.files {
            match self.resolve_existing_file(&f.name) {
                None => missing.push(f.name.clone()),
                Some(path) => match sha256_file(&path) {
                    Ok(hash) if hash == f.hash => {}
                    Ok(hash) if m.matches_prev_hash(&f.name, &hash) => missing.push(f.name.clone()),
                    _ => conflicts.push(f.name.clone()),
                },
            }
        }
        for &managed in &OVERRIDE_GUI_FILENAMES {
            if !m.files.iter().any(|f| f.name.eq_ignore_ascii_case(managed)) {
                if let Some(path) = self.resolve_existing_file(managed) {
                    let is_prev_ours = matches!(
                        sha256_file(&path),
                        Ok(ref hash) if m.matches_prev_hash(managed, hash)
                    );
                    if !is_prev_ours {
                        conflicts.push(managed.to_string());
                    }
                }
            }
        }
        if !conflicts.is_empty() {
            OverrideHudStatus::ForeignConflict { files: conflicts, has_suite_files: true }
        } else if !missing.is_empty() {
            OverrideHudStatus::Incomplete { width: m.width, height: m.height, missing }
        } else {
            OverrideHudStatus::Installed { width: m.width, height: m.height }
        }
    }

    /// Validates `Override/` ownership in pre-flight and obtains HUD/tooltip bytes in memory
    /// without touching disk.
    pub fn plan_install(
        &self,
        width: u32,
        height: u32,
        generate_hud: impl FnOnce() -> Result<GeneratedHud, String>,
    ) -> Result<HudPlan, String> {
        if has_builtin_hud(width, height) {
            return Ok(HudPlan { kind: HudPlanKind::RemoveBuiltin { width, height } });
        }
        let marker_state = self.read_marker();
        let status = self.status_for_marker(&marker_state);
        if let OverrideHudStatus::ForeignConflict { files, .. } = status {
            return Err(format!(
                "Override/ already has {} from another mod. Move it away first if you want this Override HUD.",
                files.join(", ")
            ));
        }
        let prior = match marker_state {
            MarkerState::Absent | MarkerState::Corrupt => None,
            MarkerState::Legacy(_) | MarkerState::V1(_) => {
                let mut prev_files = Vec::new();
                for &managed in &OVERRIDE_GUI_FILENAMES {
                    if let Some(path) = self.resolve_existing_file(managed) {
                        let hash = sha256_file(&path)?;
                        prev_files.push(V1FileEntry { name: managed.to_string(), hash });
                    }
                }
                Some(PriorSuiteInstall { prev_files })
            }
        };
        let generated = generate_hud()?;
        Ok(HudPlan { kind: HudPlanKind::Install { width, height, generated, prior } })
    }

    /// Commits a pre-validated [`HudPlan`] into `Override/` using atomic `.tmp` + `sync_all` +
    /// `rename` replacement.
    pub fn commit_install(&self, plan: &HudPlan) -> Result<HudCommit, String> {
        match &plan.kind {
            HudPlanKind::RemoveBuiltin { width, height } => {
                let removed_any = self.remove_ours()?;
                Ok(HudCommit::RemovedForBuiltin { width: *width, height: *height, removed_any })
            }
            HudPlanKind::Install { width, height, generated, prior } => {
                fs::create_dir_all(&self.override_dir)
                    .map_err(|e| format!("Couldn't create Override: {e}"))?;
                let hud_hash = sha256_bytes(&generated.hud_bytes);
                let tip_hash = sha256_bytes(&generated.tooltip_bytes);
                let staged = self.stage_gui_files(generated)?;
                let final_marker = format_v1_marker(*width, *height, &hud_hash, &tip_hash, &[]);

                match prior {
                    None => {
                        // Fresh install: write v1 marker before placing .gui files; roll back on rename error.
                        self.commit_marker_and_staged_files(final_marker.as_bytes(), staged, true)?;
                    }
                    Some(prior) => {
                        // Update over existing suite install: write transitional marker covering both
                        // prior and target hashes, swap both .gui files, then finalize clean v1 marker.
                        let transitional_prev: Vec<V1FileEntry> = prior
                            .prev_files
                            .iter()
                            .filter(|entry| {
                                let target = if entry.name.eq_ignore_ascii_case(HUD_FILE) {
                                    hud_hash.as_str()
                                } else if entry.name.eq_ignore_ascii_case(TOOLTIP_FILE) {
                                    tip_hash.as_str()
                                } else {
                                    ""
                                };
                                entry.hash != target
                            })
                            .cloned()
                            .collect();
                        let transitional_marker =
                            format_v1_marker(*width, *height, &hud_hash, &tip_hash, &transitional_prev);
                        self.commit_marker_and_staged_files(transitional_marker.as_bytes(), staged, false)?;
                        self.write_marker(final_marker.as_bytes())?;
                    }
                }

                Ok(HudCommit::Installed { width: *width, height: *height })
            }
        }
    }

    fn write_marker(&self, marker_bytes: &[u8]) -> Result<(), String> {
        atomic_fs::write_atomic(self.marker_path(), marker_bytes).map_err(|err| match err {
            AtomicWriteError::Stage(e) => {
                format!("Couldn't write temporary file for {MARKER_FILE}: {e}")
            }
            AtomicWriteError::Commit(e) => format!("Couldn't write {MARKER_FILE}: {e}"),
        })
    }

    fn stage_gui_files(
        &self,
        generated: &GeneratedHud,
    ) -> Result<[(&'static str, PathBuf, StagedFile); 2], String> {
        let hud_dst = self.override_dir.join(HUD_FILE);
        let hud = StagedFile::stage(&hud_dst, &generated.hud_bytes)
            .map_err(|e| format!("Couldn't write temporary file for {HUD_FILE}: {e}"))?;
        let tip_dst = self.override_dir.join(TOOLTIP_FILE);
        let tip = StagedFile::stage(&tip_dst, &generated.tooltip_bytes)
            .map_err(|e| format!("Couldn't write temporary file for {TOOLTIP_FILE}: {e}"))?;
        Ok([(HUD_FILE, hud_dst, hud), (TOOLTIP_FILE, tip_dst, tip)])
    }

    fn commit_marker_and_staged_files(
        &self,
        marker_bytes: &[u8],
        staged: [(&'static str, PathBuf, StagedFile); 2],
        rollback_on_error: bool,
    ) -> Result<(), String> {
        self.write_marker(marker_bytes)?;
        let mut placed: Vec<PathBuf> = Vec::with_capacity(staged.len());
        for (target_name, dst_path, file) in staged {
            if let Err(err) = file.commit() {
                if rollback_on_error {
                    let mut rolled_back_all = true;
                    for dst in placed {
                        match fs::remove_file(&dst) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => rolled_back_all = false,
                        }
                    }
                    if rolled_back_all {
                        let _ = fs::remove_file(self.marker_path());
                    }
                }
                return Err(format!("Couldn't write {target_name}: {}", err.io_error()));
            }
            placed.push(dst_path);
        }
        Ok(())
    }

    fn remove_marker_file(&self) -> Result<bool, String> {
        let marker = self.marker_path();
        if marker.is_file() {
            fs::remove_file(&marker).map_err(|e| format!("Couldn't remove {MARKER_FILE}: {e}"))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Removes verified suite-owned **Override HUD** files before removing the marker, leaving
    /// foreign-modified `.gui` files and the `Override/` directory intact.
    pub fn remove_ours(&self) -> Result<bool, String> {
        match self.read_marker() {
            MarkerState::Absent => Ok(false),
            MarkerState::Corrupt => {
                if !self.existing_managed_files().is_empty() {
                    return Ok(false);
                }
                self.remove_marker_file()
            }
            MarkerState::Legacy(m) => {
                let mut removed_any = false;
                for name in &m.files {
                    if let Some(path) = self.resolve_existing_file(name) {
                        if path.is_file() {
                            fs::remove_file(&path).map_err(|e| format!("Couldn't remove {name}: {e}"))?;
                            removed_any = true;
                        }
                    }
                }
                removed_any |= self.remove_marker_file()?;
                Ok(removed_any)
            }
            MarkerState::V1(m) => {
                let mut names: Vec<String> = m.files.iter().map(|f| f.name.clone()).collect();
                for prev in &m.prev_files {
                    if !names.iter().any(|n| n.eq_ignore_ascii_case(&prev.name)) {
                        names.push(prev.name.clone());
                    }
                }
                let mut removed_any = false;
                for name in &names {
                    if let Some(path) = self.resolve_existing_file(name) {
                        if matches!(sha256_file(&path), Ok(ref hash) if m.matches_any_hash(name, hash)) {
                            fs::remove_file(&path).map_err(|e| format!("Couldn't remove {name}: {e}"))?;
                            removed_any = true;
                        }
                    }
                }
                removed_any |= self.remove_marker_file()?;
                Ok(removed_any)
            }
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

fn format_v1_marker(
    width: u32,
    height: u32,
    hud_hash: &str,
    tip_hash: &str,
    prev_files: &[V1FileEntry],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let header = if prev_files.is_empty() {
        "# Managed by KotOR Patcher Suite — removed by Full Undo."
    } else {
        "# Managed by KotOR Patcher Suite — update in progress; removed by Full Undo."
    };
    let _ = writeln!(&mut out, "{header}");
    let _ = writeln!(&mut out, "version=1");
    let _ = writeln!(&mut out, "width={width}");
    let _ = writeln!(&mut out, "height={height}");
    let _ = writeln!(&mut out, "file={HUD_FILE}:{hud_hash}");
    let _ = writeln!(&mut out, "file={TOOLTIP_FILE}:{tip_hash}");
    for entry in prev_files {
        let _ = writeln!(&mut out, "prev_file={}:{}", entry.name, entry.hash);
    }
    out
}

fn is_valid_gui_filename(name: &str) -> bool {
    if name.is_empty()
        || name != name.trim()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.contains(':')
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".gui") || lower.len() <= 4 {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(c)) if c == name) && comps.next().is_none()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_positive_u32(val: &str) -> Option<u32> {
    val.parse::<u32>().ok().filter(|&n| n > 0)
}

fn parse_v1_file_entry(val: &str) -> Option<V1FileEntry> {
    let (name, hash) = val.split_once(':')?;
    if !is_valid_gui_filename(name) || !is_valid_sha256_hex(hash) {
        return None;
    }
    Some(V1FileEntry { name: name.to_string(), hash: hash.to_ascii_lowercase() })
}

fn parse_marker(text: &str) -> MarkerState {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(first) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return MarkerState::Corrupt;
    };
    if first.starts_with('#') || first.contains('=') {
        parse_v1_marker(text)
    } else {
        parse_legacy_marker(text)
    }
}

fn parse_legacy_marker(text: &str) -> MarkerState {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return MarkerState::Corrupt;
    };
    let Some((width, height)) = parse_resolution_token_in_line(header) else {
        return MarkerState::Corrupt;
    };
    let mut files: Vec<String> = Vec::new();
    for line in lines {
        if !is_valid_gui_filename(line) {
            return MarkerState::Corrupt;
        }
        if !files.iter().any(|f| f.eq_ignore_ascii_case(line)) {
            files.push(line.to_string());
        }
    }
    if files.is_empty() {
        return MarkerState::Corrupt;
    }
    MarkerState::Legacy(LegacyMarker { width, height, files })
}

fn parse_resolution_token_in_line(line: &str) -> Option<(u32, u32)> {
    for raw in line.split_whitespace() {
        let token = raw
            .trim_start_matches(|c: char| matches!(c, '(' | '['))
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | ')' | ']'));
        let sep = if token.contains('×') {
            '×'
        } else if token.contains('X') {
            'X'
        } else if token.contains('x') {
            'x'
        } else {
            continue;
        };
        let Some((w_str, h_str)) = token.split_once(sep) else { continue };
        if w_str.is_empty()
            || h_str.is_empty()
            || !w_str.bytes().all(|b| b.is_ascii_digit())
            || !h_str.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        if let (Some(w), Some(h)) = (parse_positive_u32(w_str), parse_positive_u32(h_str)) {
            return Some((w, h));
        }
    }
    None
}

fn parse_v1_marker(text: &str) -> MarkerState {
    let mut version: Option<u32> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut files: Vec<V1FileEntry> = Vec::new();
    let mut prev_files: Vec<V1FileEntry> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            return MarkerState::Corrupt;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "version" => {
                if version.is_some() || val != "1" {
                    return MarkerState::Corrupt;
                }
                version = Some(1);
            }
            "width" => {
                let Some(w) = parse_positive_u32(val) else { return MarkerState::Corrupt };
                if width.replace(w).is_some() {
                    return MarkerState::Corrupt;
                }
            }
            "height" => {
                let Some(h) = parse_positive_u32(val) else { return MarkerState::Corrupt };
                if height.replace(h).is_some() {
                    return MarkerState::Corrupt;
                }
            }
            "file" => {
                let Some(entry) = parse_v1_file_entry(val) else {
                    return MarkerState::Corrupt;
                };
                if files.iter().any(|f| f.name.eq_ignore_ascii_case(&entry.name)) {
                    return MarkerState::Corrupt;
                }
                files.push(entry);
            }
            "prev_file" => {
                let Some(entry) = parse_v1_file_entry(val) else {
                    return MarkerState::Corrupt;
                };
                prev_files.push(entry);
            }
            _ => return MarkerState::Corrupt,
        }
    }

    match (version, width, height) {
        (Some(1), Some(w), Some(h)) if !files.is_empty() => {
            MarkerState::V1(V1Marker { width: w, height: h, files, prev_files })
        }
        _ => MarkerState::Corrupt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::tests::temp_hud_dir;

    #[test]
    fn override_store_v1_round_trip_writes_sha256_marker_with_zero_tmp_files_and_cleans_up() {
        let dir = temp_hud_dir("override-v1-roundtrip");
        let store = OverrideStore::new(&dir);

        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(!dir.join("Override").exists());

        let generated = GeneratedHud {
            hud_bytes: b"abc".to_vec(),
            tooltip_bytes: b"hello".to_vec(),
        };
        // Known-good SHA-256 digests (independent of production hashing helper)
        let expected_hud_sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let expected_tip_sha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

        let plan = store.plan_install(1920, 1080, || Ok(generated.clone())).unwrap();
        // Pre-flight must not touch disk
        assert!(!dir.join("Override").exists());

        let commit = store.commit_install(&plan).unwrap();
        assert_eq!(commit, HudCommit::Installed { width: 1920, height: 1080 });
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Written .gui files match exact bytes
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), generated.hud_bytes);
        assert_eq!(fs::read(dir.join("Override/tooltip6X4.gui")).unwrap(), generated.tooltip_bytes);

        // Structured version=1 marker format with comment header and exact SHA-256 entries
        let marker = fs::read_to_string(dir.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(marker.lines().next().unwrap().starts_with('#'), "expected comment header: {marker}");
        assert!(marker.lines().any(|l| l == "version=1"), "missing version=1: {marker}");
        assert!(marker.lines().any(|l| l == "width=1920"), "missing width=1920: {marker}");
        assert!(marker.lines().any(|l| l == "height=1080"), "missing height=1080: {marker}");
        assert!(
            marker.lines().any(|l| l == format!("file=mipc28x6.gui:{expected_hud_sha}")),
            "missing HUD hash line: {marker}"
        );
        assert!(
            marker.lines().any(|l| l == format!("file=tooltip6X4.gui:{expected_tip_sha}")),
            "missing tooltip hash line: {marker}"
        );
        assert!(!marker.contains("prev_file="), "final marker should not contain prev_file: {marker}");

        // Zero leftover .tmp files in Override/
        let entries: Vec<String> = fs::read_dir(dir.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            !entries.iter().any(|n| n.ends_with(".tmp")),
            "found leftover temp files: {entries:?}"
        );

        // remove_ours deletes verified .gui files and marker while leaving Override/ intact
        assert!(store.remove_ours().unwrap());
        assert!(dir.join("Override").is_dir(), "Override/ directory must remain intact");
        assert!(!dir.join("Override/mipc28x6.gui").exists());
        assert!(!dir.join("Override/tooltip6X4.gui").exists());
        assert!(!dir.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(!store.remove_ours().unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_store_reads_upgrades_and_undoes_legacy_prose_markers() {
        // Case A: standalone kotor-widescreen prose marker -> status, Incomplete, and upgrade to v1
        let dir = temp_hud_dir("override-legacy-upgrade");
        let ov = dir.join("Override");
        fs::create_dir_all(&ov).unwrap();
        fs::write(ov.join("mipc28x6.gui"), b"LEGACY_HUD").unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"LEGACY_TIP").unwrap();
        fs::write(
            ov.join("kotor-widescreen-files.txt"),
            "Written by KotOR Widescreen for 1920x1080. These files are removed by Undo.\nmipc28x6.gui\ntooltip6X4.gui\n",
        )
        .unwrap();

        let store = OverrideStore::new(&dir);
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Missing one legacy file surfaces Incomplete
        fs::remove_file(ov.join("tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );

        // Re-applying upgrades cleanly to structured version=1 marker with SHA-256 hashes
        let new_hud = GeneratedHud {
            hud_bytes: b"abc".to_vec(),
            tooltip_bytes: b"hello".to_vec(),
        };
        let plan = store.plan_install(2560, 1440, || Ok(new_hud.clone())).unwrap();
        assert_eq!(store.commit_install(&plan).unwrap(), HudCommit::Installed { width: 2560, height: 1440 });
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 2560, height: 1440 });
        let marker = fs::read_to_string(ov.join("kotor-widescreen-files.txt")).unwrap();
        assert!(marker.contains("version=1"), "expected upgraded v1 marker: {marker}");
        assert!(marker.contains("width=2560"));
        assert!(marker.contains("height=1440"));
        assert!(marker.contains("file=mipc28x6.gui:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!marker.contains("prev_file="));
        let _ = fs::remove_dir_all(&dir);

        // Case B: v0.2.0 suite prose marker -> clean remove_ours leaves Override/ intact
        let dir2 = temp_hud_dir("override-legacy-undo");
        let ov2 = dir2.join("Override");
        fs::create_dir_all(&ov2).unwrap();
        fs::write(ov2.join("mipc28x6.gui"), b"V020_HUD").unwrap();
        fs::write(ov2.join("tooltip6X4.gui"), b"V020_TIP").unwrap();
        fs::write(
            ov2.join("kotor-widescreen-files.txt"),
            "Written by KotOR Patcher Suite for 3440x1440. These files are removed by Undo.\r\nmipc28x6.gui\r\ntooltip6X4.gui\r\n",
        )
        .unwrap();

        let store2 = OverrideStore::new(&dir2);
        assert_eq!(store2.status(), OverrideHudStatus::Installed { width: 3440, height: 1440 });
        assert!(store2.remove_ours().unwrap());
        assert!(ov2.is_dir());
        assert!(!ov2.join("mipc28x6.gui").exists());
        assert!(!ov2.join("tooltip6X4.gui").exists());
        assert!(!ov2.join("kotor-widescreen-files.txt").exists());
        assert_eq!(store2.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn override_store_rejects_unsafe_paths_and_handles_corrupt_markers_conservatively() {
        let valid_sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let unsafe_markers: Vec<String> = vec![
            // Path traversal and directory separators in v1 markers
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=../escape.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=..\\escape.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=sub/mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=sub\\mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=foo..bar.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=C:mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=swkotor.exe:{valid_sha}\n"),
            // Path traversal in legacy markers
            "Written by KotOR Widescreen for 1920x1080.\n../escape.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\n..\\escape.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\nsub/mipc28x6.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\n.gui\n".into(),
            // Structurally corrupt / unknown version / bad SHA-256 / empty
            format!("# header\nversion=2\nwidth=1920\nheight=1080\nfile=mipc28x6.gui:{valid_sha}\n"),
            "# header\nversion=1\nwidth=1920\nheight=1080\nfile=mipc28x6.gui:not_a_sha\n".into(),
            "# header\nversion=1\nwidth=0\nheight=1080\nfile=mipc28x6.gui:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n".into(),
            "random unparseable text\n".into(),
            "".into(),
        ];

        for (idx, bad_marker) in unsafe_markers.iter().enumerate() {
            let dir = temp_hud_dir(&format!("override-corrupt-{idx}"));
            let ov = dir.join("Override");
            fs::create_dir_all(&ov).unwrap();
            let escape_target = dir.join("escape.gui");
            fs::write(&escape_target, b"DO_NOT_DELETE").unwrap();
            fs::write(ov.join("mipc28x6.gui"), b"abc").unwrap();
            fs::write(ov.join("kotor-widescreen-files.txt"), bad_marker).unwrap();

            let store = OverrideStore::new(&dir);
            // With an existing managed .gui file, corrupt/unsafe marker reports ForeignConflict
            assert_eq!(
                store.status(),
                OverrideHudStatus::ForeignConflict {
                    files: vec!["mipc28x6.gui".to_string()],
                    has_suite_files: false,
                },
                "case {idx} failed status"
            );
            // Custom apply refuses in pre-flight and never clobbers the .gui file
            assert!(
                store
                    .plan_install(1920, 1080, || Ok(GeneratedHud {
                        hud_bytes: b"NEW".to_vec(),
                        tooltip_bytes: b"TIP".to_vec(),
                    }))
                    .is_err(),
                "case {idx} should refuse custom apply"
            );
            // remove_ours never deletes unverified .gui files or escaped parent targets
            assert!(!store.remove_ours().unwrap(), "case {idx} should not delete anything");
            assert_eq!(fs::read(&escape_target).unwrap(), b"DO_NOT_DELETE");
            assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"abc");

            // Once neither managed .gui file exists, corrupt marker is treated as None and can be removed
            fs::remove_file(ov.join("mipc28x6.gui")).unwrap();
            assert_eq!(store.status(), OverrideHudStatus::None, "case {idx} with no .gui should be None");
            assert!(store.remove_ours().unwrap(), "case {idx} should remove bare corrupt marker");
            assert!(!ov.join("kotor-widescreen-files.txt").exists());
            assert_eq!(fs::read(&escape_target).unwrap(), b"DO_NOT_DELETE");

            // And a bare corrupt marker can also be overwritten cleanly on apply
            fs::write(ov.join("kotor-widescreen-files.txt"), bad_marker).unwrap();
            let plan = store
                .plan_install(1920, 1080, || {
                    Ok(GeneratedHud { hud_bytes: b"abc".to_vec(), tooltip_bytes: b"hello".to_vec() })
                })
                .unwrap();
            store.commit_install(&plan).unwrap();
            assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

            let _ = fs::remove_dir_all(&dir);
        }

        // Non-UTF-8 binary marker garbage behaves identically
        let dir = temp_hud_dir("override-corrupt-binary");
        let ov = dir.join("Override");
        fs::create_dir_all(&ov).unwrap();
        fs::write(ov.join("kotor-widescreen-files.txt"), &[0xFF, 0xFE, 0x00, 0x80]).unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"FOREIGN_TIP").unwrap();
        let store = OverrideStore::new(&dir);
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["tooltip6X4.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert!(!store.remove_ours().unwrap());
        fs::remove_file(ov.join("tooltip6X4.gui")).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(store.remove_ours().unwrap());
        let _ = fs::remove_dir_all(&dir);

        // Case-insensitive valid .GUI filename in legacy marker is accepted
        let dir2 = temp_hud_dir("override-uppercase-gui");
        let ov2 = dir2.join("Override");
        fs::create_dir_all(&ov2).unwrap();
        fs::write(ov2.join("mipc28x6.gui"), b"H").unwrap();
        fs::write(ov2.join("tooltip6X4.gui"), b"T").unwrap();
        fs::write(
            ov2.join("kotor-widescreen-files.txt"),
            "Written by KotOR Widescreen for 1920x1080.\nMIPC28X6.GUI\nTOOLTIP6X4.GUI\n",
        )
        .unwrap();
        let store2 = OverrideStore::new(&dir2);
        assert_eq!(store2.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });
        assert!(store2.remove_ours().unwrap());
        assert_eq!(store2.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn override_store_recovers_from_fresh_install_and_transitional_update_mid_write_crashes() {
        let hud_a = GeneratedHud {
            hud_bytes: b"HUD_1920x1080_BYTES".to_vec(),
            tooltip_bytes: b"TIP_1920x1080_BYTES".to_vec(),
        };
        let hud_b = GeneratedHud {
            hud_bytes: b"HUD_2560x1440_BYTES".to_vec(),
            tooltip_bytes: b"TIP_2560x1440_BYTES".to_vec(),
        };

        // --- Part 1: Fresh-install mid-write crash states (marker written first -> Incomplete, zero lockout) ---
        let dir = temp_hud_dir("override-fresh-crash");
        let store = OverrideStore::new(&dir);
        let plan_a = store.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store.commit_install(&plan_a).unwrap();

        // Simulate crash after placing mipc28x6.gui but before placing tooltip6X4.gui
        fs::remove_file(dir.join("Override/tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );
        // Repairs cleanly with zero foreign-mod lockout
        let repair_plan = store.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store.commit_install(&repair_plan).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Simulate crash right after writing marker before either .gui rename
        fs::remove_file(dir.join("Override/mipc28x6.gui")).unwrap();
        fs::remove_file(dir.join("Override/tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
            }
        );
        assert!(store.remove_ours().unwrap());
        assert_eq!(store.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir);

        // --- Part 2: Fresh-install in-process rename failure rolls back newly placed .gui + marker + .tmp ---
        let dir_rb = temp_hud_dir("override-fresh-rollback");
        let store_rb = OverrideStore::new(&dir_rb);
        let plan_rb = store_rb.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        // Inject a directory collision on the 2nd file between plan and commit so rename #1 succeeds and rename #2 fails
        fs::create_dir_all(dir_rb.join("Override/tooltip6X4.gui")).unwrap();
        assert!(store_rb.commit_install(&plan_rb).is_err());
        // Newly placed mipc28x6.gui, marker, and all .tmp files must be rolled back / cleaned up
        assert!(!dir_rb.join("Override/mipc28x6.gui").exists(), "fresh rollback must remove mipc28x6.gui");
        assert!(!dir_rb.join("Override/kotor-widescreen-files.txt").exists(), "fresh rollback must remove marker");
        let leftovers: Vec<String> = fs::read_dir(dir_rb.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(!leftovers.iter().any(|n| n.ends_with(".tmp")), "leftover .tmp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir_rb);

        // --- Part 3: Two-phase transitional update mid-write crash state (1 new hash + 1 prior hash) ---
        let dir_tr = temp_hud_dir("override-transitional-crash");
        let store_tr = OverrideStore::new(&dir_tr);
        let plan_init = store_tr.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store_tr.commit_install(&plan_init).unwrap();

        // Plan an update to 2560x1440, then force rename #2 (tooltip6X4.gui) to fail so the real
        // transitional marker written by commit_install stays on disk after rename #1 succeeds.
        let plan_upd = store_tr.plan_install(2560, 1440, || Ok(hud_b.clone())).unwrap();
        fs::remove_file(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        fs::create_dir_all(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        assert!(store_tr.commit_install(&plan_upd).is_err());

        // Zero leftover .tmp files even after failed commit
        let leftovers_tr: Vec<String> = fs::read_dir(dir_tr.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(!leftovers_tr.iter().any(|n| n.ends_with(".tmp")), "leftover .tmp files: {leftovers_tr:?}");

        // Restore the prior tooltip6X4.gui bytes in place of the test blocker to represent a hard
        // crash right between renaming mipc28x6.gui (new hash) and tooltip6X4.gui (prior hash).
        fs::remove_dir(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        fs::write(dir_tr.join("Override/tooltip6X4.gui"), &hud_a.tooltip_bytes).unwrap();

        // Marker on disk is transitional (accepted both prior and target hashes) -> NOT ForeignConflict!
        assert_eq!(fs::read(dir_tr.join("Override/mipc28x6.gui")).unwrap(), hud_b.hud_bytes);
        assert_eq!(fs::read(dir_tr.join("Override/tooltip6X4.gui")).unwrap(), hud_a.tooltip_bytes);
        let transitional_marker = fs::read_to_string(dir_tr.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(
            transitional_marker.contains("prev_file="),
            "expected transitional marker with prior hashes: {transitional_marker}"
        );
        assert_eq!(
            store_tr.status(),
            OverrideHudStatus::Incomplete {
                width: 2560,
                height: 1440,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );

        // Save a copy of the crash state to also test remove_ours on the transitional state
        let dir_tr_undo = temp_hud_dir("override-transitional-undo");
        fs::create_dir_all(dir_tr_undo.join("Override")).unwrap();
        for name in ["mipc28x6.gui", "tooltip6X4.gui", "kotor-widescreen-files.txt"] {
            fs::copy(dir_tr.join("Override").join(name), dir_tr_undo.join("Override").join(name)).unwrap();
        }

        // Recovery via apply succeeds cleanly and finalizes to a clean v1 marker without prev_file
        let recover_plan = store_tr.plan_install(2560, 1440, || Ok(hud_b.clone())).unwrap();
        assert_eq!(
            store_tr.commit_install(&recover_plan).unwrap(),
            HudCommit::Installed { width: 2560, height: 1440 }
        );
        assert_eq!(store_tr.status(), OverrideHudStatus::Installed { width: 2560, height: 1440 });
        let final_marker = fs::read_to_string(dir_tr.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(!final_marker.contains("prev_file="), "final marker must drop prev_file: {final_marker}");

        // Recovery via remove_ours removes BOTH the new-hash file and the prior-hash file plus marker
        let store_tr_undo = OverrideStore::new(&dir_tr_undo);
        assert!(store_tr_undo.remove_ours().unwrap());
        assert!(!dir_tr_undo.join("Override/mipc28x6.gui").exists());
        assert!(!dir_tr_undo.join("Override/tooltip6X4.gui").exists());
        assert!(!dir_tr_undo.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(store_tr_undo.status(), OverrideHudStatus::None);

        let _ = fs::remove_dir_all(&dir_tr);
        let _ = fs::remove_dir_all(&dir_tr_undo);
    }

    #[test]
    fn override_store_protects_post_install_foreign_overwrites_on_plan_and_remove() {
        let dir = temp_hud_dir("override-foreign-sha");
        let ov = dir.join("Override");
        let store = OverrideStore::new(&dir);

        let suite_hud = GeneratedHud {
            hud_bytes: b"SUITE_HUD_1920".to_vec(),
            tooltip_bytes: b"SUITE_TIP_1920".to_vec(),
        };
        let plan = store.plan_install(1920, 1080, || Ok(suite_hud.clone())).unwrap();
        store.commit_install(&plan).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });
        assert!(store.status().has_suite_files());

        // Player drops a third-party HUD mod over mipc28x6.gui without deleting the marker
        fs::write(ov.join("mipc28x6.gui"), b"THIRD_PARTY_MOD_HUD").unwrap();

        // Status detects SHA-256 mismatch as ForeignConflict while noting suite files are still present
        let st = store.status();
        assert_eq!(
            st,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: true,
            }
        );
        assert!(st.has_suite_files());

        // Custom-resolution plan_install refuses BEFORE calling generate_hud
        let mut generator_called = false;
        let err = store
            .plan_install(2560, 1440, || {
                generator_called = true;
                Ok(GeneratedHud { hud_bytes: b"NEW".to_vec(), tooltip_bytes: b"NEW".to_vec() })
            })
            .err()
            .expect("custom apply must fail on SHA-256 foreign conflict");
        assert!(!generator_called, "pre-flight conflict must abort before generating HUD bytes");
        assert!(err.contains("mipc28x6.gui"), "error must name conflicting file: {err}");
        assert!(err.contains("another mod"), "error must mention foreign mod: {err}");
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");

        // Built-in HUD plan succeeds even during ForeignConflict and commit removes only verified suite files + marker
        let builtin_plan = store
            .plan_install(1024, 768, || unreachable!("built-in HUD must not invoke generator"))
            .unwrap();
        assert_eq!(
            store.commit_install(&builtin_plan).unwrap(),
            HudCommit::RemovedForBuiltin { width: 1024, height: 768, removed_any: true }
        );

        // Foreign-modified mipc28x6.gui and Override/ dir remain intact; verified tooltip6X4.gui and marker are gone
        assert!(ov.is_dir());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");
        assert!(!ov.join("tooltip6X4.gui").exists());
        assert!(!ov.join("kotor-widescreen-files.txt").exists());

        // Status now reports pure foreign conflict (has_suite_files = false) and remove_ours is a no-op
        let after = store.status();
        assert_eq!(
            after,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert!(!after.has_suite_files());
        assert!(!store.remove_ours().unwrap());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");

        // Direct remove_ours also protects both foreign-modified files while removing suite marker
        fs::remove_file(ov.join("mipc28x6.gui")).unwrap();
        let p2 = store.plan_install(1920, 1080, || Ok(suite_hud.clone())).unwrap();
        store.commit_install(&p2).unwrap();
        fs::write(ov.join("mipc28x6.gui"), b"MOD_A").unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"MOD_B").unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
                has_suite_files: true,
            }
        );
        assert!(store.remove_ours().unwrap());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"MOD_A");
        assert_eq!(fs::read(ov.join("tooltip6X4.gui")).unwrap(), b"MOD_B");
        assert!(!ov.join("kotor-widescreen-files.txt").exists());
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
                has_suite_files: false,
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_store_cleans_up_all_staged_tmp_files_on_marker_or_first_gui_commit_failure() {
        let hud_a = GeneratedHud {
            hud_bytes: b"HUD_1920x1080_BYTES".to_vec(),
            tooltip_bytes: b"TIP_1920x1080_BYTES".to_vec(),
        };
        let hud_b = GeneratedHud {
            hud_bytes: b"HUD_2560x1440_BYTES".to_vec(),
            tooltip_bytes: b"TIP_2560x1440_BYTES".to_vec(),
        };
        let tmp_files = |ov: &Path| -> Vec<String> {
            fs::read_dir(ov)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
                .filter(|n| n.ends_with(".tmp"))
                .collect()
        };

        // 1. Marker commit failure (obstructed by directory) cleans up both staged .gui .tmp files
        //    and the marker .tmp file without placing either .gui file.
        let dir_marker = temp_hud_dir("override-marker-commit-fail");
        let ov_marker = dir_marker.join("Override");
        let store_marker = OverrideStore::new(&dir_marker);
        let plan_marker = store_marker.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        fs::create_dir_all(ov_marker.join("kotor-widescreen-files.txt")).unwrap();
        let err = store_marker.commit_install(&plan_marker).unwrap_err();
        assert!(
            err.contains("Couldn't write kotor-widescreen-files.txt"),
            "unexpected marker commit error: {err}"
        );
        assert!(!ov_marker.join("mipc28x6.gui").exists());
        assert!(!ov_marker.join("tooltip6X4.gui").exists());
        assert!(tmp_files(&ov_marker).is_empty(), "leftover .tmp files: {:?}", tmp_files(&ov_marker));
        let _ = fs::remove_dir_all(&dir_marker);

        // 2. Fresh-install commit failure on the FIRST .gui file rolls back the fresh marker and
        //    deletes both the failing file's .tmp and the second uncommitted .gui .tmp.
        let dir_first = temp_hud_dir("override-first-gui-fresh-fail");
        let ov_first = dir_first.join("Override");
        let store_first = OverrideStore::new(&dir_first);
        let plan_first = store_first.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        fs::create_dir_all(ov_first.join("mipc28x6.gui")).unwrap();
        let err = store_first.commit_install(&plan_first).unwrap_err();
        assert!(
            err.contains("Couldn't write mipc28x6.gui"),
            "unexpected first-gui commit error: {err}"
        );
        assert!(!ov_first.join("kotor-widescreen-files.txt").exists(), "fresh marker must be rolled back");
        assert!(!ov_first.join("tooltip6X4.gui").exists());
        assert!(tmp_files(&ov_first).is_empty(), "leftover .tmp files: {:?}", tmp_files(&ov_first));
        let _ = fs::remove_dir_all(&dir_first);

        // 3. Update commit failure on the FIRST .gui file preserves the transitional marker and
        //    existing tooltip6X4.gui while deleting both uncommitted .gui .tmp files.
        let dir_upd = temp_hud_dir("override-first-gui-update-fail");
        let ov_upd = dir_upd.join("Override");
        let store_upd = OverrideStore::new(&dir_upd);
        let init_plan = store_upd.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store_upd.commit_install(&init_plan).unwrap();

        let upd_plan = store_upd.plan_install(2560, 1440, || Ok(hud_b.clone())).unwrap();
        fs::remove_file(ov_upd.join("mipc28x6.gui")).unwrap();
        fs::create_dir_all(ov_upd.join("mipc28x6.gui")).unwrap();
        let err = store_upd.commit_install(&upd_plan).unwrap_err();
        assert!(
            err.contains("Couldn't write mipc28x6.gui"),
            "unexpected update first-gui commit error: {err}"
        );
        assert!(
            fs::read_to_string(ov_upd.join("kotor-widescreen-files.txt"))
                .unwrap()
                .contains("prev_file="),
            "transitional marker must remain on update commit failure"
        );
        assert_eq!(fs::read(ov_upd.join("tooltip6X4.gui")).unwrap(), hud_a.tooltip_bytes);
        assert!(tmp_files(&ov_upd).is_empty(), "leftover .tmp files: {:?}", tmp_files(&ov_upd));
        let _ = fs::remove_dir_all(&dir_upd);
    }
}
