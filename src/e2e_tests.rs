//! End-to-end integration test on a throwaway scratch copy of KotOR (`KOTOR_SCRATCH`).
//! Exercises the real `GameInstall` seam end-to-end against a full KotOR copy:
//! Widescreen + Pazaak + Stability apply, PE checksum, Override HUD, `swkotor.ini`,
//! native-size HUD cleanup, and Full Undo back to byte-identical stock `swkotor.exe`.

use crate::display::ScreenSettings;
use crate::hud::OverrideHudStatus;
use crate::install::{ApplyRequest, GameInstall, HudOutcome, ScreenOutcome};
use crate::patch::PatchId;
use std::path::Path;

#[test]
fn full_suite_flow_on_scratch_copy() {
    let Ok(dir) = std::env::var("KOTOR_SCRATCH") else { return };
    let game = Path::new(&dir);
    let install = GameInstall::open(game).unwrap();

    let stock_bytes = std::fs::read(install.exe_path()).unwrap();
    let initial = install.inspect().unwrap();
    assert!(initial.exe.report.is_known_original(), "scratch copy must start as stock GOG v1.03");
    assert!(initial.exe.report.checksum_valid, "stock GOG v1.03 checksum must match algorithm");

    // Apply ALL 8 patches + 2560x1440 Override HUD + swkotor.ini through GameInstall
    let screen = ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
    let out = install.apply(&ApplyRequest::with_screen(PatchId::ALL, screen)).unwrap();
    assert_eq!(out.patches_changed.len(), PatchId::ALL.len());
    assert_eq!(out.hud, HudOutcome::Installed { width: 2560, height: 1440 });
    assert_eq!(out.screen, ScreenOutcome::Saved(screen));

    let after = install.inspect().unwrap();
    assert_eq!(after.exe.report.total_applied(), PatchId::ALL.len());
    assert!(after.exe.report.checksum_valid, "patched executable must have a valid PE checksum");
    assert!(after.exe.has_backup());
    assert!(after.ini.has_backup());
    assert_eq!(after.hud_status, OverrideHudStatus::Installed { width: 2560, height: 1440 });
    assert_eq!(after.ini.screen().map(|s| (s.width, s.height)), Some((2560, 1440)));

    // Native resolution removes generated Override HUD files
    let native = ScreenSettings { width: 1024, height: 768, refresh: 60, fullscreen: true };
    let out_native = install
        .apply(&ApplyRequest::with_screen(PatchId::WIDESCREEN, native))
        .unwrap();
    assert_eq!(
        out_native.hud,
        HudOutcome::RemovedForBuiltin { width: 1024, height: 768, removed_any: true }
    );
    assert!(!game.join("Override/mipc28x6.gui").exists());

    // Full Undo restores exact stock executable (byte-for-byte including PE checksum)
    let undone = install.undo_all().unwrap();
    assert_eq!(undone.patches_restored.len(), PatchId::ALL.len());
    assert_eq!(
        std::fs::read(install.exe_path()).unwrap(),
        stock_bytes,
        "Full Undo must return exact stock swkotor.exe"
    );
    assert!(install.inspect().unwrap().exe.report.is_known_original());
}
