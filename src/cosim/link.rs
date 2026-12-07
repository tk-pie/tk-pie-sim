//! The cosim socket: connect and register with esp-emu, then run the read loop
//! (emulated time, bus answers, the niceview framebuffer) alongside the clock
//! pacer.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::console::set_error;
use super::niceview_decode::FrameAccumulator;
use super::pca9555::Pca9555;
use super::session::Inner;
use super::{wire, Shared};

/// Connect to the cosim port, register as the keys+clock device, then pump
/// frames (updating the clock) until the socket closes. Starts the pacer once
/// attached.
pub(super) fn run_cosim(inner: Arc<Inner>, shared: Arc<Mutex<Shared>>, port: u16) {
    let stream = match connect(port, &inner.stop) {
        Some(s) => s,
        None => {
            if !inner.stop.load(Ordering::Acquire) {
                set_error(&shared, "cosim port never opened; is esp-emu running?");
            }
            return;
        }
    };
    let mut read_half = match stream.try_clone() {
        Ok(r) => r,
        Err(e) => {
            set_error(&shared, &format!("cosim socket clone failed: {e}"));
            return;
        }
    };
    *inner.stream.lock().unwrap() = Some(stream);

    // Register as one consumer claiming the switch pads, the clock, and — if the
    // board has a screen — the niceview display's chip-select, so the firmware's
    // SPI writes to it are routed to us.
    let mut claims = vec![
        wire::gpio_claim(inner.gpios.iter().fold(0u64, |m, g| m | (1u64 << g))),
        wire::time_claim(),
    ];
    if let Some(nv) = &inner.niceview {
        claims.push(wire::spi_claim(nv.cs, nv.sck, nv.mosi));
        log::info!(
            "claiming niceview SPI (cs={}, sck={}, mosi={}, active-high)",
            nv.cs,
            nv.sck,
            nv.mosi
        );
    }
    if let Some(exp) = &inner.expander {
        claims.push(wire::i2c_claim(exp.address, exp.scl, exp.sda));
        log::info!(
            "claiming GPIO expander I2C (addr=0x{:02x}, scl={}, sda={})",
            exp.address,
            exp.scl,
            exp.sda
        );
    }
    let register_name = format!("tk-pie-sim keys {}", inner.label);
    if let Err(e) = inner.send(&wire::register(&register_name, &claims)) {
        set_error(&shared, &format!("register send failed: {e}"));
        return;
    }
    match wire::recv(&mut read_half) {
        Ok(Some((topic, ack))) => {
            let (ok, reason) = wire::accepted(&ack);
            if !ok {
                set_error(
                    &shared,
                    &format!("registration refused on {topic}: {reason}"),
                );
                return;
            }
        }
        _ => {
            set_error(&shared, "no register ack from emulator");
            return;
        }
    }
    inner.attached.store(true, Ordering::Release);
    log::info!(
        "keys device attached, driving GPIOs {:?} and holding the clock",
        inner.gpios
    );

    // Pacer thread: wall-paced time grants. As the clock holder we MUST keep
    // granting or esp-emu freezes.
    let pacer = {
        let inner = inner.clone();
        thread::spawn(move || pace_clock(inner))
    };

    // Read loop: decode frames, track emulated time for `now_estimate`, and
    // reconstruct the niceview framebuffer from the firmware's SPI writes.
    let mut screen = FrameAccumulator::new();
    let mut expander = Pca9555::new();
    let mut logged_first_xfer = false;
    let mut logged_first_frame = false;
    loop {
        if inner.stop.load(Ordering::Acquire) {
            break;
        }
        match wire::recv(&mut read_half) {
            Ok(Some((_topic, payload))) => {
                let msg = wire::decode(&payload);
                {
                    let mut c = inner.clock.lock().unwrap();
                    if let Some(t) = wire::sim_time(&msg) {
                        c.now = t;
                    }
                    c.now_wall = Some(Instant::now());
                }
                if let Some(xfer) = wire::bus_request(&msg) {
                    if !logged_first_xfer {
                        logged_first_xfer = true;
                        log::info!(
                            "niceview SPI: first transfer ({} bytes, first={:02x?}, rx_len={})",
                            xfer.tx.len(),
                            &xfer.tx[..xfer.tx.len().min(4)],
                            xfer.rx_len
                        );
                    }
                    // Answer only a transfer that reads; a write-only one
                    // (rx_len 0, which is all the display sends) is not awaited
                    // and a reply to it is refused.
                    if xfer.rx_len > 0 {
                        let padding = vec![0xFFu8; xfer.rx_len as usize];
                        let _ = inner.send(&wire::bus_reply(xfer.correlation_id, &padding));
                    }
                    screen.push(&xfer.tx);
                    while let Some(frame) = screen.next_frame() {
                        if !logged_first_frame {
                            logged_first_frame = true;
                            log::info!("niceview SPI: first frame decoded (live)");
                        }
                        let mut s = shared.lock().unwrap();
                        s.screen = Some(frame);
                        s.screen_seq = s.screen_seq.wrapping_add(1);
                    }
                } else if let Some(txn) = wire::i2c_request(&msg) {
                    // Answer the emulated GPIO expander. esp-emu stops the chip
                    // until we reply, and every I2C transaction to a claimed
                    // address must be answered (read, write, or probe).
                    if let Some(exp) = &inner.expander {
                        if txn.addr == exp.address {
                            {
                                let mut s = shared.lock().unwrap();
                                if !s.expander_addressed {
                                    s.expander_addressed = true;
                                    log::info!(
                                        "GPIO expander 0x{:02x}: first I2C transaction",
                                        exp.address
                                    );
                                }
                            }
                            // pins: 1 = released (high), 0 = pressed (low).
                            let pins = !exp.pressed.load(Ordering::Acquire);
                            let data = expander.transaction(
                                &txn.write,
                                txn.read_len as usize,
                                txn.continues,
                                pins,
                            );
                            let _ = inner.send(&wire::bus_reply_i2c(txn.correlation_id, &data));
                        }
                    }
                }
            }
            Ok(None) | Err(_) => break, // emulator left
        }
    }

    inner.stop.store(true, Ordering::Release);
    inner.attached.store(false, Ordering::Release);
    let _ = pacer.join();
    let mut s = shared.lock().unwrap();
    s.connected = false;
    s.error
        .get_or_insert_with(|| "emulator disconnected".to_string());
}

/// Grant the emulator emulated time in `grant_ms` chunks paced to wall-clock, so
/// it runs at ~real time without racing ahead. Runs until `stop` or the socket
/// closes.
fn pace_clock(inner: Arc<Inner>) {
    let slice_ns = (inner.grant_ms * 1_000_000.0) as u64;
    let period = Duration::from_secs_f64(inner.grant_ms / 1000.0);
    while !inner.stop.load(Ordering::Acquire) {
        if inner.send(&wire::time_grant(slice_ns)).is_err() {
            return;
        }
        thread::sleep(period);
    }
}

/// Connect to the cosim socket, waiting a few seconds for an emulator still
/// starting. `None` if it never opens or a stop was requested.
fn connect(port: u16, stop: &AtomicBool) -> Option<TcpStream> {
    let addr = format!("127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        match TcpStream::connect(&addr) {
            Ok(s) => return Some(s),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
    None
}

/// Grab a free localhost TCP port by binding to `:0` and dropping the listener.
pub(super) fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_port_is_usable() {
        let p = free_port().unwrap();
        assert!(p > 0);
    }
}
