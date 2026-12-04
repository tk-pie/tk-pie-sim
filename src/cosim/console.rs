//! The firmware console log the UI shows: bounded, with ANSI colour stripped.

use std::sync::{Arc, Mutex};

use super::Shared;

/// Max log lines retained for the UI (bounded, as the Python relay was).
const MAX_LOG_LINES: usize = 2000;

pub(super) fn push_log(shared: &Arc<Mutex<Shared>>, line: String) {
    let mut s = shared.lock().unwrap();
    s.log.push_back(line);
    while s.log.len() > MAX_LOG_LINES {
        s.log.pop_front();
    }
}

pub(super) fn set_error(shared: &Arc<Mutex<Shared>>, msg: &str) {
    log::error!("{msg}");
    let mut s = shared.lock().unwrap();
    s.connected = false;
    s.error.get_or_insert_with(|| msg.to_string());
}

/// Remove ANSI CSI escape sequences (esp-println colours the console).
pub(super) fn strip_ansi(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            // Skip until a final byte in the range @..~ (0x40..=0x7e).
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1; // consume the final byte
            }
        } else {
            // Copy this UTF-8 char whole.
            let ch_len = utf8_len(bytes[i]);
            let end = (i + ch_len).min(bytes.len());
            out.push_str(&s[i..end]);
            i = end;
        }
    }
    out
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_sgr_sequences() {
        let s = "\x1b[32m[test] got event Press\x1b[0m";
        assert_eq!(strip_ansi(s), "[test] got event Press");
    }

    #[test]
    fn keeps_plain_and_unicode() {
        assert_eq!(strip_ansi("plain → ok"), "plain → ok");
    }
}
