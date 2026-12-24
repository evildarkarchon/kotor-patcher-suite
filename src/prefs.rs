//! Per-user persistent state in `%APPDATA%\kotor-patcher-suite\`:
//! - `last-game-dir.txt`: remembered game installation folder
//! - `play-with.txt`: optional/experimental patch slugs included in Apply Suite
//! - `history.txt`: timestamped history of active patches for crash correlation
//! - `nvidia-undo.txt`: pre-change NVIDIA driver settings

use std::fs;
use std::path::{Path, PathBuf};

fn app_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").into_os_string()))?;
    Some(PathBuf::from(base).join("kotor-patcher-suite"))
}

fn legacy_dir() -> Option<PathBuf> {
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

pub fn default_history_path() -> Option<PathBuf> {
    path_in_app("history.txt")
}

pub fn record_state_to(path: &Path, summary: &str) -> Result<(), String> {
    let old = fs::read_to_string(path).unwrap_or_default();
    if old.lines().last().and_then(|l| l.split_once('\t')).map(|(_, s)| s) == Some(summary) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let line = format!("{}\t{}\n", local_now(), summary);
    use std::io::Write;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut h| h.write_all(line.as_bytes()))
        .map_err(|e| e.to_string())
}

pub fn state_at(when: &str) -> Option<String> {
    let t = fs::read_to_string(path_in_app("history.txt")?)
        .or_else(|_| {
            legacy_dir()
                .map(|d| d.join("history.txt"))
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, ""))
                .and_then(fs::read_to_string)
        })
        .ok()?;
    t.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(stamp, _)| *stamp <= when)
        .last()
        .map(|(_, s)| s.to_string())
}

#[cfg(windows)]
fn local_now() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let t: SYSTEMTIME = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(not(windows))]
fn local_now() -> String {
    utc_now()
}

#[cfg_attr(windows, allow(dead_code))]
fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc(secs)
}

fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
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

pub fn save_nvidia_undo(text: &str) -> Result<(), String> {
    write_app_file("nvidia-undo.txt", text)
}

pub fn load_nvidia_undo() -> Option<String> {
    fs::read_to_string(nvidia_undo_file()?).ok()
}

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
    #[test]
    fn formats_utc() {
        assert_eq!(super::format_utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::format_utc(1_795_663_565), "2026-11-26 03:26:05");
    }
}
