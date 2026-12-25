//! Monitor display mode enumeration matching the game's Options menu rules (sub_6e0710).

use std::fmt;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Sorted, highest first.
    pub refresh_rates: Vec<u32>,
}

impl Mode {
    pub fn aspect_name(&self) -> String {
        aspect_name(self.width, self.height)
    }

    pub fn is_widescreen(&self) -> bool {
        is_widescreen(self.width, self.height)
    }

    pub fn has_builtin_hud(&self) -> bool {
        has_builtin_hud(self.width, self.height)
    }
}

pub fn is_widescreen(width: u32, height: u32) -> bool {
    height > 0 && (width as f32 / height as f32) > 1.4
}

pub fn aspect_name(w: u32, h: u32) -> String {
    if h == 0 {
        return "?".into();
    }
    let r = w as f32 / h as f32;
    let named = [
        (16.0 / 9.0, "16:9"),
        (16.0 / 10.0, "16:10"),
        (4.0 / 3.0, "4:3"),
        (5.0 / 4.0, "5:4"),
        (21.0 / 9.0, "21:9"),
        (32.0 / 9.0, "32:9"),
        (3.0 / 2.0, "3:2"),
    ];
    for (value, name) in named {
        if (r - value).abs() < value * 0.03 {
            return name.into();
        }
    }
    let g = gcd(w, h);
    format!("{}:{}", w / g, h / g)
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

pub fn game_accepts_refresh(hz: u32) -> bool {
    hz <= 1 || hz >= 60
}

pub const SAFE_HZ: u32 = 60;
pub const MAX_HZ_WITHOUT_HIGH_FREQUENCY: u32 = 85;

/// Sizes the game has its own **Built-in HUD** for; no **Override HUD** is generated for these.
pub fn has_builtin_hud(w: u32, h: u32) -> bool {
    matches!((w, h), (800, 600) | (1024, 768) | (1280, 960) | (1280, 1024) | (1600, 1200))
}

pub fn windowed_possible(size: (u32, u32), desktop: Option<(u32, u32)>) -> bool {
    match desktop {
        Some((dw, dh)) => dw >= 640 && dh >= 480 && dw > size.0 && dh > size.1,
        None => true,
    }
}

pub fn current_mode() -> Option<(u32, u32, u32)> {
    imp::current_mode()
}

pub fn list_modes() -> Vec<Mode> {
    let mut raw = imp::raw_modes();
    if raw.is_empty() {
        raw = fallback_modes();
    }
    group(raw)
}

fn group(raw: Vec<(u32, u32, u32)>) -> Vec<Mode> {
    let mut modes: Vec<Mode> = Vec::new();
    for (w, h, hz) in raw {
        if w < 640 || h < 480 {
            continue;
        }
        match modes.iter_mut().find(|m| m.width == w && m.height == h) {
            Some(m) => {
                if !m.refresh_rates.contains(&hz) {
                    m.refresh_rates.push(hz);
                }
            }
            None => modes.push(Mode { width: w, height: h, refresh_rates: vec![hz] }),
        }
    }
    for m in &mut modes {
        m.refresh_rates.sort_unstable_by(|a, b| b.cmp(a));
    }
    modes.sort_by_key(|m| std::cmp::Reverse((m.width * m.height, m.width)));
    modes
}

fn fallback_modes() -> Vec<(u32, u32, u32)> {
    [
        (3840, 2160),
        (2560, 1440),
        (2560, 1080),
        (1920, 1200),
        (1920, 1080),
        (1680, 1050),
        (1600, 1200),
        (1600, 900),
        (1440, 900),
        (1366, 768),
        (1280, 1024),
        (1280, 960),
        (1280, 800),
        (1280, 720),
        (1024, 768),
        (800, 600),
    ]
    .into_iter()
    .map(|(w, h)| (w, h, 60))
    .collect()
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};

    fn query(index: u32) -> Option<DEVMODEW> {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), index, &mut dm) };
        (ok != 0).then_some(dm)
    }

    pub fn current_mode() -> Option<(u32, u32, u32)> {
        query(ENUM_CURRENT_SETTINGS).map(|d| (d.dmPelsWidth, d.dmPelsHeight, d.dmDisplayFrequency))
    }

    pub fn raw_modes() -> Vec<(u32, u32, u32)> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(d) = query(i) {
            if d.dmBitsPerPel == 32 && super::game_accepts_refresh(d.dmDisplayFrequency) {
                let hz = if d.dmDisplayFrequency <= 1 { 60 } else { d.dmDisplayFrequency };
                out.push((d.dmPelsWidth, d.dmPelsHeight, hz));
            }
            i += 1;
            if i > 4096 {
                break;
            }
        }
        out
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn current_mode() -> Option<(u32, u32, u32)> {
        None
    }
    pub fn raw_modes() -> Vec<(u32, u32, u32)> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_aspects() {
        assert_eq!(aspect_name(1920, 1080), "16:9");
        assert_eq!(aspect_name(1366, 768), "16:9");
        assert_eq!(aspect_name(1920, 1200), "16:10");
        assert_eq!(aspect_name(1024, 768), "4:3");
        assert_eq!(aspect_name(1280, 1024), "5:4");
        assert_eq!(aspect_name(3440, 1440), "21:9");
    }

    #[test]
    fn refresh_rule_matches_options_list() {
        assert!(game_accepts_refresh(0) && game_accepts_refresh(1) && game_accepts_refresh(60) && game_accepts_refresh(240));
        assert!(!game_accepts_refresh(50) && !game_accepts_refresh(59));
    }

    #[test]
    fn windowed_needs_room() {
        assert!(windowed_possible((1920, 1080), Some((2560, 1440))));
        assert!(!windowed_possible((2560, 1440), Some((2560, 1440))));
        assert!(!windowed_possible((1920, 1440), Some((2560, 1440))));
        assert!(windowed_possible((1280, 720), None));
    }

    #[test]
    fn groups_refresh_rates() {
        let m = group(vec![(1920, 1080, 60), (1920, 1080, 144), (800, 600, 60), (320, 200, 60)]);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].refresh_rates, vec![144, 60]);
    }

    #[test]
    fn classifies_widescreen_dimensions() {
        assert!(is_widescreen(1920, 1080));
        assert!(is_widescreen(1440, 900));
        assert!(!is_widescreen(1024, 768));
        assert!(!is_widescreen(1280, 1024));
        assert!(!is_widescreen(1920, 0));

        let wide = Mode { width: 2560, height: 1440, refresh_rates: vec![60] };
        let standard = Mode { width: 1024, height: 768, refresh_rates: vec![60] };
        let zero_height = Mode { width: 1920, height: 0, refresh_rates: vec![60] };
        assert!(wide.is_widescreen());
        assert!(!standard.is_widescreen());
        assert!(!zero_height.is_widescreen());
    }

    #[test]
    fn formats_screen_settings_for_fullscreen_and_windowed() {
        let fullscreen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let windowed = ScreenSettings { width: 1920, height: 1080, refresh: 144, fullscreen: false };
        assert_eq!(fullscreen.to_string(), "2560x1440 at 60 Hz (full screen)");
        assert_eq!(windowed.to_string(), "1920x1080 at 144 Hz (windowed)");
    }

    #[test]
    fn classifies_builtin_hud_resolutions_for_function_and_mode() {
        let builtin = [
            (800, 600),
            (1024, 768),
            (1280, 960),
            (1280, 1024),
            (1600, 1200),
        ];
        for (w, h) in builtin {
            assert!(has_builtin_hud(w, h), "expected {w}x{h} to have a Built-in HUD");
            let mode = Mode { width: w, height: h, refresh_rates: vec![60] };
            assert!(mode.has_builtin_hud(), "expected Mode {w}x{h} to have a Built-in HUD");
        }

        let custom = [
            // Widescreen resolutions
            (1280, 720),
            (1280, 800),
            (1920, 1080),
            (2560, 1440),
            (3440, 1440),
            // Non-standard 4:3, swapped, and boundary sizes
            (640, 480),
            (1152, 864),
            (1400, 1050),
            (600, 800),
            (0, 0),
        ];
        for (w, h) in custom {
            assert!(!has_builtin_hud(w, h), "expected {w}x{h} to require an Override HUD");
            let mode = Mode { width: w, height: h, refresh_rates: vec![60] };
            assert!(!mode.has_builtin_hud(), "expected Mode {w}x{h} to require an Override HUD");
        }
    }
}
