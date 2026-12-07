//! Shared harness for the SIL integration tests: build a headless `EmuSession`
//! from the environment + `board.left.json`, and expose press/release plus serial
//! waiting. Each test early-returns (printing "skipped") via [`Harness::start`]
//! returning `None` when esp-emu or `firmware/firmware-left.bin` is absent, mirroring
//! the guards the ported Python tests had.

#![allow(dead_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tk_pie_sim::board::Board;
use tk_pie_sim::config::HalfConfig;
use tk_pie_sim::cosim::esp_emu::esp_emu_available;
use tk_pie_sim::cosim::EmuSession;

/// The SIL repo root (the crate directory).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A GPIO that maps to a real switch (default 9 = switch #2, as the Python
/// tests used).
pub fn test_gpio() -> u32 {
    std::env::var("GPIO")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(9)
}

pub struct Harness {
    session: EmuSession,
}

impl Harness {
    /// Start the **left** half, or `None` (test should print "skipped") if the
    /// prerequisites are missing. A thin wrapper over [`Harness::start_half`]
    /// with the left defaults, so the existing left tests are unchanged.
    pub fn start() -> Option<Harness> {
        Self::start_half(
            "board.left.json",
            "firmware/firmware-left.bin",
            "TK_PIE_FIRMWARE",
        )
    }

    /// Start a headless session for one half from the given board map and a
    /// default firmware image, or `None` (test should print "skipped") if the
    /// prerequisites are missing. `firmware_env` names the env var that overrides
    /// the default image (e.g. `TK_PIE_FIRMWARE` / `TK_PIE_FIRMWARE_RIGHT`).
    pub fn start_half(
        board_file: &str,
        firmware_default: &str,
        firmware_env: &str,
    ) -> Option<Harness> {
        let root = repo_root();
        let firmware = std::env::var_os(firmware_env)
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join(firmware_default));
        if !esp_emu_available() {
            eprintln!("skipped: esp-emu not found (set ESP_EMU or install to ~/.local/bin)");
            return None;
        }
        if !firmware.is_file() {
            eprintln!(
                "skipped: no firmware image at {} (build it — see the README \"Build the firmware image\" steps)",
                firmware.display()
            );
            return None;
        }
        let board = Board::from_path(root.join(board_file)).expect("read board map");
        let config = HalfConfig::new(firmware, board); // free cosim port, discover esp-emu
        match EmuSession::start(config) {
            Ok(session) => Some(Harness { session }),
            Err(e) => {
                eprintln!("skipped: failed to launch esp-emu: {e}");
                None
            }
        }
    }

    pub fn press(&self, gpio: u32) {
        self.session.press(gpio);
    }

    pub fn release(&self, gpio: u32) {
        self.session.release(gpio);
    }

    /// Press an expander-backed switch at `port`/`bit`.
    pub fn press_expander(&self, port: u8, bit: u8) {
        self.session.press_expander(port, bit);
    }

    /// Release an expander-backed switch at `port`/`bit`.
    pub fn release_expander(&self, port: u8, bit: u8) {
        self.session.release_expander(port, bit);
    }

    /// Whether the firmware has addressed the GPIO expander over I²C at least
    /// once (so a test can tell "firmware doesn't use it yet" from "no event").
    pub fn expander_addressed(&self) -> bool {
        self.session.shared.lock().unwrap().expander_addressed
    }

    /// Discard the serial backlog so stale lines don't satisfy a later wait.
    pub fn discard(&self) {
        self.session.shared.lock().unwrap().log.clear();
    }

    /// Wait up to `timeout` for a console line containing every one of
    /// `needles`. Returns the elapsed time when found, else `None`.
    pub fn wait_for(&self, needles: &[&str], timeout: Duration) -> Option<f64> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            {
                let s = self.session.shared.lock().unwrap();
                for line in &s.log {
                    if needles.iter().all(|n| line.contains(n)) {
                        return Some(start.elapsed().as_secs_f64());
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// Sleep `dur`, letting the emulator settle (serial keeps buffering).
    pub fn settle(&self, dur: Duration) {
        std::thread::sleep(dur);
    }

    /// Wait up to `timeout` for the cosim SPI observer to decode a niceview
    /// frame from the firmware's writes. Returns the elapsed time when one
    /// arrives, else `None`.
    pub fn wait_for_screen(&self, timeout: Duration) -> Option<f64> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.session.shared.lock().unwrap().screen.is_some() {
                return Some(start.elapsed().as_secs_f64());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}
