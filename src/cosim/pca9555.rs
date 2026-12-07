//! A pure software model of the **PCA9555** 16-bit I²C GPIO expander — enough of
//! the datasheet behaviour to answer the firmware's register traffic as a real
//! chip would, driven by externally-injected pin levels.
//!
//! Deliberately written from the datasheet, **not** from the firmware's driver,
//! so it is an independent oracle: a driver bug (wrong command byte, polarity, or
//! reliance on auto-increment that doesn't hold) surfaces here instead of being
//! silently mirrored.
//!
//! Register map (command byte, 3 LSBs): 0/1 input port, 2/3 output port, 4/5
//! polarity inversion, 6/7 configuration. The command pointer **auto-increments**
//! `(ptr + 1) % 8` after every byte read or written. Reset defaults: config =
//! 0xFF (all inputs), output = 0xFF, polarity = 0x00.
//!
//! Pins are active-low with pull-ups: a pressed switch pulls its pin **low (0)**,
//! released reads **high (1)**. The caller passes the live 16-bit pin word
//! (`pins`), port 0 in the low byte, port 1 in the high byte.

/// The PCA9555's writable register state plus its command pointer. Input-port
/// reads are computed from the `pins` argument, not stored.
#[derive(Debug, Clone)]
pub struct Pca9555 {
    /// Command register pointer (0..=7).
    ptr: u8,
    /// Output port registers 2/3 (unused by the input-only keyboard, modelled
    /// for faithfulness).
    output: [u8; 2],
    /// Polarity inversion registers 4/5: XORed into the input-port read.
    polarity: [u8; 2],
    /// Configuration registers 6/7 (1 = input). Modelled; not needed to compute
    /// the input read in this bench (nothing else drives the pins).
    config: [u8; 2],
}

impl Default for Pca9555 {
    fn default() -> Self {
        Self::new()
    }
}

impl Pca9555 {
    /// A freshly powered-on expander: all-input config, outputs high, no polarity
    /// inversion, pointer at 0.
    pub fn new() -> Self {
        Pca9555 {
            ptr: 0,
            output: [0xFF; 2],
            polarity: [0x00; 2],
            config: [0xFF; 2],
        }
    }

    /// Read register `idx` (0..=7). `pins` supplies the live pin levels for the
    /// two input-port registers (XORed with polarity).
    fn read_reg(&self, idx: u8, pins: u16) -> u8 {
        match idx {
            0 => (pins as u8) ^ self.polarity[0],
            1 => ((pins >> 8) as u8) ^ self.polarity[1],
            2 => self.output[0],
            3 => self.output[1],
            4 => self.polarity[0],
            5 => self.polarity[1],
            6 => self.config[0],
            7 => self.config[1],
            _ => 0xFF,
        }
    }

    /// Write `val` to register `idx`. The input-port registers (0/1) are
    /// read-only and ignore the write.
    fn write_reg(&mut self, idx: u8, val: u8) {
        match idx {
            2 => self.output[0] = val,
            3 => self.output[1] = val,
            4 => self.polarity[0] = val,
            5 => self.polarity[1] = val,
            6 => self.config[0] = val,
            7 => self.config[1] = val,
            _ => {} // 0/1 input port: read-only
        }
    }

    /// Run one I²C transaction and return the `read_len` bytes read back.
    ///
    /// `write` is every byte the master clocked out: when non-empty (and not a
    /// continuation) its first byte sets the command pointer and the rest are
    /// written to successive registers. Then `read_len` bytes are read from the
    /// pointer. Every byte read or written advances the pointer `(ptr + 1) % 8`.
    /// `continues` marks a split read's later piece: the pointer carries over and
    /// no command byte is consumed.
    pub fn transaction(&mut self, write: &[u8], read_len: usize, continues: bool, pins: u16) -> Vec<u8> {
        if !continues {
            if let Some((&cmd, data)) = write.split_first() {
                self.ptr = cmd & 0x07; // only the 3 LSBs index a register
                for &byte in data {
                    self.write_reg(self.ptr, byte);
                    self.ptr = (self.ptr + 1) % 8;
                }
            }
        }
        let mut out = Vec::with_capacity(read_len);
        for _ in 0..read_len {
            out.push(self.read_reg(self.ptr, pins));
            self.ptr = (self.ptr + 1) % 8;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_inputs_all_released() {
        let mut d = Pca9555::new();
        // write=[0] (command: input port 0), read 2 bytes, nothing pressed.
        assert_eq!(d.transaction(&[0x00], 2, false, 0xFFFF), vec![0xFF, 0xFF]);
    }

    #[test]
    fn read_inputs_one_pressed() {
        let mut d = Pca9555::new();
        // press port0 bit3 => that pin low => pins bit3 = 0.
        let pins = 0xFFFF & !(1 << 3);
        assert_eq!(d.transaction(&[0x00], 2, false, pins), vec![0xF7, 0xFF]);
    }

    #[test]
    fn polarity_inverts_input_read() {
        let mut d = Pca9555::new();
        // set polarity both 0xFF (auto-increment reg4 -> reg5).
        assert_eq!(d.transaction(&[0x04, 0xFF, 0xFF], 0, false, 0xFFFF), Vec::<u8>::new());
        assert_eq!(d.transaction(&[0x00], 2, false, 0xFFFF), vec![0x00, 0x00]); // 0xFF ^ 0xFF
    }

    #[test]
    fn configure_inputs_then_readback_uses_autoincrement() {
        let mut d = Pca9555::new();
        assert_eq!(d.transaction(&[0x06, 0xAA, 0x55], 0, false, 0xFFFF), Vec::<u8>::new());
        assert_eq!(d.transaction(&[0x06], 2, false, 0xFFFF), vec![0xAA, 0x55]); // reg6 then reg7
    }

    #[test]
    fn pointer_rolls_over_from_7_to_0() {
        let mut d = Pca9555::new();
        // start at reg 7 (config1=0xFF), read 2 => cfg1 then input0 (wrap to 0).
        assert_eq!(d.transaction(&[0x07], 2, false, 0xFFFF), vec![0xFF, 0xFF]);
    }

    #[test]
    fn continues_resumes_without_resetting_pointer() {
        let mut d = Pca9555::new();
        let first = d.transaction(&[0x00], 1, false, 0xFFFF); // read input0, ptr now 1
        assert_eq!(first, vec![0xFF]);
        let next = d.transaction(&[], 1, true, 0x00FF); // continuation: read input1
        assert_eq!(next, vec![0x00]); // port1 pins all low
    }

    #[test]
    fn output_write_then_readback() {
        let mut d = Pca9555::new();
        d.transaction(&[0x02, 0x12, 0x34], 0, false, 0xFFFF);
        assert_eq!(d.transaction(&[0x02], 2, false, 0xFFFF), vec![0x12, 0x34]);
    }
}
