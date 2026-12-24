//! KotOR Patcher Suite — unified Widescreen, HUD, Pazaak, and Stability patcher for
//! *Star Wars: Knights of the Old Republic* (`swkotor.exe` GOG v1.03).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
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
mod prefs;
mod ui;

use crate::hud::OverrideHudStatus;
use crate::install::{ApplyRequest, GameInstall, HudOutcome, ScreenOutcome};
use crate::patch::PatchId;
use crate::prefs::UserPrefs;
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
    if matches!(first, "--help" | "-h" | "help") {
        print_help();
        return Some(0);
    }
    let run: fn(&[String], &UserPrefs) -> i32 = match first {
        "--nvidia-status" => |_, prefs| cli_nvidia_status(prefs),
        "status" => cli_status,
        "apply" => cli_apply,
        "restore" => cli_restore,
        _ => return None,
    };
    let prefs = UserPrefs::default_user();
    Some(run(&args[1..], &prefs))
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

fn open_cli_install(args: &[String], prefs: &UserPrefs) -> Result<GameInstall, String> {
    let raw = flag_value(args, "--exe")
        .or_else(|| flag_value(args, "--game"))
        .unwrap_or_else(|| ".".to_string());
    Ok(GameInstall::open(raw)?.with_prefs(prefs))
}

fn cli_status(args: &[String], prefs: &UserPrefs) -> i32 {
    let install = match open_cli_install(args, prefs) {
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
        status
            .exe_backup
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("none")
    );
    if let Some(line) = format_cli_override_hud_status(&status.hud_status) {
        println!("  {line}");
    }
    if let Some(line) = format_cli_ini_status(&status.ini) {
        println!("  {line}");
    }
    for &id in PatchId::ALL {
        let meta = id.meta();
        let st = report.state(id);
        println!("  {:22} [{:16}] {:10} {}", meta.slug, meta.category.label(), st.label(), meta.name);
    }
    0
}

fn format_cli_ini_status(ini: &ini::IniSnapshot) -> Option<String> {
    let backup = ini.backup_file_name();
    match &ini.settings {
        Ok(settings) => match (settings.screen, backup) {
            (Some(screen), Some(b)) => Some(format!("swkotor.ini: {screen}   Stock Backup: {b}")),
            (Some(screen), None) => Some(format!("swkotor.ini: {screen}")),
            (None, Some(b)) => Some(format!("Stock Backup: {b}")),
            (None, None) => None,
        },
        Err(reason) => match backup {
            Some(b) => Some(format!("swkotor.ini: unreadable ({reason})   Stock Backup: {b}")),
            None => Some(format!("swkotor.ini: unreadable ({reason})")),
        },
    }
}

fn format_cli_override_hud_status(status: &OverrideHudStatus) -> Option<String> {
    match status {
        OverrideHudStatus::None => None,
        OverrideHudStatus::Installed { width, height } => {
            Some(format!("Override HUD: installed for {width}x{height}"))
        }
        OverrideHudStatus::Incomplete { width, height, missing } => Some(format!(
            "Override HUD: incomplete for {width}x{height} (missing or outdated: {})",
            missing.join(", ")
        )),
        OverrideHudStatus::ForeignConflict { files, .. } => Some(format!(
            "Override HUD: foreign mod conflict ({})",
            files.join(", ")
        )),
    }
}

