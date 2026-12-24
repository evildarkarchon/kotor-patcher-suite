//! Load-once **HUD Template** ([`HudTemplate`]) and crash-safe [`OverrideStore`] for KotOR.
//!
//! - `template`: single-pass `chitin.key`/`.bif`/GFF loading, edge-anchoring measurement,
//!   **Built-in HUD** and **Override HUD** previews, and in-memory GUI generation.
//! - `override_store`: crash-safe `Override/` ownership verification, structured SHA-256 marker
//!   persistence, legacy prose marker compatibility, and atomic `.gui` replacement (ADR-0003).

mod override_store;
mod template;

pub use self::override_store::{HudCommit, HudPlan, OverrideHudStatus, OverrideStore};
pub use self::template::{
    ControlKind, GeneratedHud, HudPreview, HudTemplate, PreviewControl, PreviewLayoutKind,
};

/// Sizes the game has its own **Built-in HUD** for; no **Override HUD** is generated for these.
pub fn has_builtin_hud(w: u32, h: u32) -> bool {
    crate::display::allowed_by_original_game(w, h)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) use super::template::tests::write_synthetic_gui_archives;

    static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn temp_hud_dir(label: &str) -> PathBuf {
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-hud-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
