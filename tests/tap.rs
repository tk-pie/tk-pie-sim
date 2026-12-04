//! Regression test for the missed-tap bug.
//!
//! A quick tap (release right after press) used to be lost: both edges were
//! stamped at the same coarse heartbeat time (esp-emu heartbeats ~every 50 ms),
//! so the low pulse had zero width and the firmware's falling-edge interrupt
//! never fired. The session now stamps edges at a wall-extrapolated,
//! strictly-increasing emulated time (spaced ≥ 2 ms), so even a back-to-back
//! press+release is a real pulse. Ported from the deleted `tests/tap_test.py`.
//!
//! Fires several taps with no deliberate gap after the emulator is idle and
//! asserts each produces a Press and a Release. It would FAIL if the
//! edge-stamping were reverted to the coarse heartbeat time. Skips when
//! prerequisites are absent.

mod common;

use std::time::Duration;

use common::{test_gpio, Harness};

const IDLE_WAIT: Duration = Duration::from_secs(12);
const EVENT_BUDGET: Duration = Duration::from_secs(3);
const TAPS: usize = 3;

#[test]
fn fast_taps_are_not_lost() {
    let Some(h) = Harness::start() else {
        return; // prerequisites missing: skipped
    };
    let gpio = test_gpio();

    assert!(
        h.wait_for(&["log_level: info"], Duration::from_secs(90))
            .is_some(),
        "firmware never booted"
    );

    // Settle to idle, discarding startup chatter.
    h.settle(IDLE_WAIT);

    for n in 0..TAPS {
        h.discard();
        // A fast tap: press then release with no gap, as a quick UI click would.
        h.press(gpio);
        h.release(gpio);

        let got_press = h.wait_for(&["got event", "Press"], EVENT_BUDGET).is_some();
        let got_release = h.wait_for(&["got event", "Release"], EVENT_BUDGET).is_some();
        assert!(
            got_press && got_release,
            "tap {} lost (press={got_press} release={got_release}) — bug reproduced",
            n + 1
        );
        h.settle(Duration::from_millis(500));
    }
}
