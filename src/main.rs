//! tk-pie-sim bench: an egui front-end that drives the REAL esp32-c6 firmware
//! running in esp-emu, over cosim, all in one process (no Python relay).
//!
//!   * Virtual-keys panel  -> press/release drive the mapped GPIO on the real
//!     firmware (press-and-hold works, for mod-tap testing).
//!   * Event-log panel     -> live firmware console (SwitchPress / events).
//!   * niceview VirtualDisplay -> the 160x68 framebuffer reconstructed from the
//!     firmware's SPI writes, observed over cosim.
//!
//! The bench runs one or both keyboard halves — left-only, right-only, or both
//! at once. The two esp32-c6 halves are fully independent in this image (no
//! inter-half link), so "both" is simply two independent emulators side by side,
//! each with its own keys grid, screen, and console column.
//!
//! Configuration is passed as CLI arguments (see `cli::Cli`, `--help`). At least
//! one of `--firmware-left` / `--firmware-right` is required; everything else has
//! a default and an environment-variable fallback:
//!   --firmware-left   left merged flash image   (one of left/right required)
//!   --firmware-right  right merged flash image  (one of left/right required)
//!   --board-left      left board map            (default <repo>/board.left.json)  [TK_PIE_BOARD_LEFT]
//!   --board-right     right board map           (default <repo>/board.right.json) [TK_PIE_BOARD_RIGHT]
//!   --chip            target chip               (default board's `chip`)          [TK_PIE_CHIP]
//!   --grant-ms        clock grant slice (ms)    (default 10)                      [TK_PIE_GRANT_MS]
//!   --esp-emu         esp-emu binary            (default: PATH / ~/.local/bin)    [ESP_EMU]
//!
//! Cosim ports are automatic (each emulator takes a free one), so two halves
//! never clash. Dependencies are validated up front in `cli::preflight`: a missing
//! esp-emu, missing/ELF firmware, or an unreadable board map is a hard exit
//! (non-zero) with a clear message — before any window opens.

use clap::Parser;
use eframe::egui;

use app::BenchApp;
use cli::{preflight, Cli};
use tk_pie_sim::config::Config;

mod app;
mod cli;
mod ui;
mod virtual_display;

fn main() -> eframe::Result<()> {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    let cli = Cli::parse();
    let config = match preflight(&cli) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };

    // Widen the window so two columns fit; one half still uses it comfortably.
    let width = if matches!(config, Config::Both { .. }) {
        1200.0
    } else {
        760.0
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([width, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "tk-pie-sim",
        options,
        Box::new(move |cc| Ok(Box::new(BenchApp::new(cc, config)))),
    )
}
