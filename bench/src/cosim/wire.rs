//! The esp-emu co-simulation socket (`--cosim-tcp`), hand-rolled in Rust: the
//! TCP framing and the handful of protobuf messages the keys device needs,
//! encoded and decoded by hand with no protobuf library (pure `cargo`, no
//! `protoc`/`prost`).
//!
//! Field numbers are those of `cosim/proto/esp_cosim.proto` (kept in the tree as
//! the language-neutral wire reference) and match the validated Python
//! `cosim/cosim_tcp/wire.py` this ports. A field at its default (0, false,
//! empty) is normally absent on the wire, so decoders read one with a default.
//!
//! The surface actually used is tiny: encode `register` (with `gpio_claim` +
//! `time_claim`), `gpio_drive` and `time_grant`; decode `sim_time_ns`,
//! `gpio_level` and the register-ack's `accepted`/`reject_reason`.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

// ---------------------------------------------------------------- protobuf

/// Encode an unsigned varint.
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 0x7F {
        out.push(((n & 0x7F) as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out
}

/// A varint-wire-type field (`wire type 0`): tag + varint payload.
fn field(num: u32, value: u64) -> Vec<u8> {
    let mut out = varint((num as u64) << 3);
    out.extend_from_slice(&varint(value));
    out
}

/// A length-delimited field (`wire type 2`): tag + length + bytes.
fn ld(num: u32, inner: &[u8]) -> Vec<u8> {
    let mut out = varint(((num as u64) << 3) | 2);
    out.extend_from_slice(&varint(inner.len() as u64));
    out.extend_from_slice(inner);
    out
}

/// Read one varint from `buf` starting at `i`; returns (value, next index).
fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut v: u64 = 0;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(i)?;
        i += 1;
        v |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Some((v, i));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// A decoded protobuf field value.
#[derive(Debug, Clone)]
pub enum Val {
    Varint(u64),
    Bytes(Vec<u8>),
    Fixed64([u8; 8]),
    Fixed32([u8; 4]),
}

impl Val {
    fn as_varint(&self) -> u64 {
        match self {
            Val::Varint(v) => *v,
            _ => 0,
        }
    }
    fn as_bytes(&self) -> &[u8] {
        match self {
            Val::Bytes(b) => b,
            _ => &[],
        }
    }
}

/// A message's fields as {field number: value}, keeping the last of a repeated
/// field (mirrors Python `wire.decode`). Malformed input yields what parsed.
pub fn decode(buf: &[u8]) -> BTreeMap<u32, Val> {
    let mut out = BTreeMap::new();
    let mut i = 0usize;
    while i < buf.len() {
        let (tag, ni) = match read_varint(buf, i) {
            Some(x) => x,
            None => break,
        };
        i = ni;
        let num = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        match wire {
            0 => {
                let (v, ni) = match read_varint(buf, i) {
                    Some(x) => x,
                    None => break,
                };
                i = ni;
                out.insert(num, Val::Varint(v));
            }
            1 => {
                if i + 8 > buf.len() {
                    break;
                }
                let mut a = [0u8; 8];
                a.copy_from_slice(&buf[i..i + 8]);
                i += 8;
                out.insert(num, Val::Fixed64(a));
            }
            2 => {
                let (n, ni) = match read_varint(buf, i) {
                    Some(x) => x,
                    None => break,
                };
                i = ni;
                if i + (n as usize) > buf.len() {
                    break;
                }
                let v = buf[i..i + n as usize].to_vec();
                i += n as usize;
                out.insert(num, Val::Bytes(v));
            }
            5 => {
                if i + 4 > buf.len() {
                    break;
                }
                let mut a = [0u8; 4];
                a.copy_from_slice(&buf[i..i + 4]);
                i += 4;
                out.insert(num, Val::Fixed32(a));
            }
            _ => break,
        }
    }
    out
}

/// `EmulatorMessage.sim_time_ns` (field 1) if the frame carries one.
pub const SIM_TIME: u32 = 1;

// ---------------------------------------------------------------- encoders

/// A `Claim` with a `GpioClaim` (`Claim.gpio` = field 1): `drive_pins` is the
/// switch-pad bitmask; `watch_pins` emitted as 0 (we do not watch), matching the
/// validated Python encoder.
pub fn gpio_claim(drive_pins: u64) -> Vec<u8> {
    let mut g = field(1, drive_pins); // GpioClaim.drive_pins = 1
    g.extend_from_slice(&field(2, 0)); // GpioClaim.watch_pins = 2
    ld(1, &g) // Claim.gpio = 1
}

/// A `Claim` with an (empty) `TimeClaim` (`Claim.time` = field 23): makes this
/// consumer the clock holder; the chip advances only as far as `time_grant`
/// lets it.
pub fn time_claim() -> Vec<u8> {
    ld(23, &[])
}

/// An `EmulatorMessage.register` (field 4): proto_version 1, a log name, and the
/// already-encoded `Claim`s as repeated `Register.claims` (field 3).
pub fn register(name: &str, claims: &[Vec<u8>]) -> Vec<u8> {
    let mut reg = field(1, 1); // Register.proto_version = 1
    reg.extend_from_slice(&ld(2, name.as_bytes())); // Register.name = 2
    for c in claims {
        reg.extend_from_slice(&ld(3, c)); // Register.claims = 3
    }
    ld(4, &reg) // EmulatorMessage.register = 4
}

/// An `EmulatorMessage` driving a pad: `sim_time_ns` (field 1) + `GpioDrive`
/// (`EmulatorMessage.gpio_drive` = field 6; `GpioDrive.pin` = 1, `.level` = 2).
pub fn gpio_drive(at_ns: u64, pin: u32, level: bool) -> Vec<u8> {
    let mut g = field(1, pin as u64);
    g.extend_from_slice(&field(2, level as u64));
    let mut out = field(SIM_TIME, at_ns);
    out.extend_from_slice(&ld(6, &g));
    out
}

/// An `EmulatorMessage.time_grant` (field 40): let the chip run `advance_ns`
/// more of emulated time (`TimeGrant.advance_ns` = field 1). Requires a time
/// claim. Grants add up.
pub fn time_grant(advance_ns: u64) -> Vec<u8> {
    ld(40, &field(1, advance_ns))
}

// ---------------------------------------------------------------- decoders

/// `EmulatorMessage.sim_time_ns` (field 1) of an already-decoded frame.
pub fn sim_time(msg: &BTreeMap<u32, Val>) -> Option<u64> {
    msg.get(&SIM_TIME).map(|v| v.as_varint())
}

/// `(pin, level)` of a frame's `GpioLevel` (`EmulatorMessage.gpio_level` =
/// field 3; `GpioLevel.pin` = 1, `.level` = 2), else `None`.
pub fn gpio_level(msg: &BTreeMap<u32, Val>) -> Option<(u32, bool)> {
    let g = decode(msg.get(&3)?.as_bytes());
    Some((
        g.get(&1).map(|v| v.as_varint()).unwrap_or(0) as u32,
        g.get(&2).map(|v| v.as_varint()).unwrap_or(0) != 0,
    ))
}

/// Whether a `RegisterAck` took the registration, and its reject reason if not.
/// The ack is `EmulatorMessage.register_ack` (field 5); inside,
/// `RegisterAck.accepted` = field 5 and `RegisterAck.reject_reason` = field 6.
pub fn accepted(ack: &[u8]) -> (bool, String) {
    let top = decode(ack);
    let inner = match top.get(&5) {
        Some(v) => decode(v.as_bytes()),
        None => return (false, String::new()),
    };
    let ok = inner.get(&5).map(|v| v.as_varint()).unwrap_or(0) != 0;
    let reason = inner
        .get(&6)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    (ok, reason)
}

// ---------------------------------------------------------------- the socket

/// Frame a message: `u32` little-endian length + payload.
pub fn send(stream: &mut impl Write, msg: &[u8]) -> io::Result<()> {
    let mut framed = Vec::with_capacity(4 + msg.len());
    framed.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    framed.extend_from_slice(msg);
    stream.write_all(&framed)?;
    stream.flush()
}

/// The next frame as `(topic, payload)`, or `None` once the emulator has left
/// (clean EOF). The frame is `u32` LE length, then `u16` LE topic length +
/// topic bytes + payload (mirrors Python `wire.recv`).
pub fn recv(stream: &mut impl Read) -> io::Result<Option<(String, Vec<u8>)>> {
    let mut head = [0u8; 4];
    match read_exact_or_eof(stream, &mut head)? {
        false => return Ok(None),
        true => {}
    }
    let n = u32::from_le_bytes(head) as usize;
    let mut frame = vec![0u8; n];
    if !read_exact_or_eof(stream, &mut frame)? || n < 2 {
        return Ok(None);
    }
    let tl = u16::from_le_bytes([frame[0], frame[1]]) as usize;
    if 2 + tl > frame.len() {
        return Ok(None);
    }
    let topic = String::from_utf8_lossy(&frame[2..2 + tl]).into_owned();
    let payload = frame[2 + tl..].to_vec();
    Ok(Some((topic, payload)))
}

/// Fill `buf` fully; `Ok(false)` on a clean EOF before any byte, `Ok(true)` once
/// full. A partial read (EOF mid-frame) is treated as EOF too.
fn read_exact_or_eof(stream: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        for n in [0u64, 1, 127, 128, 300, 16384, 1_000_000_000, u64::MAX] {
            let enc = varint(n);
            let (dec, i) = read_varint(&enc, 0).unwrap();
            assert_eq!(dec, n);
            assert_eq!(i, enc.len());
        }
    }

    #[test]
    fn decode_reads_fields() {
        // field 1 varint = 42, field 6 length-delimited = {field1=9, field2=1}
        let msg = gpio_drive(42, 9, true);
        let m = decode(&msg);
        assert_eq!(sim_time(&m), Some(42));
        let inner = decode(m.get(&6).unwrap().as_bytes());
        assert_eq!(inner.get(&1).unwrap().as_varint(), 9);
        assert_eq!(inner.get(&2).unwrap().as_varint(), 1);
    }

    #[test]
    fn time_grant_shape() {
        let m = decode(&time_grant(10_000_000));
        let tg = decode(m.get(&40).unwrap().as_bytes());
        assert_eq!(tg.get(&1).unwrap().as_varint(), 10_000_000);
    }

    #[test]
    fn register_shape() {
        let claims = vec![gpio_claim(0b101), time_claim()];
        let m = decode(&register("tk-pie-sim keys", &claims));
        let reg = decode(m.get(&4).unwrap().as_bytes());
        assert_eq!(reg.get(&1).unwrap().as_varint(), 1); // proto_version
        assert_eq!(
            String::from_utf8_lossy(reg.get(&2).unwrap().as_bytes()),
            "tk-pie-sim keys"
        );
        // last repeated claim wins in the map: the time claim (Claim.time=23).
        let last_claim = decode(reg.get(&3).unwrap().as_bytes());
        assert!(last_claim.contains_key(&23));
    }

    #[test]
    fn accepted_decodes() {
        // Build an ack: EmulatorMessage.register_ack(5){ accepted(5)=1 }
        let inner = field(5, 1);
        let ack = ld(5, &inner);
        let (ok, reason) = accepted(&ack);
        assert!(ok);
        assert!(reason.is_empty());

        let inner = {
            let mut b = field(5, 0);
            b.extend_from_slice(&ld(6, b"pin taken"));
            b
        };
        let ack = ld(5, &inner);
        let (ok, reason) = accepted(&ack);
        assert!(!ok);
        assert_eq!(reason, "pin taken");
    }
}
