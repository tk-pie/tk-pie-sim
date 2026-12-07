//! The cosim layer: launch esp-emu, speak the co-simulation protocol, and drive
//! the real firmware's switch GPIOs. Ported from the Python `keys_relay.py` +
//! vendored `cosim_tcp/` so the whole SIL runs in one `cargo`-only process.
//!
//! - [`wire`] — hand-rolled protobuf codec + TCP framing.
//! - [`session`] — [`EmuSession`], the relay logic (spawn, pace the clock, stamp
//!   edges).
//! - [`link`] — the socket: connect, register, read loop, clock pacer.
//! - [`esp_emu`] — locating the esp-emu binary.
//! - [`console`] — the bounded firmware console log and ANSI stripping.

use std::collections::VecDeque;

use crate::niceview::Color;
use crate::niceview::{DISP_HEIGHT, DISP_WIDTH};

use crate::board::Switch;

mod console;
pub mod esp_emu;
mod link;
pub mod niceview_decode;
pub mod pca9555;
pub mod session;
pub mod wire;

pub use session::EmuSession;

/// State the session publishes for the UI (and tests). Same shape the old
/// `cosim_client::Shared` had, so the UI barely changed.
#[derive(Default)]
pub struct Shared {
    /// True while the emulator is running and the cosim link is alive.
    pub connected: bool,
    /// First fatal error, if any (shown in the status panel).
    pub error: Option<String>,
    /// The board's switches (known up front from `board.json`).
    pub switches: Vec<Switch>,
    /// The firmware console (bounded ring buffer).
    pub log: VecDeque<String>,
    /// The latest niceview frame decoded from the firmware's SPI writes, or
    /// `None` until the firmware has painted its first frame.
    pub screen: Option<Box<[[Color; DISP_WIDTH]; DISP_HEIGHT]>>,
    /// Bumped whenever `screen` is replaced, so the UI can tell a new frame has
    /// arrived without comparing framebuffers.
    pub screen_seq: u64,
    /// Set true the first time the firmware addresses the GPIO expander over
    /// I²C, so tests can tell "firmware doesn't use it yet" from "no event".
    pub expander_addressed: bool,
}
