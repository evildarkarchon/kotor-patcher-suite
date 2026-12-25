//! Monitor display mode enumeration and [`DisplaySelection`] state matching the game's Options menu rules (sub_6e0710).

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

    fn is_widescreen(&self) -> bool {
        is_widescreen(self.width, self.height)
    }

    pub fn has_builtin_hud(&self) -> bool {
        has_builtin_hud(self.width, self.height)
    }
}

fn is_widescreen(width: u32, height: u32) -> bool {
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

fn game_accepts_refresh(hz: u32) -> bool {
    hz <= 1 || hz >= 60
}

pub const SAFE_HZ: u32 = 60;
pub const MAX_HZ_WITHOUT_HIGH_FREQUENCY: u32 = 85;
const FALLBACK_SIZE: (u32, u32) = (1920, 1080);
const FALLBACK_REFRESH_RATES: &[u32] = &[SAFE_HZ];

/// Semantic descriptor for an offered monitor mode chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeOption {
    pub width: u32,
    pub height: u32,
    pub aspect_name: String,
    pub is_selected: bool,
    pub is_desktop: bool,
    pub has_builtin_hud: bool,
}

/// Stability classification for an offered refresh rate in KotOR's OpenGL engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshSafety {
    Recommended,
    Standard,
    HighRisk,
}

/// Semantic descriptor for an offered refresh-rate choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshOption {
    pub hz: u32,
    pub safety: RefreshSafety,
}

fn refresh_safety(hz: u32) -> RefreshSafety {
    match hz.cmp(&SAFE_HZ) {
        std::cmp::Ordering::Equal => RefreshSafety::Recommended,
        std::cmp::Ordering::Less => RefreshSafety::Standard,
        std::cmp::Ordering::Greater => RefreshSafety::HighRisk,
    }
}

/// Pure in-process display configuration and selection rules for KotOR's display options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySelection {
    modes: Vec<Mode>,
    desktop: Option<(u32, u32, u32)>,
    selected: (u32, u32),
    refresh: u32,
    fullscreen_intent: bool,
    only_wide: bool,
}

impl Default for DisplaySelection {
    fn default() -> Self {
        Self::new(Vec::new(), None)
    }
}

impl DisplaySelection {
    /// Queries OS monitor modes and current desktop mode, establishing valid defaults.
    pub fn detect() -> Self {
        Self::new(list_modes(), current_mode())
    }

    /// Creates a `DisplaySelection` from explicit monitor modes and desktop mode,
    /// immediately establishing valid defaults.
    pub fn new(modes: Vec<Mode>, desktop: Option<(u32, u32, u32)>) -> Self {
        let mut selection = Self {
            modes,
            desktop,
            selected: FALLBACK_SIZE,
            refresh: SAFE_HZ,
            fullscreen_intent: true,
            only_wide: false,
        };
        selection.apply_defaults(None);
        selection
    }

    pub fn desktop(&self) -> Option<(u32, u32, u32)> {
        self.desktop
    }

    pub fn selected_size(&self) -> (u32, u32) {
        self.selected
    }

    pub fn refresh_hz(&self) -> u32 {
        self.refresh
    }

    pub fn high_refresh_warning(&self) -> bool {
        self.refresh > SAFE_HZ
    }

    pub fn windowed_ok(&self) -> bool {
        windowed_possible(self.selected, self.desktop.map(|(w, h, _)| (w, h)))
    }

    pub fn effective_fullscreen(&self) -> bool {
        self.fullscreen_intent || !self.windowed_ok()
    }

    pub fn only_wide(&self) -> bool {
        self.only_wide
    }

    pub fn screen_settings(&self) -> ScreenSettings {
        ScreenSettings {
            width: self.selected.0,
            height: self.selected.1,
            refresh: self.refresh,
            fullscreen: self.effective_fullscreen(),
        }
    }

