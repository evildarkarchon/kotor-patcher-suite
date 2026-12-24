//! Per-user persistent state in `%APPDATA%\kotor-patcher-suite\`:
//! - `last-game-dir.txt`: remembered **Game Installation** path
//! - `play-with.txt`: optional/experimental patch slugs included in Apply Suite
//! - `history.txt`: canonical UTC **Patch History** for **Crash Report** correlation
//!
//! Also exposes crate-internal `app_dir` / `legacy_dir` helpers for `crate::nvidia`, which
//! owns the `nvidia-undo.txt` **Driver Undo Snapshot** lifecycle.

use crate::patch::PatchId;
use std::fs;
use std::path::{Path, PathBuf};

const LAST_GAME_DIR_FILE: &str = "last-game-dir.txt";
const PLAY_WITH_FILE: &str = "play-with.txt";
const HISTORY_FILE: &str = "history.txt";

#[allow(dead_code)] // Consumed by DesktopState in #21
#[derive(Clone, Debug, PartialEq, Eq)]
enum PrefsStore {
    Directory {
        dir: PathBuf,
        legacy_dir: Option<PathBuf>,
    },
    Unavailable,
    Ephemeral,
}

/// Scoped per-user desktop settings store (`last-game-dir.txt`, `play-with.txt`, and
/// **Patch History**) backed by a real config folder, a test directory, or an ephemeral no-op.
#[allow(dead_code)] // Consumed by DesktopState in #21
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPrefs {
    store: PrefsStore,
}

#[allow(dead_code)] // Consumed by DesktopState in #21
impl UserPrefs {
    /// Opens the per-user settings store in the platform config directory
    /// (`kotor-patcher-suite/` with optional legacy `kotor-widescreen/` lookup support).
    pub fn default_user() -> Self {
        let store = match app_dir() {
            Some(dir) => PrefsStore::Directory { dir, legacy_dir: legacy_dir() },
            None => PrefsStore::Unavailable,
        };
        Self { store }
    }

    /// Opens a settings store rooted at an explicit directory (e.g. a temporary test folder).
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { store: PrefsStore::Directory { dir: dir.into(), legacy_dir: None } }
    }

    /// Attaches a legacy settings directory (e.g. `kotor-widescreen/`) for **Patch History**
    /// fallback merging. No-op for ephemeral or unavailable stores.
    pub fn with_legacy_dir(mut self, legacy_dir: impl Into<PathBuf>) -> Self {
        if let PrefsStore::Directory { legacy_dir: slot, .. } = &mut self.store {
            *slot = Some(legacy_dir.into());
        }
        self
    }

    /// Creates an ephemeral no-op settings store (e.g. for `--screenshot` runs) that loads empty
    /// defaults, succeeds on all saves without touching disk, and returns `None` for
    /// **Patch History**.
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

    /// Best-effort remembers a **Game Installation** path in `last-game-dir.txt`.
    /// Blank inputs are ignored and I/O failures remain non-fatal.
    pub fn save_last_game_dir(&self, dir: &str) {
        let PrefsStore::Directory { dir: root, .. } = &self.store else {
            return;
        };
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let _ = write_settings_file(&root.join(LAST_GAME_DIR_FILE), LAST_GAME_DIR_FILE, trimmed);
        }
    }

    /// Loads Stability **Patch** opt-ins for **Apply Suite** from `play-with.txt`, returned in
    /// canonical [`PatchId::STABILITY`] order and deduplicated. Unknown, blank, and non-stability
    /// lines are ignored.
    pub fn load_suite_stability_patches(&self) -> Vec<PatchId> {
        let PrefsStore::Directory { dir: root, .. } = &self.store else {
            return Vec::new();
        };
        let Ok(raw) = fs::read_to_string(root.join(PLAY_WITH_FILE)) else {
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
    /// `play-with.txt`. Returns `Ok(())` as a no-op in ephemeral mode, and `Err` when the settings
    /// folder is unavailable or unwritable.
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
        write_settings_file(&root.join(PLAY_WITH_FILE), PLAY_WITH_FILE, &slugs.join("\n"))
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
}

fn read_trimmed_non_empty(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn write_settings_file(path: &Path, name: &str, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't create settings folder: {e}"))?;
    }
    fs::write(path, content).map_err(|e| format!("Couldn't save {name}: {e}"))
}

pub(crate) fn app_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").into_os_string()))?;
    Some(PathBuf::from(base).join("kotor-patcher-suite"))
}

pub(crate) fn legacy_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").into_os_string()))?;
    Some(PathBuf::from(base).join("kotor-widescreen"))
}

fn path_in_app(name: &str) -> Option<PathBuf> {
    app_dir().map(|d| d.join(name))
}

fn write_app_file(name: &str, content: &str) -> Result<(), String> {
    let f = path_in_app(name).ok_or("No per-user settings folder available on this system.")?;
    if let Some(dir) = f.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't create settings folder: {e}"))?;
    }
    fs::write(&f, content).map_err(|e| format!("Couldn't save {name}: {e}"))
}

