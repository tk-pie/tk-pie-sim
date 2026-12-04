//! Command-line arguments, and the up-front checks that run on them before any
//! window opens: a missing esp-emu, missing or ELF firmware, or an unreadable
//! board map is a hard exit with a clear message.

use std::path::{Path, PathBuf};

use clap::Parser;

use tk_pie_sim::board::Board;
use tk_pie_sim::config::{Config, HalfConfig};
use tk_pie_sim::cosim::esp_emu::resolve_esp_emu;

/// egui SIL bench: drives the real tk-pie firmware in esp-emu over cosim.
#[derive(Parser, Debug)]
#[command(name = "tk-pie-sim", version, about)]
pub struct Cli {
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
    #[arg(
        long,
        value_name = "F64",
        env = "TK_PIE_GRANT_MS",
        default_value_t = 10.0
    )]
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

/// Validate every dependency up front and build a [`Config`] for the requested
/// halves (one or both), or return a human-readable reason to exit on. Run in
/// `main` before the window opens, so a missing tool fails fast instead of
/// surfacing as a soft label.
pub fn preflight(cli: &Cli) -> Result<Config, String> {
    // esp-emu present (explicit path or discovery), resolved once and remembered
    // so every launch uses the very binary we checked.
    let esp_emu = resolve_esp_emu(cli.esp_emu.as_deref()).ok_or_else(|| match &cli.esp_emu {
        Some(p) => format!("esp-emu not found at {}", p.display()),
        None => {
            "esp-emu not found (set ESP_EMU, or install it on PATH or in ~/.local/bin)".to_string()
        }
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
        (None, None) => {
            Err("need at least one of --firmware-left / --firmware-right (see --help)".to_string())
        }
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
