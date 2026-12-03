//! The board map (`board.json`): which GPIO each keyboard switch is wired to.
//!
//! Switches are direct, active-low GPIO reads (internal pull-up; a press pulls
//! the pad to ground). `switch_index` is the firmware's switch number (it shows
//! up in the `SwitchPress` serial event); `coord` is the layout grid cell the
//! keys panel lays the button out at. Shared by the egui bin and the
//! integration tests.

use std::path::Path;

use serde::Deserialize;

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

/// The parsed `board.json`. Unknown fields (the free-form `comment`, the
/// phase-2 `niceview_spi_todo` block, …) are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct Board {
    #[serde(default = "default_chip")]
    pub chip: String,
    pub switches: Vec<Switch>,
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
