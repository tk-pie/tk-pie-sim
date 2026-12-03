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
import queue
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

class KeysDevice(Device):
    """Drives the keyboard switch pads on command from a queue.

    Claims drive on every switch GPIO. Each tick/idle it applies whatever
    press/release commands the control server has queued. Never finishes, so
    it lives as long as the emulator does.
    """

    name = "keys"

    def __init__(self, gpios, cmd_q):
        super().__init__(args=None)
        self._gpios = list(gpios)
        self._cmd_q = cmd_q

    def claims(self):
        mask = 0
        for g in self._gpios:
            mask |= 1 << g
        return [wire.gpio_claim(mask)]

    def attached(self, ack):
        print(f"[relay] keys device attached, driving GPIOs {self._gpios}", flush=True)

    def _apply(self):
        while True:
            try:
                cmd, gpio = self._cmd_q.get_nowait()
            except queue.Empty:
                return
            if gpio not in self._gpios:
                print(f"[relay] ignoring unknown gpio {gpio}", flush=True)
                continue
            # active-low: press = drive low, release = drive high (idle/pull-up)
            level = (cmd != "press")
            self.bus.drive(gpio, level)
            print(f"[relay] {cmd} gpio {gpio} (level={int(level)})", flush=True)

    def start(self, now):
        self._apply()

    def tick(self, now):
        self._apply()

    def idle(self):
        self._apply()


# ------------------------------------------------------------------ control server

class ControlServer(threading.Thread):
    """Accepts egui bench connections: commands in, serial events out."""

    def __init__(self, host, port, cmd_q, switches):
        super().__init__(daemon=True)
        self._cmd_q = cmd_q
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
                    self._cmd_q.put((cmd, gpio))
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

    cmd_q = queue.Queue()
    ctrl = ControlServer(args.ctrl_host, args.ctrl_port, cmd_q, switches)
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

    dev = KeysDevice(gpios, cmd_q)

    def shutdown(*_):
        try:
            emu.terminate()
        except OSError:
            pass
    signal.signal(signal.SIGINT, shutdown)
    signal.signal(signal.SIGTERM, shutdown)

    # Session.run() blocks pumping cosim frames until the emulator leaves.
    try:
        session = Session(args.cosim_port, [dev], name="tk-pie-sim keys")
        session.run()
    finally:
        emu.terminate()
        try:
            emu.wait(timeout=5)
        except subprocess.TimeoutExpired:
            emu.kill()


if __name__ == "__main__":
    main()
