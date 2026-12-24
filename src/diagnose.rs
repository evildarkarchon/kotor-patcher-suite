//! Input, overlay, screenshot, and Windows Event Log crash diagnostics for `swkotor.exe`.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub ok: bool,
    pub text: String,
}

/// Read-only boundary for external operating-system diagnostic queries.
///
/// Local filesystem operations (`swkotor.ini` reads, **Game Installation** write-access probes)
/// and standalone shell launches (`open_keyboard_settings`) stay outside this seam.
pub trait HostEnv {
    /// Returns executable names of currently running host processes.
    fn process_names(&self) -> Vec<String>;
    /// Returns the Windows Accessibility `Flags` value for `Control Panel\Accessibility\{subkey}`.
    fn accessibility_flags(&self, subkey: &str) -> Option<u32>;
    /// Returns whether Print Screen is configured to open Windows Snipping Tool.
    fn print_screen_opens_snipping(&self) -> Option<bool>;
}

/// Production [`HostEnv`] adapter backed by Win32 APIs on Windows and a deterministic stub elsewhere.
pub struct SystemHost;

impl HostEnv for SystemHost {
    fn process_names(&self) -> Vec<String> {
        imp::process_names()
    }

    fn accessibility_flags(&self, subkey: &str) -> Option<u32> {
        imp::accessibility_flags(subkey)
    }

    fn print_screen_opens_snipping(&self) -> Option<bool> {
        imp::snipping_setting()
    }
}

/// In-memory [`HostEnv`] test double for deterministic diagnostics tests.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct MockHost {
    pub processes: Vec<String>,
    pub filter_keys_flags: Option<u32>,
    pub sticky_keys_flags: Option<u32>,
    pub print_screen_opens_snipping: Option<bool>,
}

#[cfg(test)]
impl Default for MockHost {
    fn default() -> Self {
        Self {
            processes: Vec::new(),
            filter_keys_flags: None,
            sticky_keys_flags: None,
            print_screen_opens_snipping: Some(false),
        }
    }
}

#[cfg(test)]
impl HostEnv for MockHost {
    fn process_names(&self) -> Vec<String> {
        self.processes.clone()
    }

    fn accessibility_flags(&self, subkey: &str) -> Option<u32> {
        match subkey {
            "Keyboard Response" => self.filter_keys_flags,
            "StickyKeys" => self.sticky_keys_flags,
            _ => None,
        }
    }

    fn print_screen_opens_snipping(&self) -> Option<bool> {
        self.print_screen_opens_snipping
    }
}

