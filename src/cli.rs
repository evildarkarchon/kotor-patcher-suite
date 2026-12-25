//! Deep CLI argument parser and headless command dispatcher for KotOR Patcher Suite.
//!
//! Exposes a single [`dispatch`] seam covering both headless CLI commands (`status`, `apply`,
//! `restore`, `--nvidia-status`, `help`/`-h`/`--help`) and GUI launch flags (`--game`/`--exe`,
//! `--tab`, `--screenshot`) with injectable [`UserPrefs`], [`DrsBackend`], `stdout`, and `stderr`.

use crate::desktop::Tab;
use crate::display;
use crate::hud::OverrideHudStatus;
use crate::ini::{IniSnapshot, ScreenSettings};
use crate::install::{ApplyRequest, GameInstall, HudOutcome, ScreenOutcome};
use crate::nvidia::{DrsBackend, NvidiaProfile, RawProfile, UndoState};
use crate::patch::{self, ExeBuildStatus, ExeReport, PatchId};
use crate::prefs::UserPrefs;
use std::io::Write;
use std::path::PathBuf;

const USAGE: &str = "\
KotOR Patcher Suite — Widescreen, HUD, Pazaak & Stability patcher for swkotor.exe (GOG v1.03)

GUI USAGE:
  kotor-patcher-suite [--game|--exe <install-or-exe>]
                      [--tab <widescreen|pazaak|stability|diagnostics>]
                      [--screenshot <path.png>]

CLI USAGE:
  kotor-patcher-suite status  [--exe|--game <install-or-exe>]
  kotor-patcher-suite apply   [--exe|--game <install-or-exe>] [--only <patches>]
                              [--size <WxH> [--refresh <Hz>] [--windowed]]
  kotor-patcher-suite restore [--exe|--game <install-or-exe>] [--only <patches>]
  kotor-patcher-suite --nvidia-status
  kotor-patcher-suite help    [status|apply|restore|--nvidia-status]

  --exe / --game default to the current directory (\".\") for CLI subcommands.
  Use --flag=value when passing a value that starts with \"-\".

PATCH GROUPS & SLUGS (--only, comma-separated):
  Groups: all, widescreen, pazaak, stability, experiments
  Slugs:  resolution-gate, hud-routing, tooltip-routing,
          alternate-first-turn, reseed-shuffle,
          large-address-aware, release-held-keys, movies-keep-screen";

/// Validated launch options for the desktop GUI shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuiOptions {
    pub initial_game: Option<String>,
    pub initial_tab: Option<Tab>,
    pub screenshot: Option<PathBuf>,
}

/// Top-level result returned by [`dispatch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Exit(i32),
    LaunchGui(GuiOptions),
}

enum Command {
    Help,
    Gui(GuiOptions),
    Status {
        game_path: String,
    },
    Apply {
        game_path: String,
        patches: Vec<PatchId>,
        screen: Option<ScreenSettings>,
    },
    Restore {
        game_path: String,
        patches: Option<Vec<PatchId>>,
    },
    NvidiaStatus,
}

/// Parses `args` strictly and executes CLI commands or returns validated [`GuiOptions`].
///
/// Exit codes:
/// - `0`: command succeeded or usage help printed
/// - `1`: runtime / domain error (missing **Game Installation**, **Patch** conflict, I/O, NVAPI)
/// - `2`: CLI argument syntax, duplicate/conflicting flag, or semantic validation error (zero disk I/O)
pub fn dispatch<B: DrsBackend>(
    args: &[String],
    prefs: &UserPrefs,
    drs: &B,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let cmd = match parse_args(args) {
        Ok(cmd) => cmd,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            let _ = writeln!(stderr, "Run `kotor-patcher-suite --help` for usage.");
            return Outcome::Exit(2);
        }
    };

    match cmd {
        Command::Help => {
            let _ = writeln!(stdout, "{USAGE}");
            Outcome::Exit(0)
        }
        Command::Gui(opts) => Outcome::LaunchGui(opts),
        Command::Status { game_path } => Outcome::Exit(run_status(&game_path, prefs, stdout, stderr)),
        Command::Apply { game_path, patches, screen } => {
            Outcome::Exit(run_apply(&game_path, patches, screen, prefs, stdout, stderr))
        }
        Command::Restore { game_path, patches } => {
            Outcome::Exit(run_restore(&game_path, patches.as_deref(), prefs, stdout, stderr))
        }
        Command::NvidiaStatus => Outcome::Exit(run_nvidia_status(prefs, drs, stdout, stderr)),
    }
}

struct DrsRef<'a, B: DrsBackend>(&'a B);

impl<B: DrsBackend> DrsBackend for DrsRef<'_, B> {
    fn read_profile(&self) -> Result<RawProfile, String> {
        self.0.read_profile()
    }

    fn write_settings(&self, values: &[(u32, u32)]) -> Result<RawProfile, String> {
        self.0.write_settings(values)
    }
}

fn run_nvidia_status<B: DrsBackend>(
    prefs: &UserPrefs,
    drs: &B,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    match NvidiaProfile::with_prefs(DrsRef(drs), prefs).status() {
        Ok(status) => {
            let _ = writeln!(
                stdout,
                "NVIDIA Driver Profile (swkotor.exe): {}",
                if status.has_profile { "present" } else { "absent" }
            );
            for setting in &status.settings {
                let _ = writeln!(
                    stdout,
                    "  {} ({}): {}",
                    setting.label, setting.hex_id, setting.value_description
                );
            }
            match &status.undo {
                UndoState::None => {
                    let _ = writeln!(stdout, "Driver Undo Snapshot: none");
                }
                UndoState::Available => {
                    let _ = writeln!(stdout, "Driver Undo Snapshot: available");
                }
                UndoState::Corrupt { path, reason } => {
                    let _ = writeln!(
                        stdout,
                        "Driver Undo Snapshot: corrupt ({}: {reason})",
                        path.display()
                    );
                }
            }
            0
        }
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            1
        }
    }
}

fn open_install(game_path: &str, prefs: &UserPrefs) -> Result<GameInstall, String> {
    Ok(GameInstall::open(game_path)?.with_prefs(prefs))
}

