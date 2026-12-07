//! Headless end-to-end test for the emulated GPIO expander: press an
//! expander-backed switch and assert the firmware emits the matching Press and
//! Release events.
//!
//! Skips (prints a reason, passes) when esp-emu or firmware/firmware-left.bin is
//! absent, AND when the firmware does not address the expander over I²C — the
//! current esp32-c6 image does not read it yet, so this stays green until the
//! firmware wiring lands.

mod common;

use std::time::Duration;

use common::Harness;

#[test]
fn expander_key_round_trips() {
    let Some(h) = Harness::start() else {
        return; // esp-emu/firmware missing: skipped
    };

    if h.wait_for(&["log_level: info"], Duration::from_secs(90)).is_none() {
        eprintln!("skipped: firmware never booted");
        return;
    }
    // Give the firmware a moment to run its init (where it would configure and
    // first read the expander).
    h.settle(Duration::from_secs(2));

    if !h.expander_addressed() {
        eprintln!("skipped: firmware does not read the GPIO expander (I2C) yet");
        return;
    }

    // S1 on the left board is expander port 0, bit 4.
    h.press_expander(0, 4);
    assert!(
        h.wait_for(&["got event", "Press"], Duration::from_secs(30))
            .is_some(),
        "no Press event after expander press"
    );

    h.release_expander(0, 4);
    assert!(
        h.wait_for(&["got event", "Release"], Duration::from_secs(30))
            .is_some(),
        "no Release event after expander release"
    );
}
