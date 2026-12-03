//! The niceview screen panel: reuses the vendored `VirtualDisplay`.

use eframe::egui::{self, Ui};

use crate::virtual_display::VirtualDisplay;

pub fn show(ui: &mut Ui, display: &VirtualDisplay) {
    ui.horizontal(|ui| {
        ui.heading("niceview");
        ui.add_space(8.0);
        ui.weak("160x68 Sharp LCD (placeholder; SPI observer is phase 2)");
    });
    egui::Frame::group(ui.style())
        .fill(egui::Color32::from_rgb(20, 40, 30))
        .show(ui, |ui| {
            display.update(ui);
        });
}
