//! The esp-emu co-simulation socket (`--cosim-tcp`), hand-rolled in Rust: the
//! TCP framing and the handful of protobuf messages the keys device needs,
//! encoded and decoded by hand with no protobuf library (pure `cargo`, no
//! `protoc`/`prost`).
//!
//! Field numbers are those of Espressif's esp-emu `esp_cosim.proto` (upstream,
//! Apache-2.0; not vendored here). A field at its default (0, false, empty) is
//! normally absent on the wire, so decoders read one with a default.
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

/// A `Claim` with a `SpiClaim` (`Claim.spi` = field 3): "I am the SPI device on
/// this chip select." The niceview CS is a plain active-high GPIO (not the
/// controller's hardware CS), so `cs_active_high` = true (field 7); the emulator
/// then takes the bus from `clk_pin`/`mosi_pin` and routes each transfer to us
/// while the CS pad is at its selecting (high) level. `clk_pin`/`mosi_pin` are
/// corroboration only (the display is write-only: no MISO).
///
/// `SpiClaim` fields: `cs_pin` = 1, `clk_pin` = 2, `mosi_pin` = 3,
/// `cs_active_high` = 7.
pub fn spi_claim(cs_pin: u32, clk_pin: u32, mosi_pin: u32) -> Vec<u8> {
    let mut s = field(1, cs_pin as u64); // SpiClaim.cs_pin = 1
    s.extend_from_slice(&field(2, clk_pin as u64)); // SpiClaim.clk_pin = 2
    s.extend_from_slice(&field(3, mosi_pin as u64)); // SpiClaim.mosi_pin = 3
    s.extend_from_slice(&field(7, 1)); // SpiClaim.cs_active_high = 7 (true)
    ld(3, &s) // Claim.spi = 3
}

/// An `EmulatorMessage.bus_reply` (field 8) answering a `BusRequest` for an SPI
/// transfer: `BusReply.correlation_id` = 1 (echoed from the request), `.ack` = 2
/// (true), `.data` = 3 (the `rx_len` bytes read back, 0xFF-padded; omitted when
/// empty), `.op` = 4 = `BUS_OP_SPI` (2).
///
/// Only sent for a transfer that reads (`rx_len > 0`): a write-only transfer
/// (`rx_len == 0`) has already completed when the request is sent and the guest
/// is not waiting on it, so the emulator refuses any reply to one.
pub fn bus_reply(correlation_id: u64, data: &[u8]) -> Vec<u8> {
    let mut r = field(1, correlation_id); // BusReply.correlation_id = 1
    r.extend_from_slice(&field(2, 1)); // BusReply.ack = 2 (true)
    if !data.is_empty() {
        r.extend_from_slice(&ld(3, data)); // BusReply.data = 3
    }
    r.extend_from_slice(&field(4, 2)); // BusReply.op = 4 = BUS_OP_SPI
    ld(8, &r) // EmulatorMessage.bus_reply = 8
}

/// A `Claim` with an `I2cClaim` (`Claim.i2c` = field 2): "I am the I2C device at
/// `addr` on this bus." `addr` is the 7-bit address, unshifted. `scl`/`sda` name
/// the bus pins (both present); the emulator routes a transaction to the
/// claimant of its address.
///
/// `I2cClaim` fields: `addr` = 1, `scl_pin` = 2, `sda_pin` = 3.
pub fn i2c_claim(addr: u8, scl: u32, sda: u32) -> Vec<u8> {
    let mut c = field(1, addr as u64); // I2cClaim.addr = 1
    c.extend_from_slice(&field(2, scl as u64)); // scl_pin = 2
    c.extend_from_slice(&field(3, sda as u64)); // sda_pin = 3
    ld(2, &c) // Claim.i2c = 2
}

/// An `EmulatorMessage.bus_reply` (field 8) answering an I2C `BusRequest`:
/// `correlation_id` = 1 (echoed), `ack` = 2 (true — we are present), `data` = 3
/// (the read bytes, omitted when empty, e.g. a write or a probe), `op` = 4 =
/// `BUS_OP_I2C` (1). Fewer bytes than `read_len` are padded with 0xFF by the
/// emulator.
pub fn bus_reply_i2c(correlation_id: u64, data: &[u8]) -> Vec<u8> {
    let mut r = field(1, correlation_id); // BusReply.correlation_id = 1
    r.extend_from_slice(&field(2, 1)); // ack = 2 (true)
    if !data.is_empty() {
        r.extend_from_slice(&ld(3, data)); // data = 3
    }
    r.extend_from_slice(&field(4, 1)); // op = 4 = BUS_OP_I2C
    ld(8, &r) // EmulatorMessage.bus_reply = 8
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

/// An SPI transfer the guest clocked out, decoded from a `BusRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpiTransfer {
    /// Echo this in the [`bus_reply`].
    pub correlation_id: u64,
    /// The data phase the master clocked out (`SpiTransfer.tx`).
    pub tx: Vec<u8>,
    /// Bytes the master reads back (`SpiTransfer.rx_len`); 0 = a write.
    pub rx_len: u32,
}

