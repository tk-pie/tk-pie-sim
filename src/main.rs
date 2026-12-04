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
//! Configuration is passed as CLI arguments (see [`Cli`], `--help`). At least one
//! of `--firmware-left` / `--firmware-right` is required; everything else has a
//! default and an environment-variable fallback:
//!   --firmware-left   left merged flash image   (one of left/right required)
//!   --firmware-right  right merged flash image  (one of left/right required)
//!   --board-left      left board map            (default <repo>/board.left.json)  [TK_PIE_BOARD_LEFT]
//!   --board-right     right board map           (default <repo>/board.right.json) [TK_PIE_BOARD_RIGHT]
//!   --chip            target chip               (default board's `chip`)          [TK_PIE_CHIP]
//!   --grant-ms        clock grant slice (ms)    (default 10)                      [TK_PIE_GRANT_MS]
//!   --esp-emu         esp-emu binary            (default: PATH / ~/.local/bin)    [ESP_EMU]
//!
//! Cosim ports are automatic (each emulator takes a free one), so two halves
//! never clash. Dependencies are validated up front in [`preflight`]: a missing
//! esp-emu, missing/ELF firmware, or an unreadable board map is a hard exit
//! (non-zero) with a clear message — before any window opens.

use std::path::{Path, PathBuf};

use clap::Parser;
use eframe::egui;

use tk_pie_sim::board::Board;
use tk_pie_sim::cosim::session::resolve_esp_emu;
use tk_pie_sim::cosim::{EmuSession, HalfConfig};

mod ui;
mod virtual_display;

use virtual_display::VirtualDisplay;

/// egui SIL bench: drives the real tk-pie firmware in esp-emu over cosim.
#[derive(Parser, Debug)]
#[command(name = "tk-pie-sim", version, about)]
struct Cli {
    /// Left-half merged flash image to boot (raw or Intel HEX). NOT a raw cargo
    /// ELF — build it with `espflash save-image --merge` (see the README). At
    /// least one of --firmware-left / --firmware-right is required.
    #[arg(long, value_name = "PATH")]
    firmware_left: Option<PathBuf>,

    /// Right-half merged flash image to boot. At least one of
    /// --firmware-left / --firmware-right is required.
    #[arg(long, value_name = "PATH")]
    firmware_right: Option<PathBuf>,

    /// Left-half board map (switch → GPIO). Defaults to <repo>/board.left.json.
    #[arg(long, value_name = "PATH", env = "TK_PIE_BOARD_LEFT")]
    board_left: Option<PathBuf>,

    /// Right-half board map (switch → GPIO). Defaults to <repo>/board.right.json.
    #[arg(long, value_name = "PATH", env = "TK_PIE_BOARD_RIGHT")]
    board_right: Option<PathBuf>,

    /// Target chip (e.g. esp32c6); overrides the board map's `chip`.
    #[arg(long, value_name = "STRING", env = "TK_PIE_CHIP")]
    chip: Option<String>,

    /// Emulated-time slice granted per wall-clock tick, in ms (lower = less
    /// input latency, more grant messages).
    #[arg(long, value_name = "F64", env = "TK_PIE_GRANT_MS", default_value_t = 10.0)]
    grant_ms: f64,

    /// esp-emu binary; overrides discovery (ESP_EMU / PATH / ~/.local/bin).
    #[arg(long, value_name = "PATH", env = "ESP_EMU")]
    esp_emu: Option<PathBuf>,
}