fn run_status(
    game_path: &str,
    prefs: &UserPrefs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let install = match open_install(game_path, prefs) {
        Ok(i) => i,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let status = match install.inspect() {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let report = &status.exe;
    let build = format_build_status(report);
    let _ = writeln!(stdout, "{}: {build}", install.exe_path().display());
    let _ = writeln!(
        stdout,
        "  PE checksum: {}   Stock Backup: {}",
        if report.checksum_valid { "valid" } else { "mismatch" },
        status
            .exe_backup
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("none")
    );
    if let Some(line) = format_override_hud_status(&status.hud_status) {
        let _ = writeln!(stdout, "  {line}");
    }
    if let Some(line) = format_ini_status(&status.ini) {
        let _ = writeln!(stdout, "  {line}");
    }
    for &id in PatchId::ALL {
        let meta = id.meta();
        let st = report.state(id);
        let _ = writeln!(
            stdout,
            "  {:22} [{:16}] {:10} {}",
            meta.slug,
            meta.category.label(),
            st.label(),
            meta.name
        );
    }
    0
}

fn format_build_status(report: &ExeReport) -> String {
    match report.build_status() {
        ExeBuildStatus::StockOriginal => "GOG v1.03 (stock)".to_string(),
        ExeBuildStatus::LegacyPatched { applied, legacy, partial } => {
            let mut parts = vec![format!(
                "{legacy} legacy {}",
                if legacy == 1 { "patch" } else { "patches" }
            )];
            if applied > 0 {
                parts.push(format!("{applied} applied"));
            }
            if partial > 0 {
                parts.push(format!("{partial} partial"));
            }
            format!("GOG v1.03 ({})", parts.join(", "))
        }
        ExeBuildStatus::PartiallyPatched { applied, partial } => {
            let mut parts = vec![format!(
                "{partial} partial {}",
                if partial == 1 { "patch" } else { "patches" }
            )];
            if applied > 0 {
                parts.push(format!("{applied} applied"));
            }
            format!("GOG v1.03 ({})", parts.join(", "))
        }
        ExeBuildStatus::Patched { applied } => {
            format!("GOG v1.03 ({applied} patch(es) applied)")
        }
        ExeBuildStatus::Recognised => "GOG v1.03 (recognised)".to_string(),
        ExeBuildStatus::Unrecognised => {
            let prefix: String = report.sha256.chars().take(16).collect();
            format!("unrecognised build (sha256 {prefix}...)")
        }
    }
}

fn format_override_hud_status(status: &OverrideHudStatus) -> Option<String> {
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

fn format_ini_status(ini: &IniSnapshot) -> Option<String> {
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

fn run_apply(
    game_path: &str,
    patches: Vec<PatchId>,
    screen: Option<ScreenSettings>,
    prefs: &UserPrefs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let install = match open_install(game_path, prefs) {
        Ok(i) => i,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let req = match screen {
        Some(s) => ApplyRequest::with_screen(patches, s),
        None => ApplyRequest::patches(patches),
    };
    match install.apply(&req) {
        Ok(out) => {
            if out.patches_changed.is_empty()
                && out.hud == HudOutcome::Unchanged
                && !matches!(out.screen, ScreenOutcome::Saved(_))
            {
                let _ = writeln!(stdout, "Nothing to do; selected patches are already applied.");
            } else {
                for id in &out.patches_changed {
                    let _ = writeln!(stdout, "Applied {}", id.meta().slug);
                }
                match out.hud {
                    HudOutcome::Installed { width, height } => {
                        let _ = writeln!(stdout, "Generated {width}x{height} Override HUD files.");
                    }
                    HudOutcome::RemovedForBuiltin { width, height, removed_any: true } => {
                        let _ = writeln!(
                            stdout,
                            "Removed generated Override HUD files ({width}x{height} uses the Built-in HUD)."
                        );
                    }
                    HudOutcome::RemovedForBuiltin { width, height, removed_any: false } => {
                        let _ = writeln!(
                            stdout,
                            "{width}x{height} uses the Built-in HUD; no Override HUD files needed."
                        );
                    }
                    HudOutcome::SkippedNoResolution => {
                        let _ = writeln!(
                            stdout,
                            "Note: hud-routing enabled without --size; no Override HUD or swkotor.ini screen size was written."
                        );
                    }
                    HudOutcome::Unchanged => {}
                }
            }
            if let Some(msg) = out.screen.status_message() {
                let _ = writeln!(stdout, "{msg}");
            }
            if let Some(w) = out.history_warning {
                let _ = writeln!(stderr, "warning: couldn't record Patch History: {w}");
            }
            0
        }
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            1
        }
    }
}

fn run_restore(
    game_path: &str,
    patches: Option<&[PatchId]>,
    prefs: &UserPrefs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let install = match open_install(game_path, prefs) {
        Ok(i) => i,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let res = match patches {
        Some(ids) => install.restore(ids),
        None => install.undo_all(),
    };
    match res {
        Ok(out) => {
            if out.patches_restored.is_empty() && !out.hud_removed {
                let _ = writeln!(stdout, "Nothing to do; selected patches are already at stock.");
            } else {
                for id in &out.patches_restored {
                    let _ = writeln!(stdout, "Restored {}", id.meta().slug);
                }
                if out.hud_removed {
                    let _ = writeln!(stdout, "Removed generated Override HUD files.");
                }
            }
            if let Some(w) = out.history_warning {
                let _ = writeln!(stderr, "warning: couldn't record Patch History: {w}");
            }
            0
        }
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            1
        }
    }
}

fn is_help_token(tok: &str) -> bool {
    tok == "-h" || tok == "--help"
}

fn is_gui_flag_token(tok: &str) -> bool {
    let name = tok.split_once('=').map_or(tok, |(k, _)| k);
    matches!(name, "--game" | "--exe" | "--tab" | "--screenshot")
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Command::Gui(GuiOptions::default()));
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" => {
            if rest.is_empty() {
                Ok(Command::Help)
            } else {
                Err(format!("unexpected argument \"{}\" after {first}", rest[0]))
            }
        }
        "help" => match rest {
            [] => Ok(Command::Help),
            [topic] if matches!(topic.as_str(), "status" | "apply" | "restore" | "--nvidia-status") => {
                Ok(Command::Help)
            }
            [topic] => Err(format!("unknown help topic \"{topic}\"")),
            [topic, extra, ..] => Err(format!("unexpected argument \"{extra}\" after \"help {topic}\"")),
        },
        "--nvidia-status" => {
            if rest.iter().any(|t| is_help_token(t)) {
                return Ok(Command::Help);
            }
            if let Some(extra) = rest.first() {
                return Err(format!("--nvidia-status does not take arguments (unexpected \"{extra}\")"));
            }
            Ok(Command::NvidiaStatus)
        }
        "status" => {
            if rest.iter().any(|t| is_help_token(t)) {
                return Ok(Command::Help);
            }
            parse_status(rest)
        }
        "apply" => {
            if rest.iter().any(|t| is_help_token(t)) {
                return Ok(Command::Help);
            }
            parse_apply(rest)
        }
        "restore" => {
            if rest.iter().any(|t| is_help_token(t)) {
                return Ok(Command::Help);
            }
            parse_restore(rest)
        }
        tok if is_gui_flag_token(tok) => {
            if rest.iter().any(|t| is_help_token(t)) {
                return Ok(Command::Help);
            }
            parse_gui(args)
        }
        other if other.starts_with('-') => Err(format!("unknown option \"{other}\"")),
        other => Err(format!("unknown command \"{other}\"")),
    }
}

fn split_option(tok: &str) -> Result<(&str, Option<&str>), String> {
    if let Some(rest) = tok.strip_prefix("--") {
        if rest.is_empty() {
            return Err("unexpected \"--\"".into());
        }
        if let Some((name, val)) = tok.split_once('=') {
            Ok((name, Some(val)))
        } else {
            Ok((tok, None))
        }
    } else if tok.starts_with('-') {
        Err(format!("unknown option \"{tok}\""))
    } else {
        Err(format!("unexpected positional argument \"{tok}\""))
    }
}

fn take_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    args: &'a [String],
    idx: &mut usize,
) -> Result<&'a str, String> {
    if let Some(val) = inline {
        if val.trim().is_empty() {
            return Err(format!("missing value for {flag}"));
        }
        return Ok(val);
    }
    let Some(next) = args.get(*idx + 1).map(String::as_str) else {
        return Err(format!("missing value for {flag}"));
    };
    if next.trim().is_empty() {
        return Err(format!("missing value for {flag}"));
    }
    if next.starts_with('-') {
        return Err(format!(
            "missing value for {flag} (found option \"{next}\"; use {flag}={next} if the value starts with '-')"
        ));
    }
    *idx += 1;
    Ok(next)
}

