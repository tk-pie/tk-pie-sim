//! `EmuSession`: the whole tk-pie-sim relay folded into the Rust bench. It owns
//! esp-emu's lifecycle, speaks the cosim protocol directly (see [`super::wire`]),
//! and exposes `press`/`release` plus a `Shared` snapshot the UI renders.
//!
//! This replaces the three-process split (esp-emu ⇄ Python relay ⇄ egui over a
//! JSON control socket) with one process. The validated timing behavior is
//! ported verbatim from `cosim/keys_relay.py`:
//!
//! 1. **Hold the clock** (`time_claim`) and **pace it** in small wall-clock
//!    slices (`pacer` thread). As the clock holder we MUST keep granting or the
//!    emulator freezes; without it esp-emu free-runs the emulated clock seconds
//!    ahead of wall-clock in bursts and an injected keypress only surfaces
//!    seconds later.
//! 2. **Drive edges immediately** on command (not queued in a frame loop), so a
//!    press wakes a standing-still emulator.
//! 3. **Stamp each edge** at a wall-extrapolated, strictly-increasing emulated
//!    time ([`Inner::now_estimate`]), spaced by ≥ [`MIN_EDGE_GAP_NS`], so even a
//!    fast tap is a real non-zero-width pulse the firmware's edge interrupt sees.

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::board::{Niceview, Switch};
use crate::config::HalfConfig;

use super::console::{push_log, strip_ansi};
use super::esp_emu::find_esp_emu;
use super::link::{free_port, run_cosim};
use super::wire;
use super::Shared;

/// Floor on the emulated-time gap between consecutive edges, so even a very fast
/// tap becomes a non-zero-width pulse the firmware's falling-edge interrupt can
/// see. 2 ms is well under human tap speed yet comfortably above esp-emu's
/// edge-delivery granularity.
const MIN_EDGE_GAP_NS: u64 = 2_000_000;

/// The GPIO expander this session emulates on the I²C bus: its address and bus
/// pins (for the claim), plus the shared "pressed bits" word the UI sets and the
/// read loop reflects on input-port reads. Bit `port*8 + bit` = 1 while held.
pub(super) struct ExpanderCfg {
    pub(super) address: u8,
    pub(super) scl: u32,
    pub(super) sda: u32,
    pub(super) pressed: Arc<AtomicU16>,
}

pub(super) struct ClockState {
    /// Emulated time (ns) of the last frame that carried one.
    pub(super) now: u64,
    /// `Instant` when any frame last arrived (for wall-extrapolation).
    pub(super) now_wall: Option<Instant>,
}

/// State shared between the UI, the reader thread, the pacer thread and the
/// drive calls. The `stream` mutex doubles as the send lock that serializes
/// pacer grants against drives on the one socket.
pub(super) struct Inner {
    /// Write half of the cosim socket, set once registration succeeds. Locking
    /// it serializes concurrent sends (grants vs. drives).
    pub(super) stream: Mutex<Option<TcpStream>>,
    pub(super) clock: Mutex<ClockState>,
    /// Emulated time of the last edge stamped, to force the next strictly after.
    last_stamp: Mutex<u64>,
    /// True once the keys device has registered and may be driven.
    pub(super) attached: AtomicBool,
    /// Set to tear every thread down.
    pub(super) stop: AtomicBool,
    pub(super) gpios: Vec<u32>,
    pub(super) grant_ms: f64,
    /// Half label (`"left"` / `"right"`), for the cosim register name.
    pub(super) label: String,
    /// The niceview display's SPI wiring, if the board has a screen. When set,
    /// the session claims the display's chip-select and reconstructs its
    /// framebuffer from the firmware's SPI writes.
    pub(super) niceview: Option<Niceview>,
    /// The GPIO expander this session emulates, if the board has one. When set,
    /// the session claims its I²C address and answers its register reads from the
    /// injected `pressed` state.
    pub(super) expander: Option<ExpanderCfg>,
}

