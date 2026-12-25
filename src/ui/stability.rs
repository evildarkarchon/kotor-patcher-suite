//! Thin Stability, **NVIDIA Driver Profile**, and Experimental Executable Fixes view.
//!
//! Renders solely from [`DesktopState::stability_view`] and dispatches explicit commands after
//! read borrows end.

use crate::desktop::DesktopState;
use crate::patch::PatchId;
use crate::ui::theme;
use eframe::egui::{self, RichText};

enum Action {
    ApplyNvidia,
    RestoreNvidia,
    TogglePatch(PatchId, bool),
    SetStabilityInSuite(PatchId, bool),
}

pub fn show(state: &mut DesktopState, ui: &mut egui::Ui) {
    let Some(action) = render(state, ui) else {
        return;
    };
    match action {
        Action::ApplyNvidia => state.apply_nvidia_safe(),
        Action::RestoreNvidia => state.restore_nvidia(),
        Action::TogglePatch(id, on) => state.toggle_single_patch(id, on),
        Action::SetStabilityInSuite(id, include) => state.set_stability_in_suite(id, include),
    }
    ui.ctx().request_repaint();
}

fn render(state: &DesktopState, ui: &mut egui::Ui) -> Option<Action> {
    let mut action = None;
    let view = state.stability_view();

    // --- Card 1: NVIDIA OpenGL Driver Profile ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::section_header(
                    ui,
                    "NVIDIA Driver Profile (swkotor.exe)",
                    Some("Per-program OpenGL settings applied via NVAPI DRS — identical to NVIDIA Control Panel Program Settings. Previous values are saved to a Driver Undo Snapshot for one-click restore."),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if let Ok(nv) = &view.nvidia {
                    theme::pill(ui, &nv.controls.badge.text, theme::tone_color(nv.controls.badge.tone));
                }
            });
        });

        match &view.nvidia {
            Ok(nv) => {
                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for setting in &nv.status.settings {
                        ui.horizontal(|ui| {
                            ui.add_sized([230.0, 22.0], egui::Label::new(RichText::new(setting.label).strong()));
                            let (glyph, col) = if setting.is_safe { ("●", theme::OK) } else { ("▲", theme::WARN) };
                            ui.label(RichText::new(glyph).size(12.0).color(col));
                            ui.label(RichText::new(&setting.value_description).size(13.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                theme::code_pill(ui, setting.hex_id);
                            });
                        });
                    }
                    if !nv.status.has_profile {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("No driver profile exists for swkotor.exe yet; one will be created when you apply safe settings.")
                                .size(12.0)
                                .color(theme::MUTED),
                        );
                    }
                });

                if let Some(banner) = &nv.controls.corrupt_banner {
                    ui.add_space(6.0);
                    theme::status_line(ui, false, banner);
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let mut apply_resp = ui.add_enabled(
                        nv.controls.can_apply,
                        theme::primary_button("Apply Old-Game-Safe NVIDIA Settings", 250.0),
                    );
                    if let Some(tip) = nv.controls.apply_hover {
                        apply_resp = apply_resp.on_hover_text(tip);
                    }
                    if let Some(tip) = &nv.controls.apply_disabled_hover {
                        apply_resp = apply_resp.on_disabled_hover_text(tip);
                    }
                    if apply_resp.clicked() {
                        action = Some(Action::ApplyNvidia);
                    }

                    let mut restore_resp = ui.add_enabled(
                        nv.controls.can_restore,
                        theme::secondary_button("Restore Previous Settings", 190.0),
                    );
                    if let Some(tip) = nv.controls.restore_hover {
                        restore_resp = restore_resp.on_hover_text(tip);
                    }
                    if let Some(tip) = &nv.controls.restore_disabled_hover {
                        restore_resp = restore_resp.on_disabled_hover_text(tip);
                    }
                    if restore_resp.clicked() {
                        action = Some(Action::RestoreNvidia);
                    }
                });
            }
            Err(e) => theme::status_line(ui, false, e),
        }
    });

    ui.add_space(12.0);

    // --- Card 2: Stability & Experimental Binary Patches ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_header(
            ui,
            "Executable Stability & Experimental Fixes",
            Some("Optional binary fixes targeting memory limits, stuck Ctrl/Shift mouse-look, and OpenGL context rebuilds during cutscenes and area loads."),
        );

        if let Some(patches) = view.patches {
            for patch in patches {
                let meta = patch.id.meta();
                let st = patch.state;
                let mut on = st.is_applied();

                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let resp = ui.add_enabled(
                            st.is_modifiable(),
                            egui::Checkbox::new(&mut on, RichText::new(meta.name).size(14.0).strong()),
                        );
                        if resp.changed() {
                            action = Some(Action::TogglePatch(patch.id, on));
                        }
                        if meta.experimental {
                            theme::pill(ui, "Experimental", theme::WARN);
                        } else {
                            theme::pill(ui, "Recommended", theme::OK);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::pill(ui, st.label(), theme::state_color(st));
                        });
                    });
                    ui.add_space(3.0);
                    ui.label(RichText::new(meta.explanation).size(12.5).color(theme::MUTED));
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let mut with_suite = patch.included_in_suite;
                        if ui.checkbox(&mut with_suite, "Include in Apply Suite").changed() {
                            action = Some(Action::SetStabilityInSuite(patch.id, with_suite));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::code_pill(ui, meta.addresses);
                        });
                    });
                });
                ui.add_space(6.0);
            }
        } else {
            ui.label(RichText::new("Select a valid Game Installation above to toggle stability patches.").color(theme::MUTED));
        }
    });

    action
}
