//! Input, overlay, screenshot, and Windows Event Log crash diagnostics for `swkotor.exe`.

use std::path::Path;

pub struct Item {
    pub ok: bool,
    pub text: String,
}

const SUSPECTS: &[(&str, &str)] = &[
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

pub fn running_suspects() -> Vec<String> {
    let names = imp::process_names();
    let mut out: Vec<String> = Vec::new();
    for (prefix, label) in SUSPECTS {
        let hit = names.iter().any(|n| n.to_ascii_lowercase().starts_with(prefix));
        if hit && !out.iter().any(|o| o == label) {
            out.push(label.to_string());
        }
    }
    out
}

pub fn print_screen_opens_snipping() -> Option<bool> {
    imp::snipping_setting()
}

pub fn open_keyboard_settings() -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg("ms-settings:easeofaccess-keyboard")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open Windows Settings: {e}"))
}

pub fn keyboard_check() -> Vec<Item> {
    let mut items = Vec::new();
    for (key, name, effect) in [
        ("Keyboard Response", "Filter Keys", "ignores short or repeated key presses"),
        ("StickyKeys", "Sticky Keys", "turns Shift, Ctrl, and Alt into toggles"),
    ] {
        match imp::accessibility_flags(key) {
            Some(f) if f & 1 != 0 => items.push(Item {
                ok: false,
                text: format!("{name} is ON ({effect}). Disable in Settings → Accessibility → Keyboard."),
            }),
            Some(_) => items.push(Item { ok: true, text: format!("{name} is off.") }),
            None => {}
        }
    }
    let suspects = running_suspects();
    if !suspects.is_empty() {
        items.push(Item {
            ok: false,
            text: format!("Running overlays that can intercept keys: {}.", suspects.join(", ")),
        });
    } else {
        items.push(Item { ok: true, text: "No known overlay or capture hooks detected.".into() });
    }
    items
}

pub fn mouse_look_check(ini: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    let option = crate::ini::read_value(ini, "Game Options", "Mouse Look").and_then(|v| v.parse::<i32>().ok());
    items.push(match option {
        Some(0) => Item { ok: true, text: "Mouse Look is off in swkotor.ini.".into() },
        Some(_) => Item {
            ok: false,
            text: "Mouse Look is ON in swkotor.ini (mouse rotates camera and movement keys strafe).".into(),
        },
        None => Item { ok: true, text: "Mouse Look is unset (defaults to off).".into() },
    });
    let left = crate::ini::read_value(ini, "Keymapping", "Action219");
    let right = crate::ini::read_value(ini, "Keymapping", "Action220");
    let default_keys = matches!((left.as_deref(), right.as_deref()), (None | Some("28"), None | Some("29")));
    items.push(if default_keys {
        Item { ok: true, text: "Look-about hold keys are default (Left / Right Ctrl).".into() }
    } else {
        Item {
            ok: false,
            text: format!(
                "Look-about hold keys remapped (Action219={}, Action220={}).",
                left.unwrap_or_else(|| "default".into()),
                right.unwrap_or_else(|| "default".into())
            ),
        }
    });
    items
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

pub fn quick_check(large_address: bool, hud_in_screenshots: Option<bool>, patched: bool) -> Vec<Item> {
    let mut items = Vec::new();
    match print_screen_opens_snipping() {
        Some(false) => items.push(Item { ok: true, text: "Print Screen does not hijack focus for Snipping Tool.".into() }),
        Some(true) => items.push(Item {
            ok: false,
            text: "Print Screen opens Windows Snipping Tool, which steals focus from full-screen KotOR.".into(),
        }),
        None => items.push(Item {
            ok: false,
            text: "Print Screen likely opens Snipping Tool (Windows 11 default), which can interrupt full-screen games.".into(),
        }),
    }
    let suspects = running_suspects();
    if suspects.is_empty() {
        items.push(Item { ok: true, text: "No overlay or capture program detected.".into() });
    } else {
        items.push(Item {
            ok: false,
            text: format!("Running capture/overlay apps: {}.", suspects.join(", ")),
        });
    }
    items.push(if large_address {
        Item { ok: true, text: "Large Address Aware enabled (game can use up to 4 GB).".into() }
    } else {
        Item {
            ok: false,
            text: "Game is limited to 2 GB; high-res screenshots allocate large unchecked buffers.".into(),
        }
    });
    items.push(match hud_in_screenshots {
        Some(true) => Item { ok: true, text: "GUIsInScreenShot=1 (uses safer direct framebuffer capture).".into() },
        _ => Item {
            ok: false,
            text: "GUIsInScreenShot is off: no-HUD capture re-renders the scene and can crash on menus/loading.".into(),
        },
    });
    if patched {
        items.push(Item {
            ok: true,
            text: "Suite patches do not alter screenshot code; only buffer size scales with resolution.".into(),
        });
    }
    items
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

    #[test]
    fn parses_crash_log() {
        let t = "Event[0]\n  Date: 2026-11-25T05:33:28.7890000Z\n  Description: \nFaulting application name: swkotor.exe, version: 1.0.3.0\nFaulting module name: nvoglv32.dll, version: 32.0.16.2101\nFault offset: 0x0089cd2c\n\nEvent[1]\n  Date: 2026-11-25T05:00:00.0Z\nFaulting application name: other.exe, version: 1\n";
        let v = parse_crash_events(t);
        assert_eq!(v, vec![("2026-11-25 05:33:28".to_string(), "nvoglv32.dll".to_string(), "0x0089cd2c".to_string())]);
    }
}
