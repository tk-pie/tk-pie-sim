//! Event-log panel: the live firmware console, streamed straight from esp-emu's
//! stdout by the cosim session. Lines that look like key events are highlighted.

use eframe::egui::{self, Color32, Ui};

use tk_pie_sim::cosim::EmuSession;

/// Render the firmware console for one half. `label` names the half ("left" /
/// "right") so the heading and the scroll-area id are distinct per column.
pub fn show(ui: &mut Ui, session: Option<&EmuSession>, label: &str) {
    ui.horizontal(|ui| {
        ui.heading(format!("{label} console"));
        ui.add_space(8.0);
        ui.weak("esp-println over USB-Serial/JTAG");
    });

    let Some(session) = session else {
        ui.weak("emulator not running");
        return;
    };

    let lines: Vec<String> = {
        let s = session.shared.lock().unwrap();
        s.log.iter().cloned().collect()
    };

    egui::ScrollArea::vertical()
        .id_salt(label)
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for line in &lines {
                let color = if line.contains("got event") || line.contains("SwitchPress") {
                    Color32::from_rgb(120, 210, 140)
                } else if line.contains("ChangeLayer") {
                    Color32::from_rgb(140, 170, 230)
                } else if line.contains("ERROR") || line.contains("panic") {
                    Color32::from_rgb(230, 120, 110)
                } else if line.contains("WARN") {
                    Color32::from_rgb(220, 190, 110)
                } else {
                    Color32::from_gray(190)
                };
                ui.label(egui::RichText::new(line).monospace().color(color));
            }
        });
}
