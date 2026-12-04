//! Headless right-half smoke test: the SIL keypress path for the right half, no
//! GUI. Mirrors `smoke.rs` but boots the right board map + right firmware image.
//!
//! Skips (prints a reason, passes) when esp-emu or the right firmware image is
//! absent. The right image isn't built by default (the esp32 `right` binary is
//! still an unfinished copy of `left`), so point `TK_PIE_FIRMWARE_RIGHT` at a
//! merged right image — or drop it at `firmware/firmware-right.bin` — to exercise
//! this.

mod common;

use std::time::Duration;

use common::{test_gpio, Harness};

#[test]
fn right_keypress_round_trips_after_boot() {
    let Some(h) = Harness::start_half(
        "board.right.json",
        "firmware/firmware-right.bin",
        "TK_PIE_FIRMWARE_RIGHT",
    ) else {
        return; // prerequisites missing: skipped
    };
    let gpio = test_gpio();

    assert!(
        h.wait_for(&["log_level: info"], Duration::from_secs(90))
            .is_some(),
        "firmware never booted"
    );

    h.press(gpio);
    assert!(
        h.wait_for(&["got event", "Press"], Duration::from_secs(30))
            .is_some(),
        "no Press event after press"
    );

    h.release(gpio);
    assert!(
        h.wait_for(&["got event", "Release"], Duration::from_secs(30))
            .is_some(),
        "no Release event after release"
    );
}
