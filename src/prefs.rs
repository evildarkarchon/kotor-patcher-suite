//! Per-user persistent state resolved once from `APPDATA` → `XDG_CONFIG_HOME` → `HOME/.config`
//! under `kotor-patcher-suite/` (with legacy `kotor-widescreen/` fallback strictly scoped to
//! **Patch History** and **Driver Undo Snapshot**):
//! - `last-game-dir.txt`: remembered **Game Installation** path
//! - `play-with.txt`: optional Stability **Patch** slugs included in **Apply Suite**
//! - `history.txt`: canonical UTC **Patch History** for **Crash Report** correlation
//! - `nvidia-undo.txt`: **Driver Undo Snapshot** paths exposed via [`UserPrefs::driver_undo_paths`]
//!   for `crate::nvidia` (keeping `prefs` acyclic)
//!
//! ## Durability boundary
//!
//! - **Tolerant convenience settings (`last-game-dir.txt`, `play-with.txt`)**: loads degrade
//!   tolerantly on missing, unreadable, UTF-8 BOM-prefixed, unknown, or non-stability entries so
//!   minor issues never block opening a **Game Installation**. Writes persist atomically via a
//!   sibling `.tmp` file + `sync_all` + `rename` (cleaning up `.tmp` on failure), skip disk writes
//!   when existing bytes already match canonical BOM-free UTF-8, and prune unknown/non-stability
//!   slugs on save.
//! - **Fail-closed durable state (`history.txt`, `nvidia-undo.txt`, `swkotor.ini`)**: **Patch
//!   History** appends flush with `sync_all` and fail closed on any non-`NotFound` read or UTF-8
//!   error so existing entries are never silently treated as empty; **Driver Undo Snapshot**
//!   (`crate::nvidia`, ADR-0004) uses staged `.tmp` writes and strict fail-closed parsing; and
//!   `swkotor.ini` (`crate::ini`, ADR-0005) uses fail-closed pre-flight planning with one-time
//!   **Stock Backup** and atomic replacement.