    /// Yields monitor modes matching the current widescreen filter without cloning `Vec<Mode>`.
    pub fn visible_modes(&self) -> impl Iterator<Item = ModeOption> {
        let only_wide = self.only_wide;
        let selected = self.selected;
        let desktop_size = self.desktop.map(|(w, h, _)| (w, h));
        self.modes
            .iter()
            .filter(move |m| !only_wide || m.is_widescreen())
            .map(move |m| {
                let size = (m.width, m.height);
                ModeOption {
                    width: m.width,
                    height: m.height,
                    aspect_name: m.aspect_name(),
                    is_selected: size == selected,
                    is_desktop: desktop_size == Some(size),
                    has_builtin_hud: m.has_builtin_hud(),
                }
            })
    }

    pub fn refresh_options(&self) -> impl Iterator<Item = RefreshOption> {
        let rates = self
            .mode(self.selected)
            .map(|m| m.refresh_rates.as_slice())
            .filter(|rates| !rates.is_empty())
            .unwrap_or(FALLBACK_REFRESH_RATES);
        rates.iter().copied().map(|hz| RefreshOption {
            hz,
            safety: refresh_safety(hz),
        })
    }

    pub fn apply_defaults(&mut self, ini_screen: Option<ScreenSettings>) {
        if let Some(s) = ini_screen
            && self.modes.iter().any(|m| (m.width, m.height) == (s.width, s.height))
        {
            self.selected = (s.width, s.height);
            self.refresh = s.refresh;
            self.fullscreen_intent = s.fullscreen;
        } else {
            self.fullscreen_intent = true;
            self.refresh = SAFE_HZ;
            self.selected = if let Some((w, h, _)) = self.desktop {
                (w, h)
            } else if let Some(m) = self.modes.iter().find(|m| m.is_widescreen()) {
                (m.width, m.height)
            } else if let Some(m) = self.modes.first() {
                (m.width, m.height)
            } else {
                FALLBACK_SIZE
            };
        }
        let has_widescreen_modes = self.modes.iter().any(Mode::is_widescreen);
        self.only_wide = has_widescreen_modes && is_widescreen(self.selected.0, self.selected.1);
        self.fix_refresh();
    }

    pub fn select_resolution(&mut self, width: u32, height: u32) {
        self.selected = (width, height);
        self.fix_refresh();
    }

    pub fn set_refresh(&mut self, hz: u32) {
        self.refresh = hz;
        self.fix_refresh();
    }

    pub fn reset_safe_refresh(&mut self) {
        self.refresh = SAFE_HZ;
        self.fix_refresh();
    }

    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.fullscreen_intent = fullscreen;
    }

    pub fn set_only_wide(&mut self, only_wide: bool) {
        self.only_wide = only_wide;
    }

    fn mode(&self, size: (u32, u32)) -> Option<&Mode> {
        self.modes.iter().find(|m| (m.width, m.height) == size)
    }

    fn fix_refresh(&mut self) {
        let Some(rates) = self
            .mode(self.selected)
            .map(|m| m.refresh_rates.as_slice())
            .filter(|rates| !rates.is_empty())
        else {
            self.refresh = SAFE_HZ;
            return;
        };
        if !rates.contains(&self.refresh) {
            self.refresh = if rates.contains(&SAFE_HZ) {
                SAFE_HZ
            } else {
                rates
                    .iter()
                    .copied()
                    .filter(|r| *r <= SAFE_HZ)
                    .max()
                    .or_else(|| rates.iter().copied().min())
                    .unwrap_or(SAFE_HZ)
            };
        }
    }
}

/// Sizes the game has its own **Built-in HUD** for; no **Override HUD** is generated for these.
pub fn has_builtin_hud(w: u32, h: u32) -> bool {
    matches!((w, h), (800, 600) | (1024, 768) | (1280, 960) | (1280, 1024) | (1600, 1200))
}

fn windowed_possible(size: (u32, u32), desktop: Option<(u32, u32)>) -> bool {
    match desktop {
        Some((dw, dh)) => dw >= 640 && dh >= 480 && dw > size.0 && dh > size.1,
        None => true,
    }
}

fn current_mode() -> Option<(u32, u32, u32)> {
    imp::current_mode()
}

