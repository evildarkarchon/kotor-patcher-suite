//! Thin Pazaak Mini-Game Fixes view.
//!
//! Renders solely from [`DesktopState::pazaak_view`] and dispatches explicit commands after read
//! borrows end.

use crate::desktop::DesktopState;
use crate::patch::PatchId;
use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};

enum Action {
    TogglePatch(PatchId, bool),
    ApplyPazaakAll,
    RestorePazaakOnly,
}

pub fn show(state: &mut DesktopState, ui: &mut egui::Ui) {
    let Some(action) = render(state, ui) else {
        return;
    };
    match action {
        Action::TogglePatch(id, on) => state.toggle_single_patch(id, on),
        Action::ApplyPazaakAll => state.apply_pazaak_all(true),
        Action::RestorePazaakOnly => state.apply_pazaak_all(false),
    }
    ui.ctx().request_repaint();
}

fn render(state: &DesktopState, ui: &mut egui::Ui) -> Option<Action> {
    let mut action = None;

    // --- Card 1: Overview & Pazaak Patches ---
    let view = state.pazaak_view();

    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::section_header(
                    ui,
                    "Pazaak Mini-Game Fixes",
                    Some("Reverse engineering proved the AI does not peek at cards — its advantage comes from you always going first and shared CRT rand() seeding."),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if view.patches.is_some() {
                    theme::pill(
                        ui,
                        &format!("{}/{} Applied", view.applied_count, PatchId::PAZAAK.len()),
                        theme::tone_color(view.applied_tone),
                    );
                }
            });
        });

        if let Some(banner) = view.legacy_reseed_banner {
            theme::sub_card().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    theme::pill(ui, "Legacy Patch", theme::CYAN);
                    ui.label(RichText::new(banner).size(12.5).color(theme::TEXT));
                });
            });
            ui.add_space(6.0);
        }

        if let Some(patches) = view.patches {
            ui.columns(2, |cols| {
                for (i, (id, st)) in patches.into_iter().enumerate() {
                    let meta = id.meta();
                    let mut on = st.is_applied();
                    cols[i].vertical(|ui| {
                        theme::sub_card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let resp = ui.add_enabled(
                                    st.is_modifiable(),
                                    egui::Checkbox::new(&mut on, RichText::new(meta.short_name).size(14.0).strong()),
                                );
                                if resp.changed() {
                                    action = Some(Action::TogglePatch(id, on));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    theme::pill(ui, st.label(), theme::state_color(st));
                                });
                            });
                            ui.add_space(4.0);
                            ui.label(RichText::new(meta.explanation).size(12.5).color(theme::MUTED));
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                theme::code_pill_prefixed(ui, meta.hook_label, meta.hook_addresses);
                                if let Some(caves) = meta.cave_addresses {
                                    theme::code_pill_prefixed(ui, "caves: ", caves);
                                }
                            });
                        });
                    });
                }
            });
        } else {
            ui.label(
                RichText::new("Select a valid Game Installation above to inspect and apply Pazaak patches.")
                    .color(theme::MUTED),
            );
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(view.can_apply, theme::primary_button(view.apply_label, 210.0)).clicked() {
                action = Some(Action::ApplyPazaakAll);
            }
            if ui.add_enabled(view.can_restore, theme::secondary_button("Restore Pazaak Only", 175.0)).clicked() {
                action = Some(Action::RestorePazaakOnly);
            }
        });
    });

    ui.add_space(12.0);

    // --- Card 2: Visual Turn-Order Diagram ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_header(
            ui,
            "Why Alternate First Turn Fixes Pazaak Fairness",
            Some("The AI decides after seeing whether you stood and your exact total (Rule 1: stand immediately if ahead of a standing player). Alternating openers gives both players equal second-mover information."),
        );
        draw_turn_order_diagram(ui);
    });

    ui.add_space(12.0);

    // --- Card 3: Reverse-Engineering Findings & Opponent Decks ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::CollapsingHeader::new(RichText::new("Reverse-Engineering Notes & Opponent Side Decks (PazaakDecks.2da)").strong().color(theme::GOLD))
            .default_open(false)
            .show(ui, |ui| {
                for bullet in [
                    "No AI peeking: 0x6e4c60 only reads its own board/hand, your board total, your standing flag, and sets won.",
                    "Fair Fisher–Yates shuffle: 0x6e4730 builds 40 cards (4× of 1–10) shared top-down by both players.",
                    "Shared RNG: app init seeds srand(GetTickCount()), while grass placement (0x4a9630) reseeds the same generator from mesh coordinates.",
                    "Opponent decks are intentionally left untouched by this binary patcher; edit Override/pazaakdecks.2da if you want custom difficulty.",
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("•").color(theme::GOLD));
                        ui.label(RichText::new(bullet).size(12.5));
                    });
                }
                ui.add_space(6.0);
                theme::sub_card().show(ui, |ui| {
                    egui::Grid::new("pazaak_decks_grid").striped(true).spacing([14.0, 5.0]).show(ui, |ui| {
                        ui.label(RichText::new("Row").strong().color(theme::GOLD));
                        ui.label(RichText::new("Internal Name").strong().color(theme::GOLD));
                        ui.label(RichText::new("10-Card Side Deck").strong().color(theme::GOLD));
                        ui.end_row();

                        for (row, name, cards) in [
                            ("0", "PlayerDefault_NOTUSED", "+1 +1 +2 +2 +3 +3 +4 +4 +5 +5"),
                            ("1", "TestAverage_ERASEME", "+3 −3 +4 −4 +5 −5 +5 −3 +4 −5"),
                            ("2", "TestNightmare_ERASEME", "±6 +4 −4 −2 +3 −2 −3 +3 +2 ±1"),
                            ("3", "SuperDeck_ERASEME", "±3 ±3 ±2 ±2 ±4 ±4 ±2 ±2 ±1 ±1  (Tier 3 & Suvam Tan)"),
                        ] {
                            ui.label(RichText::new(row).monospace());
                            ui.label(RichText::new(name).monospace().color(theme::CYAN));
                            ui.label(RichText::new(cards).monospace().size(12.0));
                            ui.end_row();
                        }
                    });
                });
            });
    });

    action
}

