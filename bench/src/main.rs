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
//! Configuration is passed as CLI arguments (see [`Cli`], `--help`). The merged
//! flash image is required (`--firmware`); everything else has a default and an
//! environment-variable fallback:
//!   --firmware/-f     merged flash image      (required)
//!   --board           board map               (default <repo>/board.json)   [TK_PIE_BOARD]
//!   --chip            target chip             (default board.json's `chip`) [TK_PIE_CHIP]
//!   --grant-ms        clock grant slice (ms)  (default 10)                  [TK_PIE_GRANT_MS]
//!   --cosim-port      cosim TCP port          (default: a free port)        [TK_PIE_COSIM_PORT]
//!   --esp-emu         esp-emu binary          (default: PATH / ~/.local/bin)[ESP_EMU]
//!
//! Dependencies are validated up front in [`preflight`]: a missing esp-emu,
//! missing/ELF firmware, or an unreadable board.json is a hard exit (non-zero)
//! with a clear message — before any window opens.

use std::path::{Path, PathBuf};

use clap::Parser;
use eframe::egui;

use tk_pie_bench::board::Board;
use tk_pie_bench::cosim::session::resolve_esp_emu;
use tk_pie_bench::cosim::{Config, EmuSession};

mod ui;
mod virtual_display;

use virtual_display::VirtualDisplay;

/// egui SIL bench: drives the real tk-pie firmware in esp-emu over cosim.
#[derive(Parser, Debug)]
#[command(name = "tk-pie-bench", version, about)]
struct Cli {
    /// Merged flash image to boot (raw or Intel HEX). NOT a raw cargo ELF —
    /// build it with `espflash save-image --merge` (see the README).
    #[arg(short, long, value_name = "PATH")]
    firmware: PathBuf,

    /// Board map (switch → GPIO). Defaults to <repo>/board.json.
    #[arg(long, value_name = "PATH", env = "TK_PIE_BOARD")]
    board: Option<PathBuf>,

    /// Target chip (e.g. esp32c6); overrides board.json's `chip`.
    #[arg(long, value_name = "STRING", env = "TK_PIE_CHIP")]
    chip: Option<String>,

    /// Emulated-time slice granted per wall-clock tick, in ms (lower = less
    /// input latency, more grant messages).
    #[arg(long, value_name = "F64", env = "TK_PIE_GRANT_MS", default_value_t = 10.0)]
    grant_ms: f64,

    /// Cosim TCP port; 0 picks a free one.
    #[arg(long, value_name = "U16", env = "TK_PIE_COSIM_PORT", default_value_t = 0)]
    cosim_port: u16,

    /// esp-emu binary; overrides discovery (ESP_EMU / PATH / ~/.local/bin).
    #[arg(long, value_name = "PATH", env = "ESP_EMU")]
    esp_emu: Option<PathBuf>,
}

fn repo_root() -> PathBuf {
    // The bench crate lives at <repo>/bench; the SIL assets are one level up.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// True if the file begins with the ELF magic (`\x7fELF`) — i.e. a raw cargo ELF
/// rather than a merged flash image esp-emu can boot.
fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == *b"\x7fELF"
}

