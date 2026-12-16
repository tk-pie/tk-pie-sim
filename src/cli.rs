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

/// Whether a 32-bit little-endian ELF (our riscv32 firmware) carries a symbol
/// table, by scanning its section headers for an `SHT_SYMTAB` (type 2) section.
/// esp-emu's BLE interception needs these symbols; a fully stripped ELF
/// (`strip = true`) has none and cannot be intercepted.
///
/// `Some(true)` = a symbol table is present, `Some(false)` = none found (the ELF
/// is stripped), `None` = can't tell (short read, or not the ELF32-LE shape we
/// parse). Callers reject only on a *confirmed* `Some(false)`, so a valid ELF is
/// never falsely blocked.
fn elf_has_symtab(path: &Path) -> Option<bool> {
    let data = std::fs::read(path).ok()?;
    // ELF32 little-endian header we care about: magic (4) + class(=1, 32-bit) +
    // data(=1, LE). Section-header table: e_shoff(u32)@0x20, e_shentsize(u16)
    // @0x2E, e_shnum(u16)@0x30.
    if data.len() < 0x34 || &data[0..4] != b"\x7fELF" || data[4] != 1 || data[5] != 1 {
        return None;
    }
    let u16_le = |off: usize| u16::from_le_bytes([data[off], data[off + 1]]);
    let u32_le = |off: usize| {
        u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
    };
    let shoff = u32_le(0x20) as usize;
    let shentsize = u16_le(0x2E) as usize;
    let shnum = u16_le(0x30) as usize;
    if shoff == 0 || shentsize < 8 || shnum == 0 {
        return None; // no section headers to read (e.g. a stripped-to-segments image)
    }
    // Each section header's sh_type is a u32 at offset 4 within the entry.
    for i in 0..shnum {
        let entry = shoff + i * shentsize;
        if entry + 8 > data.len() {
            return None; // truncated table: don't claim stripped
        }
        if u32_le(entry + 4) == 2 {
            return Some(true); // SHT_SYMTAB
        }
    }
    Some(false)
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
            // A stripped ELF has no symbols for esp-emu to hook, so BLE silently
            // never reaches the radio (0 functions intercepted). Reject only when
            // we can *confirm* the symbol table is gone.
            if elf_has_symtab(elf) == Some(false) {
                return Err(format!(
                    "{} is stripped (no symbol table); esp-emu's BLE interception needs \
                     symbols, so --ble-{label} would silently do nothing. Build the ELF with \
                     symbols kept — e.g. `--config 'profile.release.strip=false'` — and \
                     regenerate the --firmware-{label} image from that SAME build, so the two \
                     match (esp-emu rejects an ELF/image mismatch; see README).",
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Build a minimal ELF32-LE blob with one section header per entry in
    /// `sh_types` (each carrying that `sh_type`), write it to a temp file, and
    /// return the path.
    fn write_elf(sh_types: &[u32]) -> PathBuf {
        const SHENTSIZE: usize = 40;
        const SHOFF: usize = 0x34; // section headers right after the ELF32 header
        let mut buf = vec![0u8; SHOFF + sh_types.len() * SHENTSIZE];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELFCLASS32
        buf[5] = 1; // ELFDATA2LSB
        buf[0x20..0x24].copy_from_slice(&(SHOFF as u32).to_le_bytes()); // e_shoff
        buf[0x2E..0x30].copy_from_slice(&(SHENTSIZE as u16).to_le_bytes()); // e_shentsize
        buf[0x30..0x32].copy_from_slice(&(sh_types.len() as u16).to_le_bytes()); // e_shnum
        for (i, &t) in sh_types.iter().enumerate() {
            let entry = SHOFF + i * SHENTSIZE;
            buf[entry + 4..entry + 8].copy_from_slice(&t.to_le_bytes()); // sh_type
        }
        let path = temp_path("elf");
        std::fs::write(&path, &buf).unwrap();
        path
    }

    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        std::env::temp_dir().join(format!(
            "tk-pie-sim-{tag}test-{}-{}.bin",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn symtab_present_is_detected() {
        // SHT_NULL(0), SHT_PROGBITS(1), SHT_SYMTAB(2)
        let p = write_elf(&[0, 1, 2]);
        assert_eq!(elf_has_symtab(&p), Some(true));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn stripped_elf_has_no_symtab() {
        // sections present, but none is SHT_SYMTAB → confirmed stripped
        let p = write_elf(&[0, 1, 1]);
        assert_eq!(elf_has_symtab(&p), Some(false));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn non_elf_and_missing_are_uncertain() {
        let p = temp_path("nonelf");
        std::fs::write(&p, b"not an ELF, just some bytes here padding padding").unwrap();
        assert_eq!(elf_has_symtab(&p), None);
        let _ = std::fs::remove_file(&p);
        // A missing file is also "can't tell", never a false "stripped".
        assert_eq!(elf_has_symtab(Path::new("/no/such/elf/file")), None);
    }
}
