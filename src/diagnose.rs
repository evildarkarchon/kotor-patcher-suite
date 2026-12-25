//! Input, overlay, screenshot, and Windows Event Log crash diagnostics for `swkotor.exe`.

use crate::ini::{IniSnapshot, LookAboutKeys};
use crate::prefs::{DateTime, PatchHistory};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub ok: bool,
    pub text: String,
}

/// Windows Accessibility feature whose registry `Flags` value is queried via [`HostEnv`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessibilityKey {
    FilterKeys,
    StickyKeys,
}

/// Unified operating-system host seam for Diagnostics (host queries and OS settings launches).
///
/// Local **Game Installation** write-access probes live on [`crate::install::GameInstall`];
/// `swkotor.ini` settings cross into [`DiagnosticsSnapshot::capture`] as an already-inspected
/// [`IniSnapshot`].
pub trait HostEnv {
    /// Returns executable names of currently running host processes.
    fn process_names(&self) -> Vec<String>;
    /// Returns the Windows Accessibility `Flags` bitmask for the given [`AccessibilityKey`].
    fn accessibility_flags(&self, key: AccessibilityKey) -> Option<u32>;
    /// Returns whether Print Screen is configured to open Windows Snipping Tool.
    fn print_screen_opens_snipping(&self) -> Option<bool>;
    /// Queries recent Windows Application Event Log `Application Error` (EventID 1000) XML entries.
    fn query_app_error_events_xml(&self, max_events: usize) -> Result<String, String>;
    /// Opens OS keyboard accessibility settings (Windows Settings → Accessibility → Keyboard).
    fn open_keyboard_settings(&self) -> Result<(), String>;
    /// Converts a host-local wall-clock [`DateTime`] into a UTC [`DateTime`].
    fn local_to_utc(&self, local: DateTime) -> Option<DateTime>;
    /// Converts a UTC [`DateTime`] into a host-local wall-clock [`DateTime`] for display.
    fn utc_to_local(&self, utc: DateTime) -> Option<DateTime>;
}

/// Production [`HostEnv`] adapter backed by Win32 APIs on Windows and a deterministic stub elsewhere.
pub struct SystemHost;

impl HostEnv for SystemHost {
    fn process_names(&self) -> Vec<String> {
        imp::process_names()
    }

    fn accessibility_flags(&self, key: AccessibilityKey) -> Option<u32> {
        imp::accessibility_flags(key)
    }

    fn print_screen_opens_snipping(&self) -> Option<bool> {
        imp::snipping_setting()
    }

    fn query_app_error_events_xml(&self, max_events: usize) -> Result<String, String> {
        imp::query_app_error_events_xml(max_events)
    }

    fn open_keyboard_settings(&self) -> Result<(), String> {
        imp::open_keyboard_settings()
    }

    fn local_to_utc(&self, local: DateTime) -> Option<DateTime> {
        imp::local_to_utc(local)
    }

    fn utc_to_local(&self, utc: DateTime) -> Option<DateTime> {
        imp::utc_to_local(utc)
    }
}

/// In-memory [`HostEnv`] test double for deterministic diagnostics tests.
#[cfg(test)]
#[derive(Debug)]
pub struct MockHost {
    pub processes: Vec<String>,
    pub process_names_calls: std::sync::atomic::AtomicUsize,
    pub filter_keys_flags: Option<u32>,
    pub sticky_keys_flags: Option<u32>,
    pub print_screen_opens_snipping: Option<bool>,
    pub event_log_xml: Result<String, String>,
    pub open_keyboard_settings_result: Result<(), String>,
    pub open_keyboard_settings_calls: std::sync::atomic::AtomicUsize,
    /// Fixed local offset from UTC in minutes (e.g. `Some(-480)` for UTC-8, `Some(540)` for UTC+9),
    /// or `None` when local timezone conversion is unavailable.
    pub utc_offset_minutes: Option<i32>,
}

