//! Unified Binary Patch Inspector, Input Checks, and Screenshot/Crash Diagnostics view.
//!
//! Renders solely from immutable [`DesktopState`] queries and invokes explicit commands after
//! read borrows end, keeping only the OS shell launch to Windows Keyboard Settings here.

use crate::desktop::DesktopState;
use crate::diagnose;
use crate::patch::PatchId;
use crate::ui::theme;
use eframe::egui::{self, RichText};

enum Action {
    TogglePatch(PatchId, bool),
    RefreshDiagnostics,
    OpenKeyboardSettings,
    EnableHudInScreenshots,
    TestWriteAccess,
    InspectCrashes,
}

pub fn show(state: &mut DesktopState, ui: &mut egui::Ui) {
    let Some(action) = render(state, ui) else {
        return;
    };
    match action {
        Action::TogglePatch(id, on) => state.toggle_single_patch(id, on),
        Action::RefreshDiagnostics => state.refresh_diagnostics(),
        Action::OpenKeyboardSettings => {
            let res = diagnose::open_keyboard_settings()
                .map(|()| "Opened Windows Keyboard Settings.".to_string());
            state.record_external_result(res);
        }
        Action::EnableHudInScreenshots => state.enable_hud_in_screenshots(),
        Action::TestWriteAccess => state.test_install_write_access(),
        Action::InspectCrashes => state.inspect_crashes(),
    }
}

fn render(state: &DesktopState, ui: &mut egui::Ui) -> Option<Action> {
    let mut action = None;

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
                if let Some(r) = state.exe_report() {
                    theme::code_pill(ui, &format!("SHA-256: {}…", &r.sha256[..16]));
                }
            });
        });

        if let Some(r) = state.exe_report() {
            theme::sub_card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("all_patches_grid").striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                    ui.label(RichText::new("On").strong().color(theme::GOLD));
                    ui.label(RichText::new("Category").strong().color(theme::GOLD));
                    ui.label(RichText::new("Patch").strong().color(theme::GOLD));
                    ui.label(RichText::new("Status").strong().color(theme::GOLD));
                    ui.label(RichText::new("Virtual Addresses").strong().color(theme::GOLD));
                    ui.end_row();

                    for &id in PatchId::ALL {
                        let meta = id.meta();
                        let st = r.state(id);
                        let mut on = st.is_applied();
                        let resp = ui.add_enabled(st.is_modifiable(), egui::Checkbox::without_text(&mut on));
                        if resp.changed() {
                            action = Some(Action::TogglePatch(id, on));
                        }
                        ui.label(RichText::new(meta.category.label()).size(12.0).color(theme::MUTED));
                        ui.label(RichText::new(meta.name).size(12.5))
                            .on_hover_text(meta.explanation);
                        theme::pill(ui, st.label(), theme::state_color(st));
                        theme::code_pill(ui, meta.addresses);
                        ui.end_row();
                    }
                });
            });
        } else {
            ui.label(
                RichText::new("Select a valid Game Installation above to inspect swkotor.exe.")
                    .color(theme::MUTED),
            );
        }
    });

    ui.add_space(12.0);

    // --- Diagnostics Row Header ---
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("SYSTEM & INSTALLATION DIAGNOSTICS")
                .size(11.0)
                .strong()
                .color(theme::MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("Re-run Checks")
                .on_hover_text("Re-scans running interfering overlays, Windows accessibility/Print Screen settings, and swkotor.ini.")
                .clicked()
            {
                action = Some(Action::RefreshDiagnostics);
            }
        });
    });
    ui.add_space(6.0);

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
                for item in &state.diagnostics().input_checks {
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
                    Some("Detects interfering overlays, checks Game Installation writability, and correlates Windows Event Log crashes with active patches."),
                );
                for item in &state.diagnostics().screenshot_checks {
                    theme::status_line(ui, item.ok, &item.text);
                }
                ui.add_space(8.0);
                let has_valid_install = state.has_valid_install();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Windows Keyboard Settings…")
                        .on_hover_text("Opens Settings → Accessibility → Keyboard to disable Print Screen opening Snipping Tool.")
                        .clicked()
                    {
                        action = Some(Action::OpenKeyboardSettings);
                    }
                    if ui
                        .add_enabled(has_valid_install, egui::Button::new("Enable GUIsInScreenShot=1"))
                        .on_hover_text("Uses KotOR's safer direct framebuffer capture instead of re-rendering the 3D scene.")
                        .clicked()
                    {
                        action = Some(Action::EnableHudInScreenshots);
                    }
                    if ui
                        .add_enabled(has_valid_install, egui::Button::new("Test Folder Write Access"))
                        .clicked()
                    {
                        action = Some(Action::TestWriteAccess);
                    }
                    if ui.button("Inspect Last Windows Crashes").clicked() {
                        action = Some(Action::InspectCrashes);
                    }
                });

                if let Some(result) = state.crash_reports() {
                    ui.add_space(6.0);
                    theme::sub_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match result {
                            Ok(reports) if reports.is_empty() => {
                                theme::status_line(
                                    ui,
                                    true,
                                    "No Application Event Log crashes recorded for swkotor.exe.",
                                );
                            }
                            Ok(reports) => {
                                for report in reports {
                                    theme::status_line(ui, report.is_external_fault(), &report.display_line());
                                }
                            }
                            Err(err) => {
                                theme::status_line(ui, false, err);
                            }
                        }
                    });
                }
            });
        });
    });

    action
}
