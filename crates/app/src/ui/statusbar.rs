//! Bottom status bar.

use eframe::egui;

use super::App;

pub struct Statusbar;

impl Statusbar {
    pub fn show(app: &mut App, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let tab = app.active_tab.and_then(|i| app.tabs.get(i));
            let state_label = tab.map_or("no console", |t| t.console.state.label());
            ui.label(format!("State: {state_label}"));
            ui.separator();
            if let Some(tab) = tab {
                let label = if tab
                    .console
                    .guest_profile
                    .as_ref()
                    .is_some_and(|p| p.scope == crate::guest_profiles::ProfileScope::Standalone)
                {
                    "Server"
                } else {
                    "VM"
                };
                ui.label(format!("{label}: {}", tab.console.display_name()));
                ui.separator();
                ui.label(format!("Updates: {}", tab.console.updates));
                ui.separator();
                if tab.console.terminal.is_none() {
                    ui.label(format!("FPS: {:.1}", tab.console.fps));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                quality_icon(ui, tab.map(|tab| &tab.console));
                ui.separator();
                ui.label(&app.status);
            });
        });
    }
}

fn quality_icon(ui: &mut egui::Ui, console: Option<&crate::console::ConsoleTab>) {
    use crate::{console::ConsoleState, quality::Rating};
    let connected = console.is_some_and(|c| c.state == ConsoleState::Connected);
    let snapshot = console.map(|c| c.quality.snapshot(std::time::Instant::now()));
    let rating = snapshot
        .as_ref()
        .filter(|_| connected)
        .map_or(Rating::Measuring, |s| s.rating);
    let label = if !connected {
        "No connection"
    } else {
        rating.label()
    };
    let color = match rating {
        Rating::Excellent | Rating::Good => egui::Color32::from_rgb(67, 174, 85),
        Rating::Fair => egui::Color32::from_rgb(235, 148, 41),
        Rating::Poor => egui::Color32::from_rgb(220, 65, 65),
        Rating::Measuring => ui.visuals().weak_text_color(),
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(30.0, 20.0), egui::Sense::hover());
    for bar in 0..4 {
        let height = 5.0 + bar as f32 * 4.0;
        let shape = egui::Rect::from_min_size(
            egui::pos2(rect.left() + bar as f32 * 7.0, rect.bottom() - height),
            egui::vec2(5.0, height),
        );
        ui.painter().rect_filled(
            shape,
            1.0,
            if bar < rating.bars() {
                color
            } else {
                egui::Color32::from_gray(if ui.visuals().dark_mode { 80 } else { 170 })
            },
        );
    }
    let mut tooltip = format!("Connection quality: {label}");
    if let Some(sample) = snapshot.filter(|_| connected) {
        if let Some(mean) = sample.mean_ms {
            tooltip.push_str(&format!(
                "\nTCP/proxy connection check: {mean:.0} ms\nVariation: {:.0} ms",
                sample.variation_ms
            ));
        }
        tooltip.push_str(&format!(
            "\nFailed checks: {} / {}",
            sample.failed, sample.total
        ));
        tooltip.push_str("\nChecks every 10 seconds; 3-second timeout.\nMeasures service-path responsiveness, not throughput or video frame rate.");
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            format!("Connection quality: {label}, {} of 4 bars", rating.bars()),
        )
    });
    response.on_hover_text(tooltip);
}
