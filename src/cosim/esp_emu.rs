//! Locating the esp-emu binary.

use std::path::{Path, PathBuf};

/// Locate esp-emu: `ESP_EMU` env → `esp-emu` on `PATH` → `~/.local/bin/esp-emu`.
pub fn find_esp_emu() -> PathBuf {
    if let Ok(p) = std::env::var("ESP_EMU") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let cand = dir.join("esp-emu");
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let cand = PathBuf::from(home).join(".local/bin/esp-emu");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("esp-emu")
}

/// Resolve the esp-emu binary to a concrete executable file: an explicit
/// `--esp-emu`/`ESP_EMU` path if given, else discovery via [`find_esp_emu`]
/// (which already consults `ESP_EMU`, `PATH`, and `~/.local/bin`). Returns `None`
/// when no such file exists, so a caller can treat that as "not installed". The
/// resolved path is stored in `HalfConfig::esp_emu_path` so the pre-flight check
/// and the actual launch agree on which binary to run.
pub fn resolve_esp_emu(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    let found = find_esp_emu();
    found.is_file().then_some(found)
}

/// Whether esp-emu can be found (for test prerequisite checks).
pub fn esp_emu_available() -> bool {
    resolve_esp_emu(None).is_some()
}
