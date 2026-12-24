//! Widescreen & Edge-Anchored HUD view.

use crate::desktop::{DesktopState, PreviewMode};
use crate::display::{self, Mode};
use crate::hud::{self, ControlKind, OverrideHudStatus, PreviewControl};
use crate::patch::PatchId;
use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};
use std::borrow::Cow;

pub fn show(state: &mut DesktopState, ui: &mut egui::Ui) {
    // --- Card 1: Display Configuration ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::section_header(
                    ui,
                    "Display & Resolution",
                    Some("Pick any 32-bit mode your monitor offers. The 3D camera natively uses Hor+ widescreen."),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if let Some((dw, dh, dhz)) = state.desktop() {
                    theme::pill(ui, &format!("Desktop: {dw}×{dh} @ {dhz} Hz"), theme::CYAN);
                }
            });
        });

        // Filter bar + refresh / fullscreen controls
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut state.only_wide, true, "Widescreen (16:9 / 16:10 / Ultrawide)");
            ui.selectable_value(&mut state.only_wide, false, "All Monitor Modes");
            ui.separator();

            ui.label(RichText::new("Refresh:").color(theme::MUTED));
            let rates = state.mode(state.selected).map(|m| m.refresh_rates.clone()).unwrap_or_else(|| vec![60]);
            egui::ComboBox::from_id_salt("ws_hz")
                .selected_text(format!("{} Hz", state.refresh))
                .width(120.0)
                .show_ui(ui, |ui| {
                    for r in rates {
                        let label = if r == display::SAFE_HZ {
                            format!("{r} Hz (recommended)")
                        } else if r > display::SAFE_HZ {
                            format!("{r} Hz (may crash)")
                        } else {
                            format!("{r} Hz")
                        };
                        ui.selectable_value(&mut state.refresh, r, label);
                    }
                });

            ui.separator();
            ui.radio_value(&mut state.fullscreen, true, "Full screen");
            let windowed_ok = state.windowed_ok();
            if !windowed_ok {
                state.fullscreen = true;
            }
            ui.add_enabled_ui(windowed_ok, |ui| {
                ui.radio_value(&mut state.fullscreen, false, "Windowed");
            })
            .response
            .on_disabled_hover_text("KotOR only honors windowed mode when the desktop is strictly larger than the chosen resolution in both dimensions.");
        });

        ui.add_space(6.0);

        // Filtered resolution chip grid inside a neat bounded scroll box
        let modes: Vec<Mode> = state
            .modes()
            .iter()
            .filter(|m| !state.only_wide || m.is_widescreen())
            .cloned()
            .collect();

        theme::sub_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("res_grid").max_height(88.0).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for m in &modes {
                        let size = (m.width, m.height);
                        let is_selected = state.selected == size;
                        let is_desktop = state.desktop().is_some_and(|(dw, dh, _)| (dw, dh) == size);
                        let is_native = hud::has_builtin_hud(m.width, m.height);

                        let mut label = format!("{}×{}  {}", m.width, m.height, m.aspect_name());
                        if is_desktop {
                            label.push_str(" [Native]");
                        }

                        let text_col = if is_selected {
                            theme::BG_DEEP
                        } else if is_native {
                            theme::MUTED
                        } else {
                            theme::TEXT
                        };
                        let fill = if is_selected {
                            theme::GOLD
                        } else if is_desktop {
                            theme::CYAN.gamma_multiply(0.14)
                        } else {
                            theme::BG_CARD_ALT
                        };
                        let stroke = if is_selected {
                            Stroke::new(1.0, theme::GOLD)
                        } else if is_desktop {
                            Stroke::new(1.0, theme::CYAN.gamma_multiply(0.55))
                        } else {
                            Stroke::new(1.0, theme::BORDER_SUBTLE)
                        };

                        let btn = egui::Button::new(RichText::new(label).size(12.5).monospace().color(text_col))
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6));
                        let tip = if is_desktop {
                            "Matches your current desktop resolution"
                        } else if is_native {
                            "Built-in HUD resolution (uses KotOR's Built-in HUD without Override HUD files)"
                        } else {
                            "Custom resolution (installs an edge-anchored Override HUD)"
                        };
                        if ui.add(btn).on_hover_text(tip).clicked() {
                            state.selected = size;
                            state.fix_refresh();
                        }
                    }
                });
            });
        });

        ui.add_space(4.0);
        if state.refresh > display::SAFE_HZ {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "▲ {} Hz runs KotOR at {} FPS; high refresh rates can cause OpenGL driver crashes.",
                        state.refresh, state.refresh
                    ))
                    .size(12.0)
                    .color(theme::WARN),
                );
                if ui.small_button("Switch to 60 Hz").clicked() {
                    state.refresh = display::SAFE_HZ;
                    state.fix_refresh();
                }
            });
        } else {
            ui.label(
                RichText::new("[Native] Current desktop  ·  Muted chips use a Built-in HUD  ·  60 Hz + V-Sync is the most stable frame cap.")
                    .size(11.5)
                    .color(theme::MUTED),
            );
        }
    });

    ui.add_space(10.0);

    // --- Card 2: Interactive HUD Preview ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Interactive HUD Layout Preview").size(15.5).strong().color(theme::GOLD));
            ui.add_space(10.0);
            ui.selectable_value(&mut state.preview, PreviewMode::Before, "Original Game");
            ui.selectable_value(&mut state.preview, PreviewMode::After, "With Suite HUD");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                theme::pill(ui, "640×480 Menus", theme::MUTED);
                theme::pill(ui, "Panels", theme::CYAN);
                theme::pill(ui, "Buttons", theme::GOLD);
            });
        });
        ui.add_space(4.0);
        draw_hud_preview(state, ui, Vec2::new(ui.available_width(), 248.0));
    });

    ui.add_space(10.0);

    // --- Card 3: Widescreen Patches & Apply Bar ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Widescreen & HUD Binary Patches").size(15.0).strong().color(theme::GOLD));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match state.hud_status() {
                    OverrideHudStatus::None => {
                        theme::pill(ui, "Override HUD: none", theme::MUTED)
                            .interact(egui::Sense::hover())
                            .on_hover_text("No Override HUD files installed in Override/.");
                    }
                    OverrideHudStatus::Installed { width, height } => {
                        theme::pill(ui, &format!("Override HUD: {width}x{height}"), theme::OK)
                            .interact(egui::Sense::hover())
                            .on_hover_text("Suite-owned Override HUD files in Override/ are verified.");
                    }
                    OverrideHudStatus::Incomplete { width, height, missing } => {
                        theme::pill(ui, &format!("Override HUD: {width}x{height} (incomplete)"), theme::WARN)
                            .interact(egui::Sense::hover())
                            .on_hover_text(format!(
                                "Missing or outdated Override HUD file(s): {}.\nApply to repair, or use Undo Everything to clean up remaining suite files.",
                                missing.join(", ")
                            ));
                    }
                    OverrideHudStatus::ForeignConflict { files, has_suite_files } => {
                        let extra = if *has_suite_files {
                            "\nUndo Everything removes only verified suite files and preserves foreign files."
                        } else {
                            ""
                        };
                        theme::pill(ui, "Override HUD: foreign mod conflict", theme::DANGER)
                            .interact(egui::Sense::hover())
                            .on_hover_text(format!(
                                "Conflicting file(s) in Override/: {}.\nMove or back up these files before applying a custom-resolution Override HUD.{extra}",
                                files.join(", ")
                            ));
                    }
                }
            });
        });
        if let OverrideHudStatus::ForeignConflict { files, has_suite_files } = state.hud_status() {
            ui.add_space(4.0);
            let detail = if *has_suite_files {
                "Built-in HUD sizes and Undo Everything stay safe — foreign files are never overwritten or deleted."
            } else {
                "Move or back up the conflicting file(s) before applying a custom resolution; Built-in HUD sizes can still be applied."
            };
            theme::status_line(
                ui,
                false,
                &format!(
                    "Foreign HUD mod conflict in Override/ ({}). {detail}",
                    files.join(", ")
                ),
            );
        }
        ui.add_space(4.0);

        let mut pending_toggle: Option<(PatchId, bool)> = None;
        if let Some(r) = state.exe_report() {
            ui.columns(3, |cols| {
                for (i, &id) in PatchId::WIDESCREEN.iter().enumerate() {
                    let meta = id.meta();
                    let st = r.state(id);
                    let mut on = st.is_applied();
                    cols[i].vertical(|ui| {
                        theme::sub_card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let resp = ui
                                    .add_enabled(st.is_modifiable(), egui::Checkbox::new(&mut on, RichText::new(meta.short_name).strong()))
                                    .on_hover_ui(|ui| {
                                        ui.label(format!("{}\n\nAddresses: {}", meta.explanation, meta.addresses));
                                    });
                                if resp.changed() {
                                    pending_toggle = Some((id, on));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    theme::pill(ui, st.label(), theme::state_color(st));
                                });
                            });
                            theme::code_pill(ui, meta.addresses);
                        });
                    });
                }
            });
        } else {
            ui.label(RichText::new("Select a valid KotOR folder above to inspect and toggle widescreen patches.").color(theme::MUTED));
        }
        if let Some((id, on)) = pending_toggle {
            state.toggle_single_patch(id, on);
        }

        ui.add_space(10.0);
        let can_apply = state.exe_report().is_some_and(|r| r.all_widescreen_recognised());
        let (w, h) = state.selected;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_apply, theme::primary_button(&format!("Apply Widescreen ({w}×{h})"), 220.0))
                .on_hover_text("Patches swkotor.exe widescreen sites, installs an Override HUD for custom sizes (or removes it for Built-in HUD sizes), and updates swkotor.ini.")
                .clicked()
            {
                state.apply_widescreen();
            }
            if ui
                .add_enabled(can_apply, theme::secondary_button("Restore Widescreen Only", 180.0))
                .clicked()
            {
                state.restore_widescreen_only();
            }
        });
    });
}

