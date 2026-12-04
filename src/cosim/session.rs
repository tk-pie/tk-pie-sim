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
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::board::{Board, Niceview, Switch};

use super::niceview_decode::FrameAccumulator;
use super::wire;
use super::Shared;

/// Floor on the emulated-time gap between consecutive edges, so even a very fast
/// tap becomes a non-zero-width pulse the firmware's falling-edge interrupt can
/// see. 2 ms is well under human tap speed yet comfortably above esp-emu's
/// edge-delivery granularity.
const MIN_EDGE_GAP_NS: u64 = 2_000_000;

/// Max log lines retained for the UI (bounded, as the Python relay was).
const MAX_LOG_LINES: usize = 2000;

/// How to launch and drive one half's emulator.
#[derive(Clone, Debug)]
pub struct HalfConfig {
    /// Merged flash image (e.g. `firmware/firmware-left.bin`).
    pub firmware: PathBuf,
    /// Parsed board map (switch → GPIO).
    pub board: Board,
    /// Target chip (e.g. `esp32c6`).
    pub chip: String,
    /// Half label (`"left"` / `"right"`), for the cosim register name and the
    /// echoed console prefix so two emulators are distinguishable.
    pub label: String,
    /// Explicit esp-emu binary; `None` discovers it (see [`find_esp_emu`]).
    pub esp_emu_path: Option<PathBuf>,
    /// Cosim TCP port; `0` picks a free one (avoids clashes across parallel
    /// tests).
    pub cosim_port: u16,
    /// Emulated-time slice granted per wall-clock tick while holding the clock;
    /// smaller = lower input latency, more grant messages.
    pub grant_ms: f64,
}

impl HalfConfig {
    /// A config with sensible defaults for the given firmware + board: discover
    /// esp-emu, free cosim port, 10 ms grant slice.
    pub fn new(firmware: PathBuf, board: Board) -> HalfConfig {
        let chip = board.chip.clone();
        let label = board.half.as_str().to_string();
        HalfConfig {
            firmware,
            board,
            chip,
            label,
            esp_emu_path: None,
            cosim_port: 0,
            grant_ms: 10.0,
        }
    }
}

struct ClockState {
    /// Emulated time (ns) of the last frame that carried one.
    now: u64,
    /// `Instant` when any frame last arrived (for wall-extrapolation).
    now_wall: Option<Instant>,
}

/// State shared between the UI, the reader thread, the pacer thread and the
/// drive calls. The `stream` mutex doubles as the send lock that serializes
/// pacer grants against drives on the one socket.
struct Inner {
    /// Write half of the cosim socket, set once registration succeeds. Locking
    /// it serializes concurrent sends (grants vs. drives).
    stream: Mutex<Option<TcpStream>>,
    clock: Mutex<ClockState>,
    /// Emulated time of the last edge stamped, to force the next strictly after.
    last_stamp: Mutex<u64>,
    /// True once the keys device has registered and may be driven.
    attached: AtomicBool,
    /// Set to tear every thread down.
    stop: AtomicBool,
    gpios: Vec<u32>,
    grant_ms: f64,
    /// Half label (`"left"` / `"right"`), for the cosim register name.
    label: String,
    /// The niceview display's SPI wiring, if the board has a screen. When set,
    /// the session claims the display's chip-select and reconstructs its
    /// framebuffer from the firmware's SPI writes.
    niceview: Option<Niceview>,
}

impl Inner {
    /// Send a framed message under the send lock. Errors if not connected.
    fn send(&self, msg: &[u8]) -> std::io::Result<()> {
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
        let label = config.label.clone();

        // A free port if the caller did not pin one.
        let port = if config.cosim_port != 0 {
            config.cosim_port
        } else {
            free_port()?
        };

        let esp_emu = config
            .esp_emu_path
            .clone()
            .unwrap_or_else(find_esp_emu);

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

/// Connect to the cosim port, register as the keys+clock device, then pump
/// frames (updating the clock) until the socket closes. Starts the pacer once
/// attached.
fn run_cosim(inner: Arc<Inner>, shared: Arc<Mutex<Shared>>, port: u16) {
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
    s.error.get_or_insert_with(|| "emulator disconnected".to_string());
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
fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Locate esp-emu: `ESP_EMU` env → `esp-emu` on `PATH` → `~/.local/bin/esp-emu`.
pub fn find_esp_emu() -> PathBuf {
    if let Ok(p) = std::env::var("ESP_EMU") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let cand = dir.join("esp-emu");
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let cand = PathBuf::from(home).join(".local/bin/esp-emu");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("esp-emu")
}

/// Resolve the esp-emu binary to a concrete executable file: an explicit
/// `--esp-emu`/`ESP_EMU` path if given, else discovery via [`find_esp_emu`]
/// (which already consults `ESP_EMU`, `PATH`, and `~/.local/bin`). Returns `None`
/// when no such file exists, so a caller can treat that as "not installed". The
/// resolved path is stored in [`HalfConfig::esp_emu_path`] so the pre-flight check
/// and the actual launch agree on which binary to run.
pub fn resolve_esp_emu(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    let found = find_esp_emu();
    found.is_file().then_some(found)
}

/// Whether esp-emu can be found (for test prerequisite checks).
pub fn esp_emu_available() -> bool {
    resolve_esp_emu(None).is_some()
}

fn push_log(shared: &Arc<Mutex<Shared>>, line: String) {
    let mut s = shared.lock().unwrap();
    s.log.push_back(line);
    while s.log.len() > MAX_LOG_LINES {
        s.log.pop_front();
    }
}

fn set_error(shared: &Arc<Mutex<Shared>>, msg: &str) {
    log::error!("{msg}");
    let mut s = shared.lock().unwrap();
    s.connected = false;
    s.error.get_or_insert_with(|| msg.to_string());
}

/// Remove ANSI CSI escape sequences (esp-println colours the console).
fn strip_ansi(s: &str) -> String {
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

    #[test]
    fn free_port_is_usable() {
        let p = free_port().unwrap();
        assert!(p > 0);
    }
}