/// The SPI transfer of a frame's `BusRequest`, else `None`. The request is
/// `EmulatorMessage.bus_request` (field 7); inside, `BusRequest.correlation_id`
/// = 1 and `BusRequest.op.spi` = 3 (a `SpiTransfer`, with `tx` = 3 and
/// `rx_len` = 4). An I2C request (no `spi` sub-field) yields `None`.
pub fn bus_request(msg: &BTreeMap<u32, Val>) -> Option<SpiTransfer> {
    let req = decode(msg.get(&7)?.as_bytes());
    let spi = decode(req.get(&3)?.as_bytes()); // BusRequest.op.spi = 3
    Some(SpiTransfer {
        correlation_id: req.get(&1).map(|v| v.as_varint()).unwrap_or(0),
        tx: spi.get(&3).map(|v| v.as_bytes().to_vec()).unwrap_or_default(),
        rx_len: spi.get(&4).map(|v| v.as_varint()).unwrap_or(0) as u32,
    })
}

/// An I2C transaction the guest issued, decoded from a `BusRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct I2cTransaction {
    /// Echo this in the [`bus_reply_i2c`].
    pub correlation_id: u64,
    /// IDF `i2c_port_t`: 0, or 1 where the chip has two.
    pub bus: u32,
    /// 7-bit address, unshifted.
    pub addr: u8,
    /// Every byte the master clocked out (command byte then any data).
    pub write: Vec<u8>,
    /// Bytes the master expects back; 0 = write-only.
    pub read_len: u32,
    /// A continuation of a split read: resume from the current pointer, no write.
    pub continues: bool,
}

