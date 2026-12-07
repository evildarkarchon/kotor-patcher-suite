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
mod nvidia;
mod patch;
mod pe;
mod prefs;
mod ui;
mod x86;

use std::path::{Path, PathBuf};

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
        "apply" => Some(cli_apply(&args[1..], true)),
        "restore" => Some(cli_apply(&args[1..], false)),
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
  kotor-patcher-suite restore --exe <folder-or-exe> [--only <patches>]
  kotor-patcher-suite --nvidia-status

PATCH GROUPS & SLUGS (--only, comma-separated):
  Groups: all, widescreen, pazaak, stability, experiments
  Slugs:  resolution-gate, hud-routing, tooltip-routing,
          alternate-first-turn, reseed-shuffle,
          large-address-aware, release-held-keys, movies-keep-screen"
    );
}

fn resolve_exe_arg(args: &[String]) -> Result<PathBuf, String> {
    let raw = flag_value(args, "--exe")
        .or_else(|| flag_value(args, "--game"))
        .unwrap_or_else(|| ".".to_string());
    let mut p = PathBuf::from(raw);
    if p.is_dir() {
        p = p.join("swkotor.exe");
    }
    if !p.is_file() {
        return Err(format!("{} not found; pass the game folder or swkotor.exe with --exe", p.display()));
    }
    Ok(p)
}

fn cli_status(args: &[String]) -> i32 {
    let exe = match resolve_exe_arg(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let report = match patch::inspect(&exe) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let build = if report.is_known_original() {
        "GOG v1.03 (stock)".to_string()
    } else if report.total_applied() > 0 {
        format!("GOG v1.03 ({} patch(es) applied)", report.total_applied())
    } else {
        format!("unrecognised build (sha256 {}...)", &report.sha256[..16])
    };
    println!("{}: {build}", exe.display());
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
    if let Some(parent) = exe.parent() {
        if let Some(size) = hud::installed_for(parent) {
            println!("  Override HUD: installed for {size}");
        }
    }
    for &id in patch::ALL_PATCH_IDS {
        let def = patch::definition(id);
        let st = report.state(id);
        println!("  {:22} [{:16}] {:10} {}", def.slug, def.category.label(), st.label(), def.name);
    }
    0
}

fn cli_apply(args: &[String], enable: bool) -> i32 {
    let exe = match resolve_exe_arg(args) {
        Ok(p) => p,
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
            if enable {
                // Default apply: Widescreen + Pazaak (safe non-experimental core patches)
                let mut v = patch::WIDESCREEN_PATCH_IDS.to_vec();
                v.extend_from_slice(patch::PAZAAK_PATCH_IDS);
                v
            } else {
                patch::ALL_PATCH_IDS.to_vec()
            }
        }
    };
    match patch::apply_patches(&exe, &ids, enable) {
        Ok(changed) if changed.is_empty() => {
            println!(
                "Nothing to do; selected patches are already {}.",
                if enable { "applied" } else { "at stock" }
            );
            0
        }
        Ok(changed) => {
            for id in changed {
                let def = patch::definition(id);
                println!("{} {}", if enable { "Applied" } else { "Restored" }, def.slug);
            }
            if !enable {
                if let Some(parent) = exe.parent() {
                    if ids.contains(&patch::PatchId::HudRouting) {
                        let _ = hud::remove_ours(&Path::new(parent).join("Override"));
                    }
                }
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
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
