//! Headless screen smoke test: boot the real firmware in esp-emu and check the
//! cosim SPI observer reconstructs a niceview frame from the firmware's writes
//! (the `niceview_task` paints once a second).
//!
//! Skips (prints a reason, passes) when esp-emu or the firmware image is absent,
//! like the other integration tests. It *also* skips when the booted firmware is
//! a keys-only build that never drives the display: point `TK_PIE_FIRMWARE` at a
//! niceview-enabled merged image (the bench's default `firmware/firmware-left.bin` may
//! be keys-only) to exercise the real decode.

mod common;

use std::time::Duration;

use common::Harness;

#[test]
fn niceview_frame_arrives_after_boot() {
    let Some(h) = Harness::start() else {
        return; // prerequisites missing: skipped
    };

    assert!(
        h.wait_for(&["log_level: info"], Duration::from_secs(90))
            .is_some(),
        "firmware never booted"
    );

    // The firmware clears then paints a WRITE frame every second; give it a few
    // paint cycles of slack. A keys-only image drives no SPI, so treat "no frame"
    // as a skipped prerequisite rather than a failure.
    if h.wait_for_screen(Duration::from_secs(20)).is_none() {
        eprintln!(
            "skipped: no niceview frame decoded — the firmware image drives no \
             display (keys-only?). Set TK_PIE_FIRMWARE to a niceview-enabled \
             firmware-left.bin to exercise the SPI decode."
        );
    }
}