/// **Game Installation** inputs used when capturing a [`DiagnosticsSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameDiagnosticsInput<'a> {
    pub ini_path: &'a Path,
    pub large_address_aware: bool,
    pub hud_in_screenshots: Option<bool>,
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
    /// Captures a unified snapshot using at most one process scan and at most one `swkotor.ini` read.
    pub fn capture(install: Option<&GameDiagnosticsInput<'_>>, host: &dyn HostEnv) -> Self {
        let interfering_overlays = detect_interfering_overlays(&host.process_names());
        let mut input_checks = Vec::new();
        let mut screenshot_checks = Vec::new();

        match install {
            Some(game) => push_ini_input_checks(&mut input_checks, game.ini_path),
            None => input_checks.push(Item {
                ok: false,
                text: "Select a valid Game Installation to check swkotor.ini mouse-look and keymapping settings.".into(),
            }),
        }

        for (subkey, name, effect) in [
            ("Keyboard Response", "Filter Keys", "ignores short or repeated key presses"),
            ("StickyKeys", "Sticky Keys", "turns Shift, Ctrl, and Alt into toggles"),
        ] {
            match host.accessibility_flags(subkey) {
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

fn push_ini_input_checks(items: &mut Vec<Item>, ini_path: &Path) {
    let text = std::fs::read_to_string(ini_path).ok();
    let get = |section: &str, key: &str| text.as_deref().and_then(|t| crate::ini::get(t, section, key));

    let mouse_look = get("Game Options", "Mouse Look").and_then(|v| v.parse::<i32>().ok());
    items.push(match mouse_look {
        Some(0) => Item { ok: true, text: "Mouse Look is off in swkotor.ini.".into() },
        Some(_) => Item {
            ok: false,
            text: "Mouse Look is ON in swkotor.ini (mouse rotates camera and movement keys strafe).".into(),
        },
        None => Item { ok: true, text: "Mouse Look is unset (defaults to off).".into() },
    });

    let left = get("Keymapping", "Action219");
    let right = get("Keymapping", "Action220");
    let default_keys = matches!((left.as_deref(), right.as_deref()), (None | Some("28"), None | Some("29")));
    items.push(if default_keys {
        Item { ok: true, text: "Look-about hold keys are default (Left / Right Ctrl).".into() }
    } else {
        Item {
            ok: false,
            text: format!(
                "Look-about hold keys remapped (Action219={}, Action220={}).",
                left.as_deref().unwrap_or("default"),
                right.as_deref().unwrap_or("default"),
            ),
        }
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
    items.push(match game.hud_in_screenshots {
        Some(true) => Item { ok: true, text: "GUIsInScreenShot=1 (uses safer direct framebuffer capture).".into() },
        _ => Item {
            ok: false,
            text: "GUIsInScreenShot is off: no-HUD capture re-renders the scene and can crash on menus/loading.".into(),
        },
    });
    if game.any_patch_applied {
        items.push(Item {
            ok: true,
            text: "Suite patches do not alter screenshot code; only buffer size scales with resolution.".into(),
        });
    }
}

pub fn open_keyboard_settings() -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg("ms-settings:easeofaccess-keyboard")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open Windows Settings: {e}"))
}

pub fn last_game_crashes(max: usize) -> Result<Vec<(String, String, String)>, String> {
    let out = std::process::Command::new("wevtutil")
        .args(["qe", "Application", "/q:*[System[(EventID=1000)]]", "/c:50", "/rd:true", "/f:text"])
        .output()
        .map_err(|e| format!("Couldn't query Windows Event Log: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_crash_events(&text).into_iter().take(max).collect())
}

fn parse_crash_events(text: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for block in text.split("Event[").skip(1) {
        let field = |name: &str| {
            block
                .lines()
                .find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_string()))
                .unwrap_or_default()
        };
        if !field("Faulting application name:").to_ascii_lowercase().starts_with("swkotor.exe") {
            continue;
        }
        let date = field("Date:").replace('T', " ");
        let date = date.split('.').next().unwrap_or("").to_string();
        let module = field("Faulting module name:").split(',').next().unwrap_or("").to_string();
        out.push((date, module, field("Fault offset:")));
    }
    out
}

pub fn folder_writable(game: &Path) -> Result<(), String> {
    let probe = game.join("kotor-suite-write-test.tmp");
    std::fs::write(&probe, b"test").map_err(|e| e.to_string())?;
    std::fs::remove_file(&probe).map_err(|e| e.to_string())
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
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

    pub fn accessibility_flags(name: &str) -> Option<u32> {
        use windows_sys::Win32::System::Registry::RRF_RT_REG_SZ;
        let key = wide(&format!(r"Control Panel\Accessibility\{name}"));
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
}

#[cfg(not(windows))]
mod imp {
    pub fn process_names() -> Vec<String> {
        Vec::new()
    }
    pub fn snipping_setting() -> Option<bool> {
        Some(false)
    }
    pub fn accessibility_flags(_name: &str) -> Option<u32> {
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
    fn parses_crash_log() {
        let t = "Event[0]\n  Date: 2026-11-25T05:33:28.7890000Z\n  Description: \nFaulting application name: swkotor.exe, version: 1.0.3.0\nFaulting module name: nvoglv32.dll, version: 32.0.16.2101\nFault offset: 0x0089cd2c\n\nEvent[1]\n  Date: 2026-11-25T05:00:00.0Z\nFaulting application name: other.exe, version: 1\n";
        let v = parse_crash_events(t);
        assert_eq!(v, vec![("2026-11-25 05:33:28".to_string(), "nvoglv32.dll".to_string(), "0x0089cd2c".to_string())]);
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
    fn capture_parses_mouse_look_and_keymapping_from_ini() {
        let dir = temp_dir("ini");
        let ini_path = dir.join("swkotor.ini");
        let host = MockHost::default();
        let input = GameDiagnosticsInput {
            ini_path: &ini_path,
            large_address_aware: true,
            hud_in_screenshots: Some(true),
            any_patch_applied: false,
        };

        // Missing INI -> Mouse Look unset (defaults to off) and default look-about hold keys.
        let unset_snap = DiagnosticsSnapshot::capture(Some(&input), &host);
        assert!(unset_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Mouse Look is unset")));
        assert!(unset_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Look-about hold keys are default")));

        // Mouse Look off + explicit default keys (28 / 29).
        fs::write(&ini_path, "[Game Options]\nMouse Look=0\n\n[Keymapping]\nAction219=28\nAction220=29\n").unwrap();
        let off_snap = DiagnosticsSnapshot::capture(Some(&input), &host);
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Mouse Look is off in swkotor.ini")));
        assert!(off_snap.input_checks.iter().any(|i| i.ok && i.text.contains("Look-about hold keys are default")));

        // Mouse Look ON + both keys remapped.
        fs::write(&ini_path, "[Game Options]\nMouse Look=1\n\n[Keymapping]\nAction219=42\nAction220=54\n").unwrap();
        let on_snap = DiagnosticsSnapshot::capture(Some(&input), &host);
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Mouse Look is ON in swkotor.ini")));
        assert!(on_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Action219=42, Action220=54")));

        // Only one key remapped, the other omitted -> reports "default" for missing key.
        fs::write(&ini_path, "[Game Options]\nMouse Look=0\n\n[Keymapping]\nAction219=42\n").unwrap();
        let partial_snap = DiagnosticsSnapshot::capture(Some(&input), &host);
        assert!(partial_snap.input_checks.iter().any(|i| !i.ok && i.text.contains("Action219=42, Action220=default")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_reports_install_screenshot_and_memory_checks() {
        let dir = temp_dir("screenshot");
        let ini_path = dir.join("swkotor.ini");
        let host = MockHost::default();

        let patched = GameDiagnosticsInput {
            ini_path: &ini_path,
            large_address_aware: true,
            hud_in_screenshots: Some(true),
            any_patch_applied: true,
        };
        let patched_snap = DiagnosticsSnapshot::capture(Some(&patched), &host);
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("Large Address Aware enabled")));
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("GUIsInScreenShot=1")));
        assert!(patched_snap.screenshot_checks.iter().any(|i| i.ok && i.text.contains("do not alter screenshot code")));

        let stock_off = GameDiagnosticsInput {
            ini_path: &ini_path,
            large_address_aware: false,
            hud_in_screenshots: Some(false),
            any_patch_applied: false,
        };
        let stock_snap = DiagnosticsSnapshot::capture(Some(&stock_off), &host);
        assert!(stock_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("limited to 2 GB")));
        assert!(stock_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("GUIsInScreenShot is off")));
        assert!(!stock_snap.screenshot_checks.iter().any(|i| i.text.contains("do not alter screenshot code")));

        let unset_hud = GameDiagnosticsInput {
            ini_path: &ini_path,
            large_address_aware: true,
            hud_in_screenshots: None,
            any_patch_applied: false,
        };
        let unset_snap = DiagnosticsSnapshot::capture(Some(&unset_hud), &host);
        assert!(unset_snap.screenshot_checks.iter().any(|i| !i.ok && i.text.contains("GUIsInScreenShot is off")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_writable_probes_and_cleans_up_temp_dir() {
        let dir = temp_dir("writable");

        assert_eq!(folder_writable(&dir), Ok(()));
        assert!(
            fs::read_dir(&dir).unwrap().next().is_none(),
            "write-access probe should clean up its temporary file"
        );

        let missing = dir.join("does-not-exist");
        assert!(folder_writable(&missing).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
