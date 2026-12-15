//! The launch settings: one half's [`HalfConfig`], and [`Config`], which says
//! which halves a run has.

use std::path::PathBuf;

use crate::board::Board;

/// How to launch and drive one half's emulator.
#[derive(Clone, Debug)]
pub struct HalfConfig {
    /// Merged flash image (e.g. `firmware/firmware-left.bin`).
    pub firmware: PathBuf,
    /// Parsed board map (switch → GPIO).
    pub board: Board,
    /// Target chip (e.g. `esp32c6`).
    pub chip: String,
    /// Half label (`"left"` / `"right"`), for the cosim register name and the
    /// echoed console prefix so two emulators are distinguishable.
    pub label: String,
    /// Explicit esp-emu binary; `None` discovers it (see
    /// `cosim::esp_emu::find_esp_emu`).
    pub esp_emu_path: Option<PathBuf>,
    /// Firmware ELF (release build, symbols kept) for esp-emu's BLE HCI
    /// interception (`--elf`). Required when `ble_hci` is set; `None` otherwise.
    /// This is the cargo release binary *before* the `espflash save-image
    /// --merge` step that produces `firmware`.
    pub elf: Option<PathBuf>,
    /// BLE HCI backend passed to esp-emu's `--ble-hci` (e.g. `hci0` for a real
    /// Linux adapter). `None` leaves BLE off, exactly as before.
    pub ble_hci: Option<String>,
    /// Cosim TCP port; `0` picks a free one (avoids clashes across parallel
    /// tests).
    pub cosim_port: u16,
    /// Emulated-time slice granted per wall-clock tick while holding the clock;
    /// smaller = lower input latency, more grant messages.
    pub grant_ms: f64,
}

impl HalfConfig {
    /// A config with sensible defaults for the given firmware + board: discover
    /// esp-emu, free cosim port, 10 ms grant slice.
    pub fn new(firmware: PathBuf, board: Board) -> HalfConfig {
        let chip = board.chip.clone();
        let label = board.half.as_str().to_string();
        HalfConfig {
            firmware,
            board,
            chip,
            label,
            esp_emu_path: None,
            elf: None,
            ble_hci: None,
            cosim_port: 0,
            grant_ms: 10.0,
        }
    }
}

/// The halves to run: left, right, or both.
pub enum Config {
    Left(HalfConfig),
    Right(HalfConfig),
    Both { left: HalfConfig, right: HalfConfig },
}