#[cfg(test)]
impl MockHost {
    pub fn process_names_call_count(&self) -> usize {
        self.process_names_calls.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn open_keyboard_settings_call_count(&self) -> usize {
        self.open_keyboard_settings_calls
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
impl Default for MockHost {
    fn default() -> Self {
        Self {
            processes: Vec::new(),
            process_names_calls: std::sync::atomic::AtomicUsize::new(0),
            filter_keys_flags: None,
            sticky_keys_flags: None,
            print_screen_opens_snipping: Some(false),
            event_log_xml: Ok(String::new()),
            open_keyboard_settings_result: Ok(()),
            open_keyboard_settings_calls: std::sync::atomic::AtomicUsize::new(0),
            utc_offset_minutes: Some(0),
        }
    }
}

#[cfg(test)]
impl HostEnv for MockHost {
    fn process_names(&self) -> Vec<String> {
        self.process_names_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.processes.clone()
    }

    fn accessibility_flags(&self, key: AccessibilityKey) -> Option<u32> {
        match key {
            AccessibilityKey::FilterKeys => self.filter_keys_flags,
            AccessibilityKey::StickyKeys => self.sticky_keys_flags,
        }
    }

    fn print_screen_opens_snipping(&self) -> Option<bool> {
        self.print_screen_opens_snipping
    }

    fn query_app_error_events_xml(&self, _max_events: usize) -> Result<String, String> {
        self.event_log_xml.clone()
    }

    fn open_keyboard_settings(&self) -> Result<(), String> {
        self.open_keyboard_settings_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.open_keyboard_settings_result.clone()
    }

    fn local_to_utc(&self, local: DateTime) -> Option<DateTime> {
        self.utc_offset_minutes.and_then(|offset| local.add_minutes(-offset))
    }

    fn utc_to_local(&self, utc: DateTime) -> Option<DateTime> {
        self.utc_offset_minutes.and_then(|offset| utc.add_minutes(offset))
    }
}

/// **Game Installation** inputs used when capturing a [`DiagnosticsSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameDiagnosticsInput<'a> {
    pub ini: &'a IniSnapshot,
    pub large_address_aware: bool,
    pub any_patch_applied: bool,
}

/// Single-pass cached diagnostics snapshot for host and **Game Installation** checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticsSnapshot {
    pub interfering_overlays: Vec<String>,
    pub input_checks: Vec<Item>,
    pub screenshot_checks: Vec<Item>,
}

impl DiagnosticsSnapshot {
    /// Captures a unified snapshot using at most one process scan and zero `swkotor.ini`
    /// filesystem reads.
    pub fn capture(install: Option<&GameDiagnosticsInput<'_>>, host: &dyn HostEnv) -> Self {
        let interfering_overlays = detect_interfering_overlays(&host.process_names());
        let mut input_checks = Vec::new();
        let mut screenshot_checks = Vec::new();

        match install {
            Some(game) => push_ini_input_checks(&mut input_checks, game.ini),
            None => input_checks.push(Item {
                ok: false,
                text: "Select a valid Game Installation to check swkotor.ini mouse-look and keymapping settings.".into(),
            }),
        }

        for (key, name, effect) in [
            (AccessibilityKey::FilterKeys, "Filter Keys", "ignores short or repeated key presses"),
            (AccessibilityKey::StickyKeys, "Sticky Keys", "turns Shift, Ctrl, and Alt into toggles"),
        ] {
            match host.accessibility_flags(key) {
                Some(f) if f & 1 != 0 => input_checks.push(Item {
                    ok: false,
                    text: format!("{name} is ON ({effect}). Disable in Settings → Accessibility → Keyboard."),
                }),
                Some(_) => input_checks.push(Item { ok: true, text: format!("{name} is off.") }),
                None => {}
            }
        }
        input_checks.push(interfering_overlay_item(
            &interfering_overlays,
            "can intercept DirectInput keys",
        ));

        screenshot_checks.push(match host.print_screen_opens_snipping() {
            Some(false) => Item {
                ok: true,
                text: "Print Screen does not hijack focus for Snipping Tool.".into(),
            },
            Some(true) => Item {
                ok: false,
                text: "Print Screen opens Windows Snipping Tool, which steals focus from full-screen KotOR.".into(),
            },
            None => Item {
                ok: false,
                text: "Print Screen likely opens Snipping Tool (Windows 11 default), which can interrupt full-screen games.".into(),
            },
        });
        screenshot_checks.push(interfering_overlay_item(
            &interfering_overlays,
            "can steal focus during capture",
        ));
        match install {
            Some(game) => push_install_screenshot_checks(&mut screenshot_checks, game),
            None => screenshot_checks.push(Item {
                ok: false,
                text: "Select a valid Game Installation to check Large Address Aware and GUIsInScreenShot settings.".into(),
            }),
        }

        Self { interfering_overlays, input_checks, screenshot_checks }
    }
}

const INTERFERING_OVERLAYS: &[(&str, &str)] = &[
    ("snippingtool", "Windows Snipping Tool"),
    ("screenclippinghost", "Windows screen capture"),
    ("discord", "Discord (in-game overlay)"),
    ("galaxyclient", "GOG Galaxy (in-game overlay)"),
    ("nvidia overlay", "NVIDIA overlay (GeForce Experience / NVIDIA app)"),
    ("steam", "Steam (overlay, if launched from Steam)"),
    ("xboxgamebar", "Xbox Game Bar"),
    ("gamebar", "Xbox Game Bar"),
    ("rtss", "RivaTuner Statistics Server"),
    ("msiafterburner", "MSI Afterburner"),
    ("obs", "OBS Studio"),
    ("medal", "Medal"),
    ("fraps", "Fraps"),
    ("sharex", "ShareX"),
    ("lightshot", "Lightshot"),
    ("greenshot", "Greenshot"),
];

fn detect_interfering_overlays(process_names: &[String]) -> Vec<String> {
    let lowered: Vec<String> = process_names.iter().map(|n| n.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for (prefix, label) in INTERFERING_OVERLAYS {
        let hit = lowered.iter().any(|n| n.starts_with(prefix));
        if hit && !out.iter().any(|o| o == label) {
            out.push((*label).to_string());
        }
    }
    out
}

fn interfering_overlay_item(overlays: &[String], impact: &str) -> Item {
    if overlays.is_empty() {
        Item { ok: true, text: "No interfering overlays detected.".into() }
    } else {
        Item {
            ok: false,
            text: format!("Interfering overlays detected ({impact}): {}.", overlays.join(", ")),
        }
    }
}

fn push_ini_input_checks(items: &mut Vec<Item>, ini: &IniSnapshot) {
    let settings = match &ini.settings {
        Ok(s) => s,
        Err(reason) => {
            items.push(Item {
                ok: false,
                text: format!(
                    "Could not read swkotor.ini ({reason}); Mouse Look and look-about hold keys could not be checked."
                ),
            });
            return;
        }
    };

    items.push(match settings.mouse_look {
        Some(false) => Item { ok: true, text: "Mouse Look is off in swkotor.ini.".into() },
        Some(true) => Item {
            ok: false,
            text: "Mouse Look is ON in swkotor.ini (mouse rotates camera and movement keys strafe).".into(),
        },
        None => Item { ok: true, text: "Mouse Look is unset (defaults to off).".into() },
    });

    items.push(match &settings.look_about_keys {
        LookAboutKeys::Default => Item {
            ok: true,
            text: "Look-about hold keys are default (Left / Right Ctrl).".into(),
        },
        remapped @ LookAboutKeys::Remapped { .. } => Item {
            ok: false,
            text: format!("Look-about hold keys remapped ({remapped})."),
        },
    });
}

fn push_install_screenshot_checks(items: &mut Vec<Item>, game: &GameDiagnosticsInput<'_>) {
    items.push(if game.large_address_aware {
        Item { ok: true, text: "Large Address Aware enabled (game can use up to 4 GB).".into() }
    } else {
        Item {
            ok: false,
            text: "Game is limited to 2 GB; high-res screenshots allocate large unchecked buffers.".into(),
        }
    });
    items.push(match &game.ini.settings {
        Ok(s) if s.hud_in_screenshots == Some(true) => {
            Item { ok: true, text: "GUIsInScreenShot=1 (uses safer direct framebuffer capture).".into() }
        }
        Ok(_) => Item {
            ok: false,
            text: "GUIsInScreenShot is off: no-HUD capture re-renders the scene and can crash on menus/loading.".into(),
        },
        Err(reason) => Item {
            ok: false,
            text: format!("Could not read swkotor.ini ({reason}); GUIsInScreenShot could not be checked."),
        },
    });
    if game.any_patch_applied {
        items.push(Item {
            ok: true,
            text: "Suite patches do not alter screenshot code; only buffer size scales with resolution.".into(),
        });
    }
}

/// Number of recent `Application Error` (EventID 1000) events requested from Windows Event Log
/// before filtering to `swkotor.exe` crashes.
const EVENT_LOG_FETCH_LIMIT: usize = 50;

/// Classification of the faulting module reported in a **Crash Report**.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultModuleKind {
    GameExecutable,
    NvidiaOpenGlDriver,
    Other,
}

/// Structured Windows Application Event Log crash for `swkotor.exe` correlated with **Patch History**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashReport {
    /// Canonical UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) parsed from Event Log `SystemTime`.
    pub timestamp_utc: String,
    /// Display timestamp in host-local time (`YYYY-MM-DD HH:MM:SS`), or labeled UTC fallback
    /// (`YYYY-MM-DD HH:MM:SS UTC`) when local conversion is unavailable.
    pub display_time: String,
    /// Faulting module filename (e.g. `swkotor.exe`, `nvoglv32.dll`, `KERNELBASE.dll`).
    pub module: String,
    /// High-level classification of [`Self::module`].
    pub module_kind: FaultModuleKind,
    /// Normalized `0x`-prefixed fault offset (or empty if unavailable).
    pub fault_offset: String,
    /// Optional normalized `0x`-prefixed exception code (e.g. `Some("0xc0000005")`).
    pub exception_code: Option<String>,
    /// Number of other returned **Crash Report**s matching this module (case-insensitive) and fault offset.
    pub duplicate_matches: usize,
    /// Active **Patch** and **Override HUD** summary from **Patch History** at crash time,
    /// or `None` if the crash occurred before recorded history.
    pub active_state: Option<String>,
}

