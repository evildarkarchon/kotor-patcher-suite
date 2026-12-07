//! Unified Binary Patch Inspector, Input Checks, and Screenshot/Crash Diagnostics view.

use crate::diagnose;
use crate::ini;
use crate::patch::{self, PatchId};
use crate::prefs;
use crate::ui::theme;
use crate::ui::{Note, SuiteApp};
use eframe::egui::{self, RichText};

pub fn show(app: &mut SuiteApp, ui: &mut egui::Ui) {
    // --- Card 1: Complete Binary Patch Table ---
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::section_header(
                    ui,
                    "Unified Binary Patch Inspector",
                    Some("All 8 binary patches verified byte-for-byte with non-overlapping .text code caves (0x73cf00–0x73cfb0) and automatic PE checksum updates."),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if let Some(Ok(r)) = &app.report {
                    theme::code_pill(ui, &format!("SHA-256: {}…", &r.sha256[..16]));
                }
            });
        });

        let mut pending_toggle: Option<(PatchId, bool)> = None;
        if let Some(Ok(r)) = &app.report {
            theme::sub_card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("all_patches_grid").striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                    ui.label(RichText::new("On").strong().color(theme::GOLD));
                    ui.label(RichText::new("Category").strong().color(theme::GOLD));
                    ui.label(RichText::new("Patch").strong().color(theme::GOLD));
                    ui.label(RichText::new("Status").strong().color(theme::GOLD));
                    ui.label(RichText::new("Virtual Addresses").strong().color(theme::GOLD));
                    ui.end_row();

                    for &id in patch::ALL_PATCH_IDS {
                        let def = patch::definition(id);
                        let st = r.state(id);
                        let mut on = st.is_applied();
                        let resp = ui.add_enabled(st.is_modifiable(), egui::Checkbox::without_text(&mut on));
                        if resp.changed() {
                            pending_toggle = Some((id, on));
                        }
                        ui.label(RichText::new(def.category.label()).size(12.0).color(theme::MUTED));
                        ui.label(RichText::new(def.name).size(12.5))
                            .on_hover_text(def.explanation);
                        theme::pill(ui, st.label(), theme::state_color(st));
                        theme::code_pill(ui, &def.addresses());
                        ui.end_row();
                    }
                });
            });
        } else {
            ui.label(RichText::new("Select a valid KotOR folder above to inspect swkotor.exe.").color(theme::MUTED));
        }
        if let Some((id, on)) = pending_toggle {
            app.toggle_single_patch(id, on);
        }
    });

    ui.add_space(12.0);

    // --- Two-column Diagnostics Row ---
    ui.columns(2, |cols| {
        // Left column: Keyboard & Mouse-Look
        cols[0].vertical(|ui| {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                theme::section_header(
                    ui,
                    "Keyboard & Mouse-Look Check",
                    Some("DirectInput foreground mode only receives keys while KotOR has focus."),
                );
                for item in diagnose::mouse_look_check(&app.ini_path()) {
                    theme::status_line(ui, item.ok, &item.text);
                }
                for item in diagnose::keyboard_check() {
                    theme::status_line(ui, item.ok, &item.text);
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Tip: If mouse-look sticks after Alt-Tab, enable \"Release held Ctrl/Shift keys\" in the Stability tab or tap both Ctrl keys.")
                        .size(11.5)
                        .color(theme::MUTED),
                );
            });
        });

        // Right column: Screenshots & Crash Log
        cols[1].vertical(|ui| {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                theme::section_header(
                    ui,
                    "Screenshot & Crash Diagnostics",
                    Some("Detects Windows capture hooks, checks folder writability, and correlates Windows Event Log crashes with active patches."),
                );
                for item in &app.crash_items {
                    theme::status_line(ui, item.ok, &item.text);
                }
                ui.add_space(8.0);
                let ready = matches!(&app.report, Some(Ok(_)));
                ui.add_enabled_ui(ready, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Windows Keyboard Settings…")
                            .on_hover_text("Opens Settings → Accessibility → Keyboard to disable Print Screen opening Snipping Tool.")
                            .clicked()
                        {
                            app.crash_notes = vec![match diagnose::open_keyboard_settings() {
                                Ok(()) => Note {
                                    ok: true,
                                    text: "Opened Windows Keyboard Settings.".into(),
                                },
                                Err(e) => Note { ok: false, text: e },
                            }];
                        }
                        if ui
                            .button("Enable GUIsInScreenShot=1")
                            .on_hover_text("Uses KotOR's safer direct framebuffer capture instead of re-rendering the 3D scene.")
                            .clicked()
                        {
                            let r = ini::save_key(&app.ini_path(), "Game Options", "GUIsInScreenShot", "1");
                            app.crash_notes = vec![crate::ui::note(r)];
                            app.run_quick_check();
                        }
                        if ui.button("Test Folder Write Access").clicked() {
                            app.crash_notes = vec![match diagnose::folder_writable(&app.game_root()) {
                                Ok(()) => Note {
                                    ok: true,
                                    text: "Game folder is writable — TGA screenshot saves are allowed.".into(),
                                },
                                Err(e) => Note {
                                    ok: false,
                                    text: format!("Cannot write files in game folder ({e}); check Windows Controlled Folder Access."),
                                },
                            }];
                        }
                        if ui.button("Inspect Last Windows Crashes").clicked() {
                            app.crash_notes = query_crashes();
                        }
                    });
                });

                if !app.crash_notes.is_empty() {
                    ui.add_space(6.0);
                    theme::sub_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for n in &app.crash_notes {
                            theme::status_line(ui, n.ok, &n.text);
                        }
                    });
                }
            });
        });
    });
}

fn query_crashes() -> Vec<Note> {
    match diagnose::last_game_crashes(5) {
        Ok(list) if list.is_empty() => vec![Note {
            ok: true,
            text: "No Application Event Log crashes recorded for swkotor.exe.".into(),
        }],
        Ok(list) => {
            let all = list.clone();
            list.into_iter()
                .map(|(when, module, offset)| {
                    let same = all.iter().filter(|(w, m, o)| *w != when && *m == module && *o == offset).count();
                    let in_game = module.eq_ignore_ascii_case("swkotor.exe");
                    let whose = if in_game {
                        "inside swkotor.exe".to_string()
                    } else if module.to_ascii_lowercase().starts_with("nvogl") {
                        format!("inside {module} (NVIDIA OpenGL driver)")
                    } else {
                        format!("inside {module}")
                    };
                    let mut text = format!("{when}: fault {whose} @ {offset}.");
                    if same > 0 {
                        text.push_str(&format!(" Matches {same} other crash(es)."));
                    }
                    match prefs::state_at(&when) {
                        Some(st) => text.push_str(&format!(" Active at time: {st}.")),
                        None => text.push_str(" (Prior to suite history.)"),
                    }
                    Note { ok: !in_game, text }
                })
                .collect()
        }
        Err(e) => vec![Note { ok: false, text: e }],
    }
}
