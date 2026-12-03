#!/usr/bin/env bash
# Build the REAL esp32-c6 tk-pie firmware image for the emulator.
#
# This produces exactly the binary that ships to hardware -- the sim never
# recompiles the firmware for the host. It builds the `left` keyboard binary
# for riscv32imac-unknown-none-elf and merges it into a single flash image
# with `espflash save-image --merge` (no ESP-IDF toolchain required; the
# esp-bootloader-esp-idf crate provides the 2nd-stage bootloader).
#
# Usage:
#   FIRMWARE_SRC=/path/to/tk-pie BIN=left ./firmware/build-image.sh
#
# Env:
#   FIRMWARE_SRC  path to a tk-pie checkout (default: ../tk-pie next to this repo)
#   BIN           which binary to build: left | right   (default: left)
#   PROFILE       release | dev                          (default: release)
#   CHIP          target chip                            (default: esp32c6)
#   OUT           output image path             (default: <repo>/firmware/merged.bin)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"

FIRMWARE_SRC="${FIRMWARE_SRC:-$repo/../tk-pie}"
BIN="${BIN:-left}"
PROFILE="${PROFILE:-release}"
CHIP="${CHIP:-esp32c6}"
TARGET="riscv32imac-unknown-none-elf"
OUT="${OUT:-$repo/firmware/merged.bin}"

if [[ ! -d "$FIRMWARE_SRC/esp32" ]]; then
  echo "error: FIRMWARE_SRC='$FIRMWARE_SRC' is not a tk-pie checkout (no esp32/ dir)." >&2
  echo "       Set FIRMWARE_SRC to your tk-pie repo, e.g.:" >&2
  echo "       FIRMWARE_SRC=~/src/tk-pie $0" >&2
  exit 1
fi

echo ">> building $BIN ($PROFILE) for $TARGET in $FIRMWARE_SRC"
profile_flag=(); [[ "$PROFILE" == release ]] && profile_flag=(--release)
( cd "$FIRMWARE_SRC" && cargo build "${profile_flag[@]}" -p tk-pie-esp32 --bin "$BIN" --target "$TARGET" )

elf="$FIRMWARE_SRC/target/$TARGET/$PROFILE/$BIN"
[[ -f "$elf" ]] || { echo "error: expected ELF not found at $elf" >&2; exit 1; }

echo ">> merging flash image for $CHIP -> $OUT"
espflash save-image --chip "$CHIP" --merge --flash-size 4mb "$elf" "$OUT"

echo ">> done: $OUT"
ls -la "$OUT"
