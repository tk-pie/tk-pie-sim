#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Regression test for the missed-tap bug.

A quick tap (release right after press) used to be lost: both edges were stamped
at the same coarse `self.bus.now` (esp-emu only heartbeats every ~50ms), so the
pin's low pulse had zero width and the firmware's falling-edge interrupt never
fired. The relay now stamps edges at a wall-extrapolated, strictly-increasing
emulated time, so even a back-to-back press+release is a real pulse.

This presses and releases with *no* deliberate gap (as a fast UI tap would) after
the emulator is idle, and asserts both a Press and a Release come back. It fails
on the coarse-timestamp relay and passes with the fix.

Usage:
  python3 -I tests/tap_test.py                # needs firmware/merged.bin
  GPIO=19 tests/tap_test.py
"""
import json
import os
import socket
import subprocess
import sys
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GPIO = int(os.environ.get("GPIO", "9"))
CTRL = ("127.0.0.1", int(os.environ.get("CTRL_PORT", "7013")))
COSIM_PORT = int(os.environ.get("COSIM_PORT", "5597"))
IMAGE = os.environ.get("IMAGE", f"{REPO}/firmware/merged.bin")
BOOT_TIMEOUT = float(os.environ.get("BOOT_TIMEOUT", "90"))
IDLE_WAIT = float(os.environ.get("IDLE_WAIT", "12"))
# Number of back-to-back taps; each must produce a Press and a Release.
TAPS = int(os.environ.get("TAPS", "3"))
EVENT_BUDGET = float(os.environ.get("EVENT_BUDGET", "3"))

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

sock.settimeout(0.5)
buf = b""


def drain():
    global buf
    try:
        chunk = sock.recv(4096)
        if chunk:
            buf += chunk
    except socket.timeout:
        pass
    out = []
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("type") == "serial":
            out.append(msg["line"])
    return out


# Boot.
start = time.time()
booted = False
while time.time() - start < BOOT_TIMEOUT and not booted:
    for s in drain():
        if "log_level: info" in s:
            booted = True
if not booted:
    finish(2, "FAIL: firmware never booted")
print("[test] booted; letting the emulator go idle", flush=True)

# Settle to idle, discarding startup chatter.
settle_end = time.time() + IDLE_WAIT
while time.time() < settle_end:
    for _ in drain():
        pass

# Fire TAPS back-to-back taps (press then release with no gap) and count events.
for n in range(TAPS):
    for _ in drain():
        pass
    print(f"[test] tap {n + 1}/{TAPS} gpio {GPIO}", flush=True)
    sock.sendall(json.dumps({"cmd": "press", "gpio": GPIO}).encode() + b"\n")
    sock.sendall(json.dumps({"cmd": "release", "gpio": GPIO}).encode() + b"\n")
    press = release = False
    end = time.time() + EVENT_BUDGET
    while time.time() < end and not (press and release):
        for s in drain():
            if "got event" in s and "Press" in s:
                press = True
            if "got event" in s and "Release" in s:
                release = True
    if not (press and release):
        finish(2, f"FAIL: tap {n + 1} lost (press={press} release={release}) — bug reproduced")
    print(f"[test] tap {n + 1} registered", flush=True)
    time.sleep(0.5)

finish(0, f"PASS: {TAPS}/{TAPS} back-to-back taps registered press+release")