impl Inner {
    /// Send a framed message under the send lock. Errors if not connected.
    pub(super) fn send(&self, msg: &[u8]) -> std::io::Result<()> {
        let mut guard = self.stream.lock().unwrap();
        match guard.as_mut() {
            Some(s) => wire::send(s, msg),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "cosim socket not connected",
            )),
        }
    }

    /// Current emulated time (ns), extrapolated past the last frame with
    /// wall-clock (valid while we hold the clock at ~real time).
    fn now_estimate(&self) -> u64 {
        let c = self.clock.lock().unwrap();
        match c.now_wall {
            None => c.now,
            Some(w) => c.now.saturating_add(w.elapsed().as_nanos() as u64),
        }
    }

    /// Drive a switch pad right away. `level` is active-low: press drives low
    /// (`false`), release high (`true`). May be called before the device has
    /// registered, so waits briefly for attach.
    ///
    /// The edge is stamped at `now_estimate()` forced strictly after the
    /// previous edge by ≥ `MIN_EDGE_GAP_NS`, so press and release land at
    /// distinct, ordered emulated times even for a fast tap.
    fn drive(&self, gpio: u32, level: bool) {
        if !self.gpios.contains(&gpio) {
            log::warn!("ignoring unknown gpio {gpio}");
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.attached.load(Ordering::Acquire) {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            if Instant::now() >= deadline {
                log::warn!("drive gpio {gpio} dropped: device never attached");
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // Hold last_stamp across stamping AND the send, so edges reach the
        // socket in their stamped order (mirrors the Python stamp lock).
        let mut last = self.last_stamp.lock().unwrap();
        let stamp = self.now_estimate().max(*last + MIN_EDGE_GAP_NS);
        *last = stamp;
        if let Err(e) = self.send(&wire::gpio_drive(stamp, gpio, level)) {
            log::warn!("drive gpio {gpio} failed: {e}");
            return;
        }
        log::debug!("drive gpio {gpio} (level={}) @stamp={stamp}", level as u8);
    }

    /// Set or clear an expander switch's pressed bit (`port*8 + bit`). A pressed
    /// bit pulls its input pin low; the read loop reflects it on the next
    /// input-port read (the firmware polls, so no edge stamping is needed).
    fn set_expander_bit(&self, port: u8, bit: u8, pressed: bool) {
        let Some(exp) = &self.expander else {
            log::warn!("ignoring expander press: board has no expander");
            return;
        };
        let mask = 1u16 << (port * 8 + bit);
        if pressed {
            exp.pressed.fetch_or(mask, Ordering::AcqRel);
        } else {
            exp.pressed.fetch_and(!mask, Ordering::AcqRel);
        }
        log::debug!("expander P{port}_{bit} pressed={pressed}");
    }
}

/// A running emulator + cosim session. Dropping it tears everything down.
pub struct EmuSession {
    inner: Arc<Inner>,
    pub shared: Arc<Mutex<Shared>>,
    child: Mutex<Option<Child>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl EmuSession {
    /// Spawn esp-emu with the real firmware and begin driving it over cosim.
    /// Returns once esp-emu has launched; the cosim connect/register happens on
    /// a background thread, so `shared.connected` reflects the live state.
    pub fn start(config: HalfConfig) -> std::io::Result<EmuSession> {
        let switches: Vec<Switch> = config.board.switches.clone();
        let gpios = config.board.gpios();
        let niceview = config.board.niceview.clone();
        let expander = config.board.expander.as_ref().map(|e| ExpanderCfg {
            address: e.address,
            scl: e.scl,
            sda: e.sda,
            pressed: Arc::new(AtomicU16::new(0)),
        });
        let label = config.label.clone();

        // A free port if the caller did not pin one.
        let port = if config.cosim_port != 0 {
            config.cosim_port
        } else {
            free_port()?
        };

        let esp_emu = config.esp_emu_path.clone().unwrap_or_else(find_esp_emu);

        let firmware = config.firmware.clone();
        let emu_cmd = vec![
            "--chip".to_string(),
            config.chip.clone(),
            "--console".to_string(),
            "usb-jtag".to_string(),
            "--cosim-tcp".to_string(),
            format!("127.0.0.1:{port}"),
            "--firmware".to_string(),
            firmware.to_string_lossy().into_owned(),
        ];
        log::info!("launching: {} {}", esp_emu.display(), emu_cmd.join(" "));

        let mut child = Command::new(&esp_emu)
            .args(&emu_cmd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let shared = Arc::new(Mutex::new(Shared {
            connected: true, // emulator process is up
            error: None,
            switches,
            log: Default::default(),
            screen: None,
            screen_seq: 0,
            expander_addressed: false,
        }));

        let inner = Arc::new(Inner {
            stream: Mutex::new(None),
            clock: Mutex::new(ClockState {
                now: 0,
                now_wall: None,
            }),
            last_stamp: Mutex::new(0),
            attached: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            gpios,
            grant_ms: config.grant_ms,
            label: label.clone(),
            niceview,
            expander,
        });

        let mut threads = Vec::new();

        // Console thread: pump esp-emu stdout (and stderr) into the log, strip
        // ANSI, echo to our own stdout (the firmware console).
        if let Some(out) = child.stdout.take() {
            let shared = shared.clone();
            let inner_c = inner.clone();
            let label = label.clone();
            threads.push(thread::spawn(move || {
                let reader = BufReader::new(out);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    let line = strip_ansi(&line);
                    println!("[{label}] {line}");
                    push_log(&shared, line);
                }
                // esp-emu's console closed: it has left.
                inner_c.stop.store(true, Ordering::Release);
                let mut s = shared.lock().unwrap();
                s.connected = false;
            }));
        }
        if let Some(err) = child.stderr.take() {
            let shared = shared.clone();
            let label = label.clone();
            threads.push(thread::spawn(move || {
                let reader = BufReader::new(err);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    let line = strip_ansi(&line);
                    eprintln!("[{label}] {line}");
                    push_log(&shared, line);
                }
            }));
        }

        // Connect + register + read loop, with the pacer alongside.
        {
            let inner = inner.clone();
            let shared = shared.clone();
            threads.push(thread::spawn(move || {
                run_cosim(inner, shared, port);
            }));
        }

        Ok(EmuSession {
            inner,
            shared,
            child: Mutex::new(Some(child)),
            threads: Mutex::new(threads),
        })
    }

    /// Press a switch: drive its pad low (active-low).
    pub fn press(&self, gpio: u32) {
        self.inner.drive(gpio, false);
    }

    /// Release a switch: drive its pad high.
    pub fn release(&self, gpio: u32) {
        self.inner.drive(gpio, true);
    }

    /// Press an expander-backed switch at `port`/`bit`: set its pressed bit so
    /// the next input-port read sees the pin low.
    pub fn press_expander(&self, port: u8, bit: u8) {
        self.inner.set_expander_bit(port, bit, true);
    }

    /// Release an expander-backed switch at `port`/`bit`.
    pub fn release_expander(&self, port: u8, bit: u8) {
        self.inner.set_expander_bit(port, bit, false);
    }

    /// Kill esp-emu, signal every thread to stop, and join them.
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::Release);
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Dropping the stream unblocks the reader's recv if it is waiting.
        if let Ok(mut g) = self.inner.stream.lock() {
            *g = None;
        }
        let handles: Vec<JoinHandle<()>> = std::mem::take(&mut *self.threads.lock().unwrap());
        for h in handles {
            let _ = h.join();
        }
        if let Ok(mut s) = self.shared.lock() {
            s.connected = false;
        }
    }
}

impl Drop for EmuSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
