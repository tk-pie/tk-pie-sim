#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Headless end-to-end smoke test: the SIL keypress path, no GUI.

Starts cosim/keys_relay.py, connects to its control socket exactly as the egui
bench does, waits for the real firmware to boot, presses a switch GPIO, and
asserts the firmware emits the matching Press and Release events on its console.

Usage:
  python3 -I tests/smoke_test.py            # builds nothing; needs firmware/merged.bin
  GPIO=19 tests/smoke_test.py               # press a different switch

Requires: esp-emu on PATH (or ~/.local/bin), and firmware/merged.bin built via
firmware/build-image.sh.
"""
import json
import os
import socket
import subprocess
import sys
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GPIO = int(os.environ.get("GPIO", "9"))
CTRL = ("127.0.0.1", int(os.environ.get("CTRL_PORT", "7011")))
COSIM_PORT = int(os.environ.get("COSIM_PORT", "5599"))
IMAGE = os.environ.get("IMAGE", f"{REPO}/firmware/merged.bin")
TIMEOUT = float(os.environ.get("TIMEOUT", "90"))

if not os.path.exists(IMAGE):
    sys.exit(f"no firmware image at {IMAGE}; run firmware/build-image.sh first")

env = dict(os.environ)
env["PATH"] = os.path.expanduser("~/.local/bin") + ":" + env.get("PATH", "")

relay = subprocess.Popen(
    [sys.executable, f"{REPO}/cosim/keys_relay.py",
     "--firmware", IMAGE, "--board", f"{REPO}/board.json",
     "--cosim-port", str(COSIM_PORT),
     "--ctrl-host", CTRL[0], "--ctrl-port", str(CTRL[1])],
    env=env,
)


def finish(code, msg):
    print(msg, flush=True)
    relay.terminate()
    try:
        relay.wait(timeout=5)
    except subprocess.TimeoutExpired:
        relay.kill()
    sys.exit(code)


sock = None
for _ in range(60):
    try:
        sock = socket.create_connection(CTRL, timeout=1)
        break
    except OSError:
        time.sleep(0.5)
if not sock:
    finish(1, "FAIL: relay control socket never came up")

sock.settimeout(1.0)
buf = b""
booted = press_evt = release_evt = False
deadline = time.time() + TIMEOUT


def lines():
    global buf
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        yield line.decode(errors="replace")


while time.time() < deadline:
    try:
        chunk = sock.recv(4096)
        if not chunk:
            break
        buf += chunk
    except socket.timeout:
        pass
    for line in lines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("type") == "hello":
            print(f"[test] {len(msg['switches'])} switches advertised", flush=True)
        elif msg.get("type") == "serial":
            s = msg["line"]
            if "log_level: info" in s and not booted:
                booted = True
                print(f"[test] booted; PRESS gpio {GPIO}", flush=True)
                sock.sendall(json.dumps({"cmd": "press", "gpio": GPIO}).encode() + b"\n")
            if "got event" in s and "Press" in s and not press_evt:
                press_evt = True
                print(f"[test] PRESS seen: {s}", flush=True)
                sock.sendall(json.dumps({"cmd": "release", "gpio": GPIO}).encode() + b"\n")
            if "got event" in s and "Release" in s:
                release_evt = True
                print(f"[test] RELEASE seen: {s}", flush=True)
    if press_evt and release_evt:
        finish(0, "PASS: keypress round-tripped relay -> real firmware -> serial")

finish(2, f"FAIL: booted={booted} press={press_evt} release={release_evt}")
