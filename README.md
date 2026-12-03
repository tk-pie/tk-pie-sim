# tk-pie-sim

Software-in-the-loop (SIL) bench for the **Tk🥧** keyboard. It runs the **real
esp32-c6 firmware image** — the exact `riscv32imac-unknown-none-elf` binary that
ships to hardware — inside Espressif's open-source [`esp-emu`](https://github.com/espressif/esp-emulator)
emulator, and lets you click virtual keys and watch the firmware react. No board
required, and **no firmware source changes**: the image is built normally and
merged with `espflash`.

Everything is **one `cargo`-only process**: the egui bench spawns esp-emu and
speaks the co-simulation protocol directly (no Python, no separate relay).

```
  ┌────────────────────────────┐  --cosim-tcp (protobuf)   ┌──────────────────────────────┐
  │ esp-emu --chip esp32c6      │ ◀──────────────────────▶ │ bench/   (one egui process)   │
  │   REAL tk-pie `left` image  │  GPIO drive (keypress)   │  • cosim/ : spawn esp-emu,     │
  │   (espflash merge)          │  firmware console (stdout)│    register, pace clock, drive │
  └────────────────────────────┘                           │  • virtual-keys panel          │
                                                            │  • firmware console log        │
                                                            │  • niceview VirtualDisplay     │
                                                            └──────────────────────────────┘
```

The firmware never knows it is emulated; the egui app never links the firmware.
One cosim socket bridges them, inside the bench.

## Status (v1)

Validated end-to-end:

- ✅ The real `left` image **boots and runs** in esp-emu (ROM → esp-idf 2nd-stage
  bootloader from `esp-bootloader-esp-idf` → app).
- ✅ A virtual keypress drives the mapped GPIO and the **real** firmware logs the
  `SwitchPress` / key event (its async `wait_for_low` path, unchanged).
- 🔜 **Screen is phase 2.** The niceview SPI driver currently lives in a
  *separate* binary (`niceview/device` on `feature/niceview-support`), not in the
  `left` keyboard image, so one image does not yet drive the screen. The
  `VirtualDisplay` is wired and shows a placeholder; a cosim SPI observer will
  feed it once the firmware drives the panel. See `board.json` →
  `niceview_spi_todo` for the open CS-routing risk.

## Prerequisites

- A **tk-pie checkout** (for building the firmware image, see below).
- `esp-emu`, `espflash`, the `riscv32imac-unknown-none-elf` Rust target, and the
  eframe GUI libs.

## Build the firmware image

The bench boots the **real** firmware — a merged flash image, **not** a raw
cargo ELF (esp-emu auto-detects raw-binary or Intel HEX; it rejects an ELF). You
build the image yourself with two commands, in your tk-pie checkout:

```sh
# 1. build the real `left` keyboard binary for the chip's target
cargo build --release -p tk-pie-esp32 --bin left --target riscv32imac-unknown-none-elf

# 2. merge it into a single flash image (no ESP-IDF toolchain needed; the
#    esp-bootloader-esp-idf crate provides the 2nd-stage bootloader)
espflash save-image --chip esp32c6 --merge --flash-size 4mb \
    target/riscv32imac-unknown-none-elf/release/left merged.bin
```

That `merged.bin` is what you hand the bench.

## Run

```sh
# launch the bench (it spawns esp-emu + cosim) with the merged image:
cargo run --manifest-path bench/Cargo.toml -- --firmware /path/to/merged.bin
```

> **Running as a different user (e.g. in a container)?** The GUI then runs under
> a different user than the one owning your X display, so grant it access once on
> the host:
>
> ```sh
> xhost +local:
> ```
>
> A native host run (as yourself) already owns the display and needs no `xhost`.

`--firmware` is required. All other settings have defaults (and env fallbacks);
see `cargo run --manifest-path bench/Cargo.toml -- --help`:

| Flag | Env | Default |
|------|-----|---------|
| `--firmware`, `-f` | — | *(required)* merged flash image |
| `--board` | `TK_PIE_BOARD` | `<repo>/board.json` |
| `--chip` | `TK_PIE_CHIP` | board.json's `chip` |
| `--grant-ms` | `TK_PIE_GRANT_MS` | `10` |
| `--cosim-port` | `TK_PIE_COSIM_PORT` | `0` (free port) |
| `--esp-emu` | `ESP_EMU` | PATH / `~/.local/bin` |

