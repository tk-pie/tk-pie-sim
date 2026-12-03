# tk-pie-sim

Software-in-the-loop (SIL) bench for the **Tk🥧** keyboard. It runs the **real
esp32-c6 firmware image** — the exact `riscv32imac-unknown-none-elf` binary that
ships to hardware — inside Espressif's open-source [`esp-emu`](https://github.com/espressif/esp-emulator)
emulator, and lets you click virtual keys and watch the firmware react. No board
required, and **no firmware source changes**: the image is built normally and
merged with `espflash`.

```
  ┌────────────────────────────┐   --cosim-tcp (protobuf)   ┌──────────────────────────┐
  │ esp-emu --chip esp32c6      │ ◀───────────────────────▶ │ cosim/keys_relay.py       │
  │   REAL tk-pie `left` image  │   GPIO drive (keypress)   │  • keys cosim device       │
  │   (esptool merge-bin)       │   firmware console (serial)│  • esp-emu launcher/serial │
  └────────────────────────────┘                            │  • local JSON ctrl socket  │
                                                            └────────────┬──────────────┘
                                                  {press/release} ▲      │ {serial events}
                                                                  │      ▼
                                                        ┌────────────────────────────┐
                                                        │ bench/  egui app            │
                                                        │  • virtual-keys panel        │
                                                        │  • firmware console log       │
                                                        │  • niceview VirtualDisplay    │
                                                        └────────────────────────────┘
```

The firmware never knows it is emulated; the egui app never links the firmware.
One socket bridges them.

## Status (v1)

Validated end-to-end in the spike:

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

- A **tk-pie checkout** (for building the firmware image). Point `FIRMWARE_SRC`
  at it; default is `../tk-pie`.
- `esp-emu`, `espflash`, the `riscv32imac-unknown-none-elf` Rust target, Python 3,
  and the eframe GUI libs. The devcontainer installs all of these
  (`.devcontainer/setup.sh`).

## Run

```sh
# 1. (host, once) allow the container/app to open local GUI windows:
xhost +local:

# 2. build the real firmware image from your tk-pie checkout
FIRMWARE_SRC=/path/to/tk-pie ./firmware/build-image.sh      # -> firmware/merged.bin

# 3. launch emulator + relay + egui bench together
FIRMWARE_SRC=/path/to/tk-pie ./scripts/run.sh
```

Click and **hold** a key: the mapped GPIO is driven low for as long as you hold,
so press-and-hold exercises mod-tap timing against the real keypress logic.
Release to let go. The firmware console (with `[test] got event … Press/Release`)
streams into the log panel.

### Run the pieces separately

```sh
# just boot the image and watch the console (app log is on USB-Serial/JTAG):
esp-emu --chip esp32c6 --console usb-jtag --firmware firmware/merged.bin

# inject a single press with the shipped cosim device:
python3 cosim/cosim-tcp.py 5590 press --pin 9
```

## Layout

| Path | What |
|------|------|
| `firmware/build-image.sh` | build `left` for riscv32 + `espflash save-image --merge` → `merged.bin` |
| `board.json` | switch→GPIO map (mirrors `esp32/src/left.rs`); phase-2 niceview SPI notes |
| `cosim/keys_relay.py` | launches esp-emu, drives switch GPIOs on command, bridges serial to the bench |
| `cosim/cosim_tcp/` | vendored Espressif cosim device SDK (Apache-2.0) |
| `bench/` | egui app: keys panel, console log, reused niceview `VirtualDisplay` |
| `bench/vendor/niceview-lib/` | vendored niceview render lib (fonts, icons, framebuffer) |
| `scripts/run.sh` | build image (if needed) → relay → bench |
| `tests/smoke_test.py` | headless press-after-boot round-trip (relay → firmware → serial) |
| `tests/idle_latency_test.py` | headless: press onto an *idle* emulator, assert the event is near-immediate |
| `tests/tap_test.py` | headless: fast back-to-back press+release (a tap), assert it isn't lost |
| `.devcontainer/` | Rust + Python + esp-emu + GUI libs + X11/Wayland forwarding |

## Notes / known gaps

- **v1 keys only:** 6 direct-GPIO switches (the firmware's current left half).
  The PCA9555 I²C expander and BLE-HID are follow-ons to develop *in* the sim.
- **esp-emu console:** app logs are on USB-Serial/JTAG — always run with
  `--console usb-jtag`, or you only see the bootloader (UART0).
- **Clock pacing (keypress latency):** the relay holds the emulator's clock
  (`time_claim`) and grants emulated time in small wall-paced slices
  (`--grant-ms`, default 10). Without this, esp-emu free-runs the emulated clock
  ~6–8 s *ahead* of wall-clock in bursts, so an injected keypress only surfaced
  seconds later (10 s+, sometimes "never"). Holding the clock keeps the emulated
  frontier within ~one slice of wall-clock, so presses register in tens of ms.
  As the clock holder the relay *must* keep granting — if it stalls, the
  emulator freezes.
- **Edge timestamp resolution (fast taps):** esp-emu only emits SIM/CLOCK
  heartbeats every ~50 ms of emulated time, so the latest heartbeat time
  (`session.now`) is coarse. The relay stamps each GPIO edge at a
  *wall-extrapolated, strictly-increasing* emulated time (and spaces consecutive
  edges by ≥2 ms) so a quick press+release is a real non-zero-width pulse the
  firmware's falling-edge interrupt can see; stamping both at `session.now` would
  collapse a tap to zero width and lose it. The egui bench also synthesizes a
  press+release on `clicked()`, for taps too quick to be sampled as held on any
  frame.
- **Screen CS routing (phase 2):** the niceview toggles CS as a plain active-high
  GPIO, not the SPI peripheral's hardware CS. Whether `esp-emu`'s `spi_claim(cs)`
  delivers those transfers to an observer device is **unverified** and must be
  tested against the `niceview/device` image before the screen path is built.

## Licensing

`cosim/cosim_tcp/` and `cosim/proto/` are vendored from Espressif's `esp-emulator`
(Apache-2.0; see `cosim/cosim_tcp/LICENSE`). `bench/vendor/niceview-lib/` and the
`VirtualDisplay` widget are vendored from the tk-pie project.