use crate::patch::PatchId;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const APP_DIR_NAME: &str = "kotor-patcher-suite";
const LEGACY_DIR_NAME: &str = "kotor-widescreen";
const LAST_GAME_DIR_FILE: &str = "last-game-dir.txt";
const SUITE_STABILITY_FILE: &str = "play-with.txt";
const HISTORY_FILE: &str = "history.txt";
const DRIVER_UNDO_FILE: &str = "nvidia-undo.txt";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Primary and optional legacy file paths for the **Driver Undo Snapshot** (`nvidia-undo.txt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverUndoPaths {
    pub primary: PathBuf,
    pub legacy: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PrefsStore {
    Directory {
        dir: PathBuf,
        legacy_dir: Option<PathBuf>,
    },
    Unavailable,
    Ephemeral,
}

/// Scoped per-user settings store (`last-game-dir.txt`, `play-with.txt`, **Patch History**, and
/// **Driver Undo Snapshot** paths) backed by a real config folder, a test directory, or an
/// ephemeral no-op.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPrefs {
    store: PrefsStore,
}

impl UserPrefs {
    /// Opens the per-user settings store in the platform config directory
    /// (`kotor-patcher-suite/` with optional legacy `kotor-widescreen/` lookup support for
    /// **Patch History** and **Driver Undo Snapshot**).
    pub fn default_user() -> Self {
        let store = match platform_config_base() {
            Some(base) => PrefsStore::Directory {
                dir: base.join(APP_DIR_NAME),
                legacy_dir: Some(base.join(LEGACY_DIR_NAME)),
            },
            None => PrefsStore::Unavailable,
        };
        Self { store }
    }

    /// Opens a settings store rooted at an explicit directory (e.g. a temporary test folder).
    #[allow(dead_code)] // Consumed by tests and injected callers
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { store: PrefsStore::Directory { dir: dir.into(), legacy_dir: None } }
    }

    /// Attaches a legacy settings directory (e.g. `kotor-widescreen/`) for **Patch History**
    /// fallback merging and **Driver Undo Snapshot** lookup/cleanup. Legacy fallback does not apply
    /// to `last-game-dir.txt` or `play-with.txt`. No-op for ephemeral or unavailable stores.
    #[allow(dead_code)] // Consumed by tests and injected callers
    pub fn with_legacy_dir(mut self, legacy_dir: impl Into<PathBuf>) -> Self {
        if let PrefsStore::Directory { legacy_dir: slot, .. } = &mut self.store {
            *slot = Some(legacy_dir.into());
        }
        self
    }

    /// Creates an ephemeral no-op settings store (e.g. for `--screenshot` runs) that loads empty
    /// defaults, succeeds on all saves without touching disk, and returns `None` for
    /// **Patch History** and **Driver Undo Snapshot** paths.
    pub fn ephemeral() -> Self {
        Self { store: PrefsStore::Ephemeral }
    }

    /// Loads the remembered **Game Installation** path from `last-game-dir.txt`.
    pub fn load_last_game_dir(&self) -> Option<String> {
        let PrefsStore::Directory { dir, .. } = &self.store else {
            return None;
        };
        read_trimmed_non_empty(&dir.join(LAST_GAME_DIR_FILE))
    }

    /// Best-effort remembers a **Game Installation** path in `last-game-dir.txt` via atomic
    /// replacement (skipping disk writes when already byte-identical). Blank inputs are ignored and
    /// I/O failures remain non-fatal.
    pub fn save_last_game_dir(&self, dir: &str) {
        let PrefsStore::Directory { dir: root, .. } = &self.store else {
            return;
        };
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let _ = write_settings_file(root, LAST_GAME_DIR_FILE, trimmed);
        }
    }

    /// Loads Stability **Patch** opt-ins for **Apply Suite** from `play-with.txt`, returned in
    /// canonical [`PatchId::STABILITY`] order and deduplicated. Unknown, blank, and non-stability
    /// lines are ignored.
    pub fn load_suite_stability_patches(&self) -> Vec<PatchId> {
        let PrefsStore::Directory { dir: root, .. } = &self.store else {
            return Vec::new();
        };
        let Ok(raw) = fs::read_to_string(root.join(SUITE_STABILITY_FILE)) else {
            return Vec::new();
        };
        let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let slugs: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        PatchId::STABILITY
            .iter()
            .copied()
            .filter(|id| slugs.iter().any(|s| *s == id.meta().slug))
            .collect()
    }

    /// Persists canonical, deduplicated Stability **Patch** slugs for **Apply Suite** to
    /// `play-with.txt` via atomic replacement (skipping disk writes when already byte-identical and
    /// pruning unknown or non-stability entries). Returns `Ok(())` as a no-op in ephemeral mode,
    /// and `Err` when the settings folder is unavailable or unwritable.
    pub fn save_suite_stability_patches(&self, patches: &[PatchId]) -> Result<(), String> {
        let root = match &self.store {
            PrefsStore::Ephemeral => return Ok(()),
            PrefsStore::Unavailable => {
                return Err("No per-user settings folder available on this system.".into());
            }
            PrefsStore::Directory { dir, .. } => dir,
        };
        let slugs: Vec<&'static str> = PatchId::STABILITY
            .iter()
            .copied()
            .filter(|id| patches.contains(id))
            .map(|id| id.meta().slug)
            .collect();
        write_settings_file(root, SUITE_STABILITY_FILE, &slugs.join("\n"))
    }

    /// Returns a scoped **Patch History** store (with legacy history attached when configured),
    /// or `None` in ephemeral mode or when no config directory exists.
    pub fn patch_history(&self) -> Option<PatchHistory> {
        let PrefsStore::Directory { dir, legacy_dir } = &self.store else {
            return None;
        };
        let mut store = PatchHistory::at(dir.join(HISTORY_FILE));
        if let Some(legacy) = legacy_dir.as_ref() {
            store = store.with_legacy(legacy.join(HISTORY_FILE));
        }
        Some(store)
    }

    /// Returns primary and optional legacy **Driver Undo Snapshot** paths (`nvidia-undo.txt`),
    /// or `None` in ephemeral mode or when no config directory exists.
    pub fn driver_undo_paths(&self) -> Option<DriverUndoPaths> {
        let PrefsStore::Directory { dir, legacy_dir } = &self.store else {
            return None;
        };
        Some(DriverUndoPaths {
            primary: dir.join(DRIVER_UNDO_FILE),
            legacy: legacy_dir.as_ref().map(|d| d.join(DRIVER_UNDO_FILE)),
        })
    }
}

fn read_trimmed_non_empty(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn write_settings_file(dir: &Path, name: &str, content: &str) -> Result<(), String> {
    let path = dir.join(name);
    let bytes = content.as_bytes();
    if fs::read(&path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if !dir.as_os_str().is_empty() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't create settings folder: {e}"))?;
    }
    let parent = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    write_atomic_in_dir(parent, name, bytes, |e| format!("Couldn't save {name}: {e}"))
}

fn write_atomic_in_dir(
    dir: &Path,
    target_name: &str,
    bytes: &[u8],
    format_err: impl FnOnce(std::io::Error) -> String,
) -> Result<(), String> {
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{target_name}.{pid}.{seq}.tmp"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format_err(e)),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format_err(e));
    }

    let dst = dir.join(target_name);
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(format_err(e));
    }
    Ok(())
}

fn platform_config_base() -> Option<PathBuf> {
    let non_empty = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    non_empty("APPDATA")
        .or_else(|| non_empty("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| non_empty("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// Second-precision calendar date and time.
///
/// The type itself is timezone-agnostic; callers distinguish UTC vs. host-local wall-clock
/// values through explicit `*_utc` / `*_local` methods and [`crate::diagnose::HostEnv`]
/// conversions (`local_to_utc` / `utc_to_local`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    /// Returns the current system UTC timestamp at second precision on all platforms.
    pub fn now_utc() -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::from_unix_secs(secs).unwrap_or(Self {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        })
    }

    /// Converts Unix epoch seconds (UTC) into a UTC calendar date and time.
    pub fn from_unix_secs(secs: i64) -> Option<Self> {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let z = days.checked_add(719_468)?;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        if !(0..=9999).contains(&y) {
            return None;
        }
        Some(Self {
            year: y as u16,
            month: m as u8,
            day: d as u8,
            hour: (rem / 3600) as u8,
            minute: ((rem % 3600) / 60) as u8,
            second: (rem % 60) as u8,
        })
    }

    /// Validates this calendar date/time and converts it to Unix epoch seconds (treating fields as UTC).
    pub fn to_unix_secs(self) -> Option<i64> {
        if !(1..=12).contains(&self.month)
            || self.day == 0
            || self.day > days_in_month(self.year, self.month)
            || self.hour >= 24
            || self.minute >= 60
            || self.second >= 60
        {
            return None;
        }
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = if self.month > 2 { i64::from(self.month) - 3 } else { i64::from(self.month) + 9 };
        let doy = (153 * mp + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        let time = i64::from(self.hour) * 3600 + i64::from(self.minute) * 60 + i64::from(self.second);
        days.checked_mul(86_400)?.checked_add(time)
    }

    /// Shifts this timestamp by `minutes` (positive or negative).
    #[cfg(test)]
    pub fn add_minutes(self, minutes: i32) -> Option<Self> {
        let secs = self.to_unix_secs()?.checked_add(i64::from(minutes) * 60)?;
        Self::from_unix_secs(secs)
    }

    /// Parses canonical UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ` or with fractional seconds `...[.fff]Z`).
    pub fn parse_utc(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let body = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
        let base = match body.split_once('.') {
            Some((prefix, frac)) => {
                if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                prefix
            }
            None => body,
        };
        parse_ymd_hms(base, b'T')
    }

    /// Parses an untagged legacy host-local wall-clock timestamp (`YYYY-MM-DD HH:MM:SS`).
    ///
    /// Callers must convert the returned value to UTC via `HostEnv::local_to_utc` before
    /// comparing or sorting against canonical UTC timestamps.
    pub fn parse_legacy_local(raw: &str) -> Option<Self> {
        parse_ymd_hms(raw.trim(), b' ')
    }

    /// Formats a UTC `DateTime` as canonical ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`).
    pub fn format_utc(self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Formats a host-local `DateTime` (converted via `HostEnv::utc_to_local`) as
    /// `YYYY-MM-DD HH:MM:SS`, matching Windows Event Viewer.
    pub fn format_local(self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Formats a UTC `DateTime` as explicitly labeled UTC (`YYYY-MM-DD HH:MM:SS UTC`) when
    /// host-local timezone conversion is unavailable.
    pub fn format_utc_display(self) -> String {
        format!("{} UTC", self.format_local())
    }
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap =
                (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn parse_ymd_hms(s: &str, sep: u8) -> Option<DateTime> {
    let b = s.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || b[10] != sep || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let dt = DateTime {
        year: parse_ascii_int(&s[0..4])?,
        month: parse_ascii_int(&s[5..7])?,
        day: parse_ascii_int(&s[8..10])?,
        hour: parse_ascii_int(&s[11..13])?,
        minute: parse_ascii_int(&s[14..16])?,
        second: parse_ascii_int(&s[17..19])?,
    };
    dt.to_unix_secs()?;
    Some(dt)
}

fn parse_ascii_int<T: std::str::FromStr>(s: &str) -> Option<T> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// A parsed **Patch History** entry normalized to UTC.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoryEntry {
    utc: DateTime,
    summary: String,
}

/// Chronologically sorted UTC **Patch History** loaded into memory for **Crash Report** correlation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedPatchHistory {
    entries: Vec<HistoryEntry>,
}

impl LoadedPatchHistory {
    /// Returns the active **Patch** and **Override HUD** summary at or immediately before `utc`.
    pub fn state_at(&self, utc: DateTime) -> Option<&str> {
        let idx = self.entries.partition_point(|e| e.utc <= utc);
        if idx == 0 {
            None
        } else {
            Some(self.entries[idx - 1].summary.as_str())
        }
    }
}

/// Persistent **Patch History** store shared by **Game Installation** writes and **Crash Report** lookups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchHistory {
    primary: PathBuf,
    legacy: Option<PathBuf>,
}

