#!/usr/bin/env bash
# Provision the devcontainer for the tk-pie SIL.
set -euo pipefail

echo ">> apt: eframe/egui GUI runtime libs"
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libxcb1 libxkbcommon0 libwayland-client0 libgl1 libegl1 \
  libxkbcommon-x11-0 libxcb-render0 libxcb-shape0 libxcb-xfixes0 \
  libfontconfig1 ca-certificates curl tar

echo ">> esp-emu (prebuilt binary -> ~/.local/bin)"
curl -fsSL https://raw.githubusercontent.com/espressif/esp-emulator/main/install.sh | sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> "$HOME/.bashrc"

echo ">> rust: riscv target + espflash (for building the firmware image)"
rustup target add riscv32imac-unknown-none-elf
# espflash merges the ELF into a flash image; cargo-binstall grabs a prebuilt.
if ! command -v espflash >/dev/null 2>&1; then
  cargo install cargo-binstall --locked 2>/dev/null || true
  cargo binstall -y espflash || cargo install espflash --locked
fi

echo ">> NOTE: the firmware itself builds with tk-pie's pinned nightly"
echo "   (rust-toolchain.toml in the tk-pie checkout). Point FIRMWARE_SRC at it."
echo ">> done. On the HOST, allow local X clients:  xhost +local:"
