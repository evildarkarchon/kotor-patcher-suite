//! Deep module owning a **Game Installation**'s `swkotor.ini` inspection, raw ANSI-safe byte-line
//! editing, UTF-8 BOM stripping, no-op discipline, one-time **Stock Backup** creation, and
//! crash-safe atomic replacement (see ADR-0001 and ADR-0005).

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const INI_FILE_NAME: &str = "swkotor.ini";
const BACKUP_FILE_NAME: &str = "swkotor.ini.suite-backup";
const LEGACY_BACKUP_FILE_NAME: &str = "swkotor.ini.widescreen-backup";
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

const GRAPHICS_SECTION: &[u8] = b"Graphics Options";
const GAME_OPTIONS_SECTION: &[u8] = b"Game Options";
const KEYMAPPING_SECTION: &[u8] = b"Keymapping";

const DEFAULT_LOOK_LEFT: &str = "28";
const DEFAULT_LOOK_RIGHT: &str = "29";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Display configuration stored in `swkotor.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenSettings {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub fullscreen: bool,
}

impl fmt::Display for ScreenSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{} at {} Hz ({})",
            self.width,
            self.height,
            self.refresh,
            if self.fullscreen { "full screen" } else { "windowed" },
        )
    }
}

/// Typed state of KotOR's look-about hold key bindings (defaults to Left / Right Ctrl).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LookAboutKeys {
    #[default]
    Default,
    Remapped {
        left: Option<String>,
        right: Option<String>,
    },
}

impl fmt::Display for LookAboutKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("Left / Right Ctrl"),
            Self::Remapped { left, right } => write!(
                f,
                "Action219={}, Action220={}",
                left.as_deref().unwrap_or("default"),
                right.as_deref().unwrap_or("default"),
            ),
        }
    }
}

/// Typed settings extracted from `swkotor.ini` in a single byte-line pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IniSettings {
    pub screen: Option<ScreenSettings>,
    pub hud_in_screenshots: Option<bool>,
    pub mouse_look: Option<bool>,
    pub look_about_keys: LookAboutKeys,
}

/// Single-read typed snapshot of `swkotor.ini` and any existing **Stock Backup**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IniSnapshot {
    /// Parsed `swkotor.ini` settings (`Ok(IniSettings::default())` when absent), or the I/O error
    /// message when reading an existing `swkotor.ini` failed.
    pub settings: Result<IniSettings, String>,
    /// Existing **Stock Backup** (`swkotor.ini.suite-backup` or legacy
    /// `swkotor.ini.widescreen-backup`), discovered independently of `swkotor.ini` readability.
    pub backup: Option<PathBuf>,
}

impl Default for IniSnapshot {
    fn default() -> Self {
        Self::readable(IniSettings::default())
    }
}

impl IniSnapshot {
    /// Constructs a readable snapshot with no **Stock Backup**.
    pub fn readable(settings: IniSettings) -> Self {
        Self { settings: Ok(settings), backup: None }
    }

    /// Constructs an unreadable snapshot with no **Stock Backup** (for in-memory tests).
    #[cfg(test)]
    pub fn unreadable(reason: impl Into<String>) -> Self {
        Self { settings: Err(reason.into()), backup: None }
    }

    /// Attaches a **Stock Backup** path to this snapshot (for in-memory tests).
    #[cfg(test)]
    pub fn with_backup(mut self, path: impl Into<PathBuf>) -> Self {
        self.backup = Some(path.into());
        self
    }

    /// Returns parsed display settings, or `None` when unset or unreadable.
    pub fn screen(&self) -> Option<ScreenSettings> {
        self.settings.as_ref().ok().and_then(|s| s.screen)
    }

    /// Returns `true` when a **Stock Backup** of `swkotor.ini` exists on disk.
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

/// Closed set of typed mutations supported on `swkotor.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IniEdit {
    /// Sets display resolution, refresh rate, fullscreen mode, `V-Sync=1`,
    /// `AllowWindowedMode=1` (when windowed), and `AllowHighMonitorFrequency=1` (when > 85 Hz).
    Screen(ScreenSettings),
    /// Enables `GUIsInScreenShot=1` for safer direct framebuffer screenshot capture.
    EnableHudInScreenshots,
}

