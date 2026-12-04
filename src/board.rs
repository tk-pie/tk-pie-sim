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

/// One keyboard switch: a GPIO read as active-low.
#[derive(Clone, Debug, Deserialize)]
pub struct Switch {
    pub switch_index: u32,
    pub gpio: u32,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub coord: Vec<i64>,
}

/// The niceview display's SPI wiring, from `board.json`'s `niceview` block.
/// Optional: a board without a screen simply omits it (keys-only). Extra keys
/// in the block (`comment`, `bit_order`, `cs_note`, …) are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct Niceview {
    /// SPI bus name, for the record (e.g. `"SPI2"`). Not used for routing.
    #[serde(default)]
    pub bus: String,
    /// Clock pad (SCK).
    pub sck: u32,
    /// Data-out pad (MOSI).
    pub mosi: u32,
    /// Chip-select pad: a plain active-high GPIO, not the controller's CS.
    pub cs: u32,
}

/// The parsed `board.json`. Unknown fields (the free-form `comment`, …) are
/// ignored.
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

    /// The GPIO numbers of every switch.
    pub fn gpios(&self) -> Vec<u32> {
        self.switches.iter().map(|s| s.gpio).collect()
    }

    /// The `drive_pins` bitmask to claim: `1 << gpio` OR-ed over every switch.
    pub fn claim_mask(&self) -> u64 {
        self.switches.iter().fold(0u64, |m, s| m | (1u64 << s.gpio))
    }
}