fn set_game_path(
    slot: &mut Option<(&'static str, String)>,
    flag: &'static str,
    val: &str,
) -> Result<(), String> {
    if let Some((prev, _)) = *slot {
        if prev == flag {
            return Err(format!("duplicate option {flag}"));
        }
        return Err(format!("cannot specify both {prev} and {flag}"));
    }
    *slot = Some((flag, val.to_string()));
    Ok(())
}

fn parse_status(args: &[String]) -> Result<Command, String> {
    let mut game: Option<(&'static str, String)> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_option(&args[i])?;
        match flag {
            "--exe" => {
                let val = take_value("--exe", inline, args, &mut i)?;
                set_game_path(&mut game, "--exe", val)?;
            }
            "--game" => {
                let val = take_value("--game", inline, args, &mut i)?;
                set_game_path(&mut game, "--game", val)?;
            }
            other => return Err(format!("unknown option \"{other}\" for status")),
        }
        i += 1;
    }
    Ok(Command::Status { game_path: game.map_or_else(|| ".".to_string(), |(_, p)| p) })
}

fn parse_apply(args: &[String]) -> Result<Command, String> {
    let mut game: Option<(&'static str, String)> = None;
    let mut only: Option<Vec<PatchId>> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut refresh: Option<u32> = None;
    let mut windowed = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_option(&args[i])?;
        match flag {
            "--exe" => {
                let val = take_value("--exe", inline, args, &mut i)?;
                set_game_path(&mut game, "--exe", val)?;
            }
            "--game" => {
                let val = take_value("--game", inline, args, &mut i)?;
                set_game_path(&mut game, "--game", val)?;
            }
            "--only" => {
                if only.is_some() {
                    return Err("duplicate option --only".into());
                }
                let val = take_value("--only", inline, args, &mut i)?;
                only = Some(patch::resolve_selector(val)?);
            }
            "--size" => {
                if size.is_some() {
                    return Err("duplicate option --size".into());
                }
                let val = take_value("--size", inline, args, &mut i)?;
                size = Some(parse_size(val)?);
            }
            "--refresh" => {
                if refresh.is_some() {
                    return Err("duplicate option --refresh".into());
                }
                let val = take_value("--refresh", inline, args, &mut i)?;
                refresh = Some(parse_refresh(val)?);
            }
            "--windowed" => {
                if inline.is_some() {
                    return Err("--windowed does not take a value".into());
                }
                if windowed {
                    return Err("duplicate option --windowed".into());
                }
                windowed = true;
            }
            other => return Err(format!("unknown option \"{other}\" for apply")),
        }
        i += 1;
    }

    let screen = match size {
        Some((width, height)) => Some(ScreenSettings {
            width,
            height,
            refresh: refresh.unwrap_or(display::SAFE_HZ),
            fullscreen: !windowed,
        }),
        None => {
            if refresh.is_some() || windowed {
                return Err("--refresh and --windowed require --size <WxH>".into());
            }
            None
        }
    };

    let patches = only.unwrap_or_else(|| {
        let mut v = PatchId::WIDESCREEN.to_vec();
        v.extend_from_slice(PatchId::PAZAAK);
        v
    });

    Ok(Command::Apply {
        game_path: game.map_or_else(|| ".".to_string(), |(_, p)| p),
        patches,
        screen,
    })
}

fn parse_restore(args: &[String]) -> Result<Command, String> {
    let mut game: Option<(&'static str, String)> = None;
    let mut only: Option<Vec<PatchId>> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_option(&args[i])?;
        match flag {
            "--exe" => {
                let val = take_value("--exe", inline, args, &mut i)?;
                set_game_path(&mut game, "--exe", val)?;
            }
            "--game" => {
                let val = take_value("--game", inline, args, &mut i)?;
                set_game_path(&mut game, "--game", val)?;
            }
            "--only" => {
                if only.is_some() {
                    return Err("duplicate option --only".into());
                }
                let val = take_value("--only", inline, args, &mut i)?;
                only = Some(patch::resolve_selector(val)?);
            }
            other => return Err(format!("unknown option \"{other}\" for restore")),
        }
        i += 1;
    }

    Ok(Command::Restore {
        game_path: game.map_or_else(|| ".".to_string(), |(_, p)| p),
        patches: only,
    })
}

fn parse_gui(args: &[String]) -> Result<Command, String> {
    let mut game: Option<(&'static str, String)> = None;
    let mut tab: Option<Tab> = None;
    let mut screenshot: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_option(&args[i])?;
        match flag {
            "--game" => {
                let val = take_value("--game", inline, args, &mut i)?;
                set_game_path(&mut game, "--game", val)?;
            }
            "--exe" => {
                let val = take_value("--exe", inline, args, &mut i)?;
                set_game_path(&mut game, "--exe", val)?;
            }
            "--tab" => {
                if tab.is_some() {
                    return Err("duplicate option --tab".into());
                }
                let val = take_value("--tab", inline, args, &mut i)?;
                let parsed = Tab::from_str(val.trim()).ok_or_else(|| {
                    format!(
                        "invalid --tab \"{val}\"; valid values: widescreen, pazaak, stability, diagnostics"
                    )
                })?;
                tab = Some(parsed);
            }
            "--screenshot" => {
                if screenshot.is_some() {
                    return Err("duplicate option --screenshot".into());
                }
                let val = take_value("--screenshot", inline, args, &mut i)?;
                screenshot = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown option \"{other}\"")),
        }
        i += 1;
    }

    Ok(Command::Gui(GuiOptions {
        initial_game: game.map(|(_, p)| p),
        initial_tab: tab,
        screenshot,
    }))
}