/// Observable disk outcome returned by [`IniPlan::commit`].
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IniCommit {
    /// `swkotor.ini` was created or atomically updated on disk (with atomic **Stock Backup** if applicable).
    Written,
    /// Existing `swkotor.ini` already matched the planned bytes; zero disk writes occurred.
    Unchanged,
}

/// Pre-validated, one-shot in-memory `swkotor.ini` edit transaction returned by [`GameIni::plan`].
#[must_use = "call IniPlan::commit() to apply the planned swkotor.ini edit"]
#[derive(Debug)]
pub struct IniPlan {
    action: PlanAction,
}

#[derive(Debug)]
enum PlanAction {
    Unchanged,
    Write {
        dir: PathBuf,
        backup_bytes: Option<Vec<u8>>,
        planned_bytes: Vec<u8>,
    },
}

impl IniPlan {
    /// Executes the planned `swkotor.ini` edit atomically, consuming `self`.
    ///
    /// On a byte-identical no-op, performs zero disk writes, creates no **Stock Backup**, and
    /// returns `Ok(IniCommit::Unchanged)`. Otherwise, creates `swkotor.ini.suite-backup`
    /// atomically first when `swkotor.ini` existed and no **Stock Backup** exists yet, then
    /// atomically replaces `swkotor.ini`.
    pub fn commit(self) -> Result<IniCommit, String> {
        match self.action {
            PlanAction::Unchanged => Ok(IniCommit::Unchanged),
            PlanAction::Write { dir, backup_bytes, planned_bytes } => {
                if let Some(orig) = backup_bytes
                    && existing_backup_for_write(&dir)?.is_none()
                {
                    write_atomic_in_dir(&dir, BACKUP_FILE_NAME, &orig, |e| {
                        format!("Couldn't back up {INI_FILE_NAME}: {e}")
                    })?;
                }
                let dst = dir.join(INI_FILE_NAME);
                write_atomic_in_dir(&dir, INI_FILE_NAME, &planned_bytes, |e| {
                    format!("Couldn't write {}: {e}", dst.display())
                })?;
                Ok(IniCommit::Written)
            }
        }
    }
}

/// Scoped handle to `<install_dir>/swkotor.ini` and its **Stock Backup**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameIni {
    dir: PathBuf,
}

impl GameIni {
    /// Binds to `<install_dir>/swkotor.ini` with zero I/O.
    pub fn new(install_dir: impl AsRef<Path>) -> Self {
        Self { dir: install_dir.as_ref().to_path_buf() }
    }

