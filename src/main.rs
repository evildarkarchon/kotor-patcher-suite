//! KotOR Patcher Suite — unified Widescreen, HUD, Pazaak, and Stability patcher for
//! *Star Wars: Knights of the Old Republic* (`swkotor.exe` GOG v1.03).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod diagnose;
mod display;
#[cfg(test)]
mod e2e_tests;
mod folder_picker;
mod hud;
mod ini;
mod install;
mod nvidia;
mod patch;
mod pe;
mod prefs;
mod ui;
mod x86;

use crate::install::{ApplyRequest, GameInstall, HudOutcome};
use std::path::PathBuf;

/// Frames drawn before capturing in `--screenshot` mode.
const SCREENSHOT_FRAME: u64 = 45;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = maybe_run_cli(&args) {
        std::process::exit(code);
    }

    let initial_game = flag_value(&args, "--game").or_else(|| flag_value(&args, "--exe"));
    let initial_tab = flag_value(&args, "--tab").and_then(|t| ui::Tab::from_str(&t));
    let screenshot = flag_value(&args, "--screenshot").map(PathBuf::from);

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("KotOR Patcher Suite")
        .with_inner_size([1240.0, 800.0])
        .with_min_inner_size([960.0, 640.0]);
    if screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(eframe::egui::WindowLevel::AlwaysOnBottom);
        }
    }

    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if screenshot.is_some() {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        options.event_loop_builder = Some(Box::new(|b| {
            b.with_activate_ignoring_other_apps(false);
        }));
    }

    eframe::run_native(
        "KotOR Patcher Suite",
        options,
        Box::new(move |cc| {
            Ok(Box::new(ui::SuiteApp::new(
                cc,
                initial_game,
                initial_tab,
                screenshot.map(|p| (p, SCREENSHOT_FRAME)),
            )))
        }),
    )
}

/// Runs headless CLI commands when invoked with a subcommand or CLI flag.
/// Returns `Some(exit_code)` when handled, or `None` to launch the desktop UI.
fn maybe_run_cli(args: &[String]) -> Option<i32> {
    let first = args.first().map(String::as_str)?;
    match first {
        "--help" | "-h" | "help" => {
            print_help();
            Some(0)
        }
        "--nvidia-status" => {
            match nvidia::read_status() {
                Ok(st) => {
                    println!("profile for swkotor.exe: {}", st.has_profile);
                    println!(
                        "threaded optimization: {}",
                        nvidia::describe(nvidia::THREADED_OPTIMIZATION, st.threaded)
                    );
                    println!(
                        "present method: {}",
                        nvidia::describe(nvidia::PRESENT_METHOD, st.present)
                    );
                    Some(0)
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    Some(1)
                }
            }
        }
        "status" => Some(cli_status(&args[1..])),
        "apply" => Some(cli_apply(&args[1..])),
        "restore" => Some(cli_restore(&args[1..])),
        _ => None,
    }
}

fn print_help() {
    println!(
        "KotOR Patcher Suite — Widescreen, HUD, Pazaak & Stability patcher for swkotor.exe (GOG v1.03)

GUI USAGE:
  kotor-patcher-suite [--game <folder>] [--tab <widescreen|pazaak|stability|diagnostics>]
                      [--screenshot <path.png>]

CLI USAGE:
  kotor-patcher-suite status  --exe <folder-or-exe>
  kotor-patcher-suite apply   --exe <folder-or-exe> [--only <patches>]
                              [--size <WxH> [--refresh <Hz>] [--windowed]]
  kotor-patcher-suite restore --exe <folder-or-exe> [--only <patches>]
  kotor-patcher-suite --nvidia-status

PATCH GROUPS & SLUGS (--only, comma-separated):
  Groups: all, widescreen, pazaak, stability, experiments
  Slugs:  resolution-gate, hud-routing, tooltip-routing,
          alternate-first-turn, reseed-shuffle,
          large-address-aware, release-held-keys, movies-keep-screen"
    );
}

fn open_cli_install(args: &[String]) -> Result<GameInstall, String> {
    let raw = flag_value(args, "--exe")
        .or_else(|| flag_value(args, "--game"))
        .unwrap_or_else(|| ".".to_string());
    Ok(GameInstall::open(raw)?.with_default_history())
}

fn cli_status(args: &[String]) -> i32 {
    let install = match open_cli_install(args) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let status = match install.inspect() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let report = &status.exe;
    let build = if report.is_known_original() {
        "GOG v1.03 (stock)".to_string()
    } else if report.total_applied() > 0 {
        format!("GOG v1.03 ({} patch(es) applied)", report.total_applied())
    } else {
        format!("unrecognised build (sha256 {}...)", &report.sha256[..16])
    };
    println!("{}: {build}", install.exe_path().display());
    println!(
        "  PE checksum: {}   Backup: {}",
        if report.checksum_valid { "valid" } else { "mismatch" },
        report
            .backup_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("none")
    );
    if let Some(size) = &status.hud_installed_for {
        println!("  Override HUD: installed for {size}");
    }
    if let Some(screen) = &status.screen {
        println!(
            "  swkotor.ini: {}x{} @ {} Hz ({}){}",
            screen.width,
            screen.height,
            screen.refresh,
            if screen.fullscreen { "full screen" } else { "windowed" },
            status
                .ini_backup
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|b| format!("   INI backup: {b}"))
                .unwrap_or_default()
        );
    } else if let Some(b) = status.ini_backup.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        println!("  INI backup: {b}");
    }
    for &id in patch::ALL_PATCH_IDS {
        let def = patch::definition(id);
        let st = report.state(id);
        println!("  {:22} [{:16}] {:10} {}", def.slug, def.category.label(), st.label(), def.name);
    }
    0
}