impl CrashReport {
    /// Returns `true` when the fault occurred outside `swkotor.exe` (e.g. inside a graphics driver).
    pub fn is_external_fault(&self) -> bool {
        self.module_kind != FaultModuleKind::GameExecutable
    }

    /// Formats a human-readable summary line for UI or diagnostic output.
    pub fn display_line(&self) -> String {
        let whose = match self.module_kind {
            FaultModuleKind::GameExecutable => "inside swkotor.exe".to_string(),
            FaultModuleKind::NvidiaOpenGlDriver => format!("inside {} (NVIDIA OpenGL driver)", self.module),
            FaultModuleKind::Other => {
                if self.module.is_empty() {
                    "inside an unknown module".to_string()
                } else {
                    format!("inside {}", self.module)
                }
            }
        };
        let mut text = format!("{}: fault {whose}", self.display_time);
        if !self.fault_offset.is_empty() {
            text.push_str(&format!(" @ {}", self.fault_offset));
        }
        if let Some(code) = &self.exception_code {
            text.push_str(&format!(" (exception {code})"));
        }
        text.push('.');
        if self.duplicate_matches > 0 {
            text.push_str(&format!(" Matches {} other crash(es).", self.duplicate_matches));
        }
        match &self.active_state {
            Some(st) => text.push_str(&format!(" Active at time: {st}.")),
            None => text.push_str(" (Prior to suite history.)"),
        }
        text
    }
}

/// Queries recent `Application Error` EventID 1000 XML entries via `host`, parses `swkotor.exe`
/// crashes in UTC, correlates each crash against `history`, and formats local display timestamps.
pub fn inspect_crashes(
    max: usize,
    history: Option<&PatchHistory>,
    host: &dyn HostEnv,
) -> Result<Vec<CrashReport>, String> {
    let xml = host.query_app_error_events_xml(EVENT_LOG_FETCH_LIMIT)?;
    let loaded_history = history
        .map(|h| h.load(|local| host.local_to_utc(local)))
        .unwrap_or_default();

    let mut reports: Vec<CrashReport> = parse_app_error_events_xml(&xml)
        .into_iter()
        .take(max)
        .map(|ev| {
            let display_time = match host.utc_to_local(ev.utc) {
                Some(local) => local.format_local(),
                None => ev.utc.format_utc_display(),
            };
            let active_state = loaded_history.state_at(ev.utc).map(str::to_string);
            let module_kind = classify_fault_module(&ev.module);
            CrashReport {
                timestamp_utc: ev.utc.format_utc(),
                display_time,
                module: ev.module,
                module_kind,
                fault_offset: ev.fault_offset,
                exception_code: ev.exception_code,
                duplicate_matches: 0,
                active_state,
            }
        })
        .collect();

    for i in 0..reports.len() {
        if reports[i].fault_offset.is_empty() {
            continue;
        }
        let matches = reports
            .iter()
            .enumerate()
            .filter(|&(j, other)| {
                j != i
                    && other.module.eq_ignore_ascii_case(&reports[i].module)
                    && other.fault_offset == reports[i].fault_offset
            })
            .count();
        reports[i].duplicate_matches = matches;
    }

    Ok(reports)
}

struct ParsedAppErrorEvent {
    utc: DateTime,
    module: String,
    fault_offset: String,
    exception_code: Option<String>,
}

fn classify_fault_module(module: &str) -> FaultModuleKind {
    if module.eq_ignore_ascii_case("swkotor.exe") {
        FaultModuleKind::GameExecutable
    } else if module.to_ascii_lowercase().starts_with("nvogl") {
        FaultModuleKind::NvidiaOpenGlDriver
    } else {
        FaultModuleKind::Other
    }
}

fn normalize_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if body.is_empty() {
        return None;
    }
    Some(format!("0x{}", body.to_ascii_lowercase()))
}

