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

    /// Left-half firmware ELF for BLE (the release cargo binary *before* the
    /// `espflash save-image --merge` step, symbols kept). Required with
    /// --ble-left; esp-emu reads BLE HCI symbols from it.
    #[arg(long, value_name = "PATH")]
    elf_left: Option<PathBuf>,

    /// Right-half firmware ELF for BLE. Required with --ble-right.
    #[arg(long, value_name = "PATH")]
    elf_right: Option<PathBuf>,

    /// Enable BLE on the left half, bridging the firmware's BLE HCI to this
    /// backend (e.g. `hci0` for a real Linux adapter esp-emu drives as the
    /// keyboard's radio). Needs --elf-left and a prepared adapter (see README).
    #[arg(long, value_name = "BACKEND")]
    ble_left: Option<String>,

    /// Enable BLE on the right half (e.g. `hci0`). Needs --elf-right. Two halves
    /// cannot share one adapter.
    #[arg(long, value_name = "BACKEND")]
    ble_right: Option<String>,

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

    let left = cli
        .firmware_left
        .as_deref()
        .map(|firmware| {
            build_config(
                firmware,
                cli.board_left.as_deref(),
                "board.left.json",
                cli.chip.clone(),
                cli.grant_ms,
                esp_emu.clone(),
                cli.elf_left.as_deref(),
                cli.ble_left.clone(),
            )
        })
        .transpose()?;
    let right = cli
        .firmware_right
        .as_deref()
        .map(|firmware| {
            build_config(
                firmware,
                cli.board_right.as_deref(),
                "board.right.json",
                cli.chip.clone(),
                cli.grant_ms,
                esp_emu.clone(),
                cli.elf_right.as_deref(),
                cli.ble_right.clone(),
            )
        })
        .transpose()?;

    // Two emulators can't share one real adapter: esp-emu takes the adapter
    // down from BlueZ and drives it raw, so a second instance on the same
    // backend would fail or fight over it.
    if let (Some(l), Some(r)) = (&cli.ble_left, &cli.ble_right) {
        if l == r {
            return Err(format!(
                "--ble-left and --ble-right both use `{l}`; one Bluetooth adapter \
                 can only be one keyboard — give each half its own backend"
            ));
        }
    }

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
#[allow(clippy::too_many_arguments)]
fn build_config(
    firmware: &Path,
    board_override: Option<&Path>,
    default_board: &str,
    chip: Option<String>,
    grant_ms: f64,
    esp_emu: PathBuf,
    elf: Option<&Path>,
    ble_hci: Option<String>,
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

    // BLE: esp-emu intercepts the firmware's BLE HCI using symbols from the
    // ELF, so an ELF is required, and it must be an actual ELF (the opposite of
    // the firmware image check above).
    let elf = match (&ble_hci, elf) {
        (Some(backend), Some(elf)) => {
            if !elf.is_file() {
                return Err(format!(
                    "--ble-{label} needs an ELF but there is no file at {}",
                    elf.display()
                ));
            }
            if !is_elf(elf) {
                return Err(format!(
                    "{} is not an ELF; --ble-{label} needs the release cargo binary \
                     (symbols kept), not a merged flash image",
                    elf.display()
                ));
            }
            // The bench can't do sudo: remind the user of the one-time adapter
            // prep so a BLE launch that silently fails to bind the radio is less
            // of a mystery.
            eprintln!(
                "BLE on {label} → esp-emu will drive `{backend}` as the keyboard's radio. \
                 Take it down from BlueZ and grant esp-emu CAP_NET_ADMIN first (see README); \
                 pair from a separate device."
            );
            Some(elf.to_path_buf())
        }
        (Some(_), None) => {
            return Err(format!(
                "--ble-{label} needs --elf-{label} (the firmware ELF for BLE HCI \
                 interception; see README)"
            ));
        }
        // ELF given without BLE: harmless, but it does nothing, so drop it.
        (None, _) => None,
    };

    Ok(HalfConfig {
        firmware: firmware.to_path_buf(),
        board,
        chip,
        label,
        esp_emu_path: Some(esp_emu),
        elf,
        ble_hci,
        cosim_port: 0,
        grant_ms,
    })
}