fn parse_size(raw: &str) -> Result<(u32, u32), String> {
    let sep = if raw.contains('×') {
        '×'
    } else if raw.contains('X') {
        'X'
    } else {
        'x'
    };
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

fn parse_refresh(raw: &str) -> Result<u32, String> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("invalid --refresh \"{raw}\"; expected a positive Hz value"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud;
    use crate::install::{ApplyRequest, GameInstall};
    use crate::nvidia::MockDrsAdapter;
    use crate::patch::{self, PatchId};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-cli-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_game_dir(root: &std::path::Path) -> PathBuf {
        fs::create_dir_all(root).unwrap();
        patch::tests::fake_stock_exe(root);
        hud::tests::write_synthetic_gui_archives(root);
        root.to_path_buf()
    }

    fn run_cli<B: DrsBackend>(
        args: &[&str],
        prefs: &UserPrefs,
        drs: &B,
    ) -> (Outcome, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let outcome = dispatch(&owned, prefs, drs, &mut out, &mut err);
        (
            outcome,
            String::from_utf8(out).expect("stdout must be UTF-8"),
            String::from_utf8(err).expect("stderr must be UTF-8"),
        )
    }

    #[test]
    fn gui_launch_options_parse_both_flag_forms_tab_aliases_and_dash_prefixed_equals_paths() {
        let prefs = UserPrefs::ephemeral();
        let drs = MockDrsAdapter::without_profile();

        // Empty args launch default GUI cleanly
        let (outcome, out, err) = run_cli(&[], &prefs, &drs);
        assert_eq!(outcome, Outcome::LaunchGui(GuiOptions::default()));
        assert!(out.is_empty());
        assert!(err.is_empty());

        // Separate-token form with --game, --tab alias, and --screenshot
        let (outcome, out, err) = run_cli(
            &["--game", r"C:\KotOR", "--tab", "nvidia", "--screenshot", "shot.png"],
            &prefs,
            &drs,
        );
        assert_eq!(
            outcome,
            Outcome::LaunchGui(GuiOptions {
                initial_game: Some(r"C:\KotOR".to_string()),
                initial_tab: Some(Tab::Stability),
                screenshot: Some(PathBuf::from("shot.png")),
            })
        );
        assert!(out.is_empty());
        assert!(err.is_empty());

        // --flag=value form including --exe alias, dash-prefixed path via =, and tab alias
        let (outcome, out, err) = run_cli(
            &["--exe=-weird-install", "--tab=HUD", "--screenshot=-shot.png"],
            &prefs,
            &drs,
        );
        assert_eq!(
            outcome,
            Outcome::LaunchGui(GuiOptions {
                initial_game: Some("-weird-install".to_string()),
                initial_tab: Some(Tab::Widescreen),
                screenshot: Some(PathBuf::from("-shot.png")),
            })
        );
        assert!(out.is_empty());
        assert!(err.is_empty());

        // Remaining tab aliases
        for (raw, expected) in [
            ("widescreen", Tab::Widescreen),
            ("pazaak", Tab::Pazaak),
            ("stability", Tab::Stability),
            ("driver", Tab::Stability),
            ("diagnostics", Tab::Diagnostics),
            ("patches", Tab::Diagnostics),
            ("crash", Tab::Diagnostics),
        ] {
            let (outcome, _, err) = run_cli(&["--tab", raw], &prefs, &drs);
            assert_eq!(
                outcome,
                Outcome::LaunchGui(GuiOptions {
                    initial_game: None,
                    initial_tab: Some(expected),
                    screenshot: None,
                }),
                "tab={raw}, stderr={err}"
            );
        }
    }

    #[test]
    fn help_invocations_print_canonical_usage_and_exit_zero_while_invalid_help_exits_two() {
        let prefs = UserPrefs::ephemeral();
        let drs = MockDrsAdapter::without_profile();

        let valid_help_cases: &[&[&str]] = &[
            &["-h"],
            &["--help"],
            &["help"],
            &["help", "status"],
            &["help", "apply"],
            &["help", "restore"],
            &["help", "--nvidia-status"],
            &["status", "-h"],
            &["status", "--help"],
            &["status", "--exe", "--help"],
            &["apply", "-h"],
            &["apply", "--help"],
            &["apply", "--only", "--help"],
            &["restore", "--help"],
            &["restore", "--only", "--help"],
            &["--nvidia-status", "--help"],
            &["--nvidia-status", "-h"],
            &["--game", "nonexistent", "--help"],
            &["--game", "--help"],
            &["--tab", "pazaak", "-h"],
        ];

        let mut canonical_help: Option<String> = None;
        for case in valid_help_cases {
            let (outcome, out, err) = run_cli(case, &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "case={case:?}, stderr={err}");
            assert!(err.is_empty(), "case={case:?} wrote stderr: {err}");
            assert!(out.contains("GUI USAGE:"), "case={case:?} missing GUI USAGE:\n{out}");
            assert!(out.contains("CLI USAGE:"), "case={case:?} missing CLI USAGE:\n{out}");
            assert!(out.contains("--game"), "case={case:?} must document --game:\n{out}");
            assert!(out.contains("--exe"), "case={case:?} must document --exe:\n{out}");
            assert!(out.contains("experiments"), "case={case:?} must list experiments:\n{out}");
            if let Some(expected) = &canonical_help {
                assert_eq!(&out, expected, "case={case:?} diverged from canonical usage block");
            } else {
                canonical_help = Some(out);
            }
        }

        // Invalid help invocations fail closed with exit 2 and --help hint
        for bad in [
            &["help", "bogus"][..],
            &["help", "status", "extra"][..],
            &["--help", "extra"][..],
            &["-h", "status"][..],
            &["sttaus", "--help"][..],
            &["--bogus", "--help"][..],
        ] {
            let (outcome, out, err) = run_cli(bad, &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(2), "bad={bad:?}, stdout={out}, stderr={err}");
            assert!(out.is_empty(), "bad={bad:?} wrote stdout: {out}");
            assert!(err.contains("--help"), "bad={bad:?} missing --help hint: {err}");
        }
    }

    #[test]
    fn strict_parse_errors_exit_two_with_help_hint_and_never_mutate_disk() {
        let dir = temp_dir("strict-parse-no-mutation");
        let game = make_game_dir(&dir.join("game"));
        let game_str = game.to_string_lossy().into_owned();
        let prefs = UserPrefs::in_dir(dir.join("prefs"));
        let drs = MockDrsAdapter::without_profile();

        // Pre-patch the installation so we can prove `restore --only` without a value
        // never silently falls through to Full Undo.
        let install = GameInstall::open(&game).unwrap();
        install.apply(&ApplyRequest::patches(PatchId::PAZAAK)).unwrap();
        let exe_before = fs::read(install.exe_path()).unwrap();

        let bad_cases: Vec<(&str, Vec<&str>)> = vec![
            // Missing values at end of args (including critical restore --only guard)
            ("restore --only missing value", vec!["restore", "--exe", &game_str, "--only"]),
            ("apply --only missing value", vec!["apply", "--exe", &game_str, "--only"]),
            ("status --exe missing value", vec!["status", "--exe"]),
            ("apply --size missing value", vec!["apply", "--exe", &game_str, "--size"]),
            ("apply --refresh missing value", vec!["apply", "--exe", &game_str, "--refresh"]),
            ("gui --game missing value", vec!["--game"]),
            ("gui --exe missing value", vec!["--exe"]),
            ("gui --tab missing value", vec!["--tab"]),
            ("gui --screenshot missing value", vec!["--screenshot"]),
            // Flag-like next token when consuming --flag value
            ("restore --only --exe", vec!["restore", "--only", "--exe", &game_str]),
            ("status --exe --foo", vec!["status", "--exe", "--foo"]),
            ("status --exe -weird", vec!["status", "--exe", "-weird"]),
            ("gui --game --tab pazaak", vec!["--game", "--tab", "pazaak"]),
            // Empty or whitespace-only values
            ("empty --only=", vec!["apply", "--exe", &game_str, "--only="]),
            ("empty --exe=", vec!["status", "--exe="]),
            ("whitespace --exe", vec!["status", "--exe", "   "]),
            ("whitespace --size=", vec!["apply", "--exe", &game_str, "--size= "]),
            ("empty --tab=", vec!["--tab="]),
            ("whitespace --screenshot=", vec!["--screenshot=   "]),
            // Duplicate flags and --exe/--game alias collisions
            ("dup --exe", vec!["status", "--exe", &game_str, "--exe", &game_str]),
            ("alias collision --exe/--game", vec!["status", "--exe", &game_str, "--game", &game_str]),
            ("gui alias collision", vec!["--game", &game_str, "--exe", &game_str]),
            ("dup --only", vec!["apply", "--exe", &game_str, "--only", "widescreen", "--only", "pazaak"]),
            ("dup --size", vec!["apply", "--exe", &game_str, "--size", "1920x1080", "--size", "2560x1440"]),
            ("dup --refresh", vec!["apply", "--exe", &game_str, "--size", "1920x1080", "--refresh", "60", "--refresh", "120"]),
            ("dup --windowed", vec!["apply", "--exe", &game_str, "--size", "1920x1080", "--windowed", "--windowed"]),
            ("dup --tab", vec!["--tab", "widescreen", "--tab", "pazaak"]),
            ("dup --screenshot", vec!["--screenshot", "a.png", "--screenshot", "b.png"]),
            // Boolean flag given inline value
            ("--windowed=true", vec!["apply", "--exe", &game_str, "--size", "1920x1080", "--windowed=true"]),
            // Unknown subcommands, unknown flags, unexpected positionals
            ("typo subcommand", vec!["sttaus"]),
            ("unknown top flag", vec!["--bogus"]),
            ("unknown status flag", vec!["status", "--exe", &game_str, "--bogus"]),
            ("status positional", vec!["status", &game_str]),
            ("apply unknown flag", vec!["apply", "--exe", &game_str, "--tab", "widescreen"]),
            ("restore unknown flag", vec!["restore", "--exe", &game_str, "--windowed"]),
            ("nvidia-status extra arg", vec!["--nvidia-status", "--exe", &game_str]),
            ("gui unknown flag", vec!["--game", &game_str, "--bogus"]),
            ("gui positional", vec!["--game", &game_str, "extra"]),
            // Semantic validation during parsing (even with nonexistent path -> must still be Exit 2!)
            ("invalid --only before disk open", vec!["apply", "--exe", r"Z:\does\not\exist", "--only", "not-a-patch"]),
            ("empty comma --only", vec!["restore", "--exe", r"Z:\does\not\exist", "--only", " , "]),
            ("invalid --size format", vec!["apply", "--exe", r"Z:\does\not\exist", "--size", "wide"]),
            ("zero width --size", vec!["apply", "--exe", r"Z:\does\not\exist", "--size", "0x1080"]),
            ("zero height --size", vec!["apply", "--exe", r"Z:\does\not\exist", "--size", "1920x0"]),
            ("invalid --refresh", vec!["apply", "--exe", r"Z:\does\not\exist", "--size", "1920x1080", "--refresh", "0"]),
            ("non-numeric --refresh", vec!["apply", "--exe", r"Z:\does\not\exist", "--size", "1920x1080", "--refresh", "fast"]),
            ("--windowed without --size", vec!["apply", "--exe", r"Z:\does\not\exist", "--windowed"]),
            ("--refresh without --size", vec!["apply", "--exe", r"Z:\does\not\exist", "--refresh", "60"]),
            ("invalid --tab", vec!["--tab", "nonexistent"]),
        ];

        for (label, argv) in bad_cases {
            let (outcome, out, err) = run_cli(&argv, &prefs, &drs);
            assert_eq!(
                outcome,
                Outcome::Exit(2),
                "{label}: expected Exit(2), got {outcome:?}\nstdout: {out}\nstderr: {err}"
            );
            assert!(out.is_empty(), "{label}: unexpected stdout: {out}");
            assert!(
                err.contains("error:") && err.contains("--help"),
                "{label}: expected error + --help hint on stderr, got: {err}"
            );
        }

        // Invalid --only error explicitly surfaces `experiments` alias from patch::resolve_selector
        let (outcome, _, err) = run_cli(
            &["apply", "--exe", r"Z:\does\not\exist", "--only", "bogus"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(2));
        assert!(
            err.contains("experiments"),
            "invalid --only error must list experiments group: {err}"
        );

        // Zero disk mutations occurred: patched swkotor.exe is byte-identical and no Patch History exists
        assert_eq!(fs::read(install.exe_path()).unwrap(), exe_before);
        assert!(!dir.join("prefs").join("history.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_build_classification_stock_backup_and_missing_install_errors() {
        let dir = temp_dir("status-builds");
        let prefs = UserPrefs::ephemeral();
        let drs = MockDrsAdapter::without_profile();

        // 1. Missing Game Installation -> exit 1 with stderr error
        let missing = dir.join("does-not-exist");
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &missing.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(1));
        assert!(out.is_empty());
        assert!(err.contains("error:"), "expected runtime error on stderr: {err}");

        // 1b. Non-PE swkotor.exe -> exit 1 with stderr error
        let non_pe_dir = dir.join("non-pe");
        fs::create_dir_all(&non_pe_dir).unwrap();
        fs::write(non_pe_dir.join("swkotor.exe"), b"not-a-pe32-executable").unwrap();
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &non_pe_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(1));
        assert!(out.is_empty());
        assert!(err.contains("error:"), "expected PE parse error on stderr: {err}");

        // 2. Recognised stock synthetic PE (via --game alias) + Stock Backup: none + all 8 patches listed
        let recog_dir = make_game_dir(&dir.join("recognised"));
        let (outcome, out, err) =
            run_cli(&["status", "--game", &recog_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(err.is_empty());
        assert!(out.contains("GOG v1.03 (recognised)"), "stdout:\n{out}");
        assert!(out.contains("PE checksum: valid   Stock Backup: none"), "stdout:\n{out}");
        assert!(!out.contains("Override HUD:"), "unexpected Override HUD line:\n{out}");
        assert!(!out.contains("swkotor.ini:"), "unexpected swkotor.ini line:\n{out}");
        for &id in PatchId::ALL {
            assert!(out.contains(id.meta().slug), "missing patch slug {}:\n{out}", id.meta().slug);
        }

        // 2b. Stability-only conflict still classifies as Recognised (matches desktop header badge)
        let stab_dir = make_game_dir(&dir.join("stability-conflict"));
        patch::tests::corrupt_patch_site(&stab_dir.join("swkotor.exe"), PatchId::LargeAddressAware);
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &stab_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (recognised)"), "stdout:\n{out}");

        // 3. Patched (3 Widescreen patches) + Stock Backup filename surfaced
        let patched_dir = make_game_dir(&dir.join("patched"));
        GameInstall::open(&patched_dir)
            .unwrap()
            .apply(&ApplyRequest::patches(PatchId::WIDESCREEN))
            .unwrap();
        let (outcome, out, err) =
            run_cli(&["status", &format!("--exe={}", patched_dir.display())], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (3 patch(es) applied)"), "stdout:\n{out}");
        assert!(
            out.contains("PE checksum: valid   Stock Backup: swkotor.exe.suite-backup"),
            "stdout:\n{out}"
        );

        // 4a. LegacyPatched (single legacy patch alone)
        let legacy_dir = dir.join("legacy-only");
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_exe = patch::tests::write_legacy_pazaak_reseed_exe(&legacy_dir);
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &legacy_exe.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (1 legacy patch)"), "stdout:\n{out}");

        // 4b. LegacyPatched combined with Applied + Partial counts
        GameInstall::open(&legacy_dir)
            .unwrap()
            .apply(&ApplyRequest::patches([PatchId::ResolutionGate, PatchId::LargeAddressAware]))
            .unwrap();
        patch::tests::make_partial_patch_site(&legacy_exe, PatchId::PazaakAlternateFirstTurn);
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &legacy_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("GOG v1.03 (1 legacy patch, 2 applied, 1 partial)"),
            "stdout:\n{out}"
        );

        // 5a. PartiallyPatched alone
        let partial_dir = make_game_dir(&dir.join("partial"));
        let partial_exe = partial_dir.join("swkotor.exe");
        patch::tests::make_partial_patch_site(&partial_exe, PatchId::PazaakAlternateFirstTurn);
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &partial_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (1 partial patch)"), "stdout:\n{out}");

        // 5b. PartiallyPatched combined with Applied count (and plural partial patches)
        GameInstall::open(&partial_dir)
            .unwrap()
            .apply(&ApplyRequest::patches([PatchId::ResolutionGate]))
            .unwrap();
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &partial_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (1 partial patch, 1 applied)"), "stdout:\n{out}");

        patch::tests::make_partial_patch_site(&partial_exe, PatchId::HudRouting);
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &partial_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("GOG v1.03 (2 partial patches, 1 applied)"), "stdout:\n{out}");

        // 6. Unrecognised (corrupted Widescreen site) with 16-char sha256 prefix & PE checksum mismatch
        let unrec_dir = make_game_dir(&dir.join("unrecognised"));
        let unrec_exe = unrec_dir.join("swkotor.exe");
        patch::tests::corrupt_patch_site(&unrec_exe, PatchId::ResolutionGate);
        let expected_sha_prefix = patch::inspect(&unrec_exe).unwrap().sha256[..16].to_string();
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &unrec_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains(&format!("unrecognised build (sha256 {expected_sha_prefix}...)")),
            "stdout:\n{out}"
        );
        assert!(out.contains("PE checksum: mismatch"), "stdout:\n{out}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_ini_snapshot_and_override_hud_states_end_to_end() {
        let dir = temp_dir("status-ini-hud");
        let prefs = UserPrefs::ephemeral();
        let drs = MockDrsAdapter::without_profile();

        // 1. Readable swkotor.ini without Stock Backup + Installed Override HUD
        let game = make_game_dir(&dir.join("install"));
        let game_str = game.to_string_lossy().into_owned();
        fs::write(
            game.join("swkotor.ini"),
            "[Graphics Options]\r\nWidth=1920\r\nHeight=1080\r\nRefreshRate=60\r\nFullScreen=1\r\n",
        )
        .unwrap();
        GameInstall::open(&game)
            .unwrap()
            .apply(&ApplyRequest::with_hud_size(PatchId::WIDESCREEN, 2560, 1440))
            .unwrap();

        let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("Override HUD: installed for 2560x1440"), "stdout:\n{out}");
        assert!(
            out.contains("swkotor.ini: 1920x1080 at 60 Hz (full screen)\n")
                || out.contains("swkotor.ini: 1920x1080 at 60 Hz (full screen)\r\n"),
            "expected readable swkotor.ini without Stock Backup:\n{out}"
        );

        // 2. Readable swkotor.ini WITH Stock Backup + Incomplete Override HUD (delete tooltip6X4.gui)
        fs::write(game.join("swkotor.ini.suite-backup"), "backup").unwrap();
        fs::remove_file(game.join("Override").join("tooltip6X4.gui")).unwrap();
        let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("Override HUD: incomplete for 2560x1440 (missing or outdated: tooltip6X4.gui)"),
            "stdout:\n{out}"
        );
        assert!(
            out.contains(
                "swkotor.ini: 1920x1080 at 60 Hz (full screen)   Stock Backup: swkotor.ini.suite-backup"
            ),
            "stdout:\n{out}"
        );

        // 3. Absent swkotor.ini, backup-only
        fs::remove_file(game.join("swkotor.ini")).unwrap();
        let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("  Stock Backup: swkotor.ini.suite-backup"), "stdout:\n{out}");
        assert!(!out.contains("swkotor.ini:"), "stdout:\n{out}");

        // 4. Directory-obstructed unreadable swkotor.ini WITH Stock Backup
        fs::create_dir(game.join("swkotor.ini")).unwrap();
        let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("swkotor.ini: unreadable (")
                && out.contains("Stock Backup: swkotor.ini.suite-backup"),
            "stdout:\n{out}"
        );

        // 5. Directory-obstructed unreadable swkotor.ini WITHOUT Stock Backup
        fs::remove_file(game.join("swkotor.ini.suite-backup")).unwrap();
        let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("swkotor.ini: unreadable ("), "stdout:\n{out}");
        assert!(!out.contains("swkotor.ini.suite-backup"), "stdout:\n{out}");

        // 6. Foreign mod conflict in Override/
        let conflict_dir = make_game_dir(&dir.join("foreign-hud"));
        fs::create_dir_all(conflict_dir.join("Override")).unwrap();
        fs::write(conflict_dir.join("Override").join("mipc28x6.gui"), b"foreign-mod").unwrap();
        let (outcome, out, err) =
            run_cli(&["status", "--exe", &conflict_dir.to_string_lossy()], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("Override HUD: foreign mod conflict (mipc28x6.gui)"),
            "stdout:\n{out}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_and_restore_cover_defaults_only_screen_builtin_hud_full_undo_and_noop() {
        let dir = temp_dir("apply-restore-flows");
        let game = make_game_dir(&dir.join("game"));
        let game_str = game.to_string_lossy().into_owned();
        let stock_exe = fs::read(game.join("swkotor.exe")).unwrap();
        let prefs_dir = dir.join("prefs");
        let prefs = UserPrefs::in_dir(&prefs_dir);
        let drs = MockDrsAdapter::without_profile();

        // 1. Default `apply` applies Widescreen + Pazaak (5 patches), prints Override HUD notice
        //    because hud-routing was enabled without --size, and records Patch History.
        let (outcome, out, err) = run_cli(&["apply", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(err.is_empty(), "stderr={err}");
        for &id in PatchId::WIDESCREEN.iter().chain(PatchId::PAZAAK.iter()) {
            assert!(out.contains(&format!("Applied {}", id.meta().slug)), "stdout:\n{out}");
        }
        for &id in PatchId::STABILITY {
            assert!(!out.contains(&format!("Applied {}", id.meta().slug)), "stdout:\n{out}");
        }
        assert!(
            out.contains(
                "Note: hud-routing enabled without --size; no Override HUD or swkotor.ini screen size was written."
            ),
            "stdout:\n{out}"
        );
        let st = GameInstall::open(&game).unwrap().inspect().unwrap();
        assert_eq!(st.exe.applied_count(PatchId::WIDESCREEN), PatchId::WIDESCREEN.len());
        assert_eq!(st.exe.applied_count(PatchId::PAZAAK), PatchId::PAZAAK.len());
        assert_eq!(st.exe.applied_count(PatchId::STABILITY), 0);

        // 2. Apply `--only experiments` enables release-held-keys + movies-keep-screen
        let (outcome, out, err) = run_cli(
            &["apply", "--game", &game_str, "--only", "experiments"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("Applied release-held-keys"), "stdout:\n{out}");
        assert!(out.contains("Applied movies-keep-screen"), "stdout:\n{out}");

        // 3. Re-applying `--only experiments` is an idempotent no-op
        let (outcome, out, err) = run_cli(
            &["apply", "--exe", &game_str, "--only=experiments"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("Nothing to do; selected patches are already applied."),
            "stdout:\n{out}"
        );

        // 4. Apply with `--size` (unicode ×), `--refresh`, `--windowed` generates Override HUD + writes swkotor.ini
        let (outcome, out, err) = run_cli(
            &[
                "apply",
                "--exe",
                &game_str,
                "--only",
                "widescreen",
                "--size",
                "2560×1440",
                "--refresh",
                "120",
                "--windowed",
            ],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("Generated 2560x1440 Override HUD files."), "stdout:\n{out}");
        assert!(
            out.contains("Saved 2560x1440 at 120 Hz (windowed) to swkotor.ini."),
            "stdout:\n{out}"
        );
        let st = GameInstall::open(&game).unwrap().inspect().unwrap();
        assert_eq!(st.hud_status, OverrideHudStatus::Installed { width: 2560, height: 1440 });
        assert_eq!(
            st.ini.screen(),
            Some(ScreenSettings { width: 2560, height: 1440, refresh: 120, fullscreen: false })
        );

        // 5. Built-in HUD size (1024X768, default SAFE_HZ=60 full screen) removes existing Override HUD
        let (outcome, out, err) = run_cli(
            &["apply", "--exe", &game_str, "--only", "widescreen", "--size=1024X768"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("Removed generated Override HUD files (1024x768 uses the Built-in HUD)."),
            "stdout:\n{out}"
        );
        assert!(
            out.contains("Saved 1024x768 at 60 Hz (full screen) to swkotor.ini."),
            "stdout:\n{out}"
        );

        // 6. Re-applying built-in size when no Override HUD exists prints clean Built-in HUD notice + AlreadySet
        let (outcome, out, err) = run_cli(
            &["apply", "--exe", &game_str, "--only", "widescreen", "--size", "1024x768"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("1024x768 uses the Built-in HUD; no Override HUD files needed."),
            "stdout:\n{out}"
        );
        assert!(
            out.contains("swkotor.ini already matches 1024x768 at 60 Hz (full screen)."),
            "stdout:\n{out}"
        );

        // Reinstall custom Override HUD so we can test selective restore & Full Undo
        let (outcome, _, err) = run_cli(
            &["apply", "--exe", &game_str, "--only", "widescreen", "--size", "2560x1440"],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        let ini_before_restore = fs::read(game.join("swkotor.ini")).unwrap();

        // 7. Selective restore (`--only pazaak`) restores only Pazaak patches, preserves Widescreen + Override HUD + swkotor.ini
        let (outcome, out, err) =
            run_cli(&["restore", "--exe", &game_str, "--only", "pazaak"], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("Restored alternate-first-turn"), "stdout:\n{out}");
        assert!(out.contains("Restored reseed-shuffle"), "stdout:\n{out}");
        assert!(!out.contains("Removed generated Override HUD files."), "stdout:\n{out}");
        let st = GameInstall::open(&game).unwrap().inspect().unwrap();
        assert_eq!(st.exe.applied_count(PatchId::PAZAAK), 0);
        assert_eq!(st.exe.applied_count(PatchId::WIDESCREEN), PatchId::WIDESCREEN.len());
        assert_eq!(st.hud_status, OverrideHudStatus::Installed { width: 2560, height: 1440 });
        assert_eq!(fs::read(game.join("swkotor.ini")).unwrap(), ini_before_restore);

        // 8. Full Undo (`restore` without `--only`) restores remaining patches + removes Override HUD,
        //    returning byte-identical stock swkotor.exe while preserving swkotor.ini (ADR-0001).
        let (outcome, out, err) = run_cli(&["restore", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(out.contains("Restored resolution-gate"), "stdout:\n{out}");
        assert!(out.contains("Restored release-held-keys"), "stdout:\n{out}");
        assert!(out.contains("Removed generated Override HUD files."), "stdout:\n{out}");
        assert_eq!(fs::read(game.join("swkotor.exe")).unwrap(), stock_exe);
        assert_eq!(
            fs::read(game.join("swkotor.ini")).unwrap(),
            ini_before_restore,
            "Full Undo must preserve swkotor.ini per ADR-0001"
        );

        // 9. Second Full Undo is an idempotent no-op
        let (outcome, out, err) = run_cli(&["restore", "--exe", &game_str], &prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(
            out.contains("Nothing to do; selected patches are already at stock."),
            "stdout:\n{out}"
        );

        // 10. Scoped Patch History captured operations in prefs_dir/history.txt
        let hist = fs::read_to_string(prefs_dir.join("history.txt")).unwrap();
        assert!(hist.contains("nothing on (original game)"), "history:\n{hist}");

        // 11. Ephemeral UserPrefs leaves zero files anywhere in a fresh prefs dir
        let eph_game = make_game_dir(&dir.join("eph-game"));
        let eph_str = eph_game.to_string_lossy().into_owned();
        let (outcome, _, err) = run_cli(
            &["apply", "--exe", &eph_str, "--only", "pazaak"],
            &UserPrefs::ephemeral(),
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_and_restore_fail_closed_on_conflicts_missing_install_and_warn_on_unwritable_history() {
        let dir = temp_dir("apply-restore-errors");
        let prefs = UserPrefs::ephemeral();
        let drs = MockDrsAdapter::without_profile();

        // 1. Missing Game Installation returns exit 1 for both apply and restore
        let missing = dir.join("missing").to_string_lossy().into_owned();
        for subcmd in ["apply", "restore"] {
            let (outcome, out, err) = run_cli(&[subcmd, "--exe", &missing], &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(1), "{subcmd}: stderr={err}");
            assert!(out.is_empty());
            assert!(err.contains("error:"), "{subcmd}: stderr={err}");
        }

        // 2. Patch conflict aborts apply and selective restore with exit 1 and zero disk writes
        let conflict_exe_dir = make_game_dir(&dir.join("patch-conflict"));
        let exe_path = conflict_exe_dir.join("swkotor.exe");
        patch::tests::corrupt_patch_site(&exe_path, PatchId::ResolutionGate);
        let bytes_before = fs::read(&exe_path).unwrap();
        for subcmd in ["apply", "restore"] {
            let (outcome, out, err) = run_cli(
                &[subcmd, "--exe", &conflict_exe_dir.to_string_lossy(), "--only", "widescreen"],
                &prefs,
                &drs,
            );
            assert_eq!(outcome, Outcome::Exit(1), "{subcmd}: stderr={err}");
            assert!(out.is_empty());
            assert!(err.contains("error:"), "{subcmd}: stderr={err}");
            assert_eq!(fs::read(&exe_path).unwrap(), bytes_before);
        }

        // 3. Override HUD foreign conflict aborts apply --size in pre-flight with exit 1 and zero disk writes
        let hud_conflict_dir = make_game_dir(&dir.join("hud-conflict"));
        let hud_exe_before = fs::read(hud_conflict_dir.join("swkotor.exe")).unwrap();
        fs::create_dir_all(hud_conflict_dir.join("Override")).unwrap();
        let foreign_gui = hud_conflict_dir.join("Override").join("mipc28x6.gui");
        fs::write(&foreign_gui, b"foreign-hud").unwrap();
        let (outcome, out, err) = run_cli(
            &[
                "apply",
                "--exe",
                &hud_conflict_dir.to_string_lossy(),
                "--only",
                "widescreen",
                "--size",
                "2560x1440",
            ],
            &prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(1));
        assert!(out.is_empty());
        assert!(err.contains("error:"), "stderr={err}");
        assert_eq!(fs::read(hud_conflict_dir.join("swkotor.exe")).unwrap(), hud_exe_before);
        assert_eq!(fs::read(&foreign_gui).unwrap(), b"foreign-hud");
        assert!(!hud_conflict_dir.join("swkotor.ini").exists());

        // 4. Obstructed Patch History file emits glossary-aligned stderr warning without failing exit 0
        let warn_game = make_game_dir(&dir.join("warn-game"));
        let blocked_prefs_dir = dir.join("blocked-prefs");
        fs::create_dir_all(blocked_prefs_dir.join("history.txt")).unwrap();
        let blocked_prefs = UserPrefs::in_dir(&blocked_prefs_dir);

        let (outcome, out, err) = run_cli(
            &["apply", "--exe", &warn_game.to_string_lossy(), "--only", "pazaak"],
            &blocked_prefs,
            &drs,
        );
        assert_eq!(outcome, Outcome::Exit(0), "stdout={out}\nstderr={err}");
        assert!(out.contains("Applied alternate-first-turn"), "stdout:\n{out}");
        assert!(
            err.contains("warning: couldn't record Patch History:"),
            "expected glossary-aligned Patch History warning on stderr, got: {err}"
        );

        let (outcome, out, err) =
            run_cli(&["restore", "--exe", &warn_game.to_string_lossy()], &blocked_prefs, &drs);
        assert_eq!(outcome, Outcome::Exit(0), "stdout={out}\nstderr={err}");
        assert!(out.contains("Restored alternate-first-turn"), "stdout:\n{out}");
        assert!(
            err.contains("warning: couldn't record Patch History:"),
            "expected glossary-aligned Patch History warning on stderr, got: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nvidia_status_reports_absent_safe_corrupt_undo_and_nvapi_errors_via_mock_drs() {
        use crate::nvidia::NvidiaProfile;

        let dir = temp_dir("nvidia-status");
        let prefs_dir = dir.join("prefs");
        let prefs = UserPrefs::in_dir(&prefs_dir);

        // 1. Absent profile and no Driver Undo Snapshot
        let absent_drs = MockDrsAdapter::without_profile();
        let (outcome, out, err) = run_cli(&["--nvidia-status"], &prefs, &absent_drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(err.is_empty());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            vec![
                "NVIDIA Driver Profile (swkotor.exe): absent",
                "  Threaded optimization (0x20C1221E): Not set (driver default: auto)",
                "  Vulkan/OpenGL present method (0x20D690F8): Not set (driver default: auto)",
                "Driver Undo Snapshot: none",
            ]
        );

        // 2. Present safe profile with valid Driver Undo Snapshot (staged through NvidiaProfile::apply_safe)
        let safe_drs = MockDrsAdapter::without_profile();
        NvidiaProfile::with_prefs(safe_drs.clone(), &prefs).apply_safe().unwrap();
        let (outcome, out, err) = run_cli(&["--nvidia-status"], &prefs, &safe_drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(err.is_empty());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            vec![
                "NVIDIA Driver Profile (swkotor.exe): present",
                "  Threaded optimization (0x20C1221E): Off (safe)",
                "  Vulkan/OpenGL present method (0x20D690F8): Prefer native (safe)",
                "Driver Undo Snapshot: available",
            ]
        );

        // 3. Present profile with corrupt Driver Undo Snapshot surfaces path and parse reason
        let undo_path = prefs_dir.join("nvidia-undo.txt");
        fs::write(&undo_path, "not-a-valid-undo-entry\n").unwrap();
        let custom_drs = MockDrsAdapter::with_profile(&[(0x20C1_221E, 1), (0x20D6_90F8, 0)]);
        let (outcome, out, err) = run_cli(&["--nvidia-status"], &prefs, &custom_drs);
        assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
        assert!(err.is_empty());
        assert!(out.contains("NVIDIA Driver Profile (swkotor.exe): present"), "stdout:\n{out}");
        assert!(
            out.contains(&format!("Driver Undo Snapshot: corrupt ({}: ", undo_path.display())),
            "expected corrupt undo path in stdout:\n{out}"
        );
        assert!(
            out.contains("line 1"),
            "expected corrupt undo parse reason in stdout:\n{out}"
        );

        // 4. NVAPI read error returns exit 1 with stderr message
        let failing_drs = MockDrsAdapter::without_profile().with_read_error("NVAPI unavailable");
        let (outcome, out, err) = run_cli(&["--nvidia-status"], &prefs, &failing_drs);
        assert_eq!(outcome, Outcome::Exit(1));
        assert!(out.is_empty());
        assert!(err.contains("error: NVAPI unavailable"), "stderr={err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_dispatch_records_patch_history_in_injected_prefs_without_touching_appdata() {
        const CHILD_GAME_ENV: &str = "KOTOR_CLI_PREFS_GAME";
        const CHILD_DASH_PARENT_ENV: &str = "KOTOR_CLI_DASH_PARENT";
        const CHILD_PREFS_ENV: &str = "KOTOR_CLI_PREFS_DIR";

        if let Ok(game_str) = std::env::var(CHILD_GAME_ENV) {
            let prefs_dir = PathBuf::from(std::env::var_os(CHILD_PREFS_ENV).unwrap());
            let dash_parent = PathBuf::from(std::env::var_os(CHILD_DASH_PARENT_ENV).unwrap());
            let prefs = UserPrefs::in_dir(&prefs_dir);
            let drs = MockDrsAdapter::without_profile();

            // Default `--exe` (".") in empty working directory fails cleanly with exit 1
            let (outcome, _, err) = run_cli(&["status"], &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(1), "expected missing swkotor.exe in empty cwd: {err}");

            // `status` is read-only and never creates Patch History
            let (outcome, out, err) = run_cli(&["status", "--exe", &game_str], &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
            assert!(out.contains("GOG v1.03 (recognised)"), "stdout:\n{out}");
            assert!(
                !prefs_dir.join("history.txt").exists(),
                "status is read-only and must not create Patch History"
            );

            // `apply` + `restore` through cli::dispatch record Patch History strictly inside injected prefs
            let (outcome, _, err) =
                run_cli(&["apply", "--exe", &game_str, "--only", "pazaak"], &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
            assert_eq!(
                GameInstall::open(&game_str).unwrap().inspect().unwrap().exe.applied_count(PatchId::PAZAAK),
                PatchId::PAZAAK.len()
            );

            let (outcome, _, err) = run_cli(&["restore", "--exe", &game_str], &prefs, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
            assert!(GameInstall::open(&game_str).unwrap().inspect().unwrap().exe.all_stock());

            // Ephemeral UserPrefs runs apply/restore cleanly without creating history files
            let ephemeral = UserPrefs::ephemeral();
            assert_eq!(
                run_cli(&["apply", "--exe", &game_str, "--only", "pazaak"], &ephemeral, &drs).0,
                Outcome::Exit(0)
            );
            assert_eq!(
                run_cli(&["restore", "--exe", &game_str], &ephemeral, &drs).0,
                Outcome::Exit(0)
            );

            // Explicit `--exe=-dash-game` syntax reaches a dash-prefixed relative directory on disk
            std::env::set_current_dir(&dash_parent).unwrap();
            let (outcome, out, err) = run_cli(&["status", "--exe=-dash-game"], &ephemeral, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
            assert!(out.contains("GOG v1.03 (recognised)"), "stdout:\n{out}");

            // Default `--exe` (".") opens the current directory when it is a Game Installation
            std::env::set_current_dir(&game_str).unwrap();
            let (outcome, out, err) = run_cli(&["status"], &ephemeral, &drs);
            assert_eq!(outcome, Outcome::Exit(0), "stderr={err}");
            assert!(out.contains("GOG v1.03 (recognised)"), "stdout:\n{out}");
            return;
        }

        let dir = temp_dir("appdata-isolation");
        let game = make_game_dir(&dir.join("game"));
        let dash_parent = dir.join("dash-parent");
        make_game_dir(&dash_parent.join("-dash-game"));
        let prefs_dir = dir.join("prefs");
        let appdata = dir.join("appdata");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "cli::tests::cli_dispatch_records_patch_history_in_injected_prefs_without_touching_appdata",
            ])
            .env(CHILD_GAME_ENV, &game)
            .env(CHILD_DASH_PARENT_ENV, &dash_parent)
            .env(CHILD_PREFS_ENV, &prefs_dir)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "CLI isolation child failed:\nstdout: {}\nstderr: {}",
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
        assert_eq!(
            fs::read_dir(&workdir).unwrap().count(),
            0,
            "CLI dispatch must never leave files in working directory"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
