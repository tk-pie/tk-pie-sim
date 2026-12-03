//! tk-pie-sim bench: an egui front-end that drives the REAL esp32-c6 firmware
//! running in esp-emu, over cosim, all in one process (no Python relay).
//!
//! v1 (keys now, screen later):
//!   * Virtual-keys panel  -> press/release drive the mapped GPIO on the real
//!     firmware (press-and-hold works, for mod-tap testing).
//!   * Event-log panel     -> live firmware console (SwitchPress / events).
//!   * niceview VirtualDisplay is shown as a placeholder; it will be fed by a
//!     SPI observer once the firmware drives the screen (phase 2).
//!
//! Config comes from the environment, with defaults relative to the crate:
//!   TK_PIE_FIRMWARE   merged flash image      (default <repo>/firmware/merged.bin)
//!   TK_PIE_BOARD      board map               (default <repo>/board.json)
//!   TK_PIE_CHIP       target chip             (default board.json's `chip`)
//!   TK_PIE_GRANT_MS   clock grant slice (ms)  (default 10)
//!   TK_PIE_COSIM_PORT cosim TCP port          (default: a free port)
//!   ESP_EMU           esp-emu binary          (default: PATH / ~/.local/bin)

use std::path::PathBuf;

use eframe::egui;

use tk_pie_bench::board::Board;
use tk_pie_bench::cosim::{Config, EmuSession};

mod ui;
mod virtual_display;

use virtual_display::VirtualDisplay;

fn repo_root() -> PathBuf {
    // The bench crate lives at <repo>/bench; the SIL assets are one level up.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Build the session config from the environment and board.json. Returns the
/// config and the firmware path to existence-check.
fn load_config() -> Result<Config, String> {
    let root = repo_root();
    let firmware = std::env::var("TK_PIE_FIRMWARE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("firmware/merged.bin"));
    let board_path = std::env::var("TK_PIE_BOARD")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("board.json"));

    let board = Board::from_path(&board_path)
        .map_err(|e| format!("failed to read {}: {e}", board_path.display()))?;

    let mut config = Config::new(firmware, board);
    if let Ok(chip) = std::env::var("TK_PIE_CHIP") {
        config.chip = chip;
    }
    if let Ok(ms) = std::env::var("TK_PIE_GRANT_MS") {
        if let Ok(ms) = ms.parse() {
            config.grant_ms = ms;
        }
    }
    if let Ok(port) = std::env::var("TK_PIE_COSIM_PORT") {
        if let Ok(port) = port.parse() {
            config.cosim_port = port;
        }
    }
    Ok(config)
}

fn main() -> eframe::Result<()> {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([760.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "tk-pie-sim",
        options,
        Box::new(move |cc| Ok(Box::new(BenchApp::new(cc)))),
    )
}

struct BenchApp {
    config: Option<Config>,
    session: Option<EmuSession>,
    /// A fatal startup error (missing firmware, bad board.json, spawn failure).
    startup_error: Option<String>,
    display: VirtualDisplay,
    /// Per-switch "currently held" state, to emit press/release edges.
    held: Vec<bool>,
}

impl BenchApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let mut app = BenchApp {
            config: None,
            session: None,
            startup_error: None,
            display: VirtualDisplay::new(),
            held: Vec::new(),
        };
        app.draw_placeholder_screen();
        match load_config() {
            Ok(config) => {
                app.config = Some(config);
                app.start_emulator();
            }
            Err(e) => app.startup_error = Some(e),
        }
        app
    }

    /// (Re)launch esp-emu from the loaded config, after checking the firmware
    /// image exists (with build guidance if not).
    fn start_emulator(&mut self) {
        self.session = None;
        let Some(config) = self.config.clone() else {
            return;
        };
        if !config.firmware.is_file() {
            self.startup_error = Some(format!(
                "no firmware image at {} — build it with firmware/build-image.sh",
                config.firmware.display()
            ));
            return;
        }
        match EmuSession::start(config) {
            Ok(s) => {
                self.session = Some(s);
                self.startup_error = None;
            }
            Err(e) => {
                self.session = None;
                self.startup_error = Some(format!("failed to launch esp-emu: {e}"));
            }
        }
    }

    /// Phase-1 screen content: a static layout, until a SPI observer feeds the
    /// real framebuffer. Mirrors what the niceview POC draws.
    fn draw_placeholder_screen(&mut self) {
        use niceview_lib::{Icon, KeyboardDisplay, TextVariant};
        self.display.fill_white_pixels();
        self.display.draw_text("TK-Pie", 2, 20, TextVariant::LargeBold);
        self.display
            .draw_text("SIL bench - keys live", 4, 30, TextVariant::Regular);
        self.display
            .draw_text("screen: phase 2", 4, 40, TextVariant::Regular);
        self.display.draw_icon(Icon::BluetoothDisconnected, 140, 24);
        self.display.draw_icon(Icon::BatteryFull, 70, 52);
    }
}

impl eframe::App for BenchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut restart = false;
        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("tk-pie-sim");
                ui.separator();
                let running = self
                    .session
                    .as_ref()
                    .map(|s| s.shared.lock().unwrap().connected)
                    .unwrap_or(false);
                if running {
                    ui.colored_label(egui::Color32::from_rgb(90, 200, 120), "● emulator running");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(220, 120, 90), "● emulator stopped");
                    if ui.button("restart emulator").clicked() {
                        restart = true;
                    }
                }
                let err = self.startup_error.clone().or_else(|| {
                    self.session
                        .as_ref()
                        .and_then(|s| s.shared.lock().unwrap().error.clone())
                });
                if let Some(e) = err {
                    ui.weak(format!("({e})"));
                }
            });
        });

        if restart {
            self.start_emulator();
        }

        let session = self.session.as_ref();

        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(240.0)
            .show(ctx, |ui| {
                ui::log::show(ui, session);
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui::screen::show(ui, &self.display);
            ui.separator();
            ui::keys::show(ui, session, &mut self.held);
        });

        // keep serial + button-hold responsive
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}