    /// Single-read, non-fatal inspection of `swkotor.ini` and any existing **Stock Backup**.
    ///
    /// `ErrorKind::NotFound` maps to `Ok(IniSettings::default())`. Any other I/O error surfaces
    /// in `IniSnapshot.settings = Err(reason)` while `IniSnapshot.backup` is still checked.
    pub fn inspect(&self) -> IniSnapshot {
        let ini_path = self.dir.join(INI_FILE_NAME);
        let backup = find_existing_backup_in(&self.dir);
        let settings = match fs::read(&ini_path) {
            Ok(bytes) => Ok(parse_settings(&bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(IniSettings::default()),
            Err(e) => Err(e.to_string()),
        };
        IniSnapshot { settings, backup }
    }

    /// Pre-flight phase: reads `swkotor.ini` as raw bytes, computes the byte-preserving ANSI edit
    /// in memory, and checks for a byte-identical no-op without writing anything to disk.
    ///
    /// Treats only `ErrorKind::NotFound` as a brand-new file; fails closed on any real I/O error.
    pub fn plan(&self, edit: IniEdit) -> Result<IniPlan, String> {
        let ini_path = self.dir.join(INI_FILE_NAME);
        let (existed, original) = match fs::read(&ini_path) {
            Ok(bytes) => (true, bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => (false, Vec::new()),
            Err(e) => return Err(format!("Couldn't read {}: {e}", ini_path.display())),
        };

        let planned_bytes = apply_edit(&original, existed, edit);
        if existed && planned_bytes == original {
            return Ok(IniPlan { action: PlanAction::Unchanged });
        }

        if existed {
            // Pre-flight check: fail closed if a Stock Backup path is unreadable or non-regular.
            let _ = existing_backup_for_write(&self.dir)?;
        }

        Ok(IniPlan {
            action: PlanAction::Write {
                dir: self.dir.clone(),
                backup_bytes: existed.then_some(original),
                planned_bytes,
            },
        })
    }
}

fn find_existing_backup_in(dir: &Path) -> Option<PathBuf> {
    for name in [BACKUP_FILE_NAME, LEGACY_BACKUP_FILE_NAME] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Fail-closed **Stock Backup** lookup used by `plan()` and `commit()`.
///
/// Treats only `ErrorKind::NotFound` as absent; propagates metadata I/O errors and rejects
/// non-regular entries (e.g. directories or symlinks) occupying a backup path so writes never
/// silently overwrite or bypass an unreadable backup slot.
fn existing_backup_for_write(dir: &Path) -> Result<Option<PathBuf>, String> {
    for name in [BACKUP_FILE_NAME, LEGACY_BACKUP_FILE_NAME] {
        let p = dir.join(name);
        match fs::symlink_metadata(&p) {
            Ok(meta) if meta.is_file() => return Ok(Some(p)),
            Ok(_) => {
                return Err(format!(
                    "Couldn't back up {INI_FILE_NAME}: {} exists and is not a regular file.",
                    p.display()
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "Couldn't inspect {INI_FILE_NAME} Stock Backup {}: {e}",
                    p.display()
                ));
            }
        }
    }
    Ok(None)
}

// --- Raw byte-line parsing & editing (ADR-0005) -------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParsedSection {
    Other,
    Graphics,
    GameOptions,
    Keymapping,
}

fn parse_settings(raw: &[u8]) -> IniSettings {
    let body = raw.strip_prefix(UTF8_BOM).unwrap_or(raw);
    let mut section = ParsedSection::Other;

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut refresh: Option<u32> = None;
    let mut fullscreen: Option<bool> = None;
    let mut hud_in_screenshots: Option<bool> = None;
    let mut mouse_look: Option<bool> = None;
    let mut action_219: Option<String> = None;
    let mut action_220: Option<String> = None;

    for (line, _eol) in split_lines(body) {
        let trimmed = trim_ascii(line);
        if let Some(sec_name) = section_header(trimmed) {
            section = if sec_name.eq_ignore_ascii_case(GRAPHICS_SECTION) {
                ParsedSection::Graphics
            } else if sec_name.eq_ignore_ascii_case(GAME_OPTIONS_SECTION) {
                ParsedSection::GameOptions
            } else if sec_name.eq_ignore_ascii_case(KEYMAPPING_SECTION) {
                ParsedSection::Keymapping
            } else {
                ParsedSection::Other
            };
            continue;
        }
        let Some((k, v)) = split_key_value(trimmed) else {
            continue;
        };
        match section {
            ParsedSection::Graphics => {
                if width.is_none() && k.eq_ignore_ascii_case(b"Width") {
                    width = parse_ascii_u32(v).filter(|&n| n > 0);
                } else if height.is_none() && k.eq_ignore_ascii_case(b"Height") {
                    height = parse_ascii_u32(v).filter(|&n| n > 0);
                } else if refresh.is_none() && k.eq_ignore_ascii_case(b"RefreshRate") {
                    refresh = parse_ascii_u32(v);
                } else if fullscreen.is_none() && k.eq_ignore_ascii_case(b"FullScreen") {
                    fullscreen = parse_ascii_u32(v).map(|n| n != 0);
                }
            }
            ParsedSection::GameOptions => {
                if hud_in_screenshots.is_none() && k.eq_ignore_ascii_case(b"GUIsInScreenShot") {
                    hud_in_screenshots = parse_ascii_i32(v).map(|n| n != 0);
                } else if mouse_look.is_none() && k.eq_ignore_ascii_case(b"Mouse Look") {
                    mouse_look = parse_ascii_i32(v).map(|n| n != 0);
                }
            }
            ParsedSection::Keymapping => {
                if action_219.is_none() && k.eq_ignore_ascii_case(b"Action219") {
                    action_219 = Some(String::from_utf8_lossy(v).into_owned());
                } else if action_220.is_none() && k.eq_ignore_ascii_case(b"Action220") {
                    action_220 = Some(String::from_utf8_lossy(v).into_owned());
                }
            }
            ParsedSection::Other => {}
        }
    }

    let screen = match (width, height) {
        (Some(w), Some(h)) => Some(ScreenSettings {
            width: w,
            height: h,
            refresh: refresh.unwrap_or(crate::display::SAFE_HZ),
            fullscreen: fullscreen.unwrap_or(true),
        }),
        _ => None,
    };

    let look_about_keys = if matches!(
        (action_219.as_deref(), action_220.as_deref()),
        (None | Some(DEFAULT_LOOK_LEFT), None | Some(DEFAULT_LOOK_RIGHT))
    ) {
        LookAboutKeys::Default
    } else {
        LookAboutKeys::Remapped { left: action_219, right: action_220 }
    };

    IniSettings { screen, hud_in_screenshots, mouse_look, look_about_keys }
}

struct ByteLine {
    content: Vec<u8>,
    eol: Vec<u8>,
}

struct ByteIniDoc {
    lines: Vec<ByteLine>,
    default_eol: &'static [u8],
    trailing_eol: bool,
}

impl ByteIniDoc {
    fn from_raw(raw: &[u8], existed: bool) -> Self {
        let body = raw.strip_prefix(UTF8_BOM).unwrap_or(raw);
        let mut lines = Vec::new();
        let mut has_crlf = false;
        let mut has_lf = false;

        for (content, eol) in split_lines(body) {
            if eol == b"\r\n" {
                has_crlf = true;
            } else if eol == b"\n" {
                has_lf = true;
            }
            lines.push(ByteLine { content: content.to_vec(), eol: eol.to_vec() });
        }

        let default_eol: &'static [u8] = if !existed || has_crlf || !has_lf {
            b"\r\n"
        } else {
            b"\n"
        };
        let trailing_eol = !existed || body.is_empty() || body.ends_with(b"\n");

        Self { lines, default_eol, trailing_eol }
    }

    fn set(&mut self, section: &[u8], key: &[u8], value: &[u8]) {
        let mut in_section = false;
        let mut section_found = false;
        let mut insert_at = None;

        for (i, line) in self.lines.iter_mut().enumerate() {
            let trimmed = trim_ascii(&line.content);
            if let Some(sec_name) = section_header(trimmed) {
                in_section = sec_name.eq_ignore_ascii_case(section);
                if in_section {
                    section_found = true;
                    insert_at = Some(i + 1);
                }
                continue;
            }
            if in_section
                && let Some((k, v)) = split_key_value(trimmed)
            {
                if k.eq_ignore_ascii_case(key) {
                    if v != value {
                        let mut updated = Vec::with_capacity(k.len() + 1 + value.len());
                        updated.extend_from_slice(k);
                        updated.push(b'=');
                        updated.extend_from_slice(value);
                        line.content = updated;
                    }
                    return;
                }
                insert_at = Some(i + 1);
            }
        }

        let mut entry = Vec::with_capacity(key.len() + 1 + value.len());
        entry.extend_from_slice(key);
        entry.push(b'=');
        entry.extend_from_slice(value);

        if section_found {
            let idx = insert_at.unwrap_or(self.lines.len());
            if idx > 0 && self.lines[idx - 1].eol.is_empty() {
                self.lines[idx - 1].eol = self.default_eol.to_vec();
            }
            let eol = if idx < self.lines.len() || self.trailing_eol {
                self.default_eol.to_vec()
            } else {
                Vec::new()
            };
            self.lines.insert(idx, ByteLine { content: entry, eol });
        } else {
            if let Some(last) = self.lines.last_mut() {
                if last.eol.is_empty() {
                    last.eol = self.default_eol.to_vec();
                }
                if !trim_ascii(&last.content).is_empty() {
                    self.lines.push(ByteLine {
                        content: Vec::new(),
                        eol: self.default_eol.to_vec(),
                    });
                }
            }
            let mut header = Vec::with_capacity(section.len() + 2);
            header.push(b'[');
            header.extend_from_slice(section);
            header.push(b']');
            self.lines.push(ByteLine { content: header, eol: self.default_eol.to_vec() });
            let entry_eol = if self.trailing_eol { self.default_eol.to_vec() } else { Vec::new() };
            self.lines.push(ByteLine { content: entry, eol: entry_eol });
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        let cap: usize = self.lines.iter().map(|l| l.content.len() + l.eol.len()).sum();
        let mut out = Vec::with_capacity(cap);
        for line in self.lines {
            out.extend_from_slice(&line.content);
            out.extend_from_slice(&line.eol);
        }
        out
    }
}

fn apply_edit(original: &[u8], existed: bool, edit: IniEdit) -> Vec<u8> {
    let mut doc = ByteIniDoc::from_raw(original, existed);
    match edit {
        IniEdit::Screen(s) => {
            let w = s.width.to_string();
            let h = s.height.to_string();
            let r = s.refresh.to_string();
            doc.set(GRAPHICS_SECTION, b"Width", w.as_bytes());
            doc.set(GRAPHICS_SECTION, b"Height", h.as_bytes());
            doc.set(GRAPHICS_SECTION, b"RefreshRate", r.as_bytes());
            doc.set(GRAPHICS_SECTION, b"FullScreen", if s.fullscreen { b"1" } else { b"0" });
            doc.set(GRAPHICS_SECTION, b"V-Sync", b"1");
            if !s.fullscreen {
                doc.set(GRAPHICS_SECTION, b"AllowWindowedMode", b"1");
            }
            if s.refresh > crate::display::MAX_HZ_WITHOUT_HIGH_FREQUENCY {
                doc.set(GRAPHICS_SECTION, b"AllowHighMonitorFrequency", b"1");
            }
        }
        IniEdit::EnableHudInScreenshots => {
            doc.set(GAME_OPTIONS_SECTION, b"GUIsInScreenShot", b"1");
        }
    }
    doc.into_bytes()
}

fn split_lines(mut bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        match bytes.iter().position(|&b| b == b'\n') {
            Some(lf) => {
                if lf > 0 && bytes[lf - 1] == b'\r' {
                    out.push((&bytes[..lf - 1], &bytes[lf - 1..=lf]));
                } else {
                    out.push((&bytes[..lf], &bytes[lf..=lf]));
                }
                bytes = &bytes[lf + 1..];
            }
            None => {
                out.push((bytes, &[]));
                break;
            }
        }
    }
    out
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    let end = bytes[start..]
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| start + i + 1);
    &bytes[start..end]
}

fn section_header(trimmed: &[u8]) -> Option<&[u8]> {
    let inner = trimmed.strip_prefix(b"[")?.strip_suffix(b"]")?;
    Some(trim_ascii(inner))
}

fn split_key_value(trimmed: &[u8]) -> Option<(&[u8], &[u8])> {
    let eq = trimmed.iter().position(|&b| b == b'=')?;
    Some((trim_ascii(&trimmed[..eq]), trim_ascii(&trimmed[eq + 1..])))
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn parse_ascii_i32(bytes: &[u8]) -> Option<i32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

// --- Crash-safe atomic persistence --------------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-ini-{label}-{}-{n}", std::process::id()));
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

    #[test]
    fn missing_ini_inspects_as_defaults_and_creates_crlf_without_stock_backup() {
        let dir = temp_dir("missing-create");
        let ini = GameIni::new(&dir);

        let snap = ini.inspect();
        assert_eq!(snap.settings, Ok(IniSettings::default()));
        assert!(!snap.has_backup());
        assert_eq!(snap.screen(), None);

        let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        assert_eq!(screen.to_string(), "2560x1440 at 60 Hz (full screen)");

        // Plan performs zero disk writes.
        let plan = ini.plan(IniEdit::Screen(screen)).unwrap();
        assert!(!dir.join(INI_FILE_NAME).exists());
        assert!(!dir.join(BACKUP_FILE_NAME).exists());

        // Commit writes CRLF swkotor.ini with V-Sync=1 and no Stock Backup (file was missing).
        assert_eq!(plan.commit().unwrap(), IniCommit::Written);
        assert!(!dir.join(BACKUP_FILE_NAME).exists());
        assert!(tmp_files_in(&dir).is_empty());

        let written = fs::read_to_string(dir.join(INI_FILE_NAME)).unwrap();
        assert_eq!(
            written,
            "[Graphics Options]\r\nWidth=2560\r\nHeight=1440\r\nRefreshRate=60\r\nFullScreen=1\r\nV-Sync=1\r\n"
        );
        assert_eq!(ini.inspect().screen(), Some(screen));

        // Second identical edit is a byte-identical no-op: zero writes and still no Stock Backup.
        assert_eq!(ini.plan(IniEdit::Screen(screen)).unwrap().commit().unwrap(), IniCommit::Unchanged);
        assert!(!dir.join(BACKUP_FILE_NAME).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_win1252_and_crlf_strips_utf8_bom_and_writes_stock_backup_once() {
        let dir = temp_dir("ansi-bom-crlf");
        // UTF-8 BOM + Windows-1252 byte 0xE9 ('é') + mixed key casing + trailing section
        let raw: Vec<u8> = [
            UTF8_BOM,
            b"[Sound Options]\r\nMusic Volume=85\r\nDevice=Caf",
            &[0xE9],
            b"\r\n\r\n[graphics options]\r\nV-Sync=1\r\nFullScreen=1\r\n\r\n[Other]\r\nA=1\r\n",
        ]
        .concat();
        fs::write(dir.join(INI_FILE_NAME), &raw).unwrap();

        let ini = GameIni::new(&dir);
        // Inspection strips BOM and parses defaults cleanly despite non-UTF-8 bytes.
        assert_eq!(ini.inspect().settings, Ok(IniSettings::default()));

        let windowed_high_hz = ScreenSettings { width: 1920, height: 1080, refresh: 144, fullscreen: false };
        assert_eq!(windowed_high_hz.to_string(), "1920x1080 at 144 Hz (windowed)");

        assert_eq!(
            ini.plan(IniEdit::Screen(windowed_high_hz)).unwrap().commit().unwrap(),
            IniCommit::Written
        );
        assert!(tmp_files_in(&dir).is_empty());

        // Stock Backup preserves exact pre-edit raw bytes (including BOM and Windows-1252 byte).
        assert_eq!(fs::read(dir.join(BACKUP_FILE_NAME)).unwrap(), raw);
        let after_snap = ini.inspect();
        assert_eq!(after_snap.backup_file_name(), Some(BACKUP_FILE_NAME));
        assert_eq!(after_snap.screen(), Some(windowed_high_hz));

        // Updated swkotor.ini strips BOM, preserves 0xE9, keeps CRLF and section boundaries,
        // and adds AllowWindowedMode=1 and AllowHighMonitorFrequency=1.
        let updated = fs::read(dir.join(INI_FILE_NAME)).unwrap();
        assert!(!updated.starts_with(UTF8_BOM));
        assert!(updated.windows(b"Device=Caf\xE9\r\n".len()).any(|w| w == b"Device=Caf\xE9\r\n"));
        assert!(updated.windows(b"Music Volume=85\r\n".len()).any(|w| w == b"Music Volume=85\r\n"));
        assert!(
            updated
                .windows(b"AllowWindowedMode=1\r\nAllowHighMonitorFrequency=1\r\n\r\n[Other]".len())
                .any(|w| w == b"AllowWindowedMode=1\r\nAllowHighMonitorFrequency=1\r\n\r\n[Other]")
        );

        // Subsequent edit does not overwrite the existing Stock Backup.
        let next_screen = ScreenSettings { width: 1280, height: 720, refresh: 60, fullscreen: true };
        assert_eq!(ini.plan(IniEdit::Screen(next_screen)).unwrap().commit().unwrap(), IniCommit::Written);
        assert_eq!(fs::read(dir.join(BACKUP_FILE_NAME)).unwrap(), raw);

        // Repeating the same screen is a no-op.
        assert_eq!(ini.plan(IniEdit::Screen(next_screen)).unwrap().commit().unwrap(), IniCommit::Unchanged);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_lf_and_missing_trailing_newline_and_respects_legacy_stock_backup() {
        let dir = temp_dir("lf-legacy-backup");
        let legacy_backup = dir.join(LEGACY_BACKUP_FILE_NAME);
        fs::write(&legacy_backup, b"legacy-original").unwrap();
        fs::write(dir.join(INI_FILE_NAME), b"[A]\nx=1").unwrap();

        let ini = GameIni::new(&dir);
        assert_eq!(ini.inspect().backup, Some(legacy_backup.clone()));

        assert_eq!(
            ini.plan(IniEdit::EnableHudInScreenshots).unwrap().commit().unwrap(),
            IniCommit::Written
        );
        assert_eq!(
            fs::read(dir.join(INI_FILE_NAME)).unwrap(),
            b"[A]\nx=1\n\n[Game Options]\nGUIsInScreenShot=1"
        );
        // Legacy backup prevented creating a second swkotor.ini.suite-backup.
        assert!(!dir.join(BACKUP_FILE_NAME).exists());
        assert_eq!(fs::read(&legacy_backup).unwrap(), b"legacy-original");

        // Re-enabling GUIsInScreenShot=1 is a no-op with zero writes.
        assert_eq!(
            ini.plan(IniEdit::EnableHudInScreenshots).unwrap().commit().unwrap(),
            IniCommit::Unchanged
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn noop_edit_on_existing_file_creates_no_stock_backup_unless_bom_present() {
        let dir = temp_dir("noop-vs-bom");
        let ini = GameIni::new(&dir);

        // Existing BOM-free file already matching GUIsInScreenShot=1 -> no write, no backup.
        let clean = b"[Game Options]\r\nGUIsInScreenShot = 1\r\n";
        fs::write(dir.join(INI_FILE_NAME), clean).unwrap();
        assert_eq!(
            ini.plan(IniEdit::EnableHudInScreenshots).unwrap().commit().unwrap(),
            IniCommit::Unchanged
        );
        assert!(!dir.join(BACKUP_FILE_NAME).exists());
        assert_eq!(fs::read(dir.join(INI_FILE_NAME)).unwrap(), clean);

        // BOM-prefixed file with matching value still strips BOM once (backing up original BOM bytes).
        let with_bom = [UTF8_BOM, b"[Game Options]\r\nGUIsInScreenShot=1\r\n"].concat();
        fs::write(dir.join(INI_FILE_NAME), &with_bom).unwrap();
        assert_eq!(
            ini.plan(IniEdit::EnableHudInScreenshots).unwrap().commit().unwrap(),
            IniCommit::Written
        );
        assert_eq!(fs::read(dir.join(BACKUP_FILE_NAME)).unwrap(), with_bom);
        assert_eq!(
            fs::read(dir.join(INI_FILE_NAME)).unwrap(),
            b"[Game Options]\r\nGUIsInScreenShot=1\r\n"
        );
        // Now BOM-free -> next call is Unchanged.
        assert_eq!(
            ini.plan(IniEdit::EnableHudInScreenshots).unwrap().commit().unwrap(),
            IniCommit::Unchanged
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_parses_input_screenshot_and_keymapping_states_in_one_pass() {
        let dir = temp_dir("parse-all");
        let ini = GameIni::new(&dir);

        // Explicit default look-about keys (28 / 29), Mouse Look off, GUIsInScreenShot=1
        fs::write(
            dir.join(INI_FILE_NAME),
            b"[Graphics Options]\nWidth=1600\nHeight=900\n\n[Game Options]\nMouse Look=0\nGUIsInScreenShot=1\n\n[Keymapping]\nAction219=28\nAction220=29\n",
        )
        .unwrap();
        let s1 = ini.inspect().settings.unwrap();
        assert_eq!(
            s1.screen,
            Some(ScreenSettings { width: 1600, height: 900, refresh: 60, fullscreen: true })
        );
        assert_eq!(s1.mouse_look, Some(false));
        assert_eq!(s1.hud_in_screenshots, Some(true));
        assert_eq!(s1.look_about_keys, LookAboutKeys::Default);
        assert_eq!(s1.look_about_keys.to_string(), "Left / Right Ctrl");

        // Remapped single key + Mouse Look on + GUIsInScreenShot=0
        fs::write(
            dir.join(INI_FILE_NAME),
            b"[Game Options]\nMouse Look=1\nGUIsInScreenShot=0\n\n[Keymapping]\nAction219=42\n",
        )
        .unwrap();
        let s2 = ini.inspect().settings.unwrap();
        assert_eq!(s2.screen, None);
        assert_eq!(s2.mouse_look, Some(true));
        assert_eq!(s2.hud_in_screenshots, Some(false));
        assert_eq!(
            s2.look_about_keys,
            LookAboutKeys::Remapped { left: Some("42".into()), right: None }
        );
        assert_eq!(s2.look_about_keys.to_string(), "Action219=42, Action220=default");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_ini_surfaces_non_fatally_on_inspect_and_fails_closed_on_plan() {
        let dir = temp_dir("unreadable");
        // Place a directory at swkotor.ini to guarantee a cross-platform non-NotFound read error.
        fs::create_dir(dir.join(INI_FILE_NAME)).unwrap();
        let backup = dir.join(BACKUP_FILE_NAME);
        fs::write(&backup, b"existing-backup").unwrap();

        let ini = GameIni::new(&dir);
        let snap = ini.inspect();
        assert!(snap.settings.is_err(), "expected unreadable IniSnapshot");
        assert_eq!(snap.screen(), None);
        assert_eq!(snap.backup, Some(backup.clone()));
        assert_eq!(snap.backup_file_name(), Some(BACKUP_FILE_NAME));

        let err = ini
            .plan(IniEdit::Screen(ScreenSettings { width: 1920, height: 1080, refresh: 60, fullscreen: true }))
            .unwrap_err();
        assert!(err.contains("swkotor.ini"), "unexpected error: {err}");
        assert!(ini.plan(IniEdit::EnableHudInScreenshots).is_err());

        // Directory and existing backup remain completely untouched.
        assert!(dir.join(INI_FILE_NAME).is_dir());
        assert_eq!(fs::read(&backup).unwrap(), b"existing-backup");
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_regular_stock_backup_path_fails_closed_before_modifying_ini() {
        let dir = temp_dir("bad-backup-path");
        let original = b"[Graphics Options]\r\nWidth=800\r\nHeight=600\r\n";
        fs::write(dir.join(INI_FILE_NAME), original).unwrap();
        let ini = GameIni::new(&dir);

        // Directory occupying swkotor.ini.suite-backup aborts plan() cleanly.
        fs::create_dir(dir.join(BACKUP_FILE_NAME)).unwrap();
        let err = ini.plan(IniEdit::EnableHudInScreenshots).unwrap_err();
        assert!(err.contains(BACKUP_FILE_NAME), "unexpected error: {err}");
        assert_eq!(fs::read(dir.join(INI_FILE_NAME)).unwrap(), original);
        fs::remove_dir(dir.join(BACKUP_FILE_NAME)).unwrap();

        // Directory occupying legacy swkotor.ini.widescreen-backup also fails closed.
        fs::create_dir(dir.join(LEGACY_BACKUP_FILE_NAME)).unwrap();
        let err2 = ini.plan(IniEdit::EnableHudInScreenshots).unwrap_err();
        assert!(err2.contains(LEGACY_BACKUP_FILE_NAME), "unexpected error: {err2}");
        assert_eq!(fs::read(dir.join(INI_FILE_NAME)).unwrap(), original);
        assert!(!dir.join(BACKUP_FILE_NAME).exists());

        // A path becoming non-regular between plan() and commit() also fails closed in commit().
        fs::remove_dir(dir.join(LEGACY_BACKUP_FILE_NAME)).unwrap();
        let plan = ini.plan(IniEdit::EnableHudInScreenshots).unwrap();
        fs::create_dir(dir.join(BACKUP_FILE_NAME)).unwrap();
        assert!(plan.commit().is_err());
        assert_eq!(fs::read(dir.join(INI_FILE_NAME)).unwrap(), original);
        assert!(tmp_files_in(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
