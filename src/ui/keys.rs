//! Virtual-keys panel: a clickable grid of the firmware's switches. Pressing
//! (and holding) a key drives the mapped GPIO on the real firmware over cosim,
//! so press-and-hold exercises mod-tap timing against real keypress logic.

use eframe::egui::{self, Ui};

use tk_pie_sim::board::Switch;
use tk_pie_sim::cosim::EmuSession;

const KEY_SIZE: f32 = 64.0;

pub fn show(ui: &mut Ui, session: Option<&EmuSession>, held: &mut Vec<bool>, label: &str) {
    ui.horizontal(|ui| {
        ui.heading("keys");
        ui.add_space(8.0);
        ui.weak("click-hold to press; release to let go");
    });

    let Some(session) = session else {
        ui.weak("emulator not running");
        return;
    };

    // Snapshot switch metadata (known up front from board.json).
    let switches: Vec<Switch> = {
        let s = session.shared.lock().unwrap();
        s.switches.clone()
    };

    if switches.is_empty() {
        ui.weak("no switches in board map");
        return;
    }

    if held.len() != switches.len() {
        held.clear();
        held.resize(switches.len(), false);
    }

    // Lay the keys out by their board coord (row, col); fall back to a row.
    let max_col = switches
        .iter()
        .map(|s| s.coord.first().copied().unwrap_or(0))
        .max()
        .unwrap_or(0);

    egui::Grid::new(("keys_grid", label))
        .spacing([8.0, 8.0])
        .show(ui, |ui| {
            // layout is currently a single row of 6; this still works if coords grow.
            let mut current_row = switches
                .first()
                .and_then(|s| s.coord.get(1).copied())
                .unwrap_or(0);
            for (i, sw) in switches.iter().enumerate() {
                let row = sw.coord.get(1).copied().unwrap_or(0);
                if row != current_row {
                    ui.end_row();
                    current_row = row;
                }
                // Expander-backed keys are wired in Task 5; skip them here so the
                // 6 direct keys keep working meanwhile.
                let Some(gpio) = sw.gpio else {
                    continue;
                };
                let label = if sw.label.is_empty() {
                    format!("#{}", sw.switch_index)
                } else {
                    format!("{}\nGPIO{}", sw.label, gpio)
                };
                let btn = egui::Button::new(label)
                    .min_size(egui::vec2(KEY_SIZE, KEY_SIZE))
                    .fill(if held[i] {
                        egui::Color32::from_rgb(70, 110, 90)
                    } else {
                        egui::Color32::from_gray(50)
                    });
                let resp = ui.add(btn);

                // Edge-detect hold state -> press / release on the real pin.
                let down = resp.is_pointer_button_down_on();
                if down && !held[i] {
                    session.press(gpio);
                    held[i] = true;
                } else if !down && held[i] {
                    session.release(gpio);
                    held[i] = false;
                } else if resp.clicked() && !held[i] {
                    // A tap too quick to be sampled as held on any frame (press
                    // and release both fell between two repaints) still reports
                    // clicked(); synthesize a full press+release so it reaches
                    // the firmware. The session spaces the two edges in emulated
                    // time, so this registers as a real keypress.
                    session.press(gpio);
                    session.release(gpio);
                }
            }
            ui.end_row();
            let _ = max_col;
        });
}
