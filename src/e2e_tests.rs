//! End-to-end integration test on a throwaway scratch copy of KotOR (`KOTOR_SCRATCH`).
//! Verifies Widescreen + Pazaak + Stability patches all coexist without cave conflicts,
//! updates PE checksum, generates HUD, updates INI, and restores byte-identically to stock.

use crate::{hud, ini, patch};
use std::path::Path;

#[test]
fn full_suite_flow_on_scratch_copy() {
    let Ok(dir) = std::env::var("KOTOR_SCRATCH") else { return };
    let game = Path::new(&dir);
    let exe = game.join("swkotor.exe");
    let ini_path = game.join("swkotor.ini");

    let stock_bytes = std::fs::read(&exe).unwrap();
    let initial = patch::inspect(&exe).unwrap();
    assert!(initial.is_known_original(), "scratch copy must start as stock GOG v1.03");
    assert!(initial.checksum_valid, "stock GOG v1.03 checksum must match algorithm");

    // Apply ALL 8 patches across Widescreen, Pazaak, and Stability simultaneously
    let applied = patch::apply_patches(&exe, patch::ALL_PATCH_IDS, true).unwrap();
    assert_eq!(applied.len(), patch::ALL_PATCH_IDS.len());

    let after = patch::inspect(&exe).unwrap();
    assert_eq!(after.total_applied(), patch::ALL_PATCH_IDS.len());
    assert!(after.checksum_valid, "patched executable must have a valid PE checksum");
    assert!(after.backup_path.is_some());

    // HUD generation + install
    hud::install(game, 2560, 1440).unwrap();
    assert!(game.join("Override/mipc28x6.gui").exists());
    assert!(game.join("Override/tooltip6X4.gui").exists());
    assert_eq!(hud::installed_for(game).as_deref(), Some("2560x1440"));

    // INI save
    let s = ini::ScreenSettings { width: 2560, height: 1440, refresh: 60, fullscreen: true };
    ini::save_screen(&ini_path, &s).unwrap();
    let text = std::fs::read_to_string(&ini_path).unwrap();
    assert_eq!(ini::get(&text, "Graphics Options", "Width").as_deref(), Some("2560"));
    assert_eq!(ini::get(&text, "Graphics Options", "Height").as_deref(), Some("1440"));

    // Native resolution removes generated HUD files
    hud::install(game, 1024, 768).unwrap();
    assert!(!game.join("Override/mipc28x6.gui").exists());

    // Full undo restores exact stock executable (byte-for-byte including PE checksum)
    let restored = patch::restore_all(&exe).unwrap();
    assert_eq!(restored.len(), patch::ALL_PATCH_IDS.len());
    assert_eq!(std::fs::read(&exe).unwrap(), stock_bytes, "full undo must return exact stock swkotor.exe");
    assert!(patch::inspect(&exe).unwrap().is_known_original());
}
