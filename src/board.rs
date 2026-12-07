//! The board map (`board.json`): which GPIO each keyboard switch is wired to.
//!
//! Switches are direct, active-low GPIO reads (internal pull-up; a press pulls
//! the pad to ground). `switch_index` is the firmware's switch number (it shows
//! up in the `SwitchPress` serial event); `coord` is the layout grid cell the
//! keys panel lays the button out at. Shared by the egui bin and the
//! integration tests.

use std::path::Path;

use serde::Deserialize;

/// Which half of the split keyboard a board map describes. The two esp32-c6
/// halves are fully independent in the sim (no inter-half link in this image),
/// so this is just a label: it names the column, prefixes the console, and
/// distinguishes the two cosim registrations.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Half {
    #[default]
    Left,
    Right,
}

impl Half {
    /// Short lowercase label (`"left"` / `"right"`), for headings, the console
    /// prefix, and the cosim register name.
    pub fn as_str(self) -> &'static str {
        match self {
            Half::Left => "left",
            Half::Right => "right",
        }
    }
}

/// One keyboard switch, read as active-low. Either direct (`gpio` set) or
/// behind the GPIO expander (`port` + `bit` set); never both.
#[derive(Clone, Debug, Deserialize)]
pub struct Switch {
    pub switch_index: u32,
    /// MCU GPIO for a direct switch; absent for an expander-backed one.
    #[serde(default)]
    pub gpio: Option<u32>,
    /// Expander port (0 or 1) for an expander-backed switch.
    #[serde(default)]
    pub port: Option<u8>,
    /// Expander bit (0..=7) within `port` for an expander-backed switch.
    #[serde(default)]
    pub bit: Option<u8>,
    #[serde(default)]
    pub label: String,
    /// Physical position `[x, y]` in mm (from the PCB), for the board-mirroring
    /// UI layout. Absent falls back to a simple row/col from `coord`.
    #[serde(default)]
    pub pos: Option<[f32; 2]>,
    /// Rotation in degrees for a key placed at an angle (the diagonal thumb keys).
    #[serde(default)]
    pub rot: Option<f32>,
    #[serde(default)]
    pub coord: Vec<i64>,
}

impl Switch {
    /// True when this switch is read through the GPIO expander rather than a
    /// direct MCU pad.
    pub fn is_expander(&self) -> bool {
        self.port.is_some()
    }
}

/// The GPIO expander (PCA9555) wiring, from `board.json`'s `expander` block.
/// Optional: a board without one is keys-only on direct GPIO.
#[derive(Clone, Debug, Deserialize)]
pub struct Expander {
    /// 7-bit I²C address (default 0x20 on this keyboard).
    pub address: u8,
    /// I²C clock pad (SCL).
    pub scl: u32,
    /// I²C data pad (SDA).
    pub sda: u32,
    /// Interrupt pad, if wired (unused for now; the driver polls).
    #[serde(default)]
    pub int: Option<u32>,
}

/// The niceview display's SPI wiring, from `board.json`'s `niceview` block.
/// Optional: a board without a screen simply omits it (keys-only). Extra keys
/// in the block (`bit_order`, …) are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct Niceview {
    /// Clock pad (SCK).
    pub sck: u32,
    /// Data-out pad (MOSI).
    pub mosi: u32,
    /// Chip-select pad: a plain active-high GPIO, not the controller's CS.
    pub cs: u32,
}

/// The parsed `board.json`. Unknown fields are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct Board {
    #[serde(default = "default_chip")]
    pub chip: String,
    /// Which half this map describes (defaults to `left` for back-compat).
    #[serde(default)]
    pub half: Half,
    pub switches: Vec<Switch>,
    /// The niceview display's SPI wiring, if the board has a screen.
    #[serde(default)]
    pub niceview: Option<Niceview>,
    /// The GPIO expander wiring, if the board has one.
    #[serde(default)]
    pub expander: Option<Expander>,
}

fn default_chip() -> String {
    "esp32c6".to_string()
}

impl Board {
    /// Parse a `board.json` from disk.
    pub fn from_path(path: impl AsRef<Path>) -> std::io::Result<Board> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// The GPIO numbers of the **direct** switches only (expander-backed ones
    /// have no pad and must not enter the GPIO claim mask).
    pub fn gpios(&self) -> Vec<u32> {
        self.switches.iter().filter_map(|s| s.gpio).collect()
    }

    /// The switches wired through the GPIO expander (those with a `port`/`bit`).
    pub fn expander_switches(&self) -> Vec<&Switch> {
        self.switches.iter().filter(|s| s.is_expander()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expander_switches_excluded_from_gpio_mask() {
        let json = r#"{ "chip":"esp32c6","half":"left",
          "expander": { "address": 32, "scl": 7, "sda": 6 },
          "switches": [
            { "switch_index": 0, "gpio": 9, "label":"S11", "pos":[93,52] },
            { "switch_index": 6, "label":"S1", "port":0, "bit":4, "pos":[17,39] }
          ] }"#;
        let b: Board = serde_json::from_str(json).unwrap();
        assert_eq!(b.gpios(), vec![9]); // expander switch excluded
        assert_eq!(b.expander_switches().len(), 1);
        assert_eq!(b.expander.as_ref().unwrap().address, 32);
    }

    #[test]
    fn repo_board_maps_parse() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for (file, half) in [("board.left.json", Half::Left), ("board.right.json", Half::Right)] {
            let b = Board::from_path(root.join(file)).expect("parse board map");
            assert_eq!(b.half, half);
            assert_eq!(b.switches.len(), 22);
            assert_eq!(b.gpios().len(), 6); // 6 direct switches
            assert_eq!(b.expander_switches().len(), 16); // 16 via the expander
            assert_eq!(b.expander.as_ref().unwrap().address, 0x20);
        }
    }
}
