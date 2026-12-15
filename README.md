# tk-pie-sim

Software-in-the-loop (SIL) bench for the **Tk🥧** keyboard. It runs the **real
esp32-c6 firmware image** — the exact binary shipped to hardware — inside
Espressif's open-source [`esp-emu`](https://github.com/espressif/esp-emulator)
emulator. Click virtual keys, watch the firmware react on the console, and see
the niceview screen reconstructed live from the firmware's own SPI writes.
Everything is **one `cargo`-only process** (no Python, no separate relay) and
needs **no firmware source changes**.

Run **either half or both at once** — left-only, right-only, or both halves side
by side. The two esp32-c6 halves are fully independent in this image (no
inter-half link), so "both" is simply two independent emulators, each with its
own keys grid, screen, and console column.

## Architecture

```mermaid
flowchart LR
  subgraph bench["tk-pie-sim — one egui process"]
    ui["virtual keys · console log · niceview display"]
    cosim["cosim: spawn · register · pace clock · drive GPIO · decode SPI"]
    ui <--> cosim
  end
  subgraph emu["esp-emu --chip esp32c6"]
    fw["REAL firmware image (espflash flash image)"]
  end
  cosim <-->|"cosim TCP (protobuf)"| fw
  fw -->|"firmware console (stdout)"| cosim
```

The firmware never knows it is emulated; the egui app never links the firmware.
One cosim socket bridges them, inside the bench.

## Run

**Prerequisites:** a **tk-pie checkout** (to build the firmware image),
`esp-emu`, `espflash`, the `riscv32imac-unknown-none-elf` Rust target, and the
eframe GUI libs.

The bench boots a **merged flash image**, not a raw cargo ELF (esp-emu accepts
raw-binary or Intel HEX and rejects an ELF). Build it yourself with two
commands, in your tk-pie checkout:

```sh
# 1. build the real `left` keyboard binary for the chip's target
cargo build --release -p tk-pie-esp32 --bin left --target riscv32imac-unknown-none-elf

# 2. merge it into a single flash image (no ESP-IDF toolchain needed; the
#    esp-bootloader-esp-idf crate provides the 2nd-stage bootloader)
espflash save-image --chip esp32c6 --merge --flash-size 4mb \
    target/riscv32imac-unknown-none-elf/release/left firmware-left.bin
```

For the **right half**, build the `right` binary the same way (it is currently an
unfinished copy of `left`, but the sim runs it as its own emulator):

```sh
cargo build --release -p tk-pie-esp32 --bin right --target riscv32imac-unknown-none-elf
espflash save-image --chip esp32c6 --merge --flash-size 4mb \
    target/riscv32imac-unknown-none-elf/release/right firmware-right.bin
```

Then hand the image(s) to the bench (it spawns esp-emu + cosim). Pass one
firmware for a single full-width column, or both for two side-by-side columns:

```sh
# left only
cargo run -- --firmware-left /path/to/firmware-left.bin

# both halves at once
cargo run -- --firmware-left /path/to/firmware-left.bin --firmware-right /path/to/firmware-right.bin
```

At least one of `--firmware-left` / `--firmware-right` is required; cosim ports
are automatic (each emulator takes a free one). All other settings have defaults
(and env fallbacks); see `cargo run -- --help`:

