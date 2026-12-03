#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Regression test for the idle-keypress latency bug.

The smoke test presses right after boot, while the emulator is still busy, so it
never exercised the idle path. Interactively, though, a keypress onto an *idle*
keyboard took 10s+ (or never arrived): when idle, esp-emu "stands still" and
sends no cosim frames, and the old relay only applied queued presses inside the
frame loop -- so the drive waited for some unrelated frame.

This test reproduces that: boot, wait for the emulator to go idle, then press and
assert the firmware's Press event comes back within a short wall-clock budget;
release likewise. It FAILS on the queue-in-frame-loop relay and PASSES once the
drive is sent immediately.

Usage:
  python3 -I tests/idle_latency_test.py       # needs firmware/merged.bin
  GPIO=19 tests/idle_latency_test.py          # press a different switch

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
CTRL = ("127.0.0.1", int(os.environ.get("CTRL_PORT", "7012")))
COSIM_PORT = int(os.environ.get("COSIM_PORT", "5598"))
IMAGE = os.environ.get("IMAGE", f"{REPO}/firmware/merged.bin")
BOOT_TIMEOUT = float(os.environ.get("BOOT_TIMEOUT", "90"))
# How long to let the emulator settle into its idle (standing-still) state.
IDLE_WAIT = float(os.environ.get("IDLE_WAIT", "12"))
# Wall-clock budget for an idle press/release to round-trip. The bug makes this
# 10s+ or never; the fix makes it ~immediate.
EDGE_BUDGET = float(os.environ.get("EDGE_BUDGET", "3"))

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


def lines():
    global buf
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        yield line.decode(errors="replace")


def drain():
    """Yield any firmware console lines currently available (non-blocking-ish)."""
    global buf
    try:
        chunk = sock.recv(4096)
        if chunk:
            buf += chunk
    except socket.timeout:
        pass
    for line in lines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("type") == "serial":
            yield msg["line"]


def wait_for(needle, extra, timeout):
    """Wait up to `timeout` s for a serial line containing both `needle` and
    `extra`. Returns (found, elapsed_seconds)."""
    start = time.time()
    while time.time() - start < timeout:
        for s in drain():
            if needle in s and extra in s:
                return True, time.time() - start
    return False, time.time() - start


# 1. Wait for boot.
booted, _ = wait_for("log_level: info", "", BOOT_TIMEOUT)
if not booted:
    finish(2, "FAIL: firmware never booted")
print("[test] booted; letting the emulator go idle", flush=True)

# 2. Let it settle into standing-still, draining (and discarding) any startup
#    chatter so stale lines don't satisfy the asserts below.
settle_end = time.time() + IDLE_WAIT
while time.time() < settle_end:
    for _ in drain():
        pass

# 3. Press onto the idle keyboard; the Press event must come back promptly.
print(f"[test] idle PRESS gpio {GPIO} (budget {EDGE_BUDGET}s)", flush=True)
sock.sendall(json.dumps({"cmd": "press", "gpio": GPIO}).encode() + b"\n")
ok, dt = wait_for("got event", "Press", EDGE_BUDGET)
if not ok:
    finish(2, f"FAIL: idle Press not seen within {EDGE_BUDGET}s (bug reproduced)")
print(f"[test] Press seen after {dt:.2f}s", flush=True)

# 4. Release likewise.
print(f"[test] idle RELEASE gpio {GPIO} (budget {EDGE_BUDGET}s)", flush=True)
sock.sendall(json.dumps({"cmd": "release", "gpio": GPIO}).encode() + b"\n")
ok, dt = wait_for("got event", "Release", EDGE_BUDGET)
if not ok:
    finish(2, f"FAIL: idle Release not seen within {EDGE_BUDGET}s")
print(f"[test] Release seen after {dt:.2f}s", flush=True)

finish(0, "PASS: idle keypress round-tripped within budget")
