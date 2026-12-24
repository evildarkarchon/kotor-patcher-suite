//! Thin Widescreen & Edge-Anchored HUD view.
//!
//! Renders solely from immutable [`DesktopState::widescreen_view`], [`DesktopState::visible_modes`],
//! [`DesktopState::available_refresh_rates`], and [`DesktopState::active_hud_preview`], dispatching
//! explicit commands after read borrows end.

use crate::desktop::{DesktopState, PreviewMode};
use crate::display;
use crate::hud::{self, ControlKind, PreviewControl};
use crate::patch::PatchId;
use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};
use std::borrow::Cow;

pub fn show(state: &mut DesktopState, ui: &mut egui::Ui) {
    // --- Card 1: Display Configuration ---
    let mut next_only_wide: Option<bool> = None;
    let mut next_refresh: Option<u32> = None;
    let mut next_fullscreen: Option<bool> = None;
    let mut next_resolution: Option<(u32, u32)> = None;
    let mut reset_refresh = false;

    {
        let view = state.widescreen_view();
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
                    if let Some((dw, dh, dhz)) = view.desktop {
                        theme::pill(ui, &format!("Desktop: {dw}×{dh} @ {dhz} Hz"), theme::CYAN);
                    }
                });
            });

            // Filter bar + refresh / fullscreen controls
            ui.horizontal_wrapped(|ui| {
                let mut only_wide = view.only_wide;
                let wide_changed = ui
                    .selectable_value(&mut only_wide, true, "Widescreen (16:9 / 16:10 / Ultrawide)")
                    .changed();
                let all_changed = ui.selectable_value(&mut only_wide, false, "All Monitor Modes").changed();
                if wide_changed || all_changed {
                    next_only_wide = Some(only_wide);
                }
                ui.separator();

                ui.label(RichText::new("Refresh:").color(theme::MUTED));
                let mut selected_refresh = view.refresh_hz;
                egui::ComboBox::from_id_salt("ws_hz")
                    .selected_text(format!("{} Hz", view.refresh_hz))
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for &r in state.available_refresh_rates() {
                            let label = if r == display::SAFE_HZ {
                                format!("{r} Hz (recommended)")
                            } else if r > display::SAFE_HZ {
                                format!("{r} Hz (may crash)")
                            } else {
                                format!("{r} Hz")
                            };
                            if ui.selectable_value(&mut selected_refresh, r, label).changed() {
                                next_refresh = Some(selected_refresh);
                            }
                        }
                    });

                ui.separator();
                let mut fullscreen = view.effective_fullscreen;
                let fs_changed = ui.radio_value(&mut fullscreen, true, "Full screen").changed();
                let win_resp = ui.add_enabled_ui(view.windowed_ok, |ui| {
                    ui.radio_value(&mut fullscreen, false, "Windowed").changed()
                });
                win_resp.response.on_disabled_hover_text(
                    "KotOR only honors windowed mode when the desktop is strictly larger than the chosen resolution in both dimensions.",
                );
                if fs_changed || win_resp.inner {
                    next_fullscreen = Some(fullscreen);
                }
            });

            ui.add_space(6.0);

            // Filtered resolution chip grid inside a neat bounded scroll box (zero Vec<Mode> cloning)
            theme::sub_card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().id_salt("res_grid").max_height(88.0).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for m in state.visible_modes() {
                            let size = (m.width, m.height);
                            let is_selected = view.selected_size == size;
                            let is_desktop = view.desktop.is_some_and(|(dw, dh, _)| (dw, dh) == size);
                            let is_builtin_hud = hud::has_builtin_hud(m.width, m.height);

                            let mut label = format!("{}×{}  {}", m.width, m.height, m.aspect_name());
                            if is_desktop {
                                label.push_str(" [Native]");
                            }

                            let text_col = if is_selected {
                                theme::BG_DEEP
                            } else if is_builtin_hud {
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
                            } else if is_builtin_hud {
                                "Built-in HUD resolution (uses KotOR's Built-in HUD without Override HUD files)"
                            } else {
                                "Custom resolution (installs an edge-anchored Override HUD)"
                            };
                            if ui.add(btn).on_hover_text(tip).clicked() {
                                next_resolution = Some(size);
                            }
                        }
                    });
                });
            });

            ui.add_space(4.0);
            if view.high_refresh_warning {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "▲ {} Hz runs KotOR at {} FPS; high refresh rates can cause OpenGL driver crashes.",
                            view.refresh_hz, view.refresh_hz
                        ))
                        .size(12.0)
                        .color(theme::WARN),
                    );
                    if ui.small_button("Switch to 60 Hz").clicked() {
                        reset_refresh = true;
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
    }

    if let Some(only_wide) = next_only_wide {
        state.set_only_wide(only_wide);
    }
    if let Some((w, h)) = next_resolution {
        state.select_resolution(w, h);
    }
    if let Some(hz) = next_refresh {
        state.set_refresh(hz);
    }
    if reset_refresh {
        state.reset_safe_refresh();
    }
    if let Some(fs) = next_fullscreen {
        state.set_fullscreen(fs);
    }

    ui.add_space(10.0);

    // --- Card 2: Interactive HUD Preview ---
    let view = state.widescreen_view();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut next_preview: Option<PreviewMode> = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Interactive HUD Layout Preview").size(15.5).strong().color(theme::GOLD));
            ui.add_space(10.0);
            let mut preview = view.preview_mode;
            let before_changed = ui.selectable_value(&mut preview, PreviewMode::Before, "Original Game").changed();
            let after_changed = ui.selectable_value(&mut preview, PreviewMode::After, "With Suite HUD").changed();
            if before_changed || after_changed {
                next_preview = Some(preview);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                theme::pill(ui, "640×480 Menus", theme::MUTED);
                theme::pill(ui, "Panels", theme::CYAN);
                theme::pill(ui, "Buttons", theme::GOLD);
            });
        });
        if let Some(mode) = next_preview {
            state.set_preview_mode(mode);
        }
        ui.add_space(4.0);
        draw_hud_preview(state, view.selected_size, ui, Vec2::new(ui.available_width(), 248.0));
    });

    ui.add_space(10.0);

    // --- Card 3: Widescreen Patches & Apply Bar ---
    let mut pending_toggle: Option<(PatchId, bool)> = None;
    let mut trigger_apply = false;
    let mut trigger_restore = false;

    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Widescreen & HUD Binary Patches").size(15.0).strong().color(theme::GOLD));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                theme::pill(
                    ui,
                    &view.override_hud.badge.text,
                    theme::tone_color(view.override_hud.badge.tone),
                )
                .interact(egui::Sense::hover())
                .on_hover_text(&view.override_hud.tooltip);
            });
        });
        if let Some(banner) = &view.override_hud.conflict_banner {
            ui.add_space(4.0);
            theme::status_line(ui, false, banner);
        }
        ui.add_space(4.0);

        if let Some(patches) = view.patches {
            ui.columns(3, |cols| {
                for (i, (id, st)) in patches.into_iter().enumerate() {
                    let meta = id.meta();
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
            ui.label(
                RichText::new("Select a valid Game Installation above to inspect and toggle widescreen patches.")
                    .color(theme::MUTED),
            );
        }

        ui.add_space(10.0);
        let (w, h) = view.selected_size;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(view.can_apply, theme::primary_button(&format!("Apply Widescreen ({w}×{h})"), 220.0))
                .on_hover_text("Patches swkotor.exe widescreen sites, installs an Override HUD for custom sizes (or removes it for Built-in HUD sizes), and updates swkotor.ini.")
                .clicked()
            {
                trigger_apply = true;
            }
            if ui
                .add_enabled(view.can_restore, theme::secondary_button("Restore Widescreen Only", 180.0))
                .clicked()
            {
                trigger_restore = true;
            }
        });
    });

    if let Some((id, on)) = pending_toggle {
        state.toggle_single_patch(id, on);
    }
    if trigger_apply {
        state.apply_widescreen();
    }
    if trigger_restore {
        state.restore_widescreen_only();
    }
}

fn draw_hud_preview(state: &mut DesktopState, selected: (u32, u32), ui: &mut egui::Ui, max: Vec2) {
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
                "Select a Game Installation to preview its HUD layout.",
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