The bench validates its dependencies up front: a missing esp-emu, a
missing/ELF firmware, or an unreadable board.json exits non-zero with a clear
message **before** the window opens.

Click and **hold** a key: the mapped GPIO is driven low for as long as you hold,
so press-and-hold exercises mod-tap timing against the real keypress logic.
Release to let go. The firmware console (with `[test] got event … Press/Release`)
streams into the log panel.

### Just the emulator

```sh
# boot the image and watch the console (app log is on USB-Serial/JTAG):
esp-emu --chip esp32c6 --console usb-jtag --firmware firmware/merged.bin
```

## Tests

Headless integration tests drive the cosim layer (no GUI) against the real
firmware in esp-emu:

```sh
cargo test --manifest-path bench/Cargo.toml
```

Each integration test **skips** (prints a reason, still passes) if esp-emu or
`firmware/merged.bin` is absent. They run a real emulator each, so prefer running
them one at a time if the machine is loaded:

```sh
cargo test --manifest-path bench/Cargo.toml -- --test-threads=1
```

## Layout

| Path | What |
|------|------|
| `board.json` | switch→GPIO map (mirrors `esp32/src/left.rs`); phase-2 niceview SPI notes |
| `cosim/proto/esp_cosim.proto` | the language-neutral cosim wire schema (the Rust codec cites its field numbers) |
| `bench/` | the whole SIL: egui UI + the cosim layer, one process |
| `bench/src/cosim/` | launch esp-emu, speak cosim (`wire.rs` codec, `session.rs` relay logic) |
| `bench/src/board.rs` | `board.json` parsing (switch→GPIO, claim mask) |
| `bench/vendor/niceview-lib/` | vendored niceview render lib (fonts, icons, framebuffer) |
| `bench/tests/smoke.rs` | headless press-after-boot round-trip (cosim → firmware → serial) |
| `bench/tests/idle_latency.rs` | headless: press onto an *idle* emulator, assert the event is near-immediate |
| `bench/tests/tap.rs` | headless: fast back-to-back press+release (a tap), assert it isn't lost |

## Notes / known gaps

- **v1 keys only:** 6 direct-GPIO switches (the firmware's current left half).
  The PCA9555 I²C expander and BLE-HID are follow-ons to develop *in* the sim.
- **esp-emu console:** app logs are on USB-Serial/JTAG — always run with
  `--console usb-jtag`, or you only see the bootloader (UART0).
- **Clock pacing (keypress latency):** the bench holds the emulator's clock
  (`time_claim`) and grants emulated time in small wall-paced slices
  (`TK_PIE_GRANT_MS`, default 10). Without this, esp-emu free-runs the emulated
  clock ~6–8 s *ahead* of wall-clock in bursts, so an injected keypress only
  surfaced seconds later (10 s+, sometimes "never"). Holding the clock keeps the
  emulated frontier within ~one slice of wall-clock, so presses register in tens
  of ms. As the clock holder the bench *must* keep granting — if the pacer
  stalls, the emulator freezes. (`bench/src/cosim/session.rs`: `pace_clock`.)
- **Edge timestamp resolution (fast taps):** esp-emu only emits SIM/CLOCK
  heartbeats every ~50 ms of emulated time, so the latest heartbeat time is
  coarse. The bench stamps each GPIO edge at a *wall-extrapolated,
  strictly-increasing* emulated time (`now_estimate`), spacing consecutive edges
  by ≥ 2 ms (`MIN_EDGE_GAP_NS`), so a quick press+release is a real
  non-zero-width pulse the firmware's falling-edge interrupt can see; stamping
  both at the coarse heartbeat time would collapse a tap to zero width and lose
  it. The egui bench also synthesizes a press+release on `clicked()`, for taps
  too quick to be sampled as held on any frame. (`bench/src/cosim/session.rs`:
  `Inner::drive`.)
- **Screen CS routing (phase 2):** the niceview toggles CS as a plain active-high
  GPIO, not the SPI peripheral's hardware CS. Whether `esp-emu`'s `spi_claim(cs)`
  delivers those transfers to an observer device is **unverified** and must be
  tested against the `niceview/device` image before the screen path is built.

## Licensing

`cosim/proto/esp_cosim.proto` is vendored from Espressif's `esp-emulator`
(Apache-2.0) as the wire-format reference. `bench/vendor/niceview-lib/` and the
`VirtualDisplay` widget are vendored from the tk-pie project.