fn draw_hud_preview(state: &mut DesktopState, ui: &mut egui::Ui, max: Vec2) {
    let selected = state.selected;
    let active = state.active_hud_preview();

    let shown = match active.map(|a| &a.result) {
        Some(Ok(hud_preview)) => hud_preview.canvas,
        _ => selected,
    };

    let aspect = shown.0 as f32 / shown.1 as f32;
    let caption_h = 26.0;
    let avail_h = (max.y - caption_h).max(160.0);
    let mut size = Vec2::new(max.x, max.x / aspect);
    if size.y > avail_h {
        size = Vec2::new(avail_h * aspect, avail_h);
    }

    let (outer, resp) = ui.allocate_exact_size(Vec2::new(max.x, size.y + caption_h), egui::Sense::hover());
    let screen = Rect::from_min_size(Pos2::new(outer.center().x - size.x / 2.0, outer.min.y), size);
    let p = ui.painter_at(outer);
    let k = size.x / shown.0 as f32;
    let to = |r: [i32; 4]| {
        Rect::from_min_size(
            screen.min + Vec2::new(r[0] as f32 * k, r[1] as f32 * k),
            Vec2::new(r[2] as f32 * k, r[3] as f32 * k),
        )
    };

    // Subtle viewport background gradient
    let top = Color32::from_rgb(0x13, 0x22, 0x3B);
    let bottom = Color32::from_rgb(0x2D, 0x23, 0x20);
    let bands = 24;
    for i in 0..bands {
        let t0 = i as f32 / bands as f32;
        let t1 = (i + 1) as f32 / bands as f32;
        let band = Rect::from_min_max(
            Pos2::new(screen.min.x, screen.min.y + screen.height() * t0),
            Pos2::new(screen.max.x, screen.min.y + screen.height() * t1 + 1.0),
        );
        p.rect_filled(band, CornerRadius::ZERO, lerp(top, bottom, t0));
    }
    p.rect_stroke(screen, CornerRadius::same(3), Stroke::new(1.8, theme::GOLD.gamma_multiply(0.85)), StrokeKind::Outside);

    // Centered 640x480 menu area
    let menu = to([(shown.0 as i32 - 640) / 2, (shown.1 as i32 - 480) / 2, 640, 480]);
    p.rect_stroke(menu, CornerRadius::same(4), Stroke::new(1.0, Color32::from_white_alpha(65)), StrokeKind::Inside);
    p.text(
        menu.center_bottom() - Vec2::new(0.0, 6.0),
        egui::Align2::CENTER_BOTTOM,
        "640×480 centered menus",
        egui::FontId::proportional(11.5),
        Color32::from_white_alpha(110),
    );

    let pointer = resp.hover_pos();
    let mut hovered: Option<&PreviewControl> = None;

    match active.map(|a| &a.result) {
        Some(Ok(hud_preview)) => {
            for ctrl in &hud_preview.controls {
                let rr = to(ctrl.rect);
                let is_hovered = pointer.is_some_and(|pos| rr.contains(pos));
                if is_hovered {
                    hovered = Some(ctrl);
                }
                let base_col = match ctrl.kind {
                    ControlKind::Button => theme::GOLD,
                    ControlKind::Panel => theme::CYAN,
                };
                p.rect_filled(rr, CornerRadius::same(2), base_col.gamma_multiply(if is_hovered { 0.55 } else { 0.24 }));
                p.rect_stroke(
                    rr,
                    CornerRadius::same(2),
                    Stroke::new(if is_hovered { 1.8 } else { 1.0 }, base_col.gamma_multiply(0.95)),
                    StrokeKind::Inside,
                );
            }
        }
        Some(Err(e)) => {
            p.text(screen.center(), egui::Align2::CENTER_CENTER, e, egui::FontId::proportional(13.5), theme::MUTED);
        }
        None => {
            p.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                "Select a KotOR folder to preview its HUD layout.",
                egui::FontId::proportional(13.5),
                theme::MUTED,
            );
        }
    }

    let caption: Cow<'_, str> = if let Some(ctrl) = hovered {
        Cow::Owned(format!(
            "{}  [{}, {}  {}×{} px]",
            ctrl.tag, ctrl.rect[0], ctrl.rect[1], ctrl.rect[2], ctrl.rect[3]
        ))
    } else if let Some(active) = active {
        Cow::Borrowed(active.caption.as_str())
    } else {
        Cow::Borrowed("")
    };
    if !caption.is_empty() {
        p.text(
            screen.center_bottom() + Vec2::new(0.0, 7.0),
            egui::Align2::CENTER_TOP,
            caption,
            egui::FontId::proportional(12.5),
            theme::TEXT,
        );
    }
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}