| Flag | Env | Default |
|------|-----|---------|
| `--firmware-left` | — | left merged flash image *(one of left/right required)* |
| `--firmware-right` | — | right merged flash image *(one of left/right required)* |
| `--board-left` | `TK_PIE_BOARD_LEFT` | `<repo>/board.left.json` |
| `--board-right` | `TK_PIE_BOARD_RIGHT` | `<repo>/board.right.json` |
| `--chip` | `TK_PIE_CHIP` | board map's `chip` |
| `--grant-ms` | `TK_PIE_GRANT_MS` | `10` |
| `--esp-emu` | `ESP_EMU` | PATH / `~/.local/bin` |
| `--elf-left` / `--elf-right` | — | — *(firmware ELF, required with `--ble-*`; see [BLE](#ble-interactive-real-host))* |
| `--ble-left` / `--ble-right` | — | off *(HCI backend, e.g. `hci0`)* |

The bench validates its dependencies up front: no firmware flag, a missing
esp-emu, or a missing/ELF firmware or unreadable board map exits non-zero with a
clear message **before** the window opens.

Click and **hold** a key: the mapped GPIO is driven low for as long as you hold,
so press-and-hold exercises mod-tap timing against the real keypress logic.
Release to let go. The firmware console streams into the log panel.

To boot the image without the bench and just watch the console (app logs are on
USB-Serial/JTAG — without `--console usb-jtag` you only see the bootloader on
UART0):

```sh
esp-emu --chip esp32c6 --console usb-jtag --firmware firmware/firmware-left.bin
```

## BLE (interactive, real host)

The bench can expose the emulated keyboard as a **real BLE device** you pair with
from a **separate device** (a phone or a second laptop) and type into real apps.
This reuses the whole keypress path: you click a virtual key here, cosim drives
the GPIO, the real firmware emits an HID report, and esp-emu bridges its BLE over
a real Bluetooth adapter to whatever you paired.

BLE in esp-emu is **out-of-band from cosim**: esp-emu intercepts the firmware's
BLE-controller HCI (using symbols from the firmware **ELF**) and bridges it to a
`--ble-hci` backend. The bench just passes those through; keys, clock, and the
niceview screen keep working over cosim as before. BLE is **off unless you ask
for it**, so nothing above changes.

**You need, per half you BLE-enable:**

1. **The firmware ELF** — the release cargo binary **before** the merge step (so
   its symbols are intact). It is the input to the `espflash save-image --merge`
   command above, e.g. `target/riscv32imac-unknown-none-elf/release/left`. Pass
   it with `--elf-left` / `--elf-right`. On a good launch esp-emu logs
   `BLE: N functions intercepted` into the log panel.
2. **A Bluetooth adapter esp-emu can drive raw.** esp-emu takes the adapter away
   from BlueZ and drives it as the keyboard's radio, so the machine running the
   bench **can't also be the one you pair to** — pair from another device. One
   adapter is one keyboard: to BLE-enable both halves at once you need **two
   adapters** (`--ble-left hci0 --ble-right hci1`); the bench refuses two halves
   on the same backend.

   One-time prep (needs sudo; the bench can't do it for you):

   ```sh
   # free the adapter from BlueZ
   sudo hciconfig hci0 down        # or: sudo rfkill block … / bluetoothctl power off
   # let esp-emu open the raw HCI socket without running as root
   sudo setcap 'cap_net_admin+eip' "$(command -v esp-emu)"
   ```

**Run it** (left half, one adapter):

```sh
cargo run -- \
    --firmware-left /path/to/firmware-left.bin \
    --elf-left /path/to/target/riscv32imac-unknown-none-elf/release/left \
    --ble-left hci0
```

Then scan from your phone/second laptop, pair with the keyboard, and type: each
virtual key you press (and hold, for auto-repeat) lands as real keystrokes on the
paired device.

> **Timing note.** The bench paces the *emulated* clock in wall-slices
> (`--grant-ms`, default 10 ms) while the adapter runs the link in true
> wall-time. If the link is flaky or drops, try a smaller `--grant-ms` so the
> emulated clock tracks wall-clock more tightly.

## How it works

When both halves run, each is a wholly independent emulator + cosim session with
its own free port and its own column — there is no inter-half link in this
image, so the per-half architecture below is just the single-session one, twice.

The bench claims three things from esp-emu over cosim: the switch **GPIO pads**
(to drive keypresses), the **clock** (`time_claim`, so it can pace emulated
time), and the niceview **SPI chip-select** (`spi_claim` — CS is a plain
active-high GPIO, so the bench claims it with `cs_active_high` set and the firmware's SPI transfers
are delivered to the bench as an observer).

```mermaid
flowchart TB
  subgraph session["EmuSession threads"]
    pacer["pacer → clock grants"]
    readloop["cosim read loop → sim-time + SPI frames"]
    console["console → log lines"]
  end
  pacer --> shared
  readloop --> shared
  console --> shared
  shared["Shared (screen · log · sim-time)"]
  shared --> update["egui update → render"]
  update -->|"press/release"| drive["Inner::drive → stamped gpio_drive"]
  drive --> pads["switch GPIO pads"]
```

**Clock pacing.** The bench holds esp-emu's clock and grants emulated time in
wall-paced `grant_ms` slices. Without this, esp-emu free-runs the emulated clock
seconds *ahead* of wall-clock in bursts, so an injected keypress only surfaces
seconds later. As the clock holder the bench *must* keep granting — if the pacer
stalls, the emulator freezes. (`src/cosim/session.rs`: `pace_clock`.)

**Edge stamping for fast taps.** esp-emu only emits clock heartbeats every ~50 ms
of emulated time, so the latest heartbeat time is coarse. The bench stamps each
GPIO edge at a *wall-extrapolated, strictly-increasing* emulated time
(`now_estimate`), spacing consecutive edges by ≥ 2 ms (`MIN_EDGE_GAP_NS`), so a
quick press+release is a real non-zero-width pulse the firmware's falling-edge
interrupt can see; stamping both at the coarse heartbeat time would collapse a
tap to zero width and lose it. (`src/cosim/session.rs`: `Inner::drive`.)

**Screen.** The cosim read loop answers and collects the firmware's SPI
transfers on the claimed CS and feeds them to `FrameAccumulator`, which
reconstructs the 160×68 framebuffer that `VirtualDisplay` blits into the UI.

## Tests

Headless integration tests drive the cosim layer (no GUI) against the real
firmware in esp-emu:

```sh
cargo test
```

Each integration test **skips** (prints a reason, still passes) if esp-emu or
its firmware image is absent. The left tests default to `firmware/firmware-left.bin`;
the right smoke test needs a right image (`firmware/firmware-right.bin`, or
`TK_PIE_FIRMWARE_RIGHT`) and skips cleanly without one. They run a real emulator
each, so run them one at a time:

```sh
cargo test -- --test-threads=1
```

## Layout

| Path | What |
|------|------|
| `board.left.json` / `board.right.json` | switch→GPIO maps per half + niceview SPI pins (left mirrors `esp32/src/left.rs`; `board.right.json` currently mirrors left, as the esp32 `right` firmware doesn't differentiate its pins yet) |
| repo root | the whole SIL: egui UI + the cosim layer, one process |
| `src/cosim/` | launch esp-emu, speak cosim (`wire.rs` codec, `session.rs` relay logic) |
| `src/board.rs` | board map parsing (switch→GPIO, claim mask, half label) |
| `src/niceview.rs` | shared `Color` type + display dimensions (kept identical to the firmware's `niceview-lib`; the firmware does all rendering) |
| `tests/smoke.rs` | headless press-after-boot round-trip (cosim → firmware → serial), left half |
| `tests/smoke_right.rs` | the same round-trip for the right half (skips without a right image) |
| `tests/idle_latency.rs` | headless: press onto an *idle* emulator, assert the event is near-immediate |
| `tests/tap.rs` | headless: fast back-to-back press+release (a tap), assert it isn't lost |
| `tests/screen.rs` | headless: reconstruct the niceview framebuffer from the firmware's SPI writes |
