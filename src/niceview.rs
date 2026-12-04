//! Shared niceview display primitives: the monochrome `Color` type plus the
//! fixed panel dimensions. Kept definitionally identical to the tk-pie
//! firmware's `niceview-lib` so the decoded framebuffer matches the device. All
//! rendering is done by the firmware; the sim only decodes and blits.

/// Display width in pixels.
pub const DISP_WIDTH: usize = 160;

/// Display height in pixels.
pub const DISP_HEIGHT: usize = 68;

/// Monochrome color.
#[repr(u8)]
#[derive(Clone, Copy)]
pub enum Color {
    /// Off pixel.
    Black = 0,
    /// On pixel.
    White = 0xff,
}
