//! tk-pie-sim bench: an egui front-end that drives the REAL esp32-c6 firmware
//! running in esp-emu, through the Python cosim relay.
//!
//! v1 (keys now, screen later):
//!   * Virtual-keys panel  -> press/release drive the mapped GPIO on the real
//!     firmware (press-and-hold works, for mod-tap testing).
//!   * Event-log panel     -> live firmware console (SwitchPress / events).
//!   * niceview VirtualDisplay is shown as a placeholder; it will be fed by a
//!     SPI observer once the firmware drives the screen (phase 2).

use std::sync::Arc;

use eframe::egui;

mod cosim_client;
mod ui;
mod virtual_display;

use cosim_client::RelayClient;
use virtual_display::VirtualDisplay;

const DEFAULT_RELAY: &str = "127.0.0.1:7000";

fn main() -> eframe::Result<()> {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    let relay_addr =
        std::env::var("TK_PIE_RELAY").unwrap_or_else(|_| DEFAULT_RELAY.to_string());

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([760.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "tk-pie-sim",
        options,
        Box::new(move |cc| Ok(Box::new(BenchApp::new(cc, relay_addr)))),
    )
}

struct BenchApp {
    relay_addr: String,
    client: Option<Arc<RelayClient>>,
    connect_error: Option<String>,
    display: VirtualDisplay,
    /// Per-switch "currently held" state, to emit press/release edges.
    held: Vec<bool>,
}

impl BenchApp {
    fn new(_cc: &eframe::CreationContext<'_>, relay_addr: String) -> Self {
        let mut app = BenchApp {
            relay_addr,
            client: None,
            connect_error: None,
            display: VirtualDisplay::new(),
            held: Vec::new(),
        };
        app.draw_placeholder_screen();
        app.try_connect();
        app
    }

    fn try_connect(&mut self) {
        match RelayClient::connect(&self.relay_addr) {
            Ok(c) => {
                self.client = Some(c);
                self.connect_error = None;
            }
            Err(e) => {
                self.client = None;
                self.connect_error = Some(e.to_string());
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
        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("tk-pie-sim");
                ui.separator();
                let connected = self
                    .client
                    .as_ref()
                    .map(|c| c.shared.lock().unwrap().connected)
                    .unwrap_or(false);
                if connected {
                    ui.colored_label(egui::Color32::from_rgb(90, 200, 120), "● relay connected");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(220, 120, 90), "● relay offline");
                    if ui.button("reconnect").clicked() {
                        self.try_connect();
                    }
                    if let Some(e) = &self.connect_error {
                        ui.weak(format!("({e}) start scripts/run.sh"));
                    }
                }
            });
        });

        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(240.0)
            .show(ctx, |ui| {
                ui::log::show(ui, self.client.as_deref());
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui::screen::show(ui, &self.display);
            ui.separator();
            ui::keys::show(ui, self.client.as_deref(), &mut self.held);
        });

        // keep serial + button-hold responsive
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}
