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
    let has_direct = switches.iter().any(|s| s.gpio.is_some());
    let draw_overlay = has_expander || has_direct;
    let (box_w, box_h) = (140.0, 34.0);
    // Room below the key field for the two chip boxes, their trunks, and the
    // I²C link between them.
    let extra_h = if draw_overlay { 44.0 + box_h + 8.0 } else { 0.0 };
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
    //
    // Two chip boxes sit below the key field: expander-backed keys bus into a
    // "GPIO Expander" box, the directly-wired keys bus into a "DFR1075" (the
    // MCU), and the expander links to the MCU over I²C. Each trace leaves a key
    // at the bottom corner nearest its box, steps into the clear vertical gap
    // between columns, drops to a horizontal trunk, then runs to the box — so no
    // segment ever passes behind a key.
    if draw_overlay {
        let painter = ui.painter_at(area);
        let trace = Stroke::new(1.5_f32, Color32::from_rgb(70, 95, 120));
        let board_bottom = origin.y + MARGIN + KEY + span_y;
        let trunk_exp_y = board_bottom + 12.0;
        let box_y = board_bottom + 44.0;

        // Box x from each group's mean key-x, clamped into the panel; if the two
        // would collide, push them to opposite ends. Derived from the data, so
        // the mirrored left/right halves both stay tidy without hard-coding a
        // side.
        let half = KEY / 2.0;
        let centers: Vec<Pos2> = switches
            .iter()
            .enumerate()
            .map(|(i, sw)| center_of(pos_of(i, sw)))
            .collect();
        let (mut exp_sum, mut exp_n, mut dir_sum, mut dir_n) = (0.0, 0.0, 0.0, 0.0);
        for (sw, c) in switches.iter().zip(&centers) {
            if sw.is_expander() {
                exp_sum += c.x;
                exp_n += 1.0;
            } else {
                dir_sum += c.x;
                dir_n += 1.0;
            }
        }
        let lo = origin.x + MARGIN;
        let hi = origin.x + width - MARGIN - box_w;
        let place = |cx: f32| (cx - box_w / 2.0).clamp(lo, hi);
        let exp_cx = if exp_n > 0.0 { exp_sum / exp_n } else { lo };
        let dir_cx = if dir_n > 0.0 { dir_sum / dir_n } else { hi };
        let (mut exp_box_x, mut dir_box_x) = (place(exp_cx), place(dir_cx));
        if has_expander && has_direct && (exp_box_x - dir_box_x).abs() < box_w + 12.0 {
            if exp_cx <= dir_cx {
                exp_box_x = lo;
                dir_box_x = hi;
            } else {
                exp_box_x = hi;
                dir_box_x = lo;
            }
        }
        let exp_box = Rect::from_min_size(Pos2::new(exp_box_x, box_y), Vec2::new(box_w, box_h));
        let dir_box = Rect::from_min_size(Pos2::new(dir_box_x, box_y), Vec2::new(box_w, box_h));

        // Expander keys bus below the whole field into the GPIO Expander box.
        // Direct keys all sit above the thumb cluster, so they bus into a trunk
        // just below their own rows and drop to DFR1075 down a clear lane outside
        // the thumbs — that way no direct riser ever reaches a thumb key.
        let dir_bottom = switches
            .iter()
            .zip(&centers)
            .filter(|(s, _)| s.gpio.is_some())
            .map(|(_, c)| c.y)
            .fold(f32::MIN, f32::max);
        let (dir_min_x, dir_max_x) = switches
            .iter()
            .zip(&centers)
            .filter(|(s, _)| s.gpio.is_some())
            .fold((f32::MAX, f32::MIN), |(lo, hi), (_, c)| (lo.min(c.x), hi.max(c.x)));
        let trunk_dir_y = dir_bottom + half + 8.0;
        let outer_right = dir_cx >= exp_cx;
        let collect_dir_x = if outer_right {
            dir_max_x + 9.5 * SCALE
        } else {
            dir_min_x - 9.5 * SCALE
        };

        // A gap lane is usable for a riser spanning y0..trunk_y only if no other
        // key's body crosses it there — otherwise the riser runs behind that key.
        let blocked = |gap_x: f32, y0: f32, trunk_y: f32| {
            centers
                .iter()
                .any(|c| (c.x - gap_x).abs() < half && c.y > y0 + 1.0 && c.y - half < trunk_y)
        };
        // One key's trace to its trunk: prefer the gap toward `collect_x`, fall
        // back to the other if a key blocks it, then run the trunk to collect_x.
        let route = |center: Pos2, trunk_y: f32, collect_x: f32| {
            let (lg, rg) = (center.x - 9.5 * SCALE, center.x + 9.5 * SCALE);
            let y0 = center.y + half;
            let (lg_ok, rg_ok) = (!blocked(lg, y0, trunk_y), !blocked(rg, y0, trunk_y));
            let left = if collect_x < center.x {
                lg_ok || !rg_ok
            } else {
                !rg_ok && lg_ok
            };
            let gap_x = if left { lg } else { rg };
            let corner = Pos2::new(if left { center.x - half } else { center.x + half }, y0);
            painter.line_segment([corner, Pos2::new(gap_x, y0)], trace);
            painter.line_segment([Pos2::new(gap_x, y0), Pos2::new(gap_x, trunk_y)], trace);
            painter.line_segment([Pos2::new(gap_x, trunk_y), Pos2::new(collect_x, trunk_y)], trace);
        };

        for (sw, &center) in switches.iter().zip(&centers) {
            if sw.is_expander() {
                if has_expander {
                    route(center, trunk_exp_y, exp_box.center().x);
                }
            } else if has_direct {
                route(center, trunk_dir_y, collect_dir_x);
            }
        }
        // Expander trunk drops into the box top; the direct trunk drops down the
        // clear outer lane into the box's side.
        if has_expander {
            painter.line_segment(
                [Pos2::new(exp_box.center().x, trunk_exp_y), exp_box.center_top()],
                trace,
            );
        }
        if has_direct {
            let entry = if outer_right {
                dir_box.right_center()
            } else {
                dir_box.left_center()
            };
            painter.line_segment(
                [Pos2::new(collect_dir_x, trunk_dir_y), Pos2::new(collect_dir_x, entry.y)],
                trace,
            );
            painter.line_segment([Pos2::new(collect_dir_x, entry.y), entry], trace);
        }

        // I²C link between the two chips (boxes share a y, so a straight run).
        let i2c_mid = if has_expander && has_direct {
            let (l, r) = if exp_box.center().x <= dir_box.center().x {
                (exp_box, dir_box)
            } else {
                (dir_box, exp_box)
            };
            let (a, b) = (l.right_center(), r.left_center());
            painter.line_segment([a, b], trace);
            Some(a + (b - a) / 2.0)
        } else {
            None
        };

        // Boxes last, over the trace ends, both drawn the same way.
        let draw_box = |rect: Rect, label: &str| {
            painter.rect(
                rect,
                4.0,
                Color32::from_gray(38),
                Stroke::new(1.0_f32, Color32::from_rgb(70, 95, 120)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(13.0),
                Color32::from_gray(180),
            );
        };
        if has_expander {
            draw_box(exp_box, "GPIO Expander");
        }
        if has_direct {
            draw_box(dir_box, "DFR1075");
        }
        if let Some(mid) = i2c_mid {
            painter.text(
                mid + Vec2::new(0.0, -7.0),
                Align2::CENTER_BOTTOM,
                "I²C",
                FontId::proportional(11.0),
                Color32::from_gray(150),
            );
        }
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