pub fn load_last_game_dir() -> Option<String> {
    let p = path_in_app("last-game-dir.txt")?;
    let s = fs::read_to_string(p).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn save_last_game_dir(dir: &str) {
    if !dir.trim().is_empty() {
        let _ = write_app_file("last-game-dir.txt", dir.trim());
    }
}

pub fn load_play_with() -> Vec<String> {
    path_in_app("play-with.txt")
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

pub fn save_play_with(slugs: &[String]) -> Result<(), String> {
    write_app_file("play-with.txt", &slugs.join("\n"))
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
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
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
        let mut store = Self::at(path_in_app("history.txt")?);
        if let Some(legacy) = legacy_dir().map(|d| d.join("history.txt")) {
            store = store.with_legacy(legacy);
        }
        Some(store)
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
    pub fn record_at(&self, utc: DateTime, summary: &str) -> Result<(), String> {
        let old = fs::read_to_string(&self.primary).unwrap_or_default();
        let last_summary = old
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .and_then(|l| l.split_once('\t'))
            .map(|(_, s)| s);
        if last_summary == Some(summary) {
            return Ok(());
        }
        if let Some(dir) = self.primary.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let prefix = if !old.is_empty() && !old.ends_with('\n') { "\n" } else { "" };
        let line = format!("{prefix}{}\t{summary}\n", utc.format_utc());
        use std::io::Write;
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.primary)
            .and_then(|mut h| h.write_all(line.as_bytes()))
            .map_err(|e| e.to_string())
    }

    /// Loads and chronologically sorts all parseable **Patch History** entries in UTC.
    ///
    /// Legacy entries are loaded before primary entries and sorted stably so timestamp ties
    /// resolve in favor of the primary store (and later lines within a file).
    pub fn load(&self, mut local_to_utc: impl FnMut(DateTime) -> Option<DateTime>) -> LoadedPatchHistory {
        let mut entries = Vec::new();
        if let Some(legacy) = &self.legacy {
            if legacy != &self.primary {
                if let Ok(text) = fs::read_to_string(legacy) {
                    parse_history_lines(&text, &mut local_to_utc, &mut entries);
                }
            }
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-prefs-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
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
    fn user_prefs_default_user_uses_platform_config_dir_and_degrades_cleanly_when_unavailable() {
        const CHILD_MODE: &str = "KOTOR_PREFS_DEFAULT_USER_MODE";

        if let Ok(mode) = std::env::var(CHILD_MODE) {
            let prefs = UserPrefs::default_user();
            match mode.as_str() {
                "configured" => {
                    prefs.save_last_game_dir("D:\\Games\\KotOR");
                    assert_eq!(prefs.load_last_game_dir().as_deref(), Some("D:\\Games\\KotOR"));
                    prefs.save_suite_stability_patches(&[PatchId::LargeAddressAware]).unwrap();
                    assert_eq!(prefs.load_suite_stability_patches(), vec![PatchId::LargeAddressAware]);

                    let history = prefs.patch_history().expect("configured default_user has PatchHistory");
                    let t = DateTime::parse_utc("2026-11-25T12:00:00Z").unwrap();
                    history.record_at(t, "Suite active").unwrap();
                    let loaded = history.load(Some);
                    assert_eq!(
                        loaded.state_at(DateTime::parse_utc("2026-11-20T12:00:00Z").unwrap()),
                        Some("Legacy platform entry")
                    );
                    assert_eq!(loaded.state_at(t), Some("Suite active"));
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
                }
                other => panic!("unexpected child test mode: {other}"),
            }
            return;
        }

        let dir = temp_dir("user-prefs-default-user");
        let legacy_dir = dir.join("kotor-widescreen");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("history.txt"),
            "2026-11-20 10:00:00\tLegacy platform entry\n",
        )
        .unwrap();

        let exe = std::env::current_exe().unwrap();
        let configured_out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "prefs::tests::user_prefs_default_user_uses_platform_config_dir_and_degrades_cleanly_when_unavailable",
            ])
            .env(CHILD_MODE, "configured")
            .env("APPDATA", &dir)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .output()
            .unwrap();
        assert!(
            configured_out.status.success(),
            "configured default_user child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&configured_out.stdout),
            String::from_utf8_lossy(&configured_out.stderr),
        );
        let primary_dir = dir.join("kotor-patcher-suite");
        assert_eq!(
            fs::read_to_string(primary_dir.join("last-game-dir.txt")).unwrap(),
            "D:\\Games\\KotOR"
        );
        assert_eq!(
            fs::read_to_string(primary_dir.join("play-with.txt")).unwrap(),
            "large-address-aware"
        );
        assert!(primary_dir.join("history.txt").exists());

        let unavailable_out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "prefs::tests::user_prefs_default_user_uses_platform_config_dir_and_degrades_cleanly_when_unavailable",
            ])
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