/// The I2C transaction of a frame's `BusRequest`, else `None`. The request is
/// `EmulatorMessage.bus_request` (field 7); inside, `BusRequest.correlation_id`
/// = 1 and `BusRequest.op.i2c` = 2 (an `I2cTransaction`, with `bus` = 1,
/// `addr` = 2, `write` = 3, `read_len` = 4, `continues` = 5). An SPI request
/// (no `i2c` sub-field) yields `None`.
pub fn i2c_request(msg: &BTreeMap<u32, Val>) -> Option<I2cTransaction> {
    let req = decode(msg.get(&7)?.as_bytes());
    let i2c = decode(req.get(&2)?.as_bytes()); // BusRequest.op.i2c = 2
    Some(I2cTransaction {
        correlation_id: req.get(&1).map(|v| v.as_varint()).unwrap_or(0),
        bus: i2c.get(&1).map(|v| v.as_varint()).unwrap_or(0) as u32,
        addr: i2c.get(&2).map(|v| v.as_varint()).unwrap_or(0) as u8,
        write: i2c.get(&3).map(|v| v.as_bytes().to_vec()).unwrap_or_default(),
        read_len: i2c.get(&4).map(|v| v.as_varint()).unwrap_or(0) as u32,
        continues: i2c.get(&5).map(|v| v.as_varint()).unwrap_or(0) != 0,
    })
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
    fn spi_claim_shape() {
        let m = decode(&spi_claim(23, 22, 21));
        let spi = decode(m.get(&3).unwrap().as_bytes()); // Claim.spi = 3
        assert_eq!(spi.get(&1).unwrap().as_varint(), 23); // cs_pin
        assert_eq!(spi.get(&2).unwrap().as_varint(), 22); // clk_pin
        assert_eq!(spi.get(&3).unwrap().as_varint(), 21); // mosi_pin
        assert_eq!(spi.get(&7).unwrap().as_varint(), 1); // cs_active_high
    }

    #[test]
    fn bus_request_decodes_spi_transfer() {
        // EmulatorMessage.bus_request(7){ correlation_id(1)=9, spi(3){ tx(3)=..,
        // rx_len(4)=0 } }
        let spi = {
            let mut b = ld(3, &[0x01, 0xaa, 0xbb]); // SpiTransfer.tx = 3
            b.extend_from_slice(&field(4, 0)); // SpiTransfer.rx_len = 4
            b
        };
        let req = {
            let mut b = field(1, 9); // BusRequest.correlation_id = 1
            b.extend_from_slice(&ld(3, &spi)); // BusRequest.op.spi = 3
            b
        };
        let msg = ld(7, &req); // EmulatorMessage.bus_request = 7
        let xfer = bus_request(&decode(&msg)).unwrap();
        assert_eq!(xfer.correlation_id, 9);
        assert_eq!(xfer.tx, vec![0x01, 0xaa, 0xbb]);
        assert_eq!(xfer.rx_len, 0);

        // An I2C request (no spi sub-field) is not an SPI transfer.
        let i2c = ld(7, &field(1, 1));
        assert_eq!(bus_request(&decode(&i2c)), None);
    }

    #[test]
    fn bus_reply_shape() {
        // A read: rx_len bytes come back.
        let m = decode(&bus_reply(9, &[0xff, 0xff]));
        let r = decode(m.get(&8).unwrap().as_bytes()); // EmulatorMessage.bus_reply = 8
        assert_eq!(r.get(&1).unwrap().as_varint(), 9); // correlation_id
        assert_eq!(r.get(&2).unwrap().as_varint(), 1); // ack = true
        assert_eq!(r.get(&3).unwrap().as_bytes(), &[0xff, 0xff]); // data
        assert_eq!(r.get(&4).unwrap().as_varint(), 2); // op = BUS_OP_SPI

        // An empty (would-be write) reply omits the data field.
        let m = decode(&bus_reply(1, &[]));
        let r = decode(m.get(&8).unwrap().as_bytes());
        assert!(r.get(&3).is_none());
    }

    #[test]
    fn i2c_claim_shape() {
        let m = decode(&i2c_claim(0x20, 7, 6));
        let c = decode(m.get(&2).unwrap().as_bytes()); // Claim.i2c = 2
        assert_eq!(c.get(&1).unwrap().as_varint(), 0x20); // addr
        assert_eq!(c.get(&2).unwrap().as_varint(), 7); // scl_pin
        assert_eq!(c.get(&3).unwrap().as_varint(), 6); // sda_pin
    }

    #[test]
    fn i2c_request_decodes() {
        // bus_request(7){ correlation_id(1)=5, i2c(2){ bus(1)=0, addr(2)=0x20,
        //                 write(3)=[0x00], read_len(4)=2, continues(5) absent } }
        let i2c = {
            let mut b = field(1, 0); // bus
            b.extend_from_slice(&field(2, 0x20)); // addr
            b.extend_from_slice(&ld(3, &[0x00])); // write
            b.extend_from_slice(&field(4, 2)); // read_len
            b
        };
        let req = {
            let mut b = field(1, 5);
            b.extend_from_slice(&ld(2, &i2c)); // BusRequest.op.i2c = 2
            b
        };
        let msg = ld(7, &req);
        let t = i2c_request(&decode(&msg)).unwrap();
        assert_eq!(
            (t.correlation_id, t.addr, t.read_len, t.continues),
            (5, 0x20, 2, false)
        );
        assert_eq!(t.write, vec![0x00]);

        // An SPI bus request (op.spi = 3, no i2c sub-field) is not an I2C one.
        let spi = {
            let mut b = ld(3, &[0x01]); // SpiTransfer.tx
            b.extend_from_slice(&field(4, 0)); // rx_len
            b
        };
        let spi_req = {
            let mut b = field(1, 7);
            b.extend_from_slice(&ld(3, &spi)); // BusRequest.op.spi = 3
            b
        };
        assert!(i2c_request(&decode(&ld(7, &spi_req))).is_none());
    }

    #[test]
    fn bus_reply_i2c_shape() {
        let m = decode(&bus_reply_i2c(5, &[0xff, 0xff]));
        let b = decode(m.get(&8).unwrap().as_bytes());
        assert_eq!(b.get(&1).unwrap().as_varint(), 5); // correlation_id
        assert_eq!(b.get(&2).unwrap().as_varint(), 1); // ack
        assert_eq!(b.get(&3).unwrap().as_bytes(), &[0xff, 0xff]); // data
        assert_eq!(b.get(&4).unwrap().as_varint(), 1); // op = BUS_OP_I2C

        // A write/probe (empty data) omits the data field.
        let m = decode(&bus_reply_i2c(1, &[]));
        let b = decode(m.get(&8).unwrap().as_bytes());
        assert!(b.get(&3).is_none());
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
