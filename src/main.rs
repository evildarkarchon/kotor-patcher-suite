//! KotOR Patcher Suite — unified Widescreen, HUD, Pazaak, and Stability patcher for
//! *Star Wars: Knights of the Old Republic* (`swkotor.exe` GOG v1.03).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod atomic_fs;
mod cli;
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

/// Frames drawn before capturing in `--screenshot` mode.
const SCREENSHOT_FRAME: u64 = 45;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let prefs = prefs::UserPrefs::default_user();
    let opts = match cli::dispatch(
        &args,
        &prefs,
        &nvidia::NvapiAdapter,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ) {
        cli::Outcome::Exit(code) => std::process::exit(code),
        cli::Outcome::LaunchGui(opts) => opts,
    };

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("KotOR Patcher Suite")
        .with_inner_size([1240.0, 800.0])
        .with_min_inner_size([960.0, 640.0]);
    if opts.screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(eframe::egui::WindowLevel::AlwaysOnBottom);
        }
    }

    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if opts.screenshot.is_some() {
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
                opts.initial_game,
                opts.initial_tab,
                opts.screenshot.map(|p| (p, SCREENSHOT_FRAME)),
            )))
        }),
    )
}
