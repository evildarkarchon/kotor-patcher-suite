//! Stability, NVIDIA OpenGL Profile, and Experimental Executable Fixes view.

use crate::nvidia;
use crate::patch::{self, PatchId};
use crate::prefs;
use crate::ui::theme;
use crate::ui::{Note, SuiteApp};
use eframe::egui::{self, RichText};

pub fn show(app: &mut SuiteApp, ui: &mut egui::Ui) {
    // --- Card 1: NVIDIA OpenGL Driver Profile ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::section_header(
                    ui,
                    "NVIDIA Driver Profile (swkotor.exe)",
                    Some("Per-program OpenGL settings applied via NVAPI DRS — identical to NVIDIA Control Panel Program Settings. Previous values are saved for one-click restore."),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if let Some(Ok(st)) = &app.nvidia {
                    if st.is_safe() {
                        theme::pill(ui, "Old-Game Safe", theme::OK);
                    } else {
                        theme::pill(ui, "Needs Tuning", theme::WARN);
                    }
                }
            });
        });

        let mut refresh_nv = false;
        match &app.nvidia {
            Some(Ok(st)) => {
                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for (label, ok, val, id_hex) in [
                        (
                            "Threaded optimization",
                            st.threaded == Some(2),
                            nvidia::describe(nvidia::THREADED_OPTIMIZATION, st.threaded),
                            "0x20C1221E",
                        ),
                        (
                            "Vulkan/OpenGL present method",
                            st.present == Some(0),
                            nvidia::describe(nvidia::PRESENT_METHOD, st.present),
                            "0x20D690F8",
                        ),
                    ] {
                        ui.horizontal(|ui| {
                            ui.add_sized([230.0, 22.0], egui::Label::new(RichText::new(label).strong()));
                            let (glyph, col) = if ok { ("●", theme::OK) } else { ("▲", theme::WARN) };
                            ui.label(RichText::new(glyph).size(12.0).color(col));
                            ui.label(RichText::new(val).size(13.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                theme::code_pill(ui, id_hex);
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

                ui.add_space(8.0);
                let is_safe = st.is_safe();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!is_safe, theme::primary_button("Apply Old-Game-Safe NVIDIA Settings", 250.0))
                        .clicked()
                    {
                        app.push_result(nvidia::make_safe());
                        refresh_nv = true;
                    }
                    if ui
                        .add_enabled(prefs::has_nvidia_undo(), theme::secondary_button("Restore Previous Settings", 190.0))
                        .clicked()
                    {
                        app.push_result(nvidia::put_back());
                        refresh_nv = true;
                    }
                });
            }
            Some(Err(e)) => theme::status_line(ui, false, e),
            None => {}
        }
        if refresh_nv {
            app.nvidia = Some(nvidia::read_status());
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
            for &id in patch::STABILITY_PATCH_IDS {
                let def = patch::definition(id);
                let st = r.state(id);
                let mut on = st.is_applied();

                theme::sub_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let resp = ui.add_enabled(
                            st.is_modifiable(),
                            egui::Checkbox::new(&mut on, RichText::new(def.name).size(14.0).strong()),
                        );
                        if resp.changed() {
                            pending_toggle = Some((id, on));
                        }
                        if def.experimental {
                            theme::pill(ui, "Experimental", theme::WARN);
                        } else {
                            theme::pill(ui, "Recommended", theme::OK);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::pill(ui, st.label(), theme::state_color(st));
                        });
                    });
                    ui.add_space(3.0);
                    ui.label(RichText::new(def.explanation).size(12.5).color(theme::MUTED));
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let mut with_suite = app.play_with.iter().any(|s| s == def.slug);
                        if ui.checkbox(&mut with_suite, "Include in Apply Suite").changed() {
                            app.play_with.retain(|s| s != def.slug);
                            if with_suite {
                                app.play_with.push(def.slug.to_string());
                            }
                            play_with_changed = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::code_pill(ui, &def.addresses());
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
