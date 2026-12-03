#!/usr/bin/env bash
# Launch the whole SIL: build the real firmware image (if needed), start the
# esp-emu + cosim relay, then open the egui bench. Ctrl-C tears it all down.
#
# Env:
#   FIRMWARE_SRC  path to a tk-pie checkout (default ../tk-pie) -- see firmware/build-image.sh
#   IMAGE         prebuilt merged image to use instead of building
#   CTRL_PORT     relay control port (default 7000)
#   COSIM_PORT    esp-emu cosim port (default 5590)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"

CTRL_PORT="${CTRL_PORT:-7000}"
COSIM_PORT="${COSIM_PORT:-5590}"
IMAGE="${IMAGE:-$repo/firmware/merged.bin}"

if [[ ! -f "$IMAGE" ]]; then
  echo ">> no image at $IMAGE; building from firmware source"
  OUT="$IMAGE" "$repo/firmware/build-image.sh"
fi

command -v esp-emu >/dev/null 2>&1 || export PATH="$HOME/.local/bin:$PATH"

echo ">> starting relay (esp-emu + cosim) on ctrl :$CTRL_PORT"
python3 "$repo/cosim/keys_relay.py" \
  --firmware "$IMAGE" --board "$repo/board.json" \
  --cosim-port "$COSIM_PORT" --ctrl-port "$CTRL_PORT" &
relay_pid=$!

cleanup() { kill "$relay_pid" 2>/dev/null || true; wait "$relay_pid" 2>/dev/null || true; }
trap cleanup EXIT INT TERM

# Wait for the relay's control port before opening the UI.
for _ in $(seq 1 60); do
  if (exec 3<>"/dev/tcp/127.0.0.1/$CTRL_PORT") 2>/dev/null; then exec 3>&- 3<&-; break; fi
  sleep 0.5
done

echo ">> launching egui bench (TK_PIE_RELAY=127.0.0.1:$CTRL_PORT)"
TK_PIE_RELAY="127.0.0.1:$CTRL_PORT" cargo run --manifest-path "$repo/bench/Cargo.toml"
