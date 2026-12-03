//! Shared harness for the SIL integration tests: build a headless `EmuSession`
//! from the environment + `board.json`, and expose press/release plus serial
//! waiting. Each test early-returns (printing "skipped") via [`Harness::start`]
//! returning `None` when esp-emu or `firmware/merged.bin` is absent, mirroring
//! the guards the ported Python tests had.

#![allow(dead_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tk_pie_bench::board::Board;
use tk_pie_bench::cosim::session::esp_emu_available;
use tk_pie_bench::cosim::{Config, EmuSession};

/// The SIL repo root (one level above the `bench` crate).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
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
    /// Start a headless session, or `None` (test should print "skipped") if the
    /// prerequisites are missing.
    pub fn start() -> Option<Harness> {
        let root = repo_root();
        // Default to firmware/merged.bin; TK_PIE_FIRMWARE overrides it (e.g. to
        // point at a niceview-enabled image for the screen test).
        let firmware = std::env::var_os("TK_PIE_FIRMWARE")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("firmware/merged.bin"));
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
        let board = Board::from_path(root.join("board.json")).expect("read board.json");
        let config = Config::new(firmware, board); // free cosim port, discover esp-emu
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
