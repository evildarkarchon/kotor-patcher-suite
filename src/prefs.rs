//! Per-user persistent state in `%APPDATA%\kotor-patcher-suite\`:
//! - `last-game-dir.txt`: remembered **Game Installation** path
//! - `play-with.txt`: optional/experimental patch slugs included in Apply Suite
//! - `history.txt`: canonical UTC **Patch History** for **Crash Report** correlation
//! - `nvidia-undo.txt`: pre-change NVIDIA driver settings

use std::fs;
use std::path::PathBuf;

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

fn nvidia_undo_file() -> Option<PathBuf> {
    let primary = path_in_app("nvidia-undo.txt")?;
    if primary.exists() {
        return Some(primary);
    }
    if let Some(legacy) = legacy_dir().map(|d| d.join("nvidia-undo.txt")) {
        if legacy.exists() {
            return Some(legacy);
        }
    }
    Some(primary)
}

pub fn has_nvidia_undo() -> bool {
    nvidia_undo_file().is_some_and(|f| f.exists())
}

#[allow(dead_code)] // Removed in #16 when Stability tab migrates to NvidiaProfile
pub fn save_nvidia_undo(text: &str) -> Result<(), String> {
    write_app_file("nvidia-undo.txt", text)
}

#[allow(dead_code)] // Removed in #16 when Stability tab migrates to NvidiaProfile
pub fn load_nvidia_undo() -> Option<String> {
    fs::read_to_string(nvidia_undo_file()?).ok()
}

#[allow(dead_code)] // Removed in #16 when Stability tab migrates to NvidiaProfile
pub fn clear_nvidia_undo() {
    if let Some(f) = path_in_app("nvidia-undo.txt") {
        let _ = fs::remove_file(f);
    }
    if let Some(f) = legacy_dir().map(|d| d.join("nvidia-undo.txt")) {
        let _ = fs::remove_file(f);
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
}