fn list_modes() -> Vec<Mode> {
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

    fn standard_modes() -> Vec<Mode> {
        vec![
            Mode { width: 2560, height: 1440, refresh_rates: vec![144, 60] },
            Mode { width: 1920, height: 1080, refresh_rates: vec![144, 60] },
            Mode { width: 1280, height: 720, refresh_rates: vec![60] },
            Mode { width: 1024, height: 768, refresh_rates: vec![60] },
            Mode { width: 800, height: 600, refresh_rates: vec![60] },
        ]
    }

    #[test]
    fn default_and_new_establish_valid_initial_selection_across_desktop_and_fallback_branches() {
        // Default: empty modes, no desktop -> 1920x1080 @ 60 Hz full screen, only_wide = false.
        let def = DisplaySelection::default();
        assert_eq!(def.desktop(), None);
        assert_eq!(def.selected_size(), (1920, 1080));
        assert_eq!(def.refresh_hz(), SAFE_HZ);
        assert!(!def.high_refresh_warning());
        assert!(def.effective_fullscreen());
        assert!(!def.only_wide());

        // Widescreen desktop present -> selects desktop at 60 Hz (even if desktop runs at 144 Hz), only_wide = true.
        let wide_desktop = DisplaySelection::new(standard_modes(), Some((2560, 1440, 144)));
        assert_eq!(wide_desktop.desktop(), Some((2560, 1440, 144)));
        assert_eq!(wide_desktop.selected_size(), (2560, 1440));
        assert_eq!(wide_desktop.refresh_hz(), 60);
        assert!(!wide_desktop.high_refresh_warning());
        assert!(wide_desktop.effective_fullscreen());
        assert!(wide_desktop.only_wide());

        // 4:3 desktop with widescreen modes present -> selects desktop, clears only_wide.
        let modes_with_4_3 = vec![
            Mode { width: 1280, height: 720, refresh_rates: vec![60] },
            Mode { width: 1280, height: 1024, refresh_rates: vec![60] },
            Mode { width: 1024, height: 768, refresh_rates: vec![60] },
            Mode { width: 800, height: 600, refresh_rates: vec![60] },
        ];
        let desktop_4_3 = DisplaySelection::new(modes_with_4_3.clone(), Some((1024, 768, 60)));
        assert_eq!(desktop_4_3.selected_size(), (1024, 768));
        assert!(!desktop_4_3.only_wide());

        // 5:4 desktop with widescreen modes present -> selects desktop, clears only_wide.
        let desktop_5_4 = DisplaySelection::new(modes_with_4_3, Some((1280, 1024, 60)));
        assert_eq!(desktop_5_4.selected_size(), (1280, 1024));
        assert!(!desktop_5_4.only_wide());

        // Headless (desktop == None) with widescreen modes -> picks first widescreen mode, only_wide = true.
        let headless_wide = DisplaySelection::new(
            vec![
                Mode { width: 1024, height: 768, refresh_rates: vec![60] },
                Mode { width: 1920, height: 1080, refresh_rates: vec![144, 60] },
                Mode { width: 1280, height: 720, refresh_rates: vec![60] },
            ],
            None,
        );
        assert_eq!(headless_wide.selected_size(), (1920, 1080));
        assert_eq!(headless_wide.refresh_hz(), 60);
        assert!(headless_wide.only_wide());

        // Headless (desktop == None) with only 4:3 modes -> picks first mode, only_wide = false.
        let headless_4_3 = DisplaySelection::new(
            vec![
                Mode { width: 1024, height: 768, refresh_rates: vec![75, 60] },
                Mode { width: 800, height: 600, refresh_rates: vec![60] },
            ],
            None,
        );
        assert_eq!(headless_4_3.selected_size(), (1024, 768));
        assert_eq!(headless_4_3.refresh_hz(), 60);
        assert!(!headless_4_3.only_wide());

        // Widescreen desktop when modes list has NO widescreen modes -> only_wide must stay false.
        let wide_desktop_no_wide_modes = DisplaySelection::new(
            vec![Mode { width: 1024, height: 768, refresh_rates: vec![60] }],
            Some((1920, 1080, 60)),
        );
        assert_eq!(wide_desktop_no_wide_modes.selected_size(), (1920, 1080));
        assert!(!wide_desktop_no_wide_modes.only_wide());
    }

    #[test]
    fn apply_defaults_seeds_matching_ini_and_is_history_independent_across_install_switches() {
        // 1. Matching widescreen INI seeds size, clamped refresh, fullscreen intent, and keeps only_wide = true.
        let mut sel = DisplaySelection::new(standard_modes(), Some((2560, 1440, 60)));
        sel.apply_defaults(Some(ScreenSettings {
            width: 1920,
            height: 1080,
            refresh: 144,
            fullscreen: false,
        }));
        assert_eq!(sel.selected_size(), (1920, 1080));
        assert_eq!(sel.refresh_hz(), 144);
        assert!(!sel.effective_fullscreen());
        assert!(sel.only_wide());

        // Matching INI with unsupported refresh rate clamps refresh cleanly.
        sel.apply_defaults(Some(ScreenSettings {
            width: 1280,
            height: 720,
            refresh: 240,
            fullscreen: false,
        }));
        assert_eq!(sel.selected_size(), (1280, 720));
        assert_eq!(sel.refresh_hz(), 60);
        assert!(!sel.effective_fullscreen());
        assert!(sel.only_wide());

        // 2. Switching to a 4:3 INI clears only_wide; then switching to a widescreen INI or None re-enables only_wide.
        sel.apply_defaults(Some(ScreenSettings {
            width: 1024,
            height: 768,
            refresh: 60,
            fullscreen: false,
        }));
        assert_eq!(sel.selected_size(), (1024, 768));
        assert!(!sel.only_wide());
        assert!(!sel.effective_fullscreen());

        sel.apply_defaults(None);
        assert_eq!(sel.selected_size(), (2560, 1440));
        assert!(sel.only_wide(), "fallback to widescreen desktop after 4:3 INI must re-derive only_wide");
        assert!(sel.effective_fullscreen());

        sel.apply_defaults(Some(ScreenSettings {
            width: 1024,
            height: 768,
            refresh: 60,
            fullscreen: false,
        }));
        sel.apply_defaults(Some(ScreenSettings {
            width: 1920,
            height: 1080,
            refresh: 60,
            fullscreen: true,
        }));
        assert_eq!(sel.selected_size(), (1920, 1080));
        assert!(sel.only_wide(), "switching from 4:3 install to widescreen install must re-derive only_wide");
        assert!(sel.effective_fullscreen());

        // Matching INI with fullscreen = false at desktop size preserves windowed intent while enforcing full screen.
        sel.apply_defaults(Some(ScreenSettings {
            width: 2560,
            height: 1440,
            refresh: 60,
            fullscreen: false,
        }));
        assert!(sel.effective_fullscreen());
        sel.select_resolution(1920, 1080);
        assert!(!sel.effective_fullscreen());

        // Desktop fallback when desktop mode has only rates > 60 Hz resets refresh to 60 then clamps to lowest (75 Hz).
        let mut high_hz_only = DisplaySelection::new(
            vec![Mode { width: 2560, height: 1440, refresh_rates: vec![144, 75] }],
            Some((2560, 1440, 144)),
        );
        assert_eq!(high_hz_only.refresh_hz(), 75);
        high_hz_only.set_refresh(144);
        high_hz_only.apply_defaults(None);
        assert_eq!(high_hz_only.refresh_hz(), 75);

        // 3. Non-matching INI resets fullscreen_intent = true, refresh = 60, only_wide, and falls back to desktop.
        sel.select_resolution(1920, 1080);
        sel.set_refresh(144);
        sel.set_fullscreen(false);
        sel.set_only_wide(false);
        sel.apply_defaults(Some(ScreenSettings {
            width: 3840,
            height: 2160,
            refresh: 144,
            fullscreen: false,
        }));
        assert_eq!(sel.selected_size(), (2560, 1440));
        assert_eq!(sel.refresh_hz(), 60);
        assert!(sel.effective_fullscreen());
        assert!(sel.only_wide());
        // Verify fullscreen_intent itself was reset (switching to smaller resolution stays full screen).
        sel.select_resolution(1920, 1080);
        assert!(sel.effective_fullscreen());

        // 4. Headless (desktop == None): prior high refresh and cleared only_wide do NOT leak across fallback.
        let mut headless = DisplaySelection::new(standard_modes(), None);
        headless.select_resolution(1024, 768);
        headless.set_fullscreen(false);
        headless.set_only_wide(false);
        headless.select_resolution(2560, 1440);
        headless.set_refresh(144);
        assert_eq!(headless.refresh_hz(), 144);
        assert!(!headless.only_wide());

        headless.apply_defaults(None);
        assert_eq!(headless.selected_size(), (2560, 1440));
        assert_eq!(
            headless.refresh_hz(),
            SAFE_HZ,
            "headless fallback must reset refresh to 60 Hz instead of leaking prior 144 Hz"
        );
        assert!(headless.effective_fullscreen());
        assert!(headless.only_wide(), "headless widescreen fallback must re-derive only_wide = true");

        // 5. Headless with only 4:3 modes: prior high refresh resets to 60 Hz (clamped) on fallback.
        let mut headless_4_3 = DisplaySelection::new(
            vec![Mode { width: 1024, height: 768, refresh_rates: vec![120, 60] }],
            None,
        );
        headless_4_3.set_refresh(120);
        headless_4_3.set_fullscreen(false);
        headless_4_3.set_only_wide(true);
        headless_4_3.apply_defaults(None);
        assert_eq!(headless_4_3.selected_size(), (1024, 768));
        assert_eq!(headless_4_3.refresh_hz(), 60);
        assert!(headless_4_3.effective_fullscreen());
        assert!(!headless_4_3.only_wide());

        // 6. Empty modes + no desktop: prior custom selection resets back to 1920x1080 @ 60 Hz full screen.
        let mut empty = DisplaySelection::default();
        empty.select_resolution(1024, 768);
        empty.set_fullscreen(false);
        empty.set_only_wide(true);
        empty.apply_defaults(None);
        assert_eq!(empty, DisplaySelection::default());
    }

    #[test]
    fn refresh_clamping_reset_and_refresh_options_classify_safety_tiers_and_unknown_or_empty_modes() {
        let modes = vec![
            Mode { width: 2560, height: 1440, refresh_rates: vec![144, 60] },
            Mode { width: 1920, height: 1080, refresh_rates: vec![120, 60] },
            Mode { width: 1600, height: 900, refresh_rates: vec![144, 50, 30] },
            // Unsorted rates with no rate <= 60 Hz: fallback must pick the lowest (75 Hz).
            Mode { width: 1280, height: 720, refresh_rates: vec![75, 144] },
            // Advertised resolution with an empty refresh_rates list.
            Mode { width: 1366, height: 768, refresh_rates: Vec::new() },
        ];
        let mut sel = DisplaySelection::new(modes, Some((2560, 1440, 60)));

        assert_eq!(
            sel.refresh_options().collect::<Vec<_>>(),
            vec![
                RefreshOption { hz: 144, safety: RefreshSafety::HighRisk },
                RefreshOption { hz: 60, safety: RefreshSafety::Recommended },
            ]
        );
        sel.set_refresh(144);
        assert_eq!(sel.refresh_hz(), 144);
        assert!(sel.high_refresh_warning());

        // Mode without 144 Hz but with 60 Hz clamps to 60 Hz.
        sel.select_resolution(1920, 1080);
        assert_eq!(sel.refresh_hz(), 60);
        assert!(!sel.high_refresh_warning());
        assert_eq!(
            sel.refresh_options().collect::<Vec<_>>(),
            vec![
                RefreshOption { hz: 120, safety: RefreshSafety::HighRisk },
                RefreshOption { hz: 60, safety: RefreshSafety::Recommended },
            ]
        );

        // Mode without prior 120 Hz and without 60 Hz picks highest safe rate <= 60 Hz (50 Hz).
        sel.set_refresh(120);
        assert_eq!(sel.refresh_hz(), 120);
        sel.select_resolution(1600, 900);
        assert_eq!(sel.refresh_hz(), 50);
        assert!(!sel.high_refresh_warning());
        assert_eq!(
            sel.refresh_options().collect::<Vec<_>>(),
            vec![
                RefreshOption { hz: 144, safety: RefreshSafety::HighRisk },
                RefreshOption { hz: 50, safety: RefreshSafety::Standard },
                RefreshOption { hz: 30, safety: RefreshSafety::Standard },
            ]
        );

        // Mode without 50 Hz and without any rate <= 60 Hz falls back to lowest available (75 Hz).
        sel.select_resolution(1280, 720);
        assert_eq!(sel.refresh_hz(), 75);
        assert!(sel.high_refresh_warning());

        // reset_safe_refresh clamps to lowest available when 60 Hz is absent, and returns to 60 Hz when offered.
        sel.set_refresh(144);
        assert_eq!(sel.refresh_hz(), 144);
        sel.reset_safe_refresh();
        assert_eq!(sel.refresh_hz(), 75);

        sel.select_resolution(2560, 1440);
        sel.set_refresh(144);
        assert_eq!(sel.refresh_hz(), 144);
        sel.reset_safe_refresh();
        assert_eq!(sel.refresh_hz(), 60);
        assert!(!sel.high_refresh_warning());

        // Unsupported explicit refresh clamps to safe rate for the selected mode.
        sel.set_refresh(240);
        assert_eq!(sel.refresh_hz(), 60);

        // Selecting a resolution absent from modes clamps prior high refresh to SAFE_HZ and offers [60 Hz Recommended].
        sel.set_refresh(144);
        assert_eq!(sel.refresh_hz(), 144);
        sel.select_resolution(640, 480);
        assert_eq!(sel.refresh_hz(), SAFE_HZ);
        assert!(!sel.high_refresh_warning());
        assert_eq!(
            sel.refresh_options().collect::<Vec<_>>(),
            vec![RefreshOption { hz: SAFE_HZ, safety: RefreshSafety::Recommended }]
        );
        // Setting an unsupported refresh on an unknown resolution stays clamped to SAFE_HZ.
        sel.set_refresh(144);
        assert_eq!(sel.refresh_hz(), SAFE_HZ);

        // Selecting or defaulting to a mode with empty refresh_rates clamps to SAFE_HZ and offers [60 Hz Recommended].
        sel.select_resolution(2560, 1440);
        sel.set_refresh(144);
        sel.select_resolution(1366, 768);
        assert_eq!(sel.refresh_hz(), SAFE_HZ);
        assert_eq!(
            sel.refresh_options().collect::<Vec<_>>(),
            vec![RefreshOption { hz: SAFE_HZ, safety: RefreshSafety::Recommended }]
        );

        sel.apply_defaults(Some(ScreenSettings {
            width: 1366,
            height: 768,
            refresh: 144,
            fullscreen: true,
        }));
        assert_eq!(sel.selected_size(), (1366, 768));
        assert_eq!(sel.refresh_hz(), SAFE_HZ);
    }

    #[test]
    fn windowed_intent_survives_desktop_sized_visit_and_screen_settings_reflects_effective_fullscreen() {
        let modes = vec![
            Mode { width: 2560, height: 1440, refresh_rates: vec![144, 60] },
            Mode { width: 1920, height: 1440, refresh_rates: vec![60] },
            Mode { width: 1920, height: 1080, refresh_rates: vec![144, 60] },
        ];
        let mut sel = DisplaySelection::new(modes, Some((2560, 1440, 60)));

        // Desktop-sized start -> windowed impossible, effective fullscreen true.
        assert!(!sel.windowed_ok());
        assert!(sel.effective_fullscreen());
        assert_eq!(
            sel.screen_settings(),
            ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true }
        );

        // Smaller in both dimensions -> windowed allowed; choose Windowed + 144 Hz.
        sel.select_resolution(1920, 1080);
        sel.set_refresh(144);
        sel.set_fullscreen(false);
        assert!(sel.windowed_ok());
        assert!(!sel.effective_fullscreen());
        assert_eq!(
            sel.screen_settings(),
            ScreenSettings { width: 1920, height: 1080, refresh: 144, fullscreen: false }
        );

        // Equal height (1920x1440 on 2560x1440 desktop) -> windowed impossible, fullscreen enforced.
        sel.select_resolution(1920, 1440);
        assert!(!sel.windowed_ok());
        assert!(sel.effective_fullscreen());
        assert_eq!(
            sel.screen_settings(),
            ScreenSettings { width: 1920, height: 1440, refresh: 60, fullscreen: true }
        );

        // Desktop-sized visit -> windowed impossible, fullscreen enforced.
        sel.select_resolution(2560, 1440);
        assert!(!sel.windowed_ok());
        assert!(sel.effective_fullscreen());
        assert_eq!(
            sel.screen_settings(),
            ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true }
        );

        // Returning to smaller resolution restores preserved windowed intent automatically.
        sel.select_resolution(1920, 1080);
        assert!(sel.windowed_ok());
        assert!(!sel.effective_fullscreen());
        assert_eq!(
            sel.screen_settings(),
            ScreenSettings { width: 1920, height: 1080, refresh: 60, fullscreen: false }
        );

        // Headless (desktop == None) allows windowed mode for any resolution.
        let mut headless = DisplaySelection::new(standard_modes(), None);
        assert!(headless.windowed_ok());
        assert!(headless.effective_fullscreen());
        headless.set_fullscreen(false);
        assert!(!headless.effective_fullscreen());
        assert_eq!(
            headless.screen_settings(),
            ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: false }
        );
    }

    #[test]
    fn visible_modes_yields_mode_options_and_manual_only_wide_toggle_preserves_selection() {
        let modes = vec![
            Mode { width: 2560, height: 1440, refresh_rates: vec![144, 60] },
            Mode { width: 1920, height: 1080, refresh_rates: vec![60] },
            Mode { width: 1280, height: 1024, refresh_rates: vec![60] },
            Mode { width: 1024, height: 768, refresh_rates: vec![60] },
            Mode { width: 640, height: 480, refresh_rates: vec![60] },
        ];
        let mut sel = DisplaySelection::new(modes, Some((2560, 1440, 60)));
        assert!(sel.only_wide());

        // Widescreen filter active by default: yields only widescreen modes with accurate metadata.
        assert_eq!(
            sel.visible_modes().collect::<Vec<_>>(),
            vec![
                ModeOption {
                    width: 2560,
                    height: 1440,
                    aspect_name: "16:9".into(),
                    is_selected: true,
                    is_desktop: true,
                    has_builtin_hud: false,
                },
                ModeOption {
                    width: 1920,
                    height: 1080,
                    aspect_name: "16:9".into(),
                    is_selected: false,
                    is_desktop: false,
                    has_builtin_hud: false,
                },
            ]
        );

        // Disabling only_wide exposes 5:4 and 4:3 modes with Built-in HUD flags intact.
        sel.set_only_wide(false);
        sel.select_resolution(1024, 768);
        assert_eq!(
            sel.visible_modes().collect::<Vec<_>>(),
            vec![
                ModeOption {
                    width: 2560,
                    height: 1440,
                    aspect_name: "16:9".into(),
                    is_selected: false,
                    is_desktop: true,
                    has_builtin_hud: false,
                },
                ModeOption {
                    width: 1920,
                    height: 1080,
                    aspect_name: "16:9".into(),
                    is_selected: false,
                    is_desktop: false,
                    has_builtin_hud: false,
                },
                ModeOption {
                    width: 1280,
                    height: 1024,
                    aspect_name: "5:4".into(),
                    is_selected: false,
                    is_desktop: false,
                    has_builtin_hud: true,
                },
                ModeOption {
                    width: 1024,
                    height: 768,
                    aspect_name: "4:3".into(),
                    is_selected: true,
                    is_desktop: false,
                    has_builtin_hud: true,
                },
                ModeOption {
                    width: 640,
                    height: 480,
                    aspect_name: "4:3".into(),
                    is_selected: false,
                    is_desktop: false,
                    has_builtin_hud: false,
                },
            ]
        );

        // Re-enabling only_wide hides 1024x768 from visible_modes() without changing selected_size().
        sel.set_only_wide(true);
        assert!(sel.only_wide());
        assert_eq!(sel.selected_size(), (1024, 768));
        let wide_only: Vec<ModeOption> = sel.visible_modes().collect();
        assert_eq!(wide_only.len(), 2);
        assert!(wide_only.iter().all(|m| !m.is_selected));
    }
}
