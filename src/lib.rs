//! tk-pie-sim bench library: the headless cosim layer, usable by the egui bin
//! (`main.rs`) and by the integration tests (`tests/`).
//!
//! The SIL drives the REAL esp32-c6 firmware image running in esp-emu over the
//! co-simulation socket — no Python, one `cargo`-only process. See [`cosim`] for
//! the protocol + relay logic, [`config`] for the launch settings and [`board`]
//! for the switch → GPIO map.

pub mod board;
pub mod config;
pub mod cosim;
pub mod niceview;
