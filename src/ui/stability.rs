//! Stability, NVIDIA OpenGL Profile, and Experimental Executable Fixes view.

use crate::nvidia::UndoState;
use crate::patch::PatchId;
use crate::prefs;
use crate::ui::theme;
use crate::ui::{Note, SuiteApp};
use eframe::egui::{self, RichText};

enum NvidiaAction {
    Apply,
    Restore,
}

pub fn show(app: &mut SuiteApp, ui: &mut egui::Ui) {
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
                if let Some(Ok(st)) = &app.nvidia_status {
                    if st.is_safe() {
                        theme::pill(ui, "Old-Game Safe", theme::OK);
                    } else {
                        theme::pill(ui, "Needs Tuning", theme::WARN);
                    }
                }
            });
        });

        let mut action: Option<NvidiaAction> = None;
        match &app.nvidia_status {
            Some(Ok(st)) => {
                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for setting in &st.settings {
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
                    if !st.has_profile {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("No driver profile exists for swkotor.exe yet; one will be created when you apply safe settings.")
                                .size(12.0)
                                .color(theme::MUTED),
                        );
                    }
                });

                struct UndoControls {
                    corrupt_banner: Option<String>,
                    can_apply: bool,
                    can_restore: bool,
                    apply_hover: Option<&'static str>,
                    apply_disabled_hover: Option<String>,
                    restore_hover: Option<&'static str>,
                    restore_disabled_hover: Option<String>,
                }

                let is_safe = st.is_safe();
                let controls = match &st.undo {
                    UndoState::None => UndoControls {
                        corrupt_banner: None,
                        can_apply: !is_safe,
                        can_restore: false,
                        apply_hover: Some(
                            "Applies old-game-safe OpenGL settings for swkotor.exe and saves a Driver Undo Snapshot first.",
                        ),
                        apply_disabled_hover: is_safe.then(|| {
                            "NVIDIA Driver Profile already has old-game-safe settings applied.".to_string()
                        }),
                        restore_hover: None,
                        restore_disabled_hover: Some(
                            "No Driver Undo Snapshot is saved yet. Apply safe settings first to capture your current values."
                                .to_string(),
                        ),
                    },
                    UndoState::Available => UndoControls {
                        corrupt_banner: None,
                        can_apply: !is_safe,
                        can_restore: true,
                        apply_hover: Some(
                            "Applies old-game-safe OpenGL settings for swkotor.exe while preserving your existing Driver Undo Snapshot.",
                        ),
                        apply_disabled_hover: is_safe.then(|| {
                            "NVIDIA Driver Profile already has old-game-safe settings applied.".to_string()
                        }),
                        restore_hover: Some(
                            "Restores your prior swkotor.exe NVIDIA Driver Profile settings from the saved Driver Undo Snapshot.",
                        ),
                        restore_disabled_hover: None,
                    },
                    UndoState::Corrupt { path, reason } => UndoControls {
                        corrupt_banner: Some(format!(
                            "Corrupt Driver Undo Snapshot at {} ({reason}). Inspect or remove this file, then click Refresh or re-open this tab before applying or restoring NVIDIA settings.",
                            path.display()
                        )),
                        can_apply: false,
                        can_restore: false,
                        apply_hover: None,
                        apply_disabled_hover: Some(format!(
                            "Disabled because the Driver Undo Snapshot at {} is corrupt. Inspect or remove it before applying NVIDIA settings.",
                            path.display()
                        )),
                        restore_hover: None,
                        restore_disabled_hover: Some(format!(
                            "Disabled because the Driver Undo Snapshot at {} is corrupt. Inspect or remove it before restoring NVIDIA settings.",
                            path.display()
                        )),
                    },
                };

                if let Some(banner) = &controls.corrupt_banner {
                    ui.add_space(6.0);
                    theme::status_line(ui, false, banner);
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let mut apply_resp = ui.add_enabled(
                        controls.can_apply,
                        theme::primary_button("Apply Old-Game-Safe NVIDIA Settings", 250.0),
                    );
                    if let Some(tip) = controls.apply_hover {
                        apply_resp = apply_resp.on_hover_text(tip);
                    }
                    if let Some(tip) = controls.apply_disabled_hover {
                        apply_resp = apply_resp.on_disabled_hover_text(tip);
                    }
                    if apply_resp.clicked() {
                        action = Some(NvidiaAction::Apply);
                    }

                    let mut restore_resp = ui.add_enabled(
                        controls.can_restore,
                        theme::secondary_button("Restore Previous Settings", 190.0),
                    );
                    if let Some(tip) = controls.restore_hover {
                        restore_resp = restore_resp.on_hover_text(tip);
                    }
                    if let Some(tip) = controls.restore_disabled_hover {
                        restore_resp = restore_resp.on_disabled_hover_text(tip);
                    }
                    if restore_resp.clicked() {
                        action = Some(NvidiaAction::Restore);
                    }
                });
            }
            Some(Err(e)) => theme::status_line(ui, false, e),
            None => {}
        }

        match action {
            Some(NvidiaAction::Apply) => app.apply_nvidia_safe(),
            Some(NvidiaAction::Restore) => app.restore_nvidia(),
            None => {}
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

        let mut pending_toggle: Option<(PatchId, bool)> = None;
        let mut play_with_changed = false;

        if let Some(Ok(r)) = &app.report {
            for &id in PatchId::STABILITY {
                let meta = id.meta();
                let st = r.state(id);
                let mut on = st.is_applied();

                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let resp = ui.add_enabled(
                            st.is_modifiable(),
                            egui::Checkbox::new(&mut on, RichText::new(meta.name).size(14.0).strong()),
                        );
                        if resp.changed() {
                            pending_toggle = Some((id, on));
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
                        let mut with_suite = app.play_with.iter().any(|s| s == meta.slug);
                        if ui.checkbox(&mut with_suite, "Include in Apply Suite").changed() {
                            app.play_with.retain(|s| s != meta.slug);
                            if with_suite {
                                app.play_with.push(meta.slug.to_string());
                            }
                            play_with_changed = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::code_pill(ui, meta.addresses);
                        });
                    });
                });
                ui.add_space(6.0);
            }
        } else {
            ui.label(RichText::new("Select a valid KotOR folder above to toggle stability patches.").color(theme::MUTED));
        }

        if let Some((id, on)) = pending_toggle {
            app.toggle_single_patch(id, on);
        }
        if play_with_changed {
            app.activity_notes = vec![match prefs::save_play_with(&app.play_with) {
                Ok(()) if app.play_with.is_empty() => Note {
                    ok: true,
                    text: "Apply Suite will leave optional stability patches as currently set.".into(),
                },
                Ok(()) => Note {
                    ok: true,
                    text: format!("Apply Suite will also enable: {}.", app.play_with.join(", ")),
                },
                Err(e) => Note { ok: false, text: e },
            }];
        }
    });
}
