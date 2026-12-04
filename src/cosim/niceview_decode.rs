//! Reconstruct the niceview framebuffer from the firmware's SPI writes.
//!
//! The firmware drives the 160x68 Sharp LCD by serialising a `DrawCmd` (see
//! `tk-pie/lib/src/esp32_niceview.rs`) and SPI-writing it. We observe those
//! writes over cosim (as [`super::wire::SpiTransfer`]s) and rebuild the frame.
//!
//! **DMA chunking:** the firmware's DMA tx buffer is 256 bytes but a WRITE frame
//! is [`FRAME_LEN`] (1498) bytes, so one `write_async` is clocked out as several
//! back-to-back SPI transfers while CS stays high. [`FrameAccumulator`] therefore
//! appends every transfer's `tx` and frames by *content length*, not per
//! transfer.
//!
//! **Frame format** (`#[repr(C, packed)]`, little side):
//! - `DrawCmd` = `command: u8` + `lines: [DrawCmdLine; 68]` + `_trailing: u8`.
//! - `DrawCmdLine` = `line_number: u8` + `pixel_octets: [u8; 20]` + `_trailing: u8`.
//! - Commands: `WRITE` (0x01) a full frame; `CLEAR` (0x04) sent as `[0x04, 0x00]`.
//! - **Pixel bit mapping** (mirrors `draw_pixel`): pixel `x` → octet `x >> 3`,
//!   bit `x & 7`; bit set (1) = White, clear (0) = Black. `y` is the line number.
//!
//! The LSB-first SPI setting is the on-wire *bit* order and does not change the
//! byte values esp-emu reports in `tx`, so the bytes are decoded as-is.

use niceview_lib::color::Color;
use niceview_lib::{DISP_HEIGHT, DISP_WIDTH};

/// WRITE command byte: a full frame follows.
const CMD_WRITE: u8 = 0x01;
/// CLEAR command byte: sent as `[0x04, 0x00]`, blanks the screen to white.
const CMD_CLEAR: u8 = 0x04;

/// Octets per line (160 / 8 = 20).
const LINE_LEN: usize = DISP_WIDTH / 8;
/// Bytes of one encoded line: `line_number` + octets + `_trailing_zero`.
const CMD_LINE_LEN: usize = 1 + LINE_LEN + 1;
/// A full WRITE frame: `command` + 68 lines + `_trailing_zero` = 1498.
pub const FRAME_LEN: usize = 1 + DISP_HEIGHT * CMD_LINE_LEN + 1;

/// A decoded 160x68 monochrome frame.
pub type Frame = [[Color; DISP_WIDTH]; DISP_HEIGHT];

/// Accumulates SPI transfers and pops complete display commands as frames.
#[derive(Default)]
pub struct FrameAccumulator {
    buf: Vec<u8>,
}

impl FrameAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one transfer's `tx` bytes.
    pub fn push(&mut self, tx: &[u8]) {
        self.buf.extend_from_slice(tx);
    }

    /// Pop the next complete command as a decoded frame, consuming its bytes.
    /// A WRITE needs [`FRAME_LEN`] bytes; a CLEAR 2. Returns `None` when more
    /// bytes are still needed. Leading bytes that are neither command are
    /// dropped to resync, rather than wedging the stream.
    pub fn next_frame(&mut self) -> Option<Box<Frame>> {
        loop {
            match self.buf.first().copied() {
                None => return None,
                Some(CMD_WRITE) => {
                    if self.buf.len() < FRAME_LEN {
                        return None;
                    }
                    let frame = parse_write(&self.buf[..FRAME_LEN]);
                    self.buf.drain(..FRAME_LEN);
                    return Some(frame);
                }
                Some(CMD_CLEAR) => {
                    if self.buf.len() < 2 {
                        return None;
                    }
                    self.buf.drain(..2);
                    return Some(Box::new([[Color::White; DISP_WIDTH]; DISP_HEIGHT]));
                }
                Some(_) => {
                    // Not a command boundary: drop one byte and resync.
                    self.buf.remove(0);
                }
            }
        }
    }
}

/// Decode a full WRITE frame (`buf.len() >= FRAME_LEN`, `buf[0] == CMD_WRITE`).
fn parse_write(buf: &[u8]) -> Box<Frame> {
    let mut frame = Box::new([[Color::Black; DISP_WIDTH]; DISP_HEIGHT]);
    for (y, row) in frame.iter_mut().enumerate() {
        // command byte + y encoded lines, then skip the line_number byte.
        let octets = &buf[1 + y * CMD_LINE_LEN + 1..1 + y * CMD_LINE_LEN + 1 + LINE_LEN];
        for (x, px) in row.iter_mut().enumerate() {
            let bit = (octets[x >> 3] >> (x & 0b111)) & 1;
            *px = if bit == 1 { Color::White } else { Color::Black };
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a WRITE frame buffer with the given pixels set White (rest Black).
    fn write_frame(white: &[(usize, usize)]) -> Vec<u8> {
        let mut buf = vec![0u8; FRAME_LEN];
        buf[0] = CMD_WRITE;
        for (n, chunk) in buf[1..FRAME_LEN - 1].chunks_mut(CMD_LINE_LEN).enumerate() {
            chunk[0] = n as u8; // line_number
        }
        for &(x, y) in white {
            let base = 1 + y * CMD_LINE_LEN + 1;
            buf[base + (x >> 3)] |= 1 << (x & 0b111);
        }
        buf
    }

    #[test]
    fn frame_len_is_1498() {
        assert_eq!(FRAME_LEN, 1498);
    }

    #[test]
    fn decodes_known_pixels() {
        let whites = [(0, 0), (7, 0), (8, 1), (159, 67)];
        let mut acc = FrameAccumulator::new();
        acc.push(&write_frame(&whites));
        let frame = acc.next_frame().expect("a complete frame");

        for y in 0..DISP_HEIGHT {
            for x in 0..DISP_WIDTH {
                let expect_white = whites.contains(&(x, y));
                let is_white = matches!(frame[y][x], Color::White);
                assert_eq!(is_white, expect_white, "pixel ({x},{y})");
            }
        }
    }

    #[test]
    fn reassembles_across_chunked_transfers() {
        // A frame split into 256-byte transfers, as the firmware's DMA clocks it.
        let buf = write_frame(&[(3, 4)]);
        let mut acc = FrameAccumulator::new();
        for chunk in buf.chunks(256) {
            assert!(acc.next_frame().is_none(), "incomplete until the last chunk");
            acc.push(chunk);
        }
        let frame = acc.next_frame().expect("a complete frame once all chunks arrive");
        assert!(matches!(frame[4][3], Color::White));
        assert!(matches!(frame[4][2], Color::Black));
    }

    #[test]
    fn clear_yields_all_white_and_consumes_two_bytes() {
        let mut acc = FrameAccumulator::new();
        acc.push(&[CMD_CLEAR, 0x00]);
        let frame = acc.next_frame().expect("a CLEAR frame");
        assert!(frame.iter().flatten().all(|c| matches!(c, Color::White)));
        assert!(acc.next_frame().is_none());
    }

    #[test]
    fn drops_unparseable_leading_bytes() {
        let mut acc = FrameAccumulator::new();
        acc.push(&[0x00, 0x99]); // neither WRITE nor CLEAR
        acc.push(&[CMD_CLEAR, 0x00]);
        // The junk is skipped and the CLEAR still decodes.
        assert!(acc.next_frame().is_some());
    }
}