impl From<PathBuf> for PatchHistory {
    fn from(path: PathBuf) -> Self {
        Self::at(path)
    }
}

impl PatchHistory {
    /// Opens the per-user **Patch History** store (`kotor-patcher-suite/history.txt` with
    /// legacy `kotor-widescreen/history.txt` lookup support).
    pub fn default_user() -> Option<Self> {
        UserPrefs::default_user().patch_history()
    }

    /// Opens a **Patch History** store backed by an explicit file path (e.g. for tests).
    pub fn at(primary: impl Into<PathBuf>) -> Self {
        Self { primary: primary.into(), legacy: None }
    }

    /// Attaches a legacy **Patch History** file (e.g. `kotor-widescreen/history.txt`) to merge
    /// chronologically on read.
    pub fn with_legacy(mut self, legacy: impl Into<PathBuf>) -> Self {
        self.legacy = Some(legacy.into());
        self
    }

    /// Records `summary` at the current UTC time if it differs from the most recent entry.
    pub fn record(&self, summary: &str) -> Result<(), String> {
        self.record_at(DateTime::now_utc(), summary)
    }

    /// Records `summary` at the specified UTC timestamp if it differs from the most recent entry.
    ///
    /// Appends durably (`sync_all`) and fails closed on any non-`NotFound` read or UTF-8 error
    /// so unreadable or locked **Patch History** files are never silently treated as empty.
    pub fn record_at(&self, utc: DateTime, summary: &str) -> Result<(), String> {
        let old = match fs::read_to_string(&self.primary) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Couldn't read {}: {e}", self.primary.display())),
        };
        let body = old.strip_prefix('\u{feff}').unwrap_or(&old);
        let last_summary = body
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .and_then(|l| l.split_once('\t'))
            .map(|(_, s)| s);
        if last_summary == Some(summary) {
            return Ok(());
        }
        if let Some(dir) = self.primary.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Couldn't create Patch History folder {}: {e}", dir.display()))?;
        }
        let prefix = if !old.is_empty() && !old.ends_with('\n') { "\n" } else { "" };
        let line = format!("{prefix}{}\t{summary}\n", utc.format_utc());
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.primary)
            .and_then(|mut h| {
                h.write_all(line.as_bytes())?;
                h.sync_all()
            })
            .map_err(|e| format!("Couldn't append {}: {e}", self.primary.display()))
    }

    /// Loads and chronologically sorts all parseable **Patch History** entries in UTC.
    ///
    /// Legacy entries are loaded before primary entries and sorted stably so timestamp ties
    /// resolve in favor of the primary store (and later lines within a file).
    pub fn load(&self, mut local_to_utc: impl FnMut(DateTime) -> Option<DateTime>) -> LoadedPatchHistory {
        let mut entries = Vec::new();
        if let Some(legacy) = &self.legacy
            && legacy != &self.primary
            && let Ok(text) = fs::read_to_string(legacy)
        {
            parse_history_lines(&text, &mut local_to_utc, &mut entries);
        }
        if let Ok(text) = fs::read_to_string(&self.primary) {
            parse_history_lines(&text, &mut local_to_utc, &mut entries);
        }
        entries.sort_by_key(|e| e.utc);
        LoadedPatchHistory { entries }
    }
}