fn draw_turn_order_diagram(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let height = 128.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    let p = ui.painter_at(rect);

    p.rect_filled(rect, CornerRadius::same(8), theme::BG_DEEP);
    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, theme::BORDER_SUBTLE), StrokeKind::Inside);

    let label_w = 132.0;
    let pad = 12.0;
    let row_h = (height - pad * 3.0) / 2.0;
    let cols = 4usize;
    let col_gap = 10.0;
    let col_w = ((width - label_w - pad * 2.0 - col_gap * (cols as f32 - 1.0)) / cols as f32).max(80.0);

    struct TurnOrderRow {
        title: &'static str,
        title_col: Color32,
        sets: [(&'static str, bool); 4],
    }

    let rows = [
        TurnOrderRow {
            title: "Stock KotOR",
            title_col: theme::WARN,
            sets: [
                ("Set 1: You → AI", false),
                ("Set 2: You → AI", false),
                ("Set 3: You → AI", false),
                ("Set 4: You → AI", false),
            ],
        },
        TurnOrderRow {
            title: "Patched (Fair)",
            title_col: theme::OK,
            sets: [
                ("Set 1: You → AI", false),
                ("Set 2: AI → You", true),
                ("Set 3: You → AI", false),
                ("Set 4: AI → You", true),
            ],
        },
    ];

    for (r_idx, row) in rows.iter().enumerate() {
        let y0 = rect.min.y + pad + r_idx as f32 * (row_h + pad);
        p.text(
            Pos2::new(rect.min.x + pad, y0 + row_h * 0.5),
            egui::Align2::LEFT_CENTER,
            row.title,
            egui::FontId::proportional(13.0),
            row.title_col,
        );

        for (c_idx, (text, player_second)) in row.sets.iter().enumerate() {
            let x0 = rect.min.x + label_w + c_idx as f32 * (col_w + col_gap);
            let box_rect = Rect::from_min_size(Pos2::new(x0, y0 + 4.0), Vec2::new(col_w, row_h - 8.0));
            let col = if *player_second { theme::OK } else if r_idx == 0 { theme::WARN } else { theme::CYAN };
            p.rect_filled(box_rect, CornerRadius::same(6), col.gamma_multiply(0.16));
            p.rect_stroke(box_rect, CornerRadius::same(6), Stroke::new(1.0, col.gamma_multiply(0.65)), StrokeKind::Inside);
            p.text(
                box_rect.center(),
                egui::Align2::CENTER_CENTER,
                *text,
                egui::FontId::proportional(12.0),
                theme::TEXT,
            );
        }
    }
}
