//! Dedicated Pazaak Mini-Game Fixes view.

use crate::patch::{self, PatchId, PatchState};
use crate::ui::theme;
use crate::ui::SuiteApp;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};

pub fn show(app: &mut SuiteApp, ui: &mut egui::Ui) {
    // --- Card 1: Overview & Pazaak Patches ---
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
                if let Some(Ok(r)) = &app.report {
                    let count = r.applied_count(patch::PAZAAK_PATCH_IDS);
                    let col = if count == patch::PAZAAK_PATCH_IDS.len() { theme::OK } else { theme::MUTED };
                    theme::pill(ui, &format!("{count}/{} Applied", patch::PAZAAK_PATCH_IDS.len()), col);
                }
            });
        });

        let mut pending_toggle: Option<(PatchId, bool)> = None;
        let mut has_legacy_reseed = false;

        if let Some(Ok(r)) = &app.report {
            has_legacy_reseed = r.state(PatchId::PazaakReseedShuffle) == PatchState::Legacy;
            if has_legacy_reseed {
                theme::sub_card().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        theme::pill(ui, "Legacy Layout", theme::CYAN);
                        ui.label(
                            RichText::new("Detected standalone Python pazaak_patcher.py cave at 0x73cf00. Click Apply All Pazaak Fixes to relocate its helper to 0x73cfa0 so it coexists cleanly with Stability patches.")
                                .size(12.5)
                                .color(theme::TEXT),
                        );
                    });
                });
                ui.add_space(6.0);
            }

            ui.columns(2, |cols| {
                for (i, &id) in patch::PAZAAK_PATCH_IDS.iter().enumerate() {
                    let def = patch::definition(id);
                    let st = r.state(id);
                    let mut on = st.is_applied();
                    cols[i].vertical(|ui| {
                        theme::sub_card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let resp = ui.add_enabled(
                                    st.is_modifiable(),
                                    egui::Checkbox::new(&mut on, RichText::new(def.short_name).size(14.0).strong()),
                                );
                                if resp.changed() {
                                    pending_toggle = Some((id, on));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    theme::pill(ui, st.label(), theme::state_color(st));
                                });
                            });
                            ui.add_space(4.0);
                            ui.label(RichText::new(def.explanation).size(12.5).color(theme::MUTED));
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                theme::code_pill(ui, &format!("hook: {}", def.sites[0].virtual_address_hex()));
                                if !def.cave_addresses().is_empty() {
                                    theme::code_pill(ui, &format!("caves: {}", def.cave_addresses()));
                                }
                            });
                        });
                    });
                }
            });
        } else {
            ui.label(RichText::new("Select a valid KotOR folder above to inspect and apply Pazaak patches.").color(theme::MUTED));
        }

        if let Some((id, on)) = pending_toggle {
            app.toggle_single_patch(id, on);
        }

        ui.add_space(10.0);
        let can_pazaak = matches!(&app.report, Some(Ok(r)) if r.all_pazaak_recognised());
        ui.horizontal(|ui| {
            let apply_label = if has_legacy_reseed {
                "Upgrade & Apply Pazaak Fixes"
            } else {
                "Apply All Pazaak Fixes"
            };
            if ui.add_enabled(can_pazaak, theme::primary_button(apply_label, 210.0)).clicked() {
                app.apply_pazaak_all(true);
            }
            if ui.add_enabled(can_pazaak, theme::secondary_button("Restore Pazaak Only", 175.0)).clicked() {
                app.apply_pazaak_all(false);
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
}

trait SiteAddrHex {
    fn virtual_address_hex(&self) -> String;
}

impl SiteAddrHex for patch::Site {
    fn virtual_address_hex(&self) -> String {
        format!("0x{:x}", self.virtual_address)
    }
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

    let rows: [(&str, Color32, [(&str, bool); 4]); 2] = [
        (
            "Stock KotOR",
            theme::WARN,
            [
                ("Set 1: You → AI", false),
                ("Set 2: You → AI", false),
                ("Set 3: You → AI", false),
                ("Set 4: You → AI", false),
            ],
        ),
        (
            "Patched (Fair)",
            theme::OK,
            [
                ("Set 1: You → AI", false),
                ("Set 2: AI → You", true),
                ("Set 3: You → AI", false),
                ("Set 4: AI → You", true),
            ],
        ),
    ];

    for (r_idx, (title, title_col, sets)) in rows.iter().enumerate() {
        let y0 = rect.min.y + pad + r_idx as f32 * (row_h + pad);
        p.text(
            Pos2::new(rect.min.x + pad, y0 + row_h * 0.5),
            egui::Align2::LEFT_CENTER,
            *title,
            egui::FontId::proportional(13.0),
            *title_col,
        );

        for (c_idx, (text, player_second)) in sets.iter().enumerate() {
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