fn parse_history_lines(
    text: &str,
    local_to_utc: &mut impl FnMut(DateTime) -> Option<DateTime>,
    out: &mut Vec<HistoryEntry>,
) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let Some((raw_stamp, summary)) = line.split_once('\t') else {
            continue;
        };
        let stamp = raw_stamp.trim();
        let utc = if stamp.ends_with('Z') || stamp.ends_with('z') {
            DateTime::parse_utc(stamp)
        } else {
            DateTime::parse_legacy_local(stamp).and_then(&mut *local_to_utc)
        };
        if let Some(utc) = utc {
            out.push(HistoryEntry { utc, summary: summary.to_string() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-prefs-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_files_in(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    fn backdate_mtime(path: &Path) -> std::time::SystemTime {
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(past).unwrap();
        fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn patch_history_records_canonical_utc_and_deduplicates_across_format_transitions() {
        let dir = temp_dir("record-utc");
        let path = dir.join("history.txt");

        // Seed with a legacy untagged local-time entry (without trailing newline to test boundary safety).
        fs::write(&path, "2026-11-25 10:00:00\tPazaak patches").unwrap();

        let history = PatchHistory::at(&path);

        // Recording the same summary across the legacy -> UTC format transition is deduplicated.
        let t1 = DateTime::from_unix_secs(1_795_663_565).unwrap();
        assert_eq!(t1.format_utc(), "2026-11-26T03:26:05Z");
        assert_eq!(DateTime::from_unix_secs(0).unwrap().format_utc(), "1970-01-01T00:00:00Z");

        history.record_at(t1, "Pazaak patches").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "2026-11-25 10:00:00\tPazaak patches");

        // Recording a changed summary appends a canonical UTC entry on a new line.
        history.record_at(t1, "Widescreen; Pazaak patches").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "2026-11-25 10:00:00\tPazaak patches\n2026-11-26T03:26:05Z\tWidescreen; Pazaak patches\n"
        );

        // Consecutive duplicate canonical UTC entry is skipped.
        let t2 = DateTime::from_unix_secs(1_795_663_625).unwrap();
        history.record_at(t2, "Widescreen; Pazaak patches").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "2026-11-25 10:00:00\tPazaak patches\n2026-11-26T03:26:05Z\tWidescreen; Pazaak patches\n"
        );

        // Live `record()` writes canonical UTC (`YYYY-MM-DDTHH:MM:SSZ`).
        history.record("nothing on (original game)").unwrap();
        let final_text = fs::read_to_string(&path).unwrap();
        let last_line = final_text.lines().last().unwrap();
        let (stamp, summary) = last_line.split_once('\t').unwrap();
        assert_eq!(summary, "nothing on (original game)");
        assert!(stamp.ends_with('Z'), "expected canonical UTC stamp ending with Z, got {stamp}");
        assert_eq!(stamp.len(), 20, "expected YYYY-MM-DDTHH:MM:SSZ, got {stamp}");
        assert_eq!(&stamp[10..11], "T");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_history_correlates_mixed_utc_and_legacy_local_entries_across_timezones() {
        let dir = temp_dir("mixed-tz");
        let path = dir.join("history.txt");
        fs::write(
            &path,
            concat!(
                "2026-11-25 18:00:00\tLegacy state\n",
                "2026-11-26T00:00:00Z\tUTC state\n",
                "not-a-valid-line\n",
                "2026-02-30 12:00:00\tInvalid date ignored\n",
            ),
        )
        .unwrap();
        let history = PatchHistory::at(&path);

        // UTC-8: local 2026-11-25 18:00:00 == 2026-11-26T02:00:00Z (after UTC state).
        let pst = history.load(|local| local.add_minutes(480));
        assert_eq!(pst.state_at(DateTime::parse_utc("2026-11-25T23:59:59Z").unwrap()), None);
        assert_eq!(
            pst.state_at(DateTime::parse_utc("2026-11-26T01:00:00Z").unwrap()),
            Some("UTC state")
        );
        assert_eq!(
            pst.state_at(DateTime::parse_utc("2026-11-26T02:00:00Z").unwrap()),
            Some("Legacy state")
        );

        // UTC+9: local 2026-11-25 18:00:00 == 2026-11-25T09:00:00Z (before UTC state).
        let jst = history.load(|local| local.add_minutes(-540));
        assert_eq!(jst.state_at(DateTime::parse_utc("2026-11-25T08:59:59Z").unwrap()), None);
        assert_eq!(
            jst.state_at(DateTime::parse_utc("2026-11-25T09:00:00Z").unwrap()),
            Some("Legacy state")
        );
        assert_eq!(
            jst.state_at(DateTime::parse_utc("2026-11-25T23:59:59Z").unwrap()),
            Some("Legacy state")
        );
        assert_eq!(
            jst.state_at(DateTime::parse_utc("2026-11-26T00:00:00Z").unwrap()),
            Some("UTC state")
        );

        // Leap vs non-leap midnight rollover check across UTC+9.
        let leap_path = dir.join("leap.txt");
        fs::write(&leap_path, "2024-03-01 01:30:00\tLeap\n2026-03-01 01:30:00\tNon-leap\n").unwrap();
        let leap_history = PatchHistory::at(&leap_path).load(|local| local.add_minutes(-540));
        assert_eq!(
            leap_history.state_at(DateTime::parse_utc("2024-02-29T16:30:00Z").unwrap()),
            Some("Leap")
        );
        assert_eq!(
            leap_history.state_at(DateTime::parse_utc("2026-02-28T16:30:00Z").unwrap()),
            Some("Non-leap")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_history_merges_legacy_and_primary_chronologically_with_stable_tie_ordering() {
        let dir = temp_dir("merge-legacy");
        let legacy = dir.join("kotor-widescreen-history.txt");
        let primary = dir.join("kotor-patcher-suite-history.txt");

        // Under UTC-8:
        //   2026-11-20 10:00:00 local == 2026-11-20T18:00:00Z
        //   2026-11-22 10:00:00 local == 2026-11-22T18:00:00Z
        fs::write(
            &legacy,
            concat!(
                "2026-11-20 10:00:00\tLegacy widescreen only\n",
                "2026-11-22 10:00:00\tLegacy tie entry\n",
            ),
        )
        .unwrap();
        fs::write(
            &primary,
            concat!(
                "2026-11-21T12:00:00Z\tPrimary earlier entry\n",
                "2026-11-22T18:00:00Z\tPrimary tie winner\n",
                "2026-11-25T05:00:00Z\tFirst at same instant\n",
                "2026-11-25T05:00:00Z\tSecond at same instant\n",
            ),
        )
        .unwrap();

        let utc_minus_8 = |local: DateTime| local.add_minutes(480);
        let merged = PatchHistory::at(&primary).with_legacy(&legacy).load(utc_minus_8);

        // Pre-upgrade crash still correlates against legacy file even when primary exists.
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-20T19:00:00Z").unwrap()),
            Some("Legacy widescreen only")
        );
        // Chronological interleaving picks primary entry between legacy entries.
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-21T15:00:00Z").unwrap()),
            Some("Primary earlier entry")
        );
        // Timestamp tie between legacy and primary resolves stably in favor of primary.
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-22T18:00:00Z").unwrap()),
            Some("Primary tie winner")
        );
        // Timestamp tie within the same file resolves stably in favor of the later line.
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-25T05:00:00Z").unwrap()),
            Some("Second at same instant")
        );

        // Legacy-only lookup (primary does not exist yet) still correlates.
        let missing_primary = dir.join("missing-primary.txt");
        let legacy_only = PatchHistory::at(&missing_primary).with_legacy(&legacy).load(utc_minus_8);
        assert_eq!(
            legacy_only.state_at(DateTime::parse_utc("2026-11-20T18:00:00Z").unwrap()),
            Some("Legacy widescreen only")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_history_records_bare_relative_filename() {
        const CHILD_ENV: &str = "KOTOR_PREFS_BARE_RELATIVE_CHILD";
        let t1 = DateTime::from_unix_secs(1_795_663_565).unwrap();
        let t2 = DateTime::from_unix_secs(1_795_663_625).unwrap();

        if std::env::var_os(CHILD_ENV).is_some() {
            let history = PatchHistory::at("history.txt");
            history.record_at(t1, "Large Address Aware").unwrap();
            history.record_at(t2, "Large Address Aware").unwrap();
            history.record_at(t2, "Widescreen; Large Address Aware").unwrap();
            return;
        }

        let dir = temp_dir("bare-relative");
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args(["--exact", "prefs::tests::patch_history_records_bare_relative_filename"])
            .env(CHILD_ENV, "1")
            .current_dir(&dir)
            .output()
            .unwrap();

        let written = fs::read_to_string(dir.join("history.txt")).ok();
        let _ = fs::remove_dir_all(&dir);

        assert!(
            output.status.success(),
            "bare-relative child test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(
            written.as_deref(),
            Some("2026-11-26T03:26:05Z\tLarge Address Aware\n2026-11-26T03:27:05Z\tWidescreen; Large Address Aware\n")
        );
    }

    #[test]
    fn patch_history_record_at_treats_not_found_as_empty_and_fails_closed_on_read_errors() {
        let dir = temp_dir("history-fail-closed");
        let t = DateTime::from_unix_secs(1_795_663_565).unwrap();

        // 1. Missing file inside a non-existent directory (NotFound) is treated as empty.
        let nested_path = dir.join("nested").join("history.txt");
        let nested_history = PatchHistory::at(&nested_path);
        nested_history.record_at(t, "Large Address Aware").unwrap();
        assert_eq!(
            fs::read_to_string(&nested_path).unwrap(),
            "2026-11-26T03:26:05Z\tLarge Address Aware\n"
        );

        // 2. Invalid UTF-8 bytes fail closed without modifying or appending to the file.
        let invalid_utf8_path = dir.join("invalid-utf8.txt");
        let corrupt_bytes = [0xFFu8, 0xFE, b'\t', b'b', b'a', b'd'];
        fs::write(&invalid_utf8_path, corrupt_bytes).unwrap();
        let err = PatchHistory::at(&invalid_utf8_path)
            .record_at(t, "Widescreen")
            .unwrap_err();
        assert!(
            err.contains("invalid-utf8.txt"),
            "expected error to reference failing Patch History path, got: {err}"
        );
        assert_eq!(fs::read(&invalid_utf8_path).unwrap(), corrupt_bytes);

        // 3. Directory occupying history.txt fails closed and remains untouched.
        let dir_obstructed_path = dir.join("dir-history.txt");
        fs::create_dir(&dir_obstructed_path).unwrap();
        let dir_err = PatchHistory::at(&dir_obstructed_path)
            .record_at(t, "Widescreen")
            .unwrap_err();
        assert!(
            dir_err.contains("dir-history.txt"),
            "expected error to reference obstructed Patch History path, got: {dir_err}"
        );
        assert!(dir_obstructed_path.is_dir());

        // 4. Locked / unreadable existing file fails closed without modifying its contents.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let locked_path = dir.join("locked-history.txt");
            let original = "2026-11-25T12:00:00Z\tOriginal state\n";
            fs::write(&locked_path, original).unwrap();
            let _lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&locked_path)
                .unwrap();
            let lock_err = PatchHistory::at(&locked_path)
                .record_at(t, "Widescreen")
                .unwrap_err();
            assert!(
                lock_err.contains("locked-history.txt"),
                "expected error to reference locked Patch History path, got: {lock_err}"
            );
            drop(_lock);
            assert_eq!(fs::read_to_string(&locked_path).unwrap(), original);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_history_load_retains_first_entry_from_bom_prefixed_primary_and_legacy_files() {
        let dir = temp_dir("history-bom");
        let legacy = dir.join("legacy-history.txt");
        let primary = dir.join("primary-history.txt");

        // Under UTC-8: 2026-11-20 10:00:00 local == 2026-11-20T18:00:00Z
        fs::write(
            &legacy,
            "\u{feff}2026-11-20 10:00:00\tLegacy BOM first\n2026-11-20 12:00:00\tLegacy second\n",
        )
        .unwrap();
        fs::write(
            &primary,
            "\u{feff}2026-11-21T08:00:00Z\tPrimary BOM first\n2026-11-22T08:00:00Z\tPrimary second\n",
        )
        .unwrap();

        let utc_minus_8 = |local: DateTime| local.add_minutes(480);
        let merged = PatchHistory::at(&primary).with_legacy(&legacy).load(utc_minus_8);

        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-20T17:59:59Z").unwrap()),
            None
        );
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-20T18:00:00Z").unwrap()),
            Some("Legacy BOM first")
        );
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-20T20:00:00Z").unwrap()),
            Some("Legacy second")
        );
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-21T08:00:00Z").unwrap()),
            Some("Primary BOM first")
        );
        assert_eq!(
            merged.state_at(DateTime::parse_utc("2026-11-22T08:00:00Z").unwrap()),
            Some("Primary second")
        );

        // Single-entry BOM-prefixed file deduplicates identical summaries and appends changed ones.
        let single_bom = dir.join("single-bom-history.txt");
        let seeded = "\u{feff}2026-11-21T08:00:00Z\tOnly BOM entry\n";
        fs::write(&single_bom, seeded).unwrap();
        let history = PatchHistory::at(&single_bom);
        let t1 = DateTime::parse_utc("2026-11-21T09:00:00Z").unwrap();
        let t2 = DateTime::parse_utc("2026-11-21T10:00:00Z").unwrap();
        history.record_at(t1, "Only BOM entry").unwrap();
        assert_eq!(fs::read_to_string(&single_bom).unwrap(), seeded);
        history.record_at(t2, "Updated entry").unwrap();

        let reloaded = history.load(Some);
        assert_eq!(
            reloaded.state_at(DateTime::parse_utc("2026-11-21T08:00:00Z").unwrap()),
            Some("Only BOM entry")
        );
        assert_eq!(reloaded.state_at(t2), Some("Updated entry"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_in_dir_round_trips_last_game_dir_ignores_blanks_and_is_non_fatal_when_unwritable() {
        let dir = temp_dir("user-prefs-last-dir");
        let nested = dir.join("config").join("suite");
        let prefs = UserPrefs::in_dir(&nested);

        assert_eq!(prefs.load_last_game_dir(), None);

        // Blank inputs are ignored and must not create the settings folder.
        prefs.save_last_game_dir("");
        prefs.save_last_game_dir("   \t\r\n  ");
        assert!(!nested.exists(), "blank save must not create settings directory");
        assert_eq!(prefs.load_last_game_dir(), None);

        // Trimmed path round-trips through last-game-dir.txt.
        prefs.save_last_game_dir("  C:\\Games\\KotOR  \n");
        assert_eq!(prefs.load_last_game_dir().as_deref(), Some("C:\\Games\\KotOR"));
        assert_eq!(
            fs::read_to_string(nested.join("last-game-dir.txt")).unwrap(),
            "C:\\Games\\KotOR"
        );

        // Unwritable path (blocked by a regular file) fails silently and leaves blocker untouched.
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, "blocker").unwrap();
        let blocked = UserPrefs::in_dir(blocker.join("suite"));
        blocked.save_last_game_dir("C:\\Games\\KotOR");
        assert_eq!(blocked.load_last_game_dir(), None);
        assert_eq!(fs::read_to_string(&blocker).unwrap(), "blocker");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_suite_stability_patches_canonicalize_deduplicate_filter_and_error_when_unwritable() {
        let dir = temp_dir("user-prefs-stability");
        let cfg = dir.join("suite");
        let prefs = UserPrefs::in_dir(&cfg);

        // Missing file loads empty.
        assert_eq!(prefs.load_suite_stability_patches(), Vec::new());

        // Tolerantly ignores blanks, duplicates, unknown lines, and non-stability patch slugs,
        // returning PatchId::STABILITY entries in canonical order.
        fs::create_dir_all(&cfg).unwrap();
        fs::write(
            cfg.join("play-with.txt"),
            concat!(
                "\u{feff}movies-keep-screen\n",
                "\n",
                "resolution-gate\n",
                "alternate-first-turn\n",
                "unknown-slug\n",
                "large-address-aware\n",
                "movies-keep-screen\n",
                "  release-held-keys  \r\n",
            ),
        )
        .unwrap();
        assert_eq!(
            prefs.load_suite_stability_patches(),
            vec![
                PatchId::LargeAddressAware,
                PatchId::ReleaseHeldKeys,
                PatchId::MoviesKeepScreen,
            ]
        );

        // Saving persists canonical, deduplicated stability slugs to play-with.txt.
        prefs
            .save_suite_stability_patches(&[
                PatchId::MoviesKeepScreen,
                PatchId::ResolutionGate,
                PatchId::LargeAddressAware,
                PatchId::MoviesKeepScreen,
            ])
            .unwrap();
        assert_eq!(
            fs::read_to_string(cfg.join("play-with.txt")).unwrap(),
            "large-address-aware\nmovies-keep-screen"
        );
        assert_eq!(
            prefs.load_suite_stability_patches(),
            vec![PatchId::LargeAddressAware, PatchId::MoviesKeepScreen]
        );

        // Saving an empty slice clears play-with.txt cleanly.
        prefs.save_suite_stability_patches(&[]).unwrap();
        assert_eq!(fs::read_to_string(cfg.join("play-with.txt")).unwrap(), "");
        assert_eq!(prefs.load_suite_stability_patches(), Vec::new());

        // Unwritable settings folder (blocked by regular file) returns Err.
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, "blocker").unwrap();
        let blocked = UserPrefs::in_dir(blocker.join("suite"));
        assert!(blocked.save_suite_stability_patches(&[PatchId::LargeAddressAware]).is_err());

        // Unwritable play-with.txt target (occupied by a directory) also returns Err.
        let dir_target = dir.join("dir-target");
        fs::create_dir_all(dir_target.join("play-with.txt")).unwrap();
        let blocked_file = UserPrefs::in_dir(&dir_target);
        assert!(blocked_file.save_suite_stability_patches(&[PatchId::LargeAddressAware]).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_settings_writes_skip_byte_identical_noops_normalize_bom_and_leave_no_tmp_files() {
        let dir = temp_dir("user-prefs-atomic-noop-bom");
        let cfg = dir.join("suite");
        let prefs = UserPrefs::in_dir(&cfg);

        // --- last-game-dir.txt ---
        let last_dir_path = cfg.join(LAST_GAME_DIR_FILE);
        prefs.save_last_game_dir("C:\\Games\\KotOR");
        assert_eq!(fs::read(&last_dir_path).unwrap(), b"C:\\Games\\KotOR");
        assert!(tmp_files_in(&cfg).is_empty());

        // Byte-identical save skips disk writes (backdated mtime stays unchanged).
        let before = backdate_mtime(&last_dir_path);
        prefs.save_last_game_dir("  C:\\Games\\KotOR \r\n");
        assert_eq!(fs::metadata(&last_dir_path).unwrap().modified().unwrap(), before);
        assert!(tmp_files_in(&cfg).is_empty());

        // BOM-prefixed file loads tolerantly, then normalizes to BOM-free UTF-8 on save.
        fs::write(&last_dir_path, "\u{feff}C:\\Games\\KotOR").unwrap();
        let bom_mtime = backdate_mtime(&last_dir_path);
        assert_eq!(prefs.load_last_game_dir().as_deref(), Some("C:\\Games\\KotOR"));
        prefs.save_last_game_dir("C:\\Games\\KotOR");
        assert_eq!(fs::read(&last_dir_path).unwrap(), b"C:\\Games\\KotOR");
        assert_ne!(fs::metadata(&last_dir_path).unwrap().modified().unwrap(), bom_mtime);
        assert!(tmp_files_in(&cfg).is_empty());

        // Invalid UTF-8 degrades tolerantly on load and is overwritten atomically on save.
        fs::write(&last_dir_path, [0xFF, 0xFE]).unwrap();
        assert_eq!(prefs.load_last_game_dir(), None);
        prefs.save_last_game_dir("D:\\KotOR");
        assert_eq!(fs::read(&last_dir_path).unwrap(), b"D:\\KotOR");
        assert!(tmp_files_in(&cfg).is_empty());

        // --- play-with.txt ---
        let stability_path = cfg.join(SUITE_STABILITY_FILE);
        prefs
            .save_suite_stability_patches(&[PatchId::MoviesKeepScreen, PatchId::LargeAddressAware])
            .unwrap();
        assert_eq!(fs::read(&stability_path).unwrap(), b"large-address-aware\nmovies-keep-screen");
        assert!(tmp_files_in(&cfg).is_empty());

        // Byte-identical canonical save skips disk writes.
        let before_stab = backdate_mtime(&stability_path);
        prefs
            .save_suite_stability_patches(&[
                PatchId::MoviesKeepScreen,
                PatchId::ResolutionGate,
                PatchId::LargeAddressAware,
                PatchId::MoviesKeepScreen,
            ])
            .unwrap();
        assert_eq!(fs::metadata(&stability_path).unwrap().modified().unwrap(), before_stab);
        assert!(tmp_files_in(&cfg).is_empty());

        // BOM-prefixed play-with.txt loads tolerantly and normalizes to BOM-free UTF-8 on save.
        fs::write(&stability_path, "\u{feff}large-address-aware\nmovies-keep-screen").unwrap();
        let bom_stab_mtime = backdate_mtime(&stability_path);
        assert_eq!(
            prefs.load_suite_stability_patches(),
            vec![PatchId::LargeAddressAware, PatchId::MoviesKeepScreen]
        );
        prefs
            .save_suite_stability_patches(&[PatchId::LargeAddressAware, PatchId::MoviesKeepScreen])
            .unwrap();
        assert_eq!(fs::read(&stability_path).unwrap(), b"large-address-aware\nmovies-keep-screen");
        assert_ne!(fs::metadata(&stability_path).unwrap().modified().unwrap(), bom_stab_mtime);
        assert!(tmp_files_in(&cfg).is_empty());

        // BOM-only empty play-with.txt normalizes to empty BOM-free bytes, then skips repeat empty saves.
        fs::write(&stability_path, "\u{feff}").unwrap();
        let bom_empty_mtime = backdate_mtime(&stability_path);
        assert_eq!(prefs.load_suite_stability_patches(), Vec::new());
        prefs.save_suite_stability_patches(&[]).unwrap();
        assert_eq!(fs::read(&stability_path).unwrap(), b"");
        assert_ne!(fs::metadata(&stability_path).unwrap().modified().unwrap(), bom_empty_mtime);
        assert!(tmp_files_in(&cfg).is_empty());

        let empty_mtime = backdate_mtime(&stability_path);
        prefs.save_suite_stability_patches(&[]).unwrap();
        assert_eq!(fs::metadata(&stability_path).unwrap().modified().unwrap(), empty_mtime);
        assert!(tmp_files_in(&cfg).is_empty());

        // Invalid UTF-8 play-with.txt degrades tolerantly on load and recovers atomically on save.
        fs::write(&stability_path, [0xFF, 0xFE]).unwrap();
        assert_eq!(prefs.load_suite_stability_patches(), Vec::new());
        prefs.save_suite_stability_patches(&[PatchId::ReleaseHeldKeys]).unwrap();
        assert_eq!(fs::read(&stability_path).unwrap(), b"release-held-keys");
        assert!(tmp_files_in(&cfg).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_settings_atomic_writes_clean_up_tmp_files_on_failure() {
        let dir = temp_dir("user-prefs-atomic-fail-cleanup");
        let cfg = dir.join("suite");
        fs::create_dir_all(cfg.join(LAST_GAME_DIR_FILE)).unwrap();
        fs::create_dir_all(cfg.join(SUITE_STABILITY_FILE)).unwrap();
        let prefs = UserPrefs::in_dir(&cfg);

        // Obstructed last-game-dir.txt fails silently without leaving staged .tmp files.
        prefs.save_last_game_dir("C:\\Games\\KotOR");
        assert!(cfg.join(LAST_GAME_DIR_FILE).is_dir());
        assert!(tmp_files_in(&cfg).is_empty());

        // Obstructed play-with.txt returns Err without leaving staged .tmp files.
        assert!(prefs.save_suite_stability_patches(&[PatchId::LargeAddressAware]).is_err());
        assert!(cfg.join(SUITE_STABILITY_FILE).is_dir());
        assert!(tmp_files_in(&cfg).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_patch_history_wires_primary_and_legacy_history_files() {
        let dir = temp_dir("user-prefs-history");
        let primary_dir = dir.join("kotor-patcher-suite");
        let legacy_dir = dir.join("kotor-widescreen");
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_contents = "2026-11-20 10:00:00\tLegacy widescreen\n";
        fs::write(legacy_dir.join("history.txt"), legacy_contents).unwrap();

        let utc_minus_8 = |local: DateTime| local.add_minutes(480);

        // Without legacy dir attached, only primary history is visible.
        let primary_only = UserPrefs::in_dir(&primary_dir);
        let h_primary = primary_only.patch_history().expect("directory-backed prefs expose PatchHistory");
        let t1 = DateTime::parse_utc("2026-11-21T12:00:00Z").unwrap();
        h_primary.record_at(t1, "Widescreen; Large Address Aware").unwrap();
        let loaded_primary = h_primary.load(utc_minus_8);
        assert_eq!(loaded_primary.state_at(DateTime::parse_utc("2026-11-20T19:00:00Z").unwrap()), None);
        assert_eq!(loaded_primary.state_at(t1), Some("Widescreen; Large Address Aware"));

        // With legacy dir attached, pre-upgrade legacy entries merge chronologically with primary,
        // and new writes land only in primary.
        let with_legacy = UserPrefs::in_dir(&primary_dir).with_legacy_dir(&legacy_dir);
        let h_merged = with_legacy.patch_history().expect("legacy-wired prefs expose PatchHistory");
        let t2 = DateTime::parse_utc("2026-11-22T00:00:00Z").unwrap();
        h_merged.record_at(t2, "Full suite").unwrap();

        let loaded_merged = h_merged.load(utc_minus_8);
        assert_eq!(
            loaded_merged.state_at(DateTime::parse_utc("2026-11-20T19:00:00Z").unwrap()),
            Some("Legacy widescreen")
        );
        assert_eq!(loaded_merged.state_at(t1), Some("Widescreen; Large Address Aware"));
        assert_eq!(loaded_merged.state_at(t2), Some("Full suite"));
        assert_eq!(
            fs::read_to_string(legacy_dir.join("history.txt")).unwrap(),
            legacy_contents,
            "recording through primary PatchHistory must leave legacy history untouched"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_driver_undo_paths_and_strict_legacy_scoping() {
        let dir = temp_dir("user-prefs-driver-undo-legacy");
        let primary_dir = dir.join("kotor-patcher-suite");
        let legacy_dir = dir.join("kotor-widescreen");
        fs::create_dir_all(&legacy_dir).unwrap();

        let legacy_last_dir = "C:\\Legacy\\KotOR";
        let legacy_stability = "large-address-aware\nmovies-keep-screen";
        let legacy_history = "2026-11-20 10:00:00\tLegacy widescreen\n";
        let legacy_undo = "20c1221e=default\n20d690f8=default\n";
        fs::write(legacy_dir.join("last-game-dir.txt"), legacy_last_dir).unwrap();
        fs::write(legacy_dir.join("play-with.txt"), legacy_stability).unwrap();
        fs::write(legacy_dir.join("history.txt"), legacy_history).unwrap();
        fs::write(legacy_dir.join("nvidia-undo.txt"), legacy_undo).unwrap();

        let primary_only = UserPrefs::in_dir(&primary_dir);
        assert_eq!(
            primary_only.driver_undo_paths(),
            Some(DriverUndoPaths {
                primary: primary_dir.join("nvidia-undo.txt"),
                legacy: None,
            })
        );

        let with_legacy = UserPrefs::in_dir(&primary_dir).with_legacy_dir(&legacy_dir);
        assert_eq!(
            with_legacy.driver_undo_paths(),
            Some(DriverUndoPaths {
                primary: primary_dir.join("nvidia-undo.txt"),
                legacy: Some(legacy_dir.join("nvidia-undo.txt")),
            })
        );

        // Legacy fallback is strictly scoped to Patch History and Driver Undo Snapshot:
        // last-game-dir.txt and play-with.txt never fall back to kotor-widescreen.
        assert_eq!(with_legacy.load_last_game_dir(), None);
        assert_eq!(with_legacy.load_suite_stability_patches(), Vec::new());

        let loaded = with_legacy
            .patch_history()
            .expect("directory-backed prefs expose PatchHistory")
            .load(Some);
        assert_eq!(
            loaded.state_at(DateTime::parse_utc("2026-11-20T12:00:00Z").unwrap()),
            Some("Legacy widescreen")
        );

        // Writes land strictly in primary and leave legacy settings files untouched.
        with_legacy.save_last_game_dir("D:\\Primary\\KotOR");
        with_legacy.save_suite_stability_patches(&[PatchId::ReleaseHeldKeys]).unwrap();
        assert_eq!(with_legacy.load_last_game_dir().as_deref(), Some("D:\\Primary\\KotOR"));
        assert_eq!(with_legacy.load_suite_stability_patches(), vec![PatchId::ReleaseHeldKeys]);
        assert_eq!(fs::read_to_string(legacy_dir.join("last-game-dir.txt")).unwrap(), legacy_last_dir);
        assert_eq!(fs::read_to_string(legacy_dir.join("play-with.txt")).unwrap(), legacy_stability);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_default_user_uses_platform_config_dir_and_degrades_cleanly_when_unavailable() {
        const CHILD_MODE: &str = "KOTOR_PREFS_DEFAULT_USER_MODE";
        const CHILD_EXPECTED_BASE: &str = "KOTOR_PREFS_EXPECTED_BASE";

        if let Ok(mode) = std::env::var(CHILD_MODE) {
            let prefs = UserPrefs::default_user();
            match mode.as_str() {
                "appdata" => {
                    let expected_base = PathBuf::from(std::env::var_os(CHILD_EXPECTED_BASE).unwrap());
                    let expected_primary = expected_base.join("kotor-patcher-suite");
                    let expected_legacy = expected_base.join("kotor-widescreen");
                    assert_eq!(
                        prefs.driver_undo_paths(),
                        Some(DriverUndoPaths {
                            primary: expected_primary.join("nvidia-undo.txt"),
                            legacy: Some(expected_legacy.join("nvidia-undo.txt")),
                        })
                    );

                    prefs.save_last_game_dir("D:\\Games\\KotOR");
                    assert_eq!(prefs.load_last_game_dir().as_deref(), Some("D:\\Games\\KotOR"));
                    prefs.save_suite_stability_patches(&[PatchId::LargeAddressAware]).unwrap();
                    assert_eq!(prefs.load_suite_stability_patches(), vec![PatchId::LargeAddressAware]);

                    let history = prefs.patch_history().expect("configured default_user has PatchHistory");
                    assert_eq!(
                        history,
                        PatchHistory::at(expected_primary.join("history.txt"))
                            .with_legacy(expected_legacy.join("history.txt"))
                    );
                    assert_eq!(PatchHistory::default_user().as_ref(), Some(&history));
                    let t = DateTime::parse_utc("2026-11-25T12:00:00Z").unwrap();
                    history.record_at(t, "Suite active").unwrap();
                    let loaded = history.load(Some);
                    assert_eq!(
                        loaded.state_at(DateTime::parse_utc("2026-11-20T12:00:00Z").unwrap()),
                        Some("Legacy platform entry")
                    );
                    assert_eq!(loaded.state_at(t), Some("Suite active"));
                }
                "xdg" | "home" => {
                    let expected_base = PathBuf::from(std::env::var_os(CHILD_EXPECTED_BASE).unwrap());
                    let expected_primary = expected_base.join("kotor-patcher-suite");
                    let expected_legacy = expected_base.join("kotor-widescreen");
                    assert_eq!(
                        prefs.driver_undo_paths(),
                        Some(DriverUndoPaths {
                            primary: expected_primary.join("nvidia-undo.txt"),
                            legacy: Some(expected_legacy.join("nvidia-undo.txt")),
                        })
                    );
                    assert_eq!(
                        prefs.patch_history(),
                        Some(
                            PatchHistory::at(expected_primary.join("history.txt"))
                                .with_legacy(expected_legacy.join("history.txt"))
                        )
                    );
                }
                "unavailable" => {
                    assert_eq!(prefs.load_last_game_dir(), None);
                    prefs.save_last_game_dir("D:\\Games\\KotOR");
                    assert_eq!(prefs.load_last_game_dir(), None);
                    assert_eq!(prefs.load_suite_stability_patches(), Vec::new());
                    assert!(
                        prefs.save_suite_stability_patches(&[PatchId::LargeAddressAware]).is_err(),
                        "saving stability patches must fail when no settings folder is available"
                    );
                    assert!(prefs.patch_history().is_none());
                    assert!(prefs.driver_undo_paths().is_none());
                    assert!(prefs.clone().with_legacy_dir("ignored-legacy").driver_undo_paths().is_none());
                    assert_eq!(PatchHistory::default_user(), None);
                }
                other => panic!("unexpected child test mode: {other}"),
            }
            return;
        }

        let dir = temp_dir("user-prefs-default-user");
        let appdata = dir.join("appdata");
        let xdg = dir.join("xdg");
        let home = dir.join("home");
        let legacy_dir = appdata.join("kotor-widescreen");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("history.txt"),
            "2026-11-20 10:00:00\tLegacy platform entry\n",
        )
        .unwrap();

        let exe = std::env::current_exe().unwrap();
        let test_name =
            "prefs::tests::user_prefs_default_user_uses_platform_config_dir_and_degrades_cleanly_when_unavailable";

        // 1. APPDATA takes precedence over XDG_CONFIG_HOME and HOME.
        let appdata_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "appdata")
            .env(CHILD_EXPECTED_BASE, &appdata)
            .env("APPDATA", &appdata)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("HOME", &home)
            .output()
            .unwrap();
        assert!(
            appdata_out.status.success(),
            "appdata default_user child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&appdata_out.stdout),
            String::from_utf8_lossy(&appdata_out.stderr),
        );
        let primary_dir = appdata.join("kotor-patcher-suite");
        assert_eq!(
            fs::read_to_string(primary_dir.join("last-game-dir.txt")).unwrap(),
            "D:\\Games\\KotOR"
        );
        assert_eq!(
            fs::read_to_string(primary_dir.join("play-with.txt")).unwrap(),
            "large-address-aware"
        );
        assert!(primary_dir.join("history.txt").exists());

        // 2. XDG_CONFIG_HOME takes precedence over HOME when APPDATA is unset.
        let xdg_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "xdg")
            .env(CHILD_EXPECTED_BASE, &xdg)
            .env_remove("APPDATA")
            .env("XDG_CONFIG_HOME", &xdg)
            .env("HOME", &home)
            .output()
            .unwrap();
        assert!(
            xdg_out.status.success(),
            "xdg default_user child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&xdg_out.stdout),
            String::from_utf8_lossy(&xdg_out.stderr),
        );

        // 3. HOME/.config is used when both APPDATA and XDG_CONFIG_HOME are unset.
        let home_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "home")
            .env(CHILD_EXPECTED_BASE, home.join(".config"))
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", &home)
            .output()
            .unwrap();
        assert!(
            home_out.status.success(),
            "home default_user child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&home_out.stdout),
            String::from_utf8_lossy(&home_out.stderr),
        );

        // 4. All unset -> Unavailable.
        let unavailable_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "unavailable")
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .output()
            .unwrap();
        assert!(
            unavailable_out.status.success(),
            "unavailable default_user child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&unavailable_out.stdout),
            String::from_utf8_lossy(&unavailable_out.stderr),
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_prefs_ephemeral_returns_empty_defaults_succeeds_as_noop_and_never_touches_disk() {
        const CHILD_ENV: &str = "KOTOR_PREFS_EPHEMERAL_CHILD";

        if std::env::var_os(CHILD_ENV).is_some() {
            let cwd = std::env::current_dir().unwrap();
            let prefs = UserPrefs::ephemeral().with_legacy_dir(cwd.join("legacy-ignored"));

            assert_eq!(prefs.load_last_game_dir(), None);
            prefs.save_last_game_dir("C:\\Games\\KotOR");
            assert_eq!(prefs.load_last_game_dir(), None);

            assert_eq!(prefs.load_suite_stability_patches(), Vec::new());
            assert_eq!(
                prefs.save_suite_stability_patches(&[
                    PatchId::LargeAddressAware,
                    PatchId::ReleaseHeldKeys,
                ]),
                Ok(())
            );
            assert_eq!(prefs.load_suite_stability_patches(), Vec::new());

            assert!(prefs.patch_history().is_none());
            assert!(prefs.driver_undo_paths().is_none());
            return;
        }

        let dir = temp_dir("user-prefs-ephemeral");
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "prefs::tests::user_prefs_ephemeral_returns_empty_defaults_succeeds_as_noop_and_never_touches_disk",
            ])
            .env(CHILD_ENV, "1")
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ephemeral child test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(fs::read_dir(&appdata).unwrap().count(), 0, "ephemeral prefs must not touch APPDATA");
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0, "ephemeral prefs must not touch CWD");

        let _ = fs::remove_dir_all(&dir);
    }
}