/// Validate every dependency up front and build the session [`Config`], or return
/// a human-readable reason to exit on. Run in `main` before the window opens, so
/// a missing tool fails fast instead of surfacing as a soft label.
fn preflight(cli: &Cli) -> Result<Config, String> {
    // 1. esp-emu present (explicit path or discovery), and remembered so the
    //    launch uses the very binary we checked.
    let esp_emu = resolve_esp_emu(cli.esp_emu.as_deref()).ok_or_else(|| match &cli.esp_emu {
        Some(p) => format!("esp-emu not found at {}", p.display()),
        None => "esp-emu not found (set ESP_EMU, or install it on PATH or in ~/.local/bin)"
            .to_string(),
    })?;

    // 2. firmware exists.
    if !cli.firmware.is_file() {
        return Err(format!("no image at {}", cli.firmware.display()));
    }

    // 3. firmware is a merged flash image, not a raw ELF.
    if is_elf(&cli.firmware) {
        return Err(format!(
            "{} looks like a raw ELF; esp-emu needs a merged flash image — \
             run `espflash save-image --merge` (see README)",
            cli.firmware.display()
        ));
    }

    // 4. board.json parses.
    let board_path = cli
        .board
        .clone()
        .unwrap_or_else(|| repo_root().join("board.json"));
    let board = Board::from_path(&board_path)
        .map_err(|e| format!("failed to read {}: {e}", board_path.display()))?;

    let chip = cli.chip.clone().unwrap_or_else(|| board.chip.clone());

    Ok(Config {
        firmware: cli.firmware.clone(),
        board,
        chip,
        esp_emu_path: Some(esp_emu),
        cosim_port: cli.cosim_port,
        grant_ms: cli.grant_ms,
    })
}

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

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([760.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "tk-pie-sim",
        options,
        Box::new(move |cc| Ok(Box::new(BenchApp::new(cc, config)))),
    )
}

struct BenchApp {
    /// The validated config (from pre-flight); kept so "restart emulator" can
    /// relaunch from the same settings.
    config: Config,
    session: Option<EmuSession>,
    /// A spawn failure from a (re)start; the pre-flight catches everything else.
    startup_error: Option<String>,
    display: VirtualDisplay,
    /// Per-switch "currently held" state, to emit press/release edges.
    held: Vec<bool>,
    /// `screen_seq` of the last frame pushed into `display`, so we only re-blit
    /// when the session has decoded a newer one.
    last_screen_seq: u64,
    /// True once a real firmware frame has been shown (the panel then drops its
    /// "waiting…" hint). Reset on restart.
    screen_live: bool,
}

impl BenchApp {
    fn new(_cc: &eframe::CreationContext<'_>, config: Config) -> Self {
        let mut app = BenchApp {
            config,
            session: None,
            startup_error: None,
            display: VirtualDisplay::new(),
            held: Vec::new(),
            last_screen_seq: 0,
            screen_live: false,
        };
        app.start_emulator();
        app
    }

    /// (Re)launch esp-emu from the validated config. The firmware/esp-emu
    /// existence checks already happened in pre-flight; only a spawn failure is
    /// reportable here.
    fn start_emulator(&mut self) {
        self.session = None;
        // Reset the screen to the placeholder until the fresh session decodes
        // the firmware's first frame.
        self.last_screen_seq = 0;
        self.screen_live = false;
        self.draw_placeholder_screen();
        match EmuSession::start(self.config.clone()) {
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

    /// Initial screen content, shown until the cosim SPI observer decodes the
    /// firmware's first real frame. Mirrors what the niceview POC draws.
    fn draw_placeholder_screen(&mut self) {
        use niceview_lib::{Icon, KeyboardDisplay, TextVariant};
        self.display.fill_white_pixels();
        self.display.draw_text("TK-Pie", 2, 20, TextVariant::LargeBold);
        self.display
            .draw_text("SIL bench - keys live", 4, 30, TextVariant::Regular);
        self.display
            .draw_text("waiting for SPI...", 4, 40, TextVariant::Regular);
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

        // Pull the latest decoded niceview frame (if newer) and blit it into the
        // display. Cloning out under the lock keeps the lock short and avoids
        // borrowing `self.session` while mutating `self.display`.
        let new_frame = self.session.as_ref().and_then(|session| {
            let s = session.shared.lock().unwrap();
            (s.screen_seq != self.last_screen_seq)
                .then(|| s.screen.as_ref().map(|f| (s.screen_seq, f.clone())))
                .flatten()
        });
        if let Some((seq, frame)) = new_frame {
            self.display.set_frame(&frame);
            self.last_screen_seq = seq;
            self.screen_live = true;
        }

        let session = self.session.as_ref();

        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(240.0)
            .show(ctx, |ui| {
                ui::log::show(ui, session);
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui::screen::show(ui, &self.display, self.screen_live);
            ui.separator();
            ui::keys::show(ui, session, &mut self.held);
        });

        // keep serial + button-hold responsive
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}
