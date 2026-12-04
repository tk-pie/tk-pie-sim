//! Headless end-to-end smoke test: the SIL keypress path, no GUI.
//!
//! Boots the real firmware in esp-emu, presses a switch GPIO shortly after boot,
//! and asserts the firmware emits the matching Press and Release events on its
//! console. Ported from the deleted `tests/smoke_test.py`.
//!
//! Skips (prints a reason, passes) when esp-emu or firmware/firmware-left.bin is absent.

mod common;

use std::time::Duration;

use common::{test_gpio, Harness};

#[test]
fn keypress_round_trips_after_boot() {
    let Some(h) = Harness::start() else {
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
