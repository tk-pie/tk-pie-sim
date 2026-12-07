//! Virtual-keys panel: the firmware's switches laid out to mirror the real
//! board. Pressing (and holding) a key drives it on the real firmware over
//! cosim — a direct switch drives its GPIO pad, an expander-backed switch sets
//! its bit in the emulated PCA9555 — so press-and-hold exercises real keypress
//! logic. Keys that route through the expander are tied to a "GPIO Expander" box
//! with simplified traces, so the circuit is visible.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};

use tk_pie_sim::board::Switch;
use tk_pie_sim::cosim::EmuSession;

/// Key square side, in px.
const KEY: f32 = 50.0;
/// mm → px.
const SCALE: f32 = 3.0;
/// Padding around the board, in px.
const MARGIN: f32 = 24.0;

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

    // Positions (mm). Every switch in the shipped maps has one; fall back to a
    // simple row for any that doesn't, so the panel still renders.
    let pos_of = |i: usize, sw: &Switch| -> [f32; 2] {
        sw.pos.unwrap_or([i as f32 * 19.0, 0.0])
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (i, sw) in switches.iter().enumerate() {
        let [x, y] = pos_of(i, sw);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }

    let span_x = (max_x - min_x) * SCALE;
    let span_y = (max_y - min_y) * SCALE;
    let has_expander = switches.iter().any(|s| s.is_expander());
    let (box_w, box_h, box_gap) = (150.0, 34.0, 28.0);
    let extra_h = if has_expander { box_gap + box_h } else { 0.0 };
    let width = span_x + KEY + 2.0 * MARGIN;
    let height = span_y + KEY + 2.0 * MARGIN + extra_h;

    let (area, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let origin = area.min;
    let center_of = |p: [f32; 2]| -> Pos2 {
        Pos2::new(
            origin.x + MARGIN + KEY / 2.0 + (p[0] - min_x) * SCALE,
            origin.y + MARGIN + KEY / 2.0 + (p[1] - min_y) * SCALE,
        )
    };

    // --- circuit overlay (painted first, so the keys sit on top) ---
    if has_expander {
        let painter = ui.painter_at(area);
        let trace = Stroke::new(1.5_f32, Color32::from_rgb(70, 95, 120));
        let board_bottom = origin.y + MARGIN + KEY + span_y;
        let box_rect = Rect::from_min_size(
            Pos2::new(origin.x + (width - box_w) / 2.0, board_bottom + box_gap),
            Vec2::new(box_w, box_h),
        );
        let anchor = box_rect.center_top();
        for (i, sw) in switches.iter().enumerate() {
            if sw.is_expander() {
                painter.line_segment([center_of(pos_of(i, sw)), anchor], trace);
            }
        }
        // the box itself, over the trace ends
        painter.rect(
            box_rect,
            4.0,
            Color32::from_gray(38),
            Stroke::new(1.0_f32, Color32::from_rgb(70, 95, 120)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            box_rect.center(),
            Align2::CENTER_CENTER,
            "GPIO Expander",
            FontId::proportional(13.0),
            Color32::from_gray(180),
        );
        // short stub toward the I²C/MCU side
        let stub_a = box_rect.right_center();
        let stub_b = stub_a + Vec2::new(22.0, 0.0);
        painter.line_segment([stub_a, stub_b], trace);
        painter.text(
            stub_b + Vec2::new(4.0, 0.0),
            Align2::LEFT_CENTER,
            "I²C",
            FontId::proportional(11.0),
            Color32::from_gray(150),
        );
    }

    // --- the keys ---
    for (i, sw) in switches.iter().enumerate() {
        let center = center_of(pos_of(i, sw));
        let rect = Rect::from_center_size(center, Vec2::splat(KEY));

        let caption = match (sw.gpio, sw.port, sw.bit) {
            (Some(g), _, _) => format!("{}\nGPIO{}", sw.label, g),
            (None, Some(p), Some(b)) => format!("{}\nP{}_{}", sw.label, p, b),
            _ => format!("#{}", sw.switch_index),
        };
        let fill = if held[i] {
            Color32::from_rgb(70, 110, 90)
        } else {
            Color32::from_gray(50)
        };
        let resp = ui.put(rect, egui::Button::new(caption).fill(fill));

        // Edge-detect hold state -> press / release via the right path.
        let down = resp.is_pointer_button_down_on();
        if down && !held[i] {
            press(session, sw);
            held[i] = true;
        } else if !down && held[i] {
            release(session, sw);
            held[i] = false;
        } else if resp.clicked() && !held[i] {
            // A tap too quick to be sampled as held on any frame still reports
            // clicked(); synthesize a full press+release so it reaches the
            // firmware.
            press(session, sw);
            release(session, sw);
        }
    }

    let _ = label;
}

/// Press a switch by its kind: a direct switch drives its GPIO low, an
/// expander-backed one sets its PCA9555 input bit.
fn press(session: &EmuSession, sw: &Switch) {
    match (sw.gpio, sw.port, sw.bit) {
        (Some(gpio), _, _) => session.press(gpio),
        (None, Some(port), Some(bit)) => session.press_expander(port, bit),
        _ => {}
    }
}

/// Release a switch by its kind.
fn release(session: &EmuSession, sw: &Switch) {
    match (sw.gpio, sw.port, sw.bit) {
        (Some(gpio), _, _) => session.release(gpio),
        (None, Some(port), Some(bit)) => session.release_expander(port, bit),
        _ => {}
    }
}
