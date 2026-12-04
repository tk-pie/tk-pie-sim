//! Regression test for the idle-keypress latency bug.
//!
//! When idle, esp-emu "stands still" and sends no cosim frames. The original
//! (pre-fix) relay only applied presses inside its frame loop, so a press onto an
//! idle keyboard waited seconds (or never arrived). The session now holds the
//! clock, paces it, and drives edges immediately — so an idle press registers in
//! tens of ms. This asserts an idle Press/Release each round-trips within a short
//! wall-clock budget. Ported from the deleted `tests/idle_latency_test.py`.
//!
//! It would FAIL if clock-holding/immediate-drive were reverted (the press would
//! not surface within the budget). Skips when prerequisites are absent.

mod common;

use std::time::Duration;

use common::{test_gpio, Harness};

const IDLE_WAIT: Duration = Duration::from_secs(12);
const EDGE_BUDGET: Duration = Duration::from_secs(3);

#[test]
fn idle_keypress_is_prompt() {
    let Some(h) = Harness::start() else {
        return; // prerequisites missing: skipped
    };
    let gpio = test_gpio();

    // 1. Wait for boot.
    assert!(
        h.wait_for(&["log_level: info"], Duration::from_secs(90))
            .is_some(),
        "firmware never booted"
    );

    // 2. Let the emulator settle into standing-still, then drop startup chatter
    //    so stale lines don't satisfy the asserts.
    h.settle(IDLE_WAIT);
    h.discard();

    // 3. Press onto the idle keyboard; the Press event must come back promptly.
    h.press(gpio);
    let dt = h.wait_for(&["got event", "Press"], EDGE_BUDGET);
    assert!(
        dt.is_some(),
        "idle Press not seen within {:?} (bug reproduced)",
        EDGE_BUDGET
    );

    // 4. Release likewise.
    h.discard();
    h.release(gpio);
    assert!(
        h.wait_for(&["got event", "Release"], EDGE_BUDGET).is_some(),
        "idle Release not seen within {:?}",
        EDGE_BUDGET
    );
}