struct XmlElement<'a> {
    attrs: &'a str,
    /// Inner XML text, or `None` for self-closing elements (`<Tag .../>`).
    body: Option<&'a str>,
    /// Remainder of the input slice immediately following this element.
    rest: &'a str,
}

/// Scans the next `<tag .../>` or `<tag ...>...</tag>` element from `s`.
fn next_xml_element<'a>(s: &'a str, tag: &str) -> Option<XmlElement<'a>> {
    let (_, after_open_name) = find_tag_start(s, tag)?;
    let (open_end, self_closing, attrs) = scan_open_tag(&s[after_open_name..])?;
    let body_start = after_open_name + open_end;
    if self_closing {
        return Some(XmlElement { attrs, body: None, rest: &s[body_start..] });
    }
    let close_tag = format!("</{tag}>");
    let close_rel = s[body_start..].find(&close_tag)?;
    let body = &s[body_start..body_start + close_rel];
    let rest = &s[body_start + close_rel + close_tag.len()..];
    Some(XmlElement { attrs, body: Some(body), rest })
}

fn parse_app_error_events_xml(xml: &str) -> Vec<ParsedAppErrorEvent> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(el) = next_xml_element(rest, "Event") {
        rest = el.rest;
        if let Some(ev) = el.body.and_then(parse_single_event_xml) {
            out.push(ev);
        }
    }
    out
}

fn parse_single_event_xml(event_body: &str) -> Option<ParsedAppErrorEvent> {
    let time_el = next_xml_element(event_body, "TimeCreated")?;
    let sys_time = find_attr(time_el.attrs, "SystemTime")?;
    let utc = DateTime::parse_utc(&sys_time)?;

    let event_data = next_xml_element(event_body, "EventData")?.body?;

    let mut items: Vec<(Option<String>, String)> = Vec::new();
    let mut cursor = event_data;
    while let Some(el) = next_xml_element(cursor, "Data") {
        cursor = el.rest;
        let name = find_attr(el.attrs, "Name");
        let value = el.body.map(unescape_xml).unwrap_or_default();
        items.push((name, value));
    }

    let has_named = items.iter().any(|(name, _)| name.is_some());
    let field = |names: &[&str], pos: usize| -> Option<&str> {
        if has_named {
            items.iter().find_map(|(n, v)| {
                n.as_deref()
                    .filter(|name| names.iter().any(|wanted| name.eq_ignore_ascii_case(wanted)))
                    .map(|_| v.as_str())
            })
        } else {
            items.get(pos).map(|(_, v)| v.as_str())
        }
    };

    let app_name = field(&["AppName"], 0)?.trim();
    if !app_name.eq_ignore_ascii_case("swkotor.exe") {
        return None;
    }
    let module = field(&["ModuleName"], 3).unwrap_or("").trim().to_string();
    let exception_code = field(&["ExceptionCode"], 6).and_then(normalize_hex);
    let fault_offset = field(&["FaultingOffset", "FaultOffset"], 7)
        .and_then(normalize_hex)
        .unwrap_or_default();

    Some(ParsedAppErrorEvent { utc, module, fault_offset, exception_code })
}

/// Finds the start and post-name offset of `<{tag}` delimited by whitespace, `>`, or `/`.
fn find_tag_start(s: &str, tag: &str) -> Option<(usize, usize)> {
    let needle = format!("<{tag}");
    let mut offset = 0;
    while let Some(rel) = s[offset..].find(&needle) {
        let start = offset + rel;
        let after = start + needle.len();
        let next = s.as_bytes().get(after).copied();
        if matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
            return Some((start, after));
        }
        offset = after;
    }
    None
}

/// Scans from right after `<TagName` to its closing `>`, respecting quoted attribute values.
fn scan_open_tag(s: &str) -> Option<(usize, bool, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                } else if b == b'>' {
                    let before = s[..i].trim_end();
                    let (self_closing, attrs) = match before.strip_suffix('/') {
                        Some(stripped) => (true, stripped),
                        None => (false, before),
                    };
                    return Some((i + 1, self_closing, attrs));
                }
            }
        }
        i += 1;
    }
    None
}

/// Extracts and unescapes attribute `target` from an XML tag's attribute substring.
fn find_attr(attrs: &str, target: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'\'' && bytes[i] != b'"') {
            break;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let raw_val = &attrs[val_start..i];
        i += 1;
        if name.eq_ignore_ascii_case(target) {
            return Some(unescape_xml(raw_val));
        }
    }
    None
}