fn repo_root() -> PathBuf {
    // The crate is the repo root; the SIL assets live alongside it.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

/// The halves to run: left, right, or both.
enum Config {
    Left(HalfConfig),
    Right(HalfConfig),
    Both { left: HalfConfig, right: HalfConfig },
}

/// Validate every dependency up front and build a session [`Config`] for the
/// requested halves (one or both), or return a human-readable reason to exit on.
/// Run in `main` before the window opens, so a missing tool fails fast instead of
/// surfacing as a soft label.
fn preflight(cli: &Cli) -> Result<Config, String> {
    // esp-emu present (explicit path or discovery), resolved once and remembered
    // so every launch uses the very binary we checked.
    let esp_emu = resolve_esp_emu(cli.esp_emu.as_deref()).ok_or_else(|| match &cli.esp_emu {
        Some(p) => format!("esp-emu not found at {}", p.display()),
        None => "esp-emu not found (set ESP_EMU, or install it on PATH or in ~/.local/bin)"
            .to_string(),
    })?;

    let build = |firmware: &Option<PathBuf>, board: &Option<PathBuf>, default_board: &str| {
        firmware
            .as_deref()
            .map(|firmware| {
                build_config(
                    firmware,
                    board.as_deref(),
                    default_board,
                    cli.chip.clone(),
                    cli.grant_ms,
                    esp_emu.clone(),
                )
            })
            .transpose()
    };
    let left = build(&cli.firmware_left, &cli.board_left, "board.left.json")?;
    let right = build(&cli.firmware_right, &cli.board_right, "board.right.json")?;
    match (left, right) {
        (Some(left), Some(right)) => Ok(Config::Both { left, right }),
        (Some(left), None) => Ok(Config::Left(left)),
        (None, Some(right)) => Ok(Config::Right(right)),
        (None, None) => Err(
            "need at least one of --firmware-left / --firmware-right (see --help)".to_string(),
        ),
    }
}

/// Validate one half's firmware + board and build its [`HalfConfig`].
fn build_config(
    firmware: &Path,
    board_override: Option<&Path>,
    default_board: &str,
    chip: Option<String>,
    grant_ms: f64,
    esp_emu: PathBuf,
) -> Result<HalfConfig, String> {
    // firmware exists.
    if !firmware.is_file() {
        return Err(format!("no image at {}", firmware.display()));
    }
    // firmware is a merged flash image, not a raw ELF.
    if is_elf(firmware) {
        return Err(format!(
            "{} looks like a raw ELF; esp-emu needs a merged flash image — \
             run `espflash save-image --merge` (see README)",
            firmware.display()
        ));
    }
    // board map parses.
    let board_path = board_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| repo_root().join(default_board));
    let board = Board::from_path(&board_path)
        .map_err(|e| format!("failed to read {}: {e}", board_path.display()))?;

    let chip = chip.unwrap_or_else(|| board.chip.clone());
    let label = board.half.as_str().to_string();

    Ok(HalfConfig {
        firmware: firmware.to_path_buf(),
        board,
        chip,
        label,
        esp_emu_path: Some(esp_emu),
        cosim_port: 0,
        grant_ms,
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

/// One keyboard half: its emulator session plus the per-half UI state (screen,
/// held keys, screen sequencing). Both halves run as fully independent
/// emulators, so everything that was once "the session" lives here, once per
/// half.
struct HalfView {
    /// The validated config (from pre-flight); kept so "restart" can relaunch
    /// from the same settings.
    config: HalfConfig,
    /// Half label (`"left"` / `"right"`), for the column heading and console.
    label: String,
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

impl HalfView {
    fn new(config: HalfConfig) -> Self {
        let label = config.label.clone();
        let mut view = HalfView {
            config,
            label,
            session: None,
            startup_error: None,
            display: VirtualDisplay::new(),
            held: Vec::new(),
            last_screen_seq: 0,
            screen_live: false,
        };
        view.start_emulator();
        view
    }

    /// (Re)launch esp-emu from the validated config. The firmware/esp-emu
    /// existence checks already happened in pre-flight; only a spawn failure is
    /// reportable here.
    fn start_emulator(&mut self) {
        self.session = None;
        // Blank the screen until the fresh session decodes the firmware's first
        // frame, so a restart doesn't keep showing the previous session's frame.
        self.last_screen_seq = 0;
        self.screen_live = false;
        self.display = VirtualDisplay::new();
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

    /// Pull the latest decoded niceview frame (if newer) and blit it into the
    /// display. Cloning out under the lock keeps the lock short.
    fn pull_frame(&mut self) {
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
    }
}

struct BenchApp {
    halves: Vec<HalfView>,
}

impl BenchApp {
    fn new(_cc: &eframe::CreationContext<'_>, config: Config) -> Self {
        let configs = match config {
            Config::Left(left) => vec![left],
            Config::Right(right) => vec![right],
            Config::Both { left, right } => vec![left, right],
        };
        BenchApp {
            halves: configs.into_iter().map(HalfView::new).collect(),
        }
    }
}

impl eframe::App for BenchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Top status panel: one running/stopped indicator + restart per half.
        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("tk-pie-sim");
                for half in &mut self.halves {
                    ui.separator();
                    let running = half
                        .session
                        .as_ref()
                        .map(|s| s.shared.lock().unwrap().connected)
                        .unwrap_or(false);
                    if running {
                        ui.colored_label(
                            egui::Color32::from_rgb(90, 200, 120),
                            format!("● {} running", half.label),
                        );
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(220, 120, 90),
                            format!("● {} stopped", half.label),
                        );
                        if ui.button(format!("restart {}", half.label)).clicked() {
                            half.start_emulator();
                        }
                    }
                    let err = half.startup_error.clone().or_else(|| {
                        half.session
                            .as_ref()
                            .and_then(|s| s.shared.lock().unwrap().error.clone())
                    });
                    if let Some(e) = err {
                        ui.weak(format!("({e})"));
                    }
                }
            });
        });

        // Per-half frame pull.
        for half in &mut self.halves {
            half.pull_frame();
        }

        // One self-contained column per half: heading, screen, keys, console.
        egui::CentralPanel::default().show(ctx, |ui| {
            let n = self.halves.len();
            ui.columns(n, |cols| {
                for (col, half) in cols.iter_mut().zip(self.halves.iter_mut()) {
                    col.heading(&half.label);
                    col.separator();
                    let session = half.session.as_ref();
                    ui::screen::show(col, &half.display, half.screen_live);
                    col.separator();
                    ui::keys::show(col, session, &mut half.held, &half.label);
                    col.separator();
                    ui::log::show(col, session, &half.label);
                }
            });
        });

        // keep serial + button-hold responsive
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}
