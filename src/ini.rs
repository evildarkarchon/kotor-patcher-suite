//! Format-preserving editor for `swkotor.ini`.

use std::fs;
use std::path::{Path, PathBuf};

pub const GRAPHICS_SECTION: &str = "Graphics Options";

pub fn backup_path(ini: &Path) -> PathBuf {
    ini.with_file_name("swkotor.ini.suite-backup")
}

pub fn find_existing_backup(ini: &Path) -> Option<PathBuf> {
    for name in ["swkotor.ini.suite-backup", "swkotor.ini.widescreen-backup"] {
        let p = ini.with_file_name(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn get(text: &str, section: &str, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(name) = section_name(t) {
            in_section = name.eq_ignore_ascii_case(section);
            continue;
        }
        if in_section {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

pub fn set(text: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut in_section = false;
    let mut section_found = false;
    let mut insert_at = None;
    for (i, line) in lines.iter_mut().enumerate() {
        let t = line.trim();
        if let Some(name) = section_name(t) {
            in_section = name.eq_ignore_ascii_case(section);
            if in_section {
                section_found = true;
                insert_at = Some(i + 1);
            }
            continue;
        }
        if in_section {
            if let Some((k, _)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    *line = format!("{}={value}", k.trim());
                    return join(&lines, newline, text);
                }
                insert_at = Some(i + 1);
            }
        }
    }
    let entry = format!("{key}={value}");
    if section_found {
        lines.insert(insert_at.unwrap_or(lines.len()), entry);
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.push(entry);
    }
    join(&lines, newline, text)
}

fn section_name(trimmed: &str) -> Option<&str> {
    trimmed.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

fn join(lines: &[String], newline: &str, original: &str) -> String {
    let mut out = lines.join(newline);
    if original.ends_with('\n') || original.is_empty() {
        out.push_str(newline);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenSettings {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub fullscreen: bool,
}

pub fn save_screen(ini: &Path, s: &ScreenSettings) -> Result<String, String> {
    let original = fs::read_to_string(ini).unwrap_or_default();
    if ini.exists() && find_existing_backup(ini).is_none() {
        let backup = backup_path(ini);
        fs::copy(ini, &backup).map_err(|e| format!("Couldn't back up swkotor.ini: {e}"))?;
    }
    let mut t = original;
    let sec = GRAPHICS_SECTION;
    t = set(&t, sec, "Width", &s.width.to_string());
    t = set(&t, sec, "Height", &s.height.to_string());
    t = set(&t, sec, "RefreshRate", &s.refresh.to_string());
    t = set(&t, sec, "FullScreen", if s.fullscreen { "1" } else { "0" });
    t = set(&t, sec, "V-Sync", "1");
    if !s.fullscreen {
        t = set(&t, sec, "AllowWindowedMode", "1");
    }
    if s.refresh > crate::display::MAX_HZ_WITHOUT_HIGH_FREQUENCY {
        t = set(&t, sec, "AllowHighMonitorFrequency", "1");
    }
    fs::write(ini, t).map_err(|e| format!("Couldn't write {}: {e}", ini.display()))?;
    Ok(format!(
        "Saved {}x{} at {} Hz ({}) to swkotor.ini.",
        s.width,
        s.height,
        s.refresh,
        if s.fullscreen { "full screen" } else { "windowed" }
    ))
}

pub fn save_key(ini: &Path, section: &str, key: &str, value: &str) -> Result<String, String> {
    let original = fs::read_to_string(ini).unwrap_or_default();
    if ini.exists() && find_existing_backup(ini).is_none() {
        let backup = backup_path(ini);
        fs::copy(ini, &backup).map_err(|e| format!("Couldn't back up swkotor.ini: {e}"))?;
    }
    fs::write(ini, set(&original, section, key, value))
        .map_err(|e| format!("Couldn't write {}: {e}", ini.display()))?;
    Ok(format!("Saved {key}={value} in swkotor.ini."))
}

pub fn hud_in_screenshots(ini: &Path) -> Option<bool> {
    let t = fs::read_to_string(ini).ok()?;
    get(&t, "Game Options", "GUIsInScreenShot")
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v != 0)
}

pub fn read_value(ini: &Path, section: &str, key: &str) -> Option<String> {
    let t = fs::read_to_string(ini).ok()?;
    get(&t, section, key)
}

pub fn read_screen(ini: &Path) -> Option<ScreenSettings> {
    let t = fs::read_to_string(ini).ok()?;
    let num = |k: &str| get(&t, GRAPHICS_SECTION, k).and_then(|v| v.parse::<u32>().ok());
    Some(ScreenSettings {
        width: num("Width")?,
        height: num("Height")?,
        refresh: num("RefreshRate").unwrap_or(60),
        fullscreen: num("FullScreen").unwrap_or(1) != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_adds_and_keeps_crlf() {
        let src = "[Sound Options]\r\nMusic Volume=85\r\n\r\n[Graphics Options]\r\nV-Sync=1\r\nFullScreen=1\r\n\r\n[Other]\r\nA=1\r\n";
        let out = set(src, "Graphics Options", "FullScreen", "0");
        let out = set(&out, "graphics options", "Width", "1920");
        assert!(out.contains("FullScreen=0\r\nWidth=1920\r\n\r\n[Other]"));
        assert!(out.contains("Music Volume=85\r\n"));
        assert_eq!(get(&out, "Graphics Options", "width").as_deref(), Some("1920"));
    }

    #[test]
    fn adds_missing_section() {
        let out = set("[A]\nx=1\n", "Graphics Options", "Height", "1080");
        assert_eq!(out, "[A]\nx=1\n\n[Graphics Options]\nHeight=1080\n");
    }
}