/// Single-pass XML entity unescaping (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, and numeric refs).
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix('#')
                    .and_then(|num| {
                        if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            num.parse::<u32>().ok()
                        }
                    })
                    .and_then(char::from_u32),
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
mod imp {
    use super::AccessibilityKey;
    use crate::prefs::DateTime;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, SYSTEMTIME};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::System::Time::{
        SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn to_system_time(dt: DateTime) -> Option<SYSTEMTIME> {
        dt.to_unix_secs()?;
        Some(SYSTEMTIME {
            wYear: dt.year,
            wMonth: u16::from(dt.month),
            wDayOfWeek: 0,
            wDay: u16::from(dt.day),
            wHour: u16::from(dt.hour),
            wMinute: u16::from(dt.minute),
            wSecond: u16::from(dt.second),
            wMilliseconds: 0,
        })
    }

    fn from_system_time(st: SYSTEMTIME) -> DateTime {
        DateTime {
            year: st.wYear,
            month: st.wMonth as u8,
            day: st.wDay as u8,
            hour: st.wHour as u8,
            minute: st.wMinute as u8,
            second: st.wSecond as u8,
        }
    }

    pub fn query_app_error_events_xml(max_events: usize) -> Result<String, String> {
        let count_arg = format!("/c:{max_events}");
        let out = std::process::Command::new("wevtutil")
            .args([
                "qe",
                "Application",
                "/q:*[System[Provider[@Name='Application Error'] and (EventID=1000)]]",
                &count_arg,
                "/rd:true",
                "/f:xml",
            ])
            .output()
            .map_err(|e| format!("Couldn't query Windows Event Log: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if stderr.is_empty() {
                return Err(format!("Windows Event Log query failed ({}).", out.status));
            }
            return Err(format!("Windows Event Log query failed: {stderr}"));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn local_to_utc(local: DateTime) -> Option<DateTime> {
        let src = to_system_time(local)?;
        let mut dst = unsafe { std::mem::zeroed() };
        let ok = unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &src, &mut dst) };
        (ok != 0).then(|| from_system_time(dst))
    }

    pub fn utc_to_local(utc: DateTime) -> Option<DateTime> {
        let src = to_system_time(utc)?;
        let mut dst = unsafe { std::mem::zeroed() };
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &src, &mut dst) };
        (ok != 0).then(|| from_system_time(dst))
    }

    pub fn process_names() -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return out;
            }
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                out.push(String::from_utf16_lossy(&e.szExeFile[..len]));
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn accessibility_flags(key: AccessibilityKey) -> Option<u32> {
        use windows_sys::Win32::System::Registry::RRF_RT_REG_SZ;
        let subkey = match key {
            AccessibilityKey::FilterKeys => "Keyboard Response",
            AccessibilityKey::StickyKeys => "StickyKeys",
        };
        let key = wide(&format!(r"Control Panel\Accessibility\{subkey}"));
        let value = wide("Flags");
        let mut buf = [0u16; 32];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if r != 0 {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().parse().ok()
    }

    pub fn snipping_setting() -> Option<bool> {
        let key = wide(r"Control Panel\Keyboard");
        let name = wide("PrintScreenKeyForSnippingEnabled");
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        (r == 0).then_some(value != 0)
    }

    pub fn open_keyboard_settings() -> Result<(), String> {
        std::process::Command::new("explorer")
            .arg("ms-settings:easeofaccess-keyboard")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Couldn't open Windows Settings: {e}"))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::AccessibilityKey;
    use crate::prefs::DateTime;

    pub fn process_names() -> Vec<String> {
        Vec::new()
    }
    pub fn snipping_setting() -> Option<bool> {
        Some(false)
    }
    pub fn accessibility_flags(_key: AccessibilityKey) -> Option<u32> {
        None
    }
    pub fn query_app_error_events_xml(_max_events: usize) -> Result<String, String> {
        Err("Windows Event Log crash inspection is only available on Windows.".into())
    }
    pub fn open_keyboard_settings() -> Result<(), String> {
        Err("Windows Keyboard Settings is only available on Windows.".into())
    }
    pub fn local_to_utc(local: DateTime) -> Option<DateTime> {
        Some(local)
    }
    pub fn utc_to_local(_utc: DateTime) -> Option<DateTime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-diagnose-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn inspect_crashes_parses_win11_named_xml_and_correlates_in_utc() {
        let dir = temp_dir("win11-xml");
        let hist_path = dir.join("history.txt");
        fs::write(&hist_path, "2026-11-26T01:00:00Z\tLarge Address Aware\n").unwrap();
        let history = PatchHistory::at(&hist_path);

        let xml = concat!(
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><Provider Name='Application Error'/><EventID>1000</EventID>",
            "<TimeCreated SystemTime='2026-11-26T01:33:28.3956711Z'/></System>",
            "<EventData>",
            "<Data Name='AppName'>swkotor.exe</Data>",
            "<Data Name='AppVersion'>1.0.3.0</Data>",
            "<Data Name='AppTimeStamp'>3f4d1234</Data>",
            "<Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='ModuleVersion'>32.0.16.2101</Data>",
            "<Data Name='ModuleTimeStamp'>55977942</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data>",
            "<Data Name='FaultingOffset'>0089cd2c</Data>",
            "</EventData></Event>"
        );
        let host = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(-480), // UTC-8
            ..MockHost::default()
        };

        let reports = inspect_crashes(5, Some(&history), &host).unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0],
            CrashReport {
                timestamp_utc: "2026-11-26T01:33:28Z".into(),
                display_time: "2026-11-25 17:33:28".into(),
                module: "nvoglv32.dll".into(),
                module_kind: FaultModuleKind::NvidiaOpenGlDriver,
                fault_offset: "0x0089cd2c".into(),
                exception_code: Some("0xc0000005".into()),
                duplicate_matches: 0,
                active_state: Some("Large Address Aware".into()),
            }
        );
        let line = reports[0].display_line();
        assert!(line.contains("2026-11-25 17:33:28"), "unexpected line: {line}");
        assert!(line.contains("nvoglv32.dll (NVIDIA OpenGL driver)"), "unexpected line: {line}");
        assert!(line.contains("0x0089cd2c"), "unexpected line: {line}");
        assert!(line.contains("0xc0000005"), "unexpected line: {line}");
        assert!(line.contains("Large Address Aware"), "unexpected line: {line}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_crashes_handles_win10_positional_entities_aliases_and_exact_app_filtering() {
        let xml = concat!(
            "<Events>",
            // Should be excluded: prefix match only, not exact swkotor.exe
            "<Event xmlns=\"http://schemas.microsoft.com/win/2004/08/events/event\">",
            "<System><TimeCreated SystemTime=\"2026-11-25T14:00:00Z\"/></System>",
            "<EventData><Data>swkotor.exe.bak</Data><Data>1</Data><Data>2</Data>",
            "<Data>swkotor.exe</Data><Data>1</Data><Data>2</Data><Data>c0000005</Data><Data>0001</Data></EventData>",
            "</Event>",
            // Should be excluded: different app
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T13:30:00Z'/></System>",
            "<EventData><Data Name='AppName'>VSIXAutoUpdate.exe</Data><Data Name='ModuleName'>KERNELBASE.dll</Data>",
            "<Data Name='ExceptionCode'>e0434352</Data><Data Name='FaultingOffset'>0016d444</Data></EventData>",
            "</Event>",
            // Included #1: Win10 positional <Data> with double quotes, self-closing <Data/>, uppercase 0X hex, and entities
            "<Event xmlns=\"http://schemas.microsoft.com/win/2004/08/events/event\">",
            "<System><TimeCreated SystemTime=\"2026-11-25T12:00:00Z\"/></System>",
            "<EventData>",
            "<Data>SWKOTOR.EXE</Data>",
            "<Data>1.0.3.0</Data>",
            "<Data/>",
            "<Data>R&amp;D&lt;hook&gt;&apos;a&apos;&quot;b&quot;&#x33;&amp;lt;.dll</Data>",
            "<Data/>",
            "<Data/>",
            "<Data>0xC0000005</Data>",
            "<Data>0X0089CD2C</Data>",
            "</EventData>",
            "</Event>",
            // Included #2: Named FaultOffset alias with self-closing ExceptionCode (omitted/empty)
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T11:00:00.0Z'/></System>",
            "<EventData>",
            "<Data Name='AppName'>SwKotor.exe</Data>",
            "<Data Name='ModuleName'>swkotor.exe</Data>",
            "<Data Name='ExceptionCode'/>",
            "<Data Name='FaultOffset'>0012ab34</Data>",
            "</EventData>",
            "</Event>",
            "</Events>"
        );
        let host = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(0),
            ..MockHost::default()
        };

        let reports = inspect_crashes(5, None, &host).unwrap();
        assert_eq!(reports.len(), 2);

        assert_eq!(reports[0].timestamp_utc, "2026-11-25T12:00:00Z");
        assert_eq!(reports[0].module, "R&D<hook>'a'\"b\"3&lt;.dll");
        assert_eq!(reports[0].module_kind, FaultModuleKind::Other);
        assert_eq!(reports[0].exception_code.as_deref(), Some("0xc0000005"));
        assert_eq!(reports[0].fault_offset, "0x0089cd2c");

        assert_eq!(reports[1].timestamp_utc, "2026-11-25T11:00:00Z");
        assert_eq!(reports[1].module, "swkotor.exe");
        assert_eq!(reports[1].module_kind, FaultModuleKind::GameExecutable);
        assert_eq!(reports[1].exception_code, None);
        assert_eq!(reports[1].fault_offset, "0x0012ab34");
        assert!(!reports[1].display_line().contains("exception"));
        assert!(reports[1].display_line().contains("Prior to suite history"));
    }

    #[test]
    fn inspect_crashes_classifies_modules_counts_same_second_duplicates_and_respects_max() {
        let xml = concat!(
            // #1 and #2 happen in the exact same UTC second with same module (different case) and offset (different 0x/case).
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T18:00:00.900Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0089cd2c</Data></EventData>",
            "</Event>",
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T18:00:00.100Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>NVOGLV32.DLL</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0x0089CD2C</Data></EventData>",
            "</Event>",
            // #3: fault inside swkotor.exe itself (different module)
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T17:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>SWKOTOR.EXE</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0089cd2c</Data></EventData>",
            "</Event>",
            // #4: another module
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T16:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>KERNELBASE.dll</Data>",
            "<Data Name='ExceptionCode'>e0434352</Data><Data Name='FaultingOffset'>0016d444</Data></EventData>",
            "</Event>",
            // #5: beyond max=4 cap
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T15:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0089cd2c</Data></EventData>",
            "</Event>"
        );
        let host = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(0),
            ..MockHost::default()
        };

        let reports = inspect_crashes(4, None, &host).unwrap();
        assert_eq!(reports.len(), 4);

        // Same-second pair matches each other by entry index (not excluded by identical timestamp).
        assert_eq!(reports[0].timestamp_utc, reports[1].timestamp_utc);
        assert_eq!(reports[0].module_kind, FaultModuleKind::NvidiaOpenGlDriver);
        assert!(reports[0].is_external_fault());
        assert_eq!(reports[0].duplicate_matches, 1);
        assert_eq!(reports[1].duplicate_matches, 1);
        assert!(reports[0].display_line().contains("Matches 1 other crash(es)."));

        assert_eq!(reports[2].module_kind, FaultModuleKind::GameExecutable);
        assert!(!reports[2].is_external_fault());
        assert_eq!(reports[2].duplicate_matches, 0);

        assert_eq!(reports[3].module_kind, FaultModuleKind::Other);
        assert!(reports[3].is_external_fault());
        assert_eq!(reports[3].duplicate_matches, 0);
    }

    #[test]
    fn inspect_crashes_correlates_merged_history_across_timezones_and_handles_utc_fallback_and_errors() {
        let dir = temp_dir("tz-and-errors");
        let legacy = dir.join("legacy-history.txt");
        let primary = dir.join("primary-history.txt");
        // Legacy untagged local entry at 2026-11-25 10:00:00:
        //   - in UTC-8 -> 2026-11-25T18:00:00Z
        //   - in UTC+9 -> 2026-11-25T01:00:00Z
        fs::write(&legacy, "2026-11-25 10:00:00\tLegacy widescreen\n").unwrap();
        fs::write(&primary, "2026-11-25T20:00:00Z\tFull suite + HUD\n").unwrap();
        let history = PatchHistory::at(&primary).with_legacy(&legacy);

        let xml = concat!(
            // Crash A: 2026-11-25T21:00:00Z -> after primary in both timezones
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T21:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='FaultingOffset'>0010</Data></EventData></Event>",
            // Crash B: 2026-11-25T19:00:00Z -> after legacy in both UTC-8 (18:00Z) and UTC+9 (01:00Z), before primary
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T19:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>nvoglv32.dll</Data>",
            "<Data Name='FaultingOffset'>0020</Data></EventData></Event>",
            // Crash C: 2026-11-25T05:00:00Z -> pre-history in UTC-8 (before 18:00Z), but AFTER legacy in UTC+9 (01:00Z)!
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>",
            "<System><TimeCreated SystemTime='2026-11-25T05:00:00Z'/></System>",
            "<EventData><Data Name='AppName'>swkotor.exe</Data><Data Name='ModuleName'>swkotor.exe</Data>",
            "<Data Name='FaultingOffset'>0030</Data></EventData></Event>"
        );

        // Negative UTC offset: UTC-8
        let host_pst = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(-480),
            ..MockHost::default()
        };
        let pst = inspect_crashes(5, Some(&history), &host_pst).unwrap();
        assert_eq!(pst.len(), 3);
        assert_eq!(pst[0].display_time, "2026-11-25 13:00:00");
        assert_eq!(pst[0].active_state.as_deref(), Some("Full suite + HUD"));
        assert_eq!(pst[1].display_time, "2026-11-25 11:00:00");
        assert_eq!(pst[1].active_state.as_deref(), Some("Legacy widescreen"));
        assert_eq!(pst[2].display_time, "2026-11-24 21:00:00");
        assert_eq!(pst[2].active_state, None);

        // Positive UTC offset: UTC+9 (crosses midnight forward for Crash A & B)
        let host_jst = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: Some(540),
            ..MockHost::default()
        };
        let jst = inspect_crashes(5, Some(&history), &host_jst).unwrap();
        assert_eq!(jst[0].display_time, "2026-11-26 06:00:00");
        assert_eq!(jst[0].active_state.as_deref(), Some("Full suite + HUD"));
        assert_eq!(jst[1].display_time, "2026-11-26 04:00:00");
        assert_eq!(jst[1].active_state.as_deref(), Some("Legacy widescreen"));
        assert_eq!(jst[2].display_time, "2026-11-25 14:00:00");
        assert_eq!(jst[2].active_state.as_deref(), Some("Legacy widescreen"));

        // Unavailable local conversion falls back to labeled UTC while canonical UTC history still correlates.
        let host_utc_fallback = MockHost {
            event_log_xml: Ok(xml.to_string()),
            utc_offset_minutes: None,
            ..MockHost::default()
        };
        let fallback = inspect_crashes(5, Some(&history), &host_utc_fallback).unwrap();
        assert_eq!(fallback[0].display_time, "2026-11-25 21:00:00 UTC");
        assert_eq!(fallback[0].active_state.as_deref(), Some("Full suite + HUD"));

        // wevtutil failure propagates explicitly rather than returning an empty list.
        let host_err = MockHost {
            event_log_xml: Err("Windows Event Log query failed: Access is denied.".into()),
            ..MockHost::default()
        };
        let err = inspect_crashes(5, Some(&history), &host_err).unwrap_err();
        assert!(err.contains("Access is denied."), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_without_install_runs_host_checks_and_prompts_for_install() {
        let host = MockHost {
            filter_keys_flags: Some(0),
            sticky_keys_flags: Some(0),
            print_screen_opens_snipping: Some(false),
            ..MockHost::default()
        };

        let snap = DiagnosticsSnapshot::capture(None, &host);

        assert!(snap.interfering_overlays.is_empty());
        assert!(snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Game Installation")));
        assert!(snap.input_checks.iter().any(|i| i.ok && i.text.contains("Filter Keys is off")));
        assert!(snap.input_checks.iter().any(|i| i.ok && i.text.contains("Sticky Keys is off")));
        assert!(snap.input_checks.iter().any(|i| i.ok && i.text.contains("No interfering overlays detected")));
        assert!(!snap.input_checks.iter().any(|i| i.text.contains("Mouse Look")));
        assert!(!snap.input_checks.iter().any(|i| i.text.contains("Look-about")));

        assert!(snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("Print Screen does not hijack focus")));
        assert!(snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("No interfering overlays detected")));
        assert!(snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("Game Installation")));
        assert!(!snap.screenshot_checks.iter().any(|i| i.text.contains("limited to 2 GB")));
        assert!(!snap.screenshot_checks.iter().any(|i| i.text.contains("GUIsInScreenShot is off")));
    }

    #[test]
    fn capture_reports_accessibility_and_snipping_states() {
        let on_host = MockHost {
            filter_keys_flags: Some(127), // bit 0 set
            sticky_keys_flags: Some(511), // bit 0 set
            print_screen_opens_snipping: Some(true),
            ..MockHost::default()
        };
        let on_snap = DiagnosticsSnapshot::capture(None, &on_host);
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Filter Keys is ON")));
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Sticky Keys is ON")));
        assert!(on_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("Print Screen opens Windows Snipping Tool")));

        let off_non_zero_host = MockHost {
            filter_keys_flags: Some(126), // bit 0 clear
            sticky_keys_flags: Some(510), // bit 0 clear
            print_screen_opens_snipping: Some(false),
            ..MockHost::default()
        };
        let off_snap = DiagnosticsSnapshot::capture(None, &off_non_zero_host);
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Filter Keys is off")));
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Sticky Keys is off")));
        assert!(off_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("Print Screen does not hijack focus")));

        let unknown_host = MockHost {
            filter_keys_flags: None,
            sticky_keys_flags: None,
            print_screen_opens_snipping: None,
            ..MockHost::default()
        };
        let unknown_snap = DiagnosticsSnapshot::capture(None, &unknown_host);
        assert!(!unknown_snap.input_checks.iter().any(|i| i.text.contains("Filter Keys")));
        assert!(!unknown_snap.input_checks.iter().any(|i| i.text.contains("Sticky Keys")));
        assert!(unknown_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("Print Screen likely opens Snipping Tool")));
    }

    #[test]
    fn capture_detects_and_deduplicates_interfering_overlays() {
        let host = MockHost {
            processes: vec![
                "notepad.exe".into(),
                "DISCORD.EXE".into(),
                "DiscordHelper.exe".into(),
                "XboxGameBar.exe".into(),
                "GameBarFTServer.exe".into(),
                "OBS64.exe".into(),
                "swkotor.exe".into(),
            ],
            ..MockHost::default()
        };

        let snap = DiagnosticsSnapshot::capture(None, &host);

        assert_eq!(host.process_names_call_count(), 1);
        assert_eq!(
            snap.interfering_overlays,
            vec![
                "Discord (in-game overlay)".to_string(),
                "Xbox Game Bar".to_string(),
                "OBS Studio".to_string(),
            ]
        );
        let expected_list = "Discord (in-game overlay), Xbox Game Bar, OBS Studio";
        assert!(snap.input_checks.iter().any(|i| {
            !i.ok && i.text.contains("Interfering overlays detected") && i.text.contains(expected_list)
        }));
        assert!(snap.screenshot_checks.iter().any(|i| {
            !i.ok && i.text.contains("Interfering overlays detected") && i.text.contains(expected_list)
        }));
    }

    #[test]
    fn capture_reports_mouse_look_keymapping_and_unreadable_ini_in_memory() {
        use crate::ini::IniSettings;
        let host = MockHost::default();

        // Missing / unset INI -> Mouse Look unset (defaults to off) and default look-about hold keys.
        let unset = IniSnapshot::default();
        let unset_input = GameDiagnosticsInput {
            ini: &unset,
            large_address_aware: true,
            any_patch_applied: false,
        };
        let unset_snap = DiagnosticsSnapshot::capture(Some(&unset_input), &host);
        assert!(unset_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Mouse Look is unset")));
        assert!(unset_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Look-about hold keys are default")));

        // Mouse Look off + default keys.
        let off = IniSnapshot::readable(IniSettings {
            mouse_look: Some(false),
            look_about_keys: LookAboutKeys::Default,
            ..Default::default()
        });
        let off_input = GameDiagnosticsInput { ini: &off, large_address_aware: true, any_patch_applied: false };
        let off_snap = DiagnosticsSnapshot::capture(Some(&off_input), &host);
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Mouse Look is off in swkotor.ini")));
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Look-about hold keys are default")));

        // Mouse Look ON + both keys remapped.
        let on = IniSnapshot::readable(IniSettings {
            mouse_look: Some(true),
            look_about_keys: LookAboutKeys::Remapped { left: Some("42".into()), right: Some("54".into()) },
            ..Default::default()
        });
        let on_input = GameDiagnosticsInput { ini: &on, large_address_aware: true, any_patch_applied: false };
        let on_snap = DiagnosticsSnapshot::capture(Some(&on_input), &host);
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Mouse Look is ON in swkotor.ini")));
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Action219=42, Action220=54")));

        // Only one key remapped -> reports "default" for missing key.
        let partial = IniSnapshot::readable(IniSettings {
            mouse_look: Some(false),
            look_about_keys: LookAboutKeys::Remapped { left: Some("42".into()), right: None },
            ..Default::default()
        });
        let partial_input = GameDiagnosticsInput { ini: &partial, large_address_aware: true, any_patch_applied: false };
        let partial_snap = DiagnosticsSnapshot::capture(Some(&partial_input), &host);
        assert!(partial_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Action219=42, Action220=default")));

        // Unreadable swkotor.ini -> explicit warning in BOTH input_checks and screenshot_checks.
        let unreadable = IniSnapshot::unreadable("permission denied");
        let unreadable_input = GameDiagnosticsInput {
            ini: &unreadable,
            large_address_aware: true,
            any_patch_applied: false,
        };
        let unreadable_snap = DiagnosticsSnapshot::capture(Some(&unreadable_input), &host);
        assert!(unreadable_snap.input_checks.iter().any(|i| {
            !i.ok && i.text.contains("Could not read swkotor.ini") && i.text.contains("permission denied")
        }));
        assert!(!unreadable_snap.input_checks.iter().any(|i| i.text.contains("Mouse Look is unset")));
        assert!(unreadable_snap.screenshot_checks.iter().any(|i| {
            !i.ok && i.text.contains("Could not read swkotor.ini") && i.text.contains("permission denied")
        }));
        assert!(!unreadable_snap.screenshot_checks.iter().any(|i| i.text.contains("GUIsInScreenShot is off")));
    }

    #[test]
    fn capture_reports_install_screenshot_and_memory_checks() {
        use crate::ini::IniSettings;
        let host = MockHost::default();

        let hud_on = IniSnapshot::readable(IniSettings { hud_in_screenshots: Some(true), ..Default::default() });
        let patched = GameDiagnosticsInput {
            ini: &hud_on,
            large_address_aware: true,
            any_patch_applied: true,
        };
        let patched_snap = DiagnosticsSnapshot::capture(Some(&patched), &host);
        assert_eq!(host.process_names_call_count(), 1);
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("Large Address Aware enabled")));
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("GUIsInScreenShot=1")));
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("do not alter screenshot code")));

        let hud_off = IniSnapshot::readable(IniSettings { hud_in_screenshots: Some(false), ..Default::default() });
        let stock_off = GameDiagnosticsInput {
            ini: &hud_off,
            large_address_aware: false,
            any_patch_applied: false,
        };
        let stock_snap = DiagnosticsSnapshot::capture(Some(&stock_off), &host);
        assert_eq!(host.process_names_call_count(), 2);
        assert!(stock_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("limited to 2 GB")));
        assert!(stock_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("GUIsInScreenShot is off")));
        assert!(!stock_snap.screenshot_checks.iter().any(|i| i.text.contains("do not alter screenshot code")));

        let hud_unset = IniSnapshot::default();
        let unset_input = GameDiagnosticsInput {
            ini: &hud_unset,
            large_address_aware: true,
            any_patch_applied: false,
        };
        let unset_snap = DiagnosticsSnapshot::capture(Some(&unset_input), &host);
        assert_eq!(host.process_names_call_count(), 3);
        assert!(unset_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("GUIsInScreenShot is off")));
    }

    #[test]
    fn mock_host_open_keyboard_settings_returns_configured_outcome_and_counts_calls() {
        let ok_host = MockHost::default();
        assert_eq!(ok_host.open_keyboard_settings_call_count(), 0);
        let host_ref: &dyn HostEnv = &ok_host;
        assert_eq!(host_ref.open_keyboard_settings(), Ok(()));
        assert_eq!(ok_host.open_keyboard_settings_call_count(), 1);

        let err_host = MockHost {
            open_keyboard_settings_result: Err("Couldn't open Windows Settings: blocked".into()),
            ..MockHost::default()
        };
        let err_ref: &dyn HostEnv = &err_host;
        assert_eq!(
            err_ref.open_keyboard_settings(),
            Err("Couldn't open Windows Settings: blocked".into())
        );
        assert_eq!(err_host.open_keyboard_settings_call_count(), 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn system_host_open_keyboard_settings_returns_platform_error_on_non_windows() {
        assert_eq!(
            SystemHost.open_keyboard_settings(),
            Err("Windows Keyboard Settings is only available on Windows.".into())
        );
    }
}