fn cli_nvidia_status(prefs: &UserPrefs) -> i32 {
    match nvidia::NvidiaProfile::with_prefs(nvidia::NvapiAdapter, prefs).status() {
        Ok(status) => {
            for line in format_cli_nvidia_status(&status) {
                println!("{line}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn format_cli_nvidia_status(status: &nvidia::NvidiaStatus) -> Vec<String> {
    let mut lines = Vec::with_capacity(status.settings.len() + 2);
    lines.push(format!(
        "NVIDIA Driver Profile (swkotor.exe): {}",
        if status.has_profile { "present" } else { "absent" }
    ));
    for setting in &status.settings {
        lines.push(format!("  {} ({}): {}", setting.label, setting.hex_id, setting.value_description));
    }
    let undo_line = match &status.undo {
        nvidia::UndoState::None => "Driver Undo Snapshot: none".to_string(),
        nvidia::UndoState::Available => "Driver Undo Snapshot: available".to_string(),
        nvidia::UndoState::Corrupt { path, reason } => {
            format!("Driver Undo Snapshot: corrupt ({}: {reason})", path.display())
        }
    };
    lines.push(undo_line);
    lines
}

fn cli_apply(args: &[String], prefs: &UserPrefs) -> i32 {
    let install = match open_cli_install(args, prefs) {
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
            let mut v = PatchId::WIDESCREEN.to_vec();
            v.extend_from_slice(PatchId::PAZAAK);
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
            if out.patches_changed.is_empty()
                && out.hud == HudOutcome::Unchanged
                && !matches!(out.screen, ScreenOutcome::Saved(_))
            {
                println!("Nothing to do; selected patches are already applied.");
            } else {
                for id in &out.patches_changed {
                    println!("Applied {}", id.meta().slug);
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
            }
            if let Some(msg) = out.screen.status_message() {
                println!("{msg}");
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

fn cli_restore(args: &[String], prefs: &UserPrefs) -> i32 {
    let install = match open_cli_install(args, prefs) {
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
                    println!("Restored {}", id.meta().slug);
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

    #[test]
    fn formats_cli_ini_status_variants() {
        assert_eq!(format_cli_ini_status(&ini::IniSnapshot::default()), None);

        let screen = ini::ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
        let readable = ini::IniSnapshot::readable(ini::IniSettings {
            screen: Some(screen),
            ..Default::default()
        });
        assert_eq!(
            format_cli_ini_status(&readable).as_deref(),
            Some("swkotor.ini: 2560x1440 at 60 Hz (full screen)")
        );
        assert_eq!(
            format_cli_ini_status(&readable.with_backup("game/swkotor.ini.suite-backup")).as_deref(),
            Some("swkotor.ini: 2560x1440 at 60 Hz (full screen)   Stock Backup: swkotor.ini.suite-backup")
        );

        let backup_only = ini::IniSnapshot::default().with_backup("game/swkotor.ini.widescreen-backup");
        assert_eq!(
            format_cli_ini_status(&backup_only).as_deref(),
            Some("Stock Backup: swkotor.ini.widescreen-backup")
        );

        let unreadable = ini::IniSnapshot::unreadable("access denied");
        assert_eq!(
            format_cli_ini_status(&unreadable).as_deref(),
            Some("swkotor.ini: unreadable (access denied)")
        );
        assert_eq!(
            format_cli_ini_status(&unreadable.with_backup("game/swkotor.ini.suite-backup")).as_deref(),
            Some("swkotor.ini: unreadable (access denied)   Stock Backup: swkotor.ini.suite-backup")
        );
    }

    #[test]
    fn formats_cli_override_hud_status_variants() {
        assert_eq!(format_cli_override_hud_status(&OverrideHudStatus::None), None);
        assert_eq!(
            format_cli_override_hud_status(&OverrideHudStatus::Installed { width: 2560, height: 1440 }).as_deref(),
            Some("Override HUD: installed for 2560x1440")
        );
        assert_eq!(
            format_cli_override_hud_status(&OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            })
            .as_deref(),
            Some("Override HUD: incomplete for 1920x1080 (missing or outdated: tooltip6X4.gui)")
        );
        assert_eq!(
            format_cli_override_hud_status(&OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
                has_suite_files: false,
            })
            .as_deref(),
            Some("Override HUD: foreign mod conflict (mipc28x6.gui, tooltip6X4.gui)")
        );
    }

    #[test]
    fn formats_cli_nvidia_status_absent_profile_and_no_undo_snapshot() {
        let status = nvidia::NvidiaStatus {
            has_profile: false,
            settings: vec![
                nvidia::SettingStatus {
                    label: "Threaded optimization",
                    hex_id: "0x20C1221E",
                    value_description: "Not set (driver default: auto)".into(),
                    is_safe: false,
                },
                nvidia::SettingStatus {
                    label: "Vulkan/OpenGL present method",
                    hex_id: "0x20D690F8",
                    value_description: "Not set (driver default: auto)".into(),
                    is_safe: false,
                },
            ],
            undo: nvidia::UndoState::None,
        };

        assert_eq!(
            format_cli_nvidia_status(&status),
            vec![
                "NVIDIA Driver Profile (swkotor.exe): absent",
                "  Threaded optimization (0x20C1221E): Not set (driver default: auto)",
                "  Vulkan/OpenGL present method (0x20D690F8): Not set (driver default: auto)",
                "Driver Undo Snapshot: none",
            ]
        );
    }

    #[test]
    fn formats_cli_nvidia_status_present_profile_and_available_undo_snapshot() {
        let status = nvidia::NvidiaStatus {
            has_profile: true,
            settings: vec![
                nvidia::SettingStatus {
                    label: "Threaded optimization",
                    hex_id: "0x20C1221E",
                    value_description: "Off (safe)".into(),
                    is_safe: true,
                },
                nvidia::SettingStatus {
                    label: "Vulkan/OpenGL present method",
                    hex_id: "0x20D690F8",
                    value_description: "Prefer native (safe)".into(),
                    is_safe: true,
                },
            ],
            undo: nvidia::UndoState::Available,
        };

        assert_eq!(
            format_cli_nvidia_status(&status),
            vec![
                "NVIDIA Driver Profile (swkotor.exe): present",
                "  Threaded optimization (0x20C1221E): Off (safe)",
                "  Vulkan/OpenGL present method (0x20D690F8): Prefer native (safe)",
                "Driver Undo Snapshot: available",
            ]
        );
    }

    #[test]
    fn formats_cli_nvidia_status_corrupt_undo_snapshot_with_path_and_reason() {
        let status = nvidia::NvidiaStatus {
            has_profile: true,
            settings: vec![
                nvidia::SettingStatus {
                    label: "Threaded optimization",
                    hex_id: "0x20C1221E",
                    value_description: "On".into(),
                    is_safe: false,
                },
                nvidia::SettingStatus {
                    label: "Vulkan/OpenGL present method",
                    hex_id: "0x20D690F8",
                    value_description: "Auto".into(),
                    is_safe: false,
                },
            ],
            undo: nvidia::UndoState::Corrupt {
                path: PathBuf::from("config/kotor-patcher-suite/nvidia-undo.txt"),
                reason: "line 1: expected 'HEX_ID=value'".into(),
            },
        };

        assert_eq!(
            format_cli_nvidia_status(&status),
            vec![
                "NVIDIA Driver Profile (swkotor.exe): present",
                "  Threaded optimization (0x20C1221E): On",
                "  Vulkan/OpenGL present method (0x20D690F8): Auto",
                "Driver Undo Snapshot: corrupt (config/kotor-patcher-suite/nvidia-undo.txt: line 1: expected 'HEX_ID=value')",
            ]
        );
    }

    #[test]
    fn cli_install_apply_and_restore_record_patch_history_in_injected_prefs_without_touching_appdata() {
        use std::fs;
        use std::sync::atomic::{AtomicUsize, Ordering};

        const CHILD_GAME_ENV: &str = "KOTOR_CLI_PREFS_GAME";
        const CHILD_PREFS_ENV: &str = "KOTOR_CLI_PREFS_DIR";

        if let Ok(game_str) = std::env::var(CHILD_GAME_ENV) {
            let prefs_dir = PathBuf::from(std::env::var_os(CHILD_PREFS_ENV).unwrap());
            let prefs = prefs::UserPrefs::in_dir(&prefs_dir);

            let base_args = vec!["--exe".to_string(), game_str.clone()];
            let opened = open_cli_install(&base_args, &prefs).unwrap();
            assert_eq!(opened.root(), std::path::Path::new(&game_str));
            assert!(opened.inspect().unwrap().exe.all_stock());

            assert_eq!(cli_status(&base_args, &prefs), 0);
            assert!(
                !prefs_dir.join("history.txt").exists(),
                "cli_status is read-only and must not create Patch History"
            );

            let apply_args = vec![
                "--exe".to_string(),
                game_str.clone(),
                "--only".to_string(),
                "pazaak".to_string(),
            ];
            assert_eq!(cli_apply(&apply_args, &prefs), 0);
            assert_eq!(
                open_cli_install(&base_args, &prefs)
                    .unwrap()
                    .inspect()
                    .unwrap()
                    .exe
                    .applied_count(PatchId::PAZAAK),
                PatchId::PAZAAK.len()
            );

            assert_eq!(cli_restore(&base_args, &prefs), 0);
            assert!(
                open_cli_install(&base_args, &prefs)
                    .unwrap()
                    .inspect()
                    .unwrap()
                    .exe
                    .all_stock()
            );

            // Ephemeral UserPrefs runs CLI apply/restore cleanly without creating history files.
            let ephemeral = prefs::UserPrefs::ephemeral();
            assert_eq!(cli_apply(&apply_args, &ephemeral), 0);
            assert_eq!(cli_restore(&base_args, &ephemeral), 0);
            return;
        }

        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-cli-prefs-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let game = dir.join("game");
        let prefs_dir = dir.join("prefs");
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        patch::tests::fake_stock_exe(&game);
        hud::tests::write_synthetic_gui_archives(&game);

        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::cli_install_apply_and_restore_record_patch_history_in_injected_prefs_without_touching_appdata",
            ])
            .env(CHILD_GAME_ENV, &game)
            .env(CHILD_PREFS_ENV, &prefs_dir)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "CLI UserPrefs child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );

        let hist_text = fs::read_to_string(prefs_dir.join("history.txt")).unwrap();
        assert!(
            hist_text.contains(PatchId::PazaakAlternateFirstTurn.meta().name),
            "expected Pazaak patch in scoped Patch History:\n{hist_text}"
        );
        assert!(
            hist_text.contains("nothing on (original game)"),
            "expected restored stock entry in scoped Patch History:\n{hist_text}"
        );
        assert_eq!(
            fs::read_dir(&appdata).unwrap().count(),
            0,
            "injected CLI UserPrefs must never touch APPDATA"
        );
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
