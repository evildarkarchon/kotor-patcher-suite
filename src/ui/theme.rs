//! Visual design system for KotOR Patcher Suite.
//!
//! Inspired by the Old Republic datapad aesthetic: deep obsidian surfaces, warm gold primary
//! accents, republic cyan highlights, semantic status pills, and generous card spacing.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

// --- Surfaces ---
pub const BG_DEEP: Color32 = Color32::from_rgb(0x0B, 0x0F, 0x17);
pub const BG_SURFACE: Color32 = Color32::from_rgb(0x12, 0x18, 0x24);
pub const BG_CARD: Color32 = Color32::from_rgb(0x18, 0x20, 0x30);
pub const BG_CARD_ALT: Color32 = Color32::from_rgb(0x1D, 0x26, 0x38);
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x35, 0x4A);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x21, 0x2B, 0x3D);

// --- Accents & Semantics ---
pub const GOLD: Color32 = Color32::from_rgb(0xEC, 0xBC, 0x4E);
pub const GOLD_DIM: Color32 = Color32::from_rgb(0xB9, 0x8F, 0x34);
pub const CYAN: Color32 = Color32::from_rgb(0x6C, 0xB8, 0xF6);
pub const OK: Color32 = Color32::from_rgb(0x5E, 0xD3, 0x8A);
pub const WARN: Color32 = Color32::from_rgb(0xF2, 0x99, 0x4A);
pub const DANGER: Color32 = Color32::from_rgb(0xEB, 0x5E, 0x5E);
pub const TEXT: Color32 = Color32::from_rgb(0xEA, 0xEF, 0xF7);
pub const MUTED: Color32 = Color32::from_rgb(0x8D, 0x99, 0xAE);

/// Configures global egui visuals and spacing.
pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG_SURFACE;
    v.window_fill = BG_CARD;
    v.extreme_bg_color = BG_DEEP;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = GOLD.gamma_multiply(0.28);
    v.selection.stroke = Stroke::new(1.0, GOLD);
    v.hyperlink_color = CYAN;
    v.widgets.noninteractive.bg_fill = BG_CARD;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.weak_bg_fill = BG_CARD_ALT;
    v.widgets.inactive.bg_fill = BG_CARD_ALT;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.inactive.corner_radius = CornerRadius::same(6);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x25, 0x31, 0x47);
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x25, 0x31, 0x47);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, GOLD_DIM);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x2E, 0x3C, 0x56);
    v.widgets.active.bg_fill = Color32::from_rgb(0x2E, 0x3C, 0x56);
    v.widgets.active.bg_stroke = Stroke::new(1.0, GOLD);
    v.widgets.active.corner_radius = CornerRadius::same(6);
    ctx.set_visuals(v);

    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 7.0);
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.interact_size.y = 26.0;
    });
}

/// Standard rounded container card.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

/// Slightly recessed inner card for nested blocks or reference tables.
pub fn sub_card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
}

/// Renders a section heading with optional subtitle.
pub fn section_header(ui: &mut egui::Ui, title: &str, subtitle: Option<&str>) {
    ui.label(RichText::new(title).size(16.0).strong().color(GOLD));
    if let Some(sub) = subtitle {
        ui.label(RichText::new(sub).size(12.5).color(MUTED));
    }
    ui.add_space(4.0);
}

/// Renders a small rounded pill badge (e.g. `Applied`, `Stock`, `GOG v1.03`, `Experimental`).
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).strong().color(color));
        })
        .response
}

fn code_pill_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_DEEP)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 2))
}

/// Renders a compact monospace tag (e.g. virtual address `0x5f0c60`).
pub fn code_pill(ui: &mut egui::Ui, text: &str) {
    code_pill_frame().show(ui, |ui| {
        ui.label(RichText::new(text).size(11.0).monospace().color(MUTED));
    });
}

/// Renders a compact monospace tag from a static prefix and value without heap concatenation.
pub fn code_pill_prefixed(ui: &mut egui::Ui, prefix: &str, text: &str) {
    code_pill_frame().show(ui, |ui| {
        ui.spacing_mut().interact_size.y = 0.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(RichText::new(prefix).size(11.0).monospace().color(MUTED));
            ui.label(RichText::new(text).size(11.0).monospace().color(MUTED));
        });
    });
}

/// Renders a primary gold action button.
pub fn primary_button(label: &str, min_width: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(14.5).strong().color(BG_DEEP))
        .fill(GOLD)
        .stroke(Stroke::new(1.0, GOLD))
        .corner_radius(CornerRadius::same(7))
        .min_size(Vec2::new(min_width, 34.0))
}

/// Renders a secondary outlined button.
pub fn secondary_button(label: &str, min_width: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(13.5).color(TEXT))
        .fill(BG_CARD_ALT)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(7))
        .min_size(Vec2::new(min_width, 34.0))
}

/// Renders a subtle danger/undo outlined button.
pub fn danger_button(label: &str, min_width: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(13.0).color(WARN))
        .fill(WARN.gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(7))
        .min_size(Vec2::new(min_width, 32.0))
}

/// Semantic status line with colored indicator dot.
pub fn status_line(ui: &mut egui::Ui, ok: bool, text: &str) {
    ui.horizontal_wrapped(|ui| {
        let (glyph, col) = if ok { ("●", OK) } else { ("▲", WARN) };
        ui.label(RichText::new(glyph).size(12.0).color(col));
        ui.label(RichText::new(text).size(13.0));
    });
}

/// Semantic color for a `PatchState`.
pub fn state_color(state: crate::patch::PatchState) -> Color32 {
    match state {
        crate::patch::PatchState::Applied => OK,
        crate::patch::PatchState::Stock => MUTED,
        crate::patch::PatchState::Legacy => CYAN,
        crate::patch::PatchState::Partial => WARN,
        crate::patch::PatchState::Conflict => DANGER,
    }
}

/// Semantic palette color for a headless [`crate::desktop::Tone`].
pub fn tone_color(tone: crate::desktop::Tone) -> Color32 {
    match tone {
        crate::desktop::Tone::Ok => OK,
        crate::desktop::Tone::Cyan => CYAN,
        crate::desktop::Tone::Gold => GOLD,
        crate::desktop::Tone::Warn => WARN,
        crate::desktop::Tone::Danger => DANGER,
        crate::desktop::Tone::Muted => MUTED,
    }
}