fn cli_apply(args: &[String]) -> i32 {
    let install = match open_cli_install(args) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let ids = match flag_value(args, "--only") {
        Some(spec) => match patch::resolve_selector(&spec) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        },
        None => {
            // Default apply: Widescreen + Pazaak (safe non-experimental core patches)
            let mut v = patch::WIDESCREEN_PATCH_IDS.to_vec();
            v.extend_from_slice(patch::PAZAAK_PATCH_IDS);
            v
        }
    };
    let screen = match parse_cli_screen(args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let req = match screen {
        Some(s) => ApplyRequest::with_screen(ids, s),
        None => ApplyRequest::patches(ids),
    };
    match install.apply(&req) {
        Ok(out) => {
            if out.patches_changed.is_empty() && out.hud == HudOutcome::Unchanged && out.screen_saved.is_none() {
                println!("Nothing to do; selected patches are already applied.");
            } else {
                for id in &out.patches_changed {
                    println!("Applied {}", patch::definition(*id).slug);
                }
                match out.hud {
                    HudOutcome::Installed { width, height } => {
                        println!("Generated {width}x{height} Override HUD files.");
                    }
                    HudOutcome::RemovedForBuiltin { width, height, removed_any: true } => {
                        println!("Removed generated Override HUD files ({width}x{height} uses the built-in HUD).");
                    }
                    HudOutcome::RemovedForBuiltin { width, height, removed_any: false } => {
                        println!("{width}x{height} uses the built-in HUD; no Override files needed.");
                    }
                    HudOutcome::SkippedNoResolution => {
                        println!("Note: hud-routing enabled without --size; no Override/ HUD or swkotor.ini screen size was written.");
                    }
                    HudOutcome::Unchanged => {}
                }
                if let Some(s) = &out.screen_saved {
                    println!(
                        "Saved {}x{} at {} Hz ({}) to swkotor.ini.",
                        s.width,
                        s.height,
                        s.refresh,
                        if s.fullscreen { "full screen" } else { "windowed" }
                    );
                }
            }
            if let Some(w) = out.history_warning {
                eprintln!("warning: couldn't record patch history: {w}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn cli_restore(args: &[String]) -> i32 {
    let install = match open_cli_install(args) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let res = match flag_value(args, "--only") {
        Some(spec) => match patch::resolve_selector(&spec) {
            Ok(ids) => install.restore(&ids),
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        },
        None => install.undo_all(),
    };
    match res {
        Ok(out) => {
            if out.patches_restored.is_empty() && !out.hud_removed {
                println!("Nothing to do; selected patches are already at stock.");
            } else {
                for id in &out.patches_restored {
                    println!("Restored {}", patch::definition(*id).slug);
                }
                if out.hud_removed {
                    println!("Removed generated Override HUD files.");
                }
            }
            if let Some(w) = out.history_warning {
                eprintln!("warning: couldn't record patch history: {w}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn parse_size(raw: &str) -> Result<(u32, u32), String> {
    let sep = if raw.contains('×') { '×' } else if raw.contains('X') { 'X' } else { 'x' };
    let (w, h) = raw
        .split_once(sep)
        .ok_or_else(|| format!("invalid --size \"{raw}\"; expected WIDTHxHEIGHT (e.g. 2560x1440)"))?;
    let width: u32 = w
        .trim()
        .parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("invalid width in --size \"{raw}\""))?;
    let height: u32 = h
        .trim()
        .parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("invalid height in --size \"{raw}\""))?;
    Ok((width, height))
}

fn parse_cli_screen(args: &[String]) -> Result<Option<ini::ScreenSettings>, String> {
    let size = flag_value(args, "--size");
    let refresh_flag = flag_value(args, "--refresh");
    let windowed = args.iter().any(|a| a == "--windowed");
    let Some(size_str) = size else {
        if refresh_flag.is_some() || windowed {
            return Err("--refresh and --windowed require --size <WxH>".into());
        }
        return Ok(None);
    };
    let (width, height) = parse_size(&size_str)?;
    let refresh = match refresh_flag {
        Some(r) => r
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("invalid --refresh \"{r}\"; expected a positive Hz value"))?,
        None => display::SAFE_HZ,
    };
    Ok(Some(ini::ScreenSettings { width, height, refresh, fullscreen: !windowed }))
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            return args.get(i + 1).cloned();
        }
        if let Some(rest) = args[i].strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_size_and_screen_flags() {
        assert_eq!(parse_size("2560x1440").unwrap(), (2560, 1440));
        assert_eq!(parse_size("1920X1080").unwrap(), (1920, 1080));
        assert_eq!(parse_size("3440×1440").unwrap(), (3440, 1440));
        assert!(parse_size("0x1080").is_err());
        assert!(parse_size("bad").is_err());

        let args: Vec<String> = ["--size", "2560x1440", "--refresh", "120", "--windowed"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            parse_cli_screen(&args).unwrap(),
            Some(ini::ScreenSettings { width: 2560, height: 1440, refresh: 120, fullscreen: false })
        );

        let bad: Vec<String> = ["--windowed"].into_iter().map(String::from).collect();
        assert!(parse_cli_screen(&bad).is_err());
    }
}
