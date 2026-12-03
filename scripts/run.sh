#!/usr/bin/env bash
# Launch the whole SIL in one process: build the real firmware image (if needed),
# then run the egui bench, which spawns esp-emu and drives it over cosim. Ctrl-C
# tears it all down.
#
# Env:
#   FIRMWARE_SRC  path to a tk-pie checkout (default ../tk-pie) -- see firmware/build-image.sh
#   IMAGE         prebuilt merged image to use instead of building
#   COSIM_PORT    esp-emu cosim port (default: a free port)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"

IMAGE="${IMAGE:-$repo/firmware/merged.bin}"

if [[ ! -f "$IMAGE" ]]; then
  echo ">> no image at $IMAGE; building from firmware source"
  OUT="$IMAGE" "$repo/firmware/build-image.sh"
fi

command -v esp-emu >/dev/null 2>&1 || export PATH="$HOME/.local/bin:$PATH"

echo ">> launching egui bench (spawns esp-emu + cosim)"
export TK_PIE_FIRMWARE="$IMAGE"
[[ -n "${COSIM_PORT:-}" ]] && export TK_PIE_COSIM_PORT="$COSIM_PORT"
exec cargo run --manifest-path "$repo/bench/Cargo.toml"
