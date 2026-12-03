#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""tk-pie-sim relay: the bridge between esp-emu and the egui bench.

Responsibilities
----------------
1. Launch esp-emu running the REAL firmware image, with a co-simulation TCP
   socket and the app console on USB-Serial/JTAG (where esp-println writes).
2. Register on that socket as a co-sim *keys* device that can drive the
   keyboard's switch GPIOs. When the bench asks for a press, the device pulls
   the pin low (switches are active-low, pull-up); a release drives it high.
3. Serve a thin line-delimited JSON socket for the egui bench:
     bench -> relay : {"cmd":"press","gpio":19}
                      {"cmd":"release","gpio":19}
     relay -> bench : {"type":"serial","line":"..."}     (firmware console)
                      {"type":"hello","switches":[...]}   (on connect)

Why a relay (not prost-in-egui): the documented Python Device SDK already
speaks the cosim protobuf, and this keeps the validated key path (press ->
GPIO edge -> firmware async wait_for_low) exactly as proven in the spike.

Run:
  python3 cosim/keys_relay.py --firmware firmware/merged.bin --board board.json
"""
import argparse
import collections
import json
import os
import re
import signal
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)  # so `cosim_tcp` (vendored beside this file) imports

from cosim_tcp import wire  # noqa: E402
from cosim_tcp.device import Device, Session  # noqa: E402

ANSI = re.compile(r"\x1b\[[0-9;]*m")


# ------------------------------------------------------------------ cosim device

class LockedSession(Session):
    """A `Session` whose `send` is serialized by a lock, so the control
    thread's `drive_now` and the main `run()` loop never interleave frames on
    the one socket. `send` is called from `Session.__init__` (to register), so
    the lock is created before the base constructor runs.

    Also exposes `now_estimate()`: a finer emulated-time reading than `self.now`.
    esp-emu only emits SIM/CLOCK heartbeats every ~50 ms of emulated time, so
    `self.now` jumps in coarse steps; two edges stamped at `self.now` within one
    heartbeat interval collapse to the *same* timestamp (a zero-width pulse the
    firmware's edge interrupt never sees). Because we hold the clock and run at
    ~real time, emulated time tracks wall-clock, so we extrapolate from the last
    heartbeat using wall-clock to get sub-ms resolution between heartbeats."""

    def __init__(self, *args, **kwargs):
        self.send_lock = threading.Lock()
        self._now_wall = None       # monotonic() when self.now was last updated
        super().__init__(*args, **kwargs)

    def send(self, msg):
        with self.send_lock:
            super().send(msg)

    def frame(self, topic, payload):
        super().frame(topic, payload)
        self._now_wall = time.monotonic()

    def now_estimate(self):
        """The current emulated time in ns, extrapolated past the last heartbeat
        with wall-clock (valid while we hold the clock at ~real time)."""
        if self._now_wall is None:
            return self.now
        return self.now + int((time.monotonic() - self._now_wall) * 1_000_000_000)


class KeysDevice(Device):
    """Drives the keyboard switch pads on command from the control thread, and
    holds the emulator's clock so an injected edge takes effect promptly.

    Two cooperating mechanisms fix interactive keypress latency:

    1. `drive_now` sends the GPIO edge to the emulator *immediately* (under the
       session's send lock) when the bench command arrives, rather than queuing
       it for the frame loop (frames only arrive in bursts, so a queued edge
       could wait seconds for one).

    2. Claiming the clock (`wire.time_claim`) and granting emulated time in
       small wall-paced slices (see `pace_clock`). Without a clock holder this
       esp-emu build free-runs the emulator ~6-8s of emulated time *ahead* of
       wall-clock in bursts, then throttles to real time; an edge injected
       "now" lands at that future frontier and only surfaces seconds later when
       wall-clock catches up -- regardless of its timestamp. Holding the clock
       keeps the emulated frontier within one slice of wall-clock, so a press
       is sampled and logged within ~a slice (tens of ms). This is why sending
       the edge immediately is not enough on its own.

    Never finishes, so it lives as long as the emulator does.
    """

    name = "keys"

    # Floor on the emulated-time gap between consecutive edges, so even a very
    # fast tap becomes a non-zero-width pulse the firmware's edge interrupt can
    # see. 2 ms is well under human tap speed yet comfortably above esp-emu's
    # edge-delivery granularity.
    MIN_EDGE_GAP_NS = 2_000_000

    def __init__(self, gpios):
        super().__init__(args=None)
        self._gpios = list(gpios)
        self._attached = False
        self._stamp_lock = threading.Lock()
        self._last_stamp = 0

    def claims(self):
        mask = 0
        for g in self._gpios:
            mask |= 1 << g
        # time_claim makes us the clock holder: the chip advances only as far
        # as our time grants let it (see pace_clock).
        return [wire.gpio_claim(mask), wire.time_claim()]

    def attached(self, ack):
        self._attached = True
        print(f"[relay] keys device attached, driving GPIOs {self._gpios} and holding the clock", flush=True)

    def drive_now(self, gpio, level):
        """Drive a switch pad right away. `level` is active-low: press drives
        low (False), release high (True). Called from the control thread, which
        may arrive before the cosim device has registered, so wait briefly for
        attach.

        The edge is stamped at `now_estimate()` (wall-extrapolated emulated time)
        rather than the coarse `self.bus.now`, and forced strictly after the
        previous edge by at least MIN_EDGE_GAP_NS. That guarantees press and
        release land at distinct, ordered emulated times even for a fast tap, so
        the pulse has real width and the firmware's falling-edge interrupt fires.
        Stamping at ~current emulated time keeps latency low (we hold the clock,
        so the frontier is within a slice of wall-clock)."""
        if gpio not in self._gpios:
            print(f"[relay] ignoring unknown gpio {gpio}", flush=True)
            return
        deadline = time.time() + 10.0
        while not (self._attached and self.bus is not None):
            if time.time() >= deadline:
                print(f"[relay] drive gpio {gpio} dropped: device never attached", flush=True)
                return
            time.sleep(0.02)
        with self._stamp_lock:
            stamp = max(self.bus.now_estimate(), self._last_stamp + self.MIN_EDGE_GAP_NS)
            self._last_stamp = stamp
            # LockedSession.send serializes this against the run() loop.
            self.bus.send(wire.gpio_drive(stamp, gpio, level))
        print(f"[relay] drive gpio {gpio} (level={int(level)}) @stamp={stamp}", flush=True)


def pace_clock(session, slice_ms, stop):
    """Grant the emulator emulated time in `slice_ms` chunks paced to wall-clock,
    so it runs at ~real time without racing ahead. We grant one slice, then wait
    one slice of wall-clock: the chip can never advance more than ~one slice past
    wall, which keeps injected input near-immediate and bounds any clock banking.
    Runs until `stop` is set or the socket closes. Requires time_claim."""
    slice_ns = int(slice_ms * 1_000_000)
    period = slice_ms / 1000.0
    while not stop.is_set():
        try:
            session.send(wire.time_grant(slice_ns))
        except OSError:
            return
        stop.wait(period)


# ------------------------------------------------------------------ control server

class ControlServer(threading.Thread):
    """Accepts egui bench connections: commands in, serial events out."""

    def __init__(self, host, port, dev, switches):
        super().__init__(daemon=True)
        self._dev = dev
        self._switches = switches
        self._clients = []
        self._backlog = collections.deque(maxlen=1000)  # recent serial lines
        self._lock = threading.Lock()
        self._srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._srv.bind((host, port))
        self._srv.listen(4)
        self.port = self._srv.getsockname()[1]

    def broadcast(self, obj):
        line = (json.dumps(obj) + "\n").encode()
        with self._lock:
            dead = []
            for c in self._clients:
                try:
                    c.sendall(line)
                except OSError:
                    dead.append(c)
            for c in dead:
                self._clients.remove(c)

    def record_serial(self, text):
        """Buffer a firmware console line (for replay to late clients) and
        broadcast it to anyone connected now."""
        with self._lock:
            self._backlog.append(text)
        self.broadcast({"type": "serial", "line": text})

    def run(self):
        while True:
            try:
                conn, _ = self._srv.accept()
            except OSError:
                return
            with self._lock:
                self._clients.append(conn)
                backlog = list(self._backlog)
            try:
                out = [{"type": "hello", "switches": self._switches}]
                out += [{"type": "serial", "line": s} for s in backlog]
                conn.sendall(("".join(json.dumps(o) + "\n" for o in out)).encode())
            except OSError:
                pass
            threading.Thread(target=self._reader, args=(conn,), daemon=True).start()

    def _reader(self, conn):
        buf = b""
        while True:
            try:
                chunk = conn.recv(4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                line = line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                    cmd = msg.get("cmd")
                    gpio = int(msg.get("gpio"))
                except (ValueError, TypeError):
                    continue
                if cmd in ("press", "release"):
                    # active-low: press drives low (False), release high (True).
                    # Send immediately so it wakes a standing-still emulator.
                    self._dev.drive_now(gpio, cmd != "press")
        with self._lock:
            if conn in self._clients:
                self._clients.remove(conn)


# ------------------------------------------------------------------ orchestration

def wait_for_port(host, port, timeout=30.0):
    end = time.time() + timeout
    while time.time() < end:
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return True
        except OSError:
            time.sleep(0.2)
    return False


def main():
    ap = argparse.ArgumentParser(description="tk-pie-sim esp-emu <-> egui relay")
    ap.add_argument("--firmware", required=True, help="merged flash image (merged.bin)")
    ap.add_argument("--board", required=True, help="board.json")
    ap.add_argument("--chip", default="esp32c6")
    ap.add_argument("--esp-emu", default=os.path.expanduser("~/.local/bin/esp-emu"))
    ap.add_argument("--cosim-port", type=int, default=5590)
    ap.add_argument("--ctrl-host", default="127.0.0.1")
    ap.add_argument("--ctrl-port", type=int, default=7000)
    ap.add_argument("--grant-ms", type=float, default=10.0,
                    help="emulated-time slice granted per wall-clock tick while "
                         "holding the clock; smaller = lower input latency, more "
                         "grant messages (default 10)")
    args = ap.parse_args()

    with open(args.board) as f:
        board = json.load(f)
    switches = board["switches"]
    gpios = [s["gpio"] for s in switches]

    # 1. launch esp-emu with the real firmware, app console on usb-jtag.
    emu_cmd = [
        args.esp_emu, "--chip", args.chip, "--console", "usb-jtag",
        "--cosim-tcp", f"127.0.0.1:{args.cosim_port}",
        "--firmware", args.firmware,
    ]
    print(f"[relay] launching: {' '.join(emu_cmd)}", flush=True)
    emu = subprocess.Popen(emu_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           bufsize=1, text=True)

    dev = KeysDevice(gpios)
    ctrl = ControlServer(args.ctrl_host, args.ctrl_port, dev, switches)
    ctrl.start()
    print(f"[relay] control server on {args.ctrl_host}:{ctrl.port}", flush=True)

    # 2. pump the firmware console to stdout and to the bench.
    def pump_serial():
        for line in emu.stdout:
            line = ANSI.sub("", line.rstrip("\n"))
            print(line, flush=True)
            ctrl.record_serial(line)
        print("[relay] emulator serial closed", flush=True)

    threading.Thread(target=pump_serial, daemon=True).start()

    # 3. connect to the cosim socket and run the keys device.
    if not wait_for_port("127.0.0.1", args.cosim_port):
        print("[relay] cosim port never opened; is esp-emu running?", file=sys.stderr)
        emu.terminate()
        sys.exit(1)

    def shutdown(*_):
        try:
            emu.terminate()
        except OSError:
            pass
    signal.signal(signal.SIGINT, shutdown)
    signal.signal(signal.SIGTERM, shutdown)

    # Session.run() blocks pumping cosim frames until the emulator leaves.
    # Meanwhile pace_clock grants emulated time so the emulator tracks wall-clock
    # (as the clock holder, we MUST keep granting or the emulator freezes).
    stop_pacer = threading.Event()
    try:
        session = LockedSession(args.cosim_port, [dev], name="tk-pie-sim keys")
        pacer = threading.Thread(target=pace_clock, args=(session, args.grant_ms, stop_pacer),
                                 daemon=True)
        pacer.start()
        session.run()
    finally:
        stop_pacer.set()
        emu.terminate()
        try:
            emu.wait(timeout=5)
        except subprocess.TimeoutExpired:
            emu.kill()


if __name__ == "__main__":
    main()
