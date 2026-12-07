# GPIO Expander Emulation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the tk-pie-sim bench emulate the keyboard's PCA9555 GPIO expander over the cosim I²C bus and add its 16 keys to the UI, so expander-backed keys are click-to-press like the direct-GPIO ones.

**Architecture:** The cosim read loop already decodes bus requests but drops the I²C ones. Add I²C claim/transaction/reply to the hand-rolled protobuf codec; add a pure PCA9555 register model driven by a shared "pressed bits" word; claim the expander's address, answer its reads in the read loop, and inject presses from the UI. The board map gains an `expander` block and per-switch expander/position metadata; the keys panel lays all 22 keys out by physical position with a "GPIO Expander" circuit overlay.

**Tech Stack:** Rust (edition 2021), `egui`/`eframe` 0.31, `serde`/`serde_json`, hand-rolled protobuf (no protobuf crate), `std::sync::atomic`. No new dependencies.

**Spec:** `~/.claude/plans/i-d-like-to-be-abstract-moler.md` (approved design).

## Global Constraints

- Pure `cargo`, no `protoc`/protobuf crate — extend the hand-rolled codec in `src/cosim/wire.rs`, matching its field/encode/decode helpers and `#[cfg(test)]` style.
- No new runtime dependencies.
- cosim field numbers (from Espressif `esp_cosim.proto`): `Claim.i2c=2`; `I2cClaim{ addr=1, scl_pin=2, sda_pin=3 }`; `BusRequest.op.i2c=2`; `I2cTransaction{ bus=1, addr=2, write=3, read_len=4, continues=5 }`; `BusReply{ correlation_id=1, ack=2, data=3, op=4 }`; `BusOp::I2C=1`; `EmulatorMessage.bus_reply=8`.
- Expander is a **PCA9555**, default I²C address **0x20** (the KiCad symbol reads PCA9539PW and is wrong; confirm the strap with firmware). Register map: 0/1 input, 2/3 output, 4/5 polarity, 6/7 config; command pointer auto-increments `(ptr+1) % 8`; reset defaults config=0xFF, output=0xFF, polarity=0x00.
- Switches are active-low with pull-ups: a pressed switch pulls its pin **low (0)**; released reads **high (1)**.
- The firmware image does not talk I²C yet (the user wires that separately), so the end-to-end test must skip cleanly, never fail, until it does.

## Review Focus

- **I²C read split (`continues`)** — a read arriving as a continuation frame (empty `write`, `continues=true`) must resume from the current command pointer, not reset it. → Task 2 test.
- **Command-pointer auto-increment rollover** — reading past register 7 must wrap to 0, and a multi-byte write must advance the pointer per byte. → Task 2 test.
- **Polarity inversion on input read** — a non-zero polarity register must XOR the input-port read (the driver sets polarity 0xFF). → Task 2 test.
- **Expander switches must not enter the GPIO claim mask** — `Board::gpios()` must exclude expander-backed switches (no `gpio`), or esp-emu rejects the claim / drives a nonexistent pad. → Task 3 test.
- **Unclaimed/foreign I²C address** — an I²C transaction whose `addr` isn't the expander's must be ignored by our handler (esp-emu NACKs it itself), not answered with stale data. → Task 4 (handler guards on `addr`); covered by Task 2's model being addr-agnostic + Task 4 guard.

---

### Task 1: Cosim I²C codec

**Files:**
- Modify: `src/cosim/wire.rs` (add encoders/decoder + unit tests, beside the SPI ones)

**Interfaces:**
- Consumes: existing `field`, `ld`, `decode`, `Val`, `BTreeMap<u32, Val>` helpers in `wire.rs`.
- Produces:
  - `pub fn i2c_claim(addr: u8, scl: u32, sda: u32) -> Vec<u8>`
  - `pub struct I2cTransaction { pub correlation_id: u64, pub bus: u32, pub addr: u8, pub write: Vec<u8>, pub read_len: u32, pub continues: bool }`
  - `pub fn i2c_request(msg: &BTreeMap<u32, Val>) -> Option<I2cTransaction>` (returns `None` for an SPI bus request or a non-bus frame)
  - `pub fn bus_reply_i2c(correlation_id: u64, data: &[u8]) -> Vec<u8>` (ack=true, op=1)

- [ ] **Step 1: Write failing tests** in `wire.rs` `#[cfg(test)]`:

```rust
#[test]
fn i2c_claim_shape() {
    let m = decode(&i2c_claim(0x20, 7, 6));
    let c = decode(m.get(&2).unwrap().as_bytes()); // Claim.i2c = 2
    assert_eq!(c.get(&1).unwrap().as_varint(), 0x20); // addr
    assert_eq!(c.get(&2).unwrap().as_varint(), 7);    // scl_pin
    assert_eq!(c.get(&3).unwrap().as_varint(), 6);    // sda_pin
}

#[test]
fn i2c_request_decodes() {
    // bus_request(7){ correlation_id(1)=5, i2c(2){ bus(1)=0, addr(2)=0x20,
    //                 write(3)=[0x00], read_len(4)=2, continues(5)=0 } }
    let i2c = {
        let mut b = field(1, 0);                 // bus
        b.extend_from_slice(&field(2, 0x20));    // addr
        b.extend_from_slice(&ld(3, &[0x00]));    // write
        b.extend_from_slice(&field(4, 2));       // read_len
        b
    };
    let req = { let mut b = field(1, 5); b.extend_from_slice(&ld(2, &i2c)); b };
    let msg = ld(7, &req);
    let t = i2c_request(&decode(&msg)).unwrap();
    assert_eq!((t.correlation_id, t.addr, t.read_len, t.continues), (5, 0x20, 2, false));
    assert_eq!(t.write, vec![0x00]);
    // An SPI bus request is not an I2C transaction.
    assert!(i2c_request(&decode(&spi_claim_free_spi_request())).is_none()); // see note
}

#[test]
fn bus_reply_i2c_shape() {
    let r = decode(&bus_reply_i2c(5, &[0xff, 0xff]));
    let b = decode(r.get(&8).unwrap().as_bytes());
    assert_eq!(b.get(&1).unwrap().as_varint(), 5);        // correlation_id
    assert_eq!(b.get(&2).unwrap().as_varint(), 1);        // ack
    assert_eq!(b.get(&3).unwrap().as_bytes(), &[0xff, 0xff]); // data
    assert_eq!(b.get(&4).unwrap().as_varint(), 1);        // op = BUS_OP_I2C
}
```

For the SPI-vs-I2C negative check, build a bus_request carrying `spi(3)` inline in the test (mirror `bus_request_decodes_spi_transfer`) instead of the placeholder helper; assert `i2c_request` returns `None` on it.

- [ ] **Step 2: Run tests, verify they fail** — `cargo test -p tk-pie-sim wire -- i2c` → FAIL (undefined).
- [ ] **Step 3: Implement** the three items with the signatures above in `src/cosim/wire.rs`. `i2c_claim` mirrors `spi_claim` (build the inner `I2cClaim`, wrap in `ld(2, ..)`). `i2c_request` mirrors `bus_request`: read `msg[&7]`, decode, require sub-field `2` (i2c), decode its `bus/addr/write/read_len/continues`; return `None` when field `2` is absent. `bus_reply_i2c` mirrors `bus_reply` but with `op=1`.
- [ ] **Step 4: Run tests, verify pass** — `cargo test -p tk-pie-sim wire` → PASS.
- [ ] **Step 5: Commit** — `feat(cosim): add I2C claim/transaction/reply to the wire codec`.

---

### Task 2: PCA9555 device model

**Files:**
- Create: `src/cosim/pca9555.rs`
- Modify: `src/cosim/mod.rs` (add `pub mod pca9555;`)

**Interfaces:**
- Produces:
  - `pub struct Pca9555` with `pub fn new() -> Self` (defaults: output=[0xFF;2], polarity=[0;2], config=[0xFF;2], ptr=0)
  - `pub fn transaction(&mut self, write: &[u8], read_len: usize, continues: bool, pins: u16) -> Vec<u8>` — `pins` is the live 16-bit pin level word, port 0 = low byte, port 1 = high byte, bit=1 high/released, bit=0 low/pressed.

**Model rules:** command byte = `write[0]` sets `ptr` (unless `continues`); remaining write bytes write registers from `ptr` with `ptr=(ptr+1)%8` each; then emit `read_len` bytes reading from `ptr` with the same increment. Register reads: 0 → `(pins as port0) ^ polarity[0]`, 1 → `(pins>>8 as port1) ^ polarity[1]`, 2/3 → output, 4/5 → polarity, 6/7 → config. Register writes: 2/3 output, 4/5 polarity, 6/7 config; 0/1 (input) ignored.

- [ ] **Step 1: Write failing tests** in `pca9555.rs`:

```rust
#[test]
fn read_inputs_all_released() {
    let mut d = Pca9555::new();
    // write=[0] (command: input port 0), read 2 bytes, no key pressed (pins=0xFFFF)
    assert_eq!(d.transaction(&[0x00], 2, false, 0xFFFF), vec![0xFF, 0xFF]);
}

#[test]
fn read_inputs_one_pressed() {
    let mut d = Pca9555::new();
    // press port0 bit3 => that pin low => pins bit3 = 0
    let pins = 0xFFFF & !(1 << 3);
    assert_eq!(d.transaction(&[0x00], 2, false, pins), vec![0xF7, 0xFF]);
}

#[test]
fn polarity_inverts_input_read() {
    let mut d = Pca9555::new();
    assert_eq!(d.transaction(&[0x04, 0xFF, 0xFF], 0, false, 0xFFFF), Vec::<u8>::new()); // set polarity both 0xFF
    assert_eq!(d.transaction(&[0x00], 2, false, 0xFFFF), vec![0x00, 0x00]); // 0xFF ^ 0xFF
}

#[test]
fn configure_inputs_then_readback_uses_autoincrement() {
    let mut d = Pca9555::new();
    assert_eq!(d.transaction(&[0x06, 0xAA, 0x55], 0, false, 0xFFFF), Vec::<u8>::new()); // cfg0=0xAA, cfg1=0x55
    assert_eq!(d.transaction(&[0x06], 2, false, 0xFFFF), vec![0xAA, 0x55]); // read cfg0 then cfg1 (auto-inc)
}

#[test]
fn pointer_rolls_over_from_7_to_0() {
    let mut d = Pca9555::new();
    // start at reg 7 (config1), read 2 => cfg1 then input0 (wrap). cfg1 default 0xFF; input0 all-released=0xFF.
    assert_eq!(d.transaction(&[0x07], 2, false, 0xFFFF), vec![0xFF, 0xFF]);
}

#[test]
fn continues_resumes_without_resetting_pointer() {
    let mut d = Pca9555::new();
    let first = d.transaction(&[0x00], 1, false, 0xFFFF);   // read input0, ptr now 1
    assert_eq!(first, vec![0xFF]);
    let next = d.transaction(&[], 1, true, 0x00FF);          // continuation: read input1
    assert_eq!(next, vec![0x00]);                            // port1 pins all low
}

#[test]
fn output_write_then_readback() {
    let mut d = Pca9555::new();
    d.transaction(&[0x02, 0x12, 0x34], 0, false, 0xFFFF);
    assert_eq!(d.transaction(&[0x02], 2, false, 0xFFFF), vec![0x12, 0x34]);
}
```

- [ ] **Step 2: Run tests, verify they fail** — `cargo test -p tk-pie-sim pca9555` → FAIL.
- [ ] **Step 3: Implement** `Pca9555` + `transaction` per the model rules above. Confirm the register map / auto-increment / defaults against the PCA9555 datasheet (retry the Mouser PDF or NXP/TI product page) before finalising; the tests encode the expected behaviour.
- [ ] **Step 4: Run tests, verify pass** — `cargo test -p tk-pie-sim pca9555` → PASS.
- [ ] **Step 5: Commit** — `feat(cosim): add pure PCA9555 register model`.

---

### Task 3: Board schema + board maps

**Files:**
- Modify: `src/board.rs` (Switch fields, `Expander`, `Board.expander`, `gpios()`, `expander_switches()`)
- Modify: `board.left.json`, `board.right.json`
- Test: `src/board.rs` `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `Switch` gains `gpio: Option<u32>`, `port: Option<u8>`, `bit: Option<u8>`, `pos: Option<[f32; 2]>`, `rot: Option<f32>` (all `#[serde(default)]`); keep `switch_index`, `label`, `coord`. `pub fn is_expander(&self) -> bool` = `self.port.is_some()`.
  - `pub struct Expander { pub address: u8, pub scl: u32, pub sda: u32, pub int: Option<u32> }` (`#[derive(Clone, Debug, Deserialize)]`).
  - `Board` gains `#[serde(default)] pub expander: Option<Expander>`.
  - `Board::gpios()` returns only direct switches: `self.switches.iter().filter_map(|s| s.gpio).collect()`.
  - `pub fn expander_switches(&self) -> Vec<&Switch>` = switches where `is_expander()`.

- [ ] **Step 1: Write failing test** in `board.rs`:

```rust
#[test]
fn expander_switches_excluded_from_gpio_mask() {
    let json = r#"{ "chip":"esp32c6","half":"left",
      "expander": { "address": 32, "scl": 7, "sda": 6 },
      "switches": [
        { "switch_index": 0, "gpio": 9, "label":"S11", "pos":[93,52] },
        { "switch_index": 6, "label":"S1", "port":0, "bit":4, "pos":[17,39] }
      ] }"#;
    let b: Board = serde_json::from_str(json).unwrap();
    assert_eq!(b.gpios(), vec![9]);                 // expander switch excluded
    assert_eq!(b.expander_switches().len(), 1);
    assert_eq!(b.expander.as_ref().unwrap().address, 32);
}
```

- [ ] **Step 2: Run test, verify it fails** — `cargo test -p tk-pie-sim board` → FAIL (compile / assertion).
- [ ] **Step 3: Implement** the schema changes and methods in `src/board.rs`.
- [ ] **Step 4: Run test, verify pass** — `cargo test -p tk-pie-sim board` → PASS.
- [ ] **Step 5: Rewrite `board.left.json`** with the full map (switch_index: keep direct S5/S6/S11/S12/S17/S18 at 0–5; expander keys 6–21 in S-number order — provisional, confirm vs firmware). Direct GPIO + pos:
  - S5 gpio19 pos[93,33]; S6 gpio20 pos[112,36]; S11 gpio9 pos[93,52]; S12 gpio18 pos[112,55]; S17 gpio1 pos[93,71]; S18 gpio14 pos[112,74].
  - Expander `{ address: 32, scl: 7, sda: 6, int: 15 }` (scl/sda/int placeholders → confirm esp32-c6 GPIOs). Switches (port,bit,pos):
    S1(0,4,[17,39]) S2(0,6,[36,39]) S3(1,0,[55,33]) S4(1,4,[74,30])
    S7(0,3,[17,58]) S8(0,5,[36,58]) S9(1,1,[55,52]) S10(1,3,[74,49])
    S13(0,2,[17,77]) S14(0,1,[36,77]) S15(0,7,[55,71]) S16(1,2,[74,68])
    S19(0,0,[55,90]) S20(1,7,[78.25,89.0],rot:18) S21(1,6,[79.0,86.75],rot:18) S22(1,5,[79.75,84.5],rot:18)
  - Keep the existing `niceview` block.
- [ ] **Step 6: Write `board.right.json`** by mirroring x (`x' = 129 - x`, max x 112 + key extent; pick the constant so columns stay ≥0 and ordered), same (port,bit)/address/niceview. Verify against `../tk-pie/schematic/pcb_right/` if present; if it differs, use its data instead and note it.
- [ ] **Step 7: Run** `cargo test -p tk-pie-sim` → existing tests still pass (board maps parse).
- [ ] **Step 8: Commit** — `feat(board): expander + physical-position switch schema and full board maps`.

---

### Task 4: Session + link I²C integration

**Files:**
- Modify: `src/cosim/mod.rs` (`Shared` gains `pub expander_addressed: bool`)
- Modify: `src/cosim/session.rs` (`Inner` gains expander state; `press_expander`/`release_expander`; build state in `start`)
- Modify: `src/cosim/link.rs` (claim I²C; answer I²C in the read loop)

**Interfaces:**
- Consumes: `wire::i2c_claim`, `wire::i2c_request`, `wire::bus_reply_i2c` (Task 1); `pca9555::Pca9555` (Task 2); `Board::expander` / `expander_switches` (Task 3).
- Produces (on `EmuSession`):
  - `pub fn press_expander(&self, port: u8, bit: u8)`
  - `pub fn release_expander(&self, port: u8, bit: u8)`
  - `Inner.expander: Option<ExpanderCfg>` where `struct ExpanderCfg { address: u8, scl: u32, sda: u32, pressed: Arc<AtomicU16> }` (`pressed` bit index = `port*8 + bit`; 1 = pressed).

- [ ] **Step 1: Implement `Shared.expander_addressed: bool`** (default false) in `src/cosim/mod.rs`, and initialise it in `session.rs` where `Shared { .. }` is built.
- [ ] **Step 2: Implement `Inner.expander` + `press_expander`/`release_expander`** in `session.rs`. In `start`, when `config.board.expander` is `Some`, build `ExpanderCfg` with a fresh `Arc<AtomicU16>`; `press_expander` sets bit `port*8+bit` (fetch_or), `release_expander` clears it (fetch_and !mask), both no-ops when `expander` is `None`.
- [ ] **Step 3: Claim the address + answer transactions** in `link.rs`:
  - In `run_cosim`, if `inner.expander` is `Some(cfg)`, push `wire::i2c_claim(cfg.address, cfg.scl, cfg.sda)` into `claims` and log it.
  - In the read loop, construct `let mut dev = pca9555::Pca9555::new();` before the loop. Add, beside the SPI `bus_request` branch, `else if let Some(txn) = wire::i2c_request(&msg)`: guard `txn.addr == cfg.address`; on the first match set `shared.expander_addressed = true`; compute `let pins = !cfg.pressed.load(Ordering::Acquire);` and `let data = dev.transaction(&txn.write, txn.read_len as usize, txn.continues, pins);` then `inner.send(&wire::bus_reply_i2c(txn.correlation_id, &data));`.
- [ ] **Step 4: Verify it builds** — `cargo build` → OK. `cargo test -p tk-pie-sim` → existing + Task 1–3 tests pass (no regressions).
- [ ] **Step 5: Commit** — `feat(cosim): claim the expander address and answer its I2C reads from injected keys`.

> Note on esp-emu routing: `I2cClaim` carries `scl_pin`/`sda_pin` but no explicit port; esp-emu routes a transaction to the claimant of its address. If a live run shows the claim rejected or unrouted, set `scl`/`sda` in `board.*.json` to the firmware's actual I²C-bus GPIOs so esp-emu binds the right port (verify against esp-emu behaviour; see Review Focus).

---

### Task 5: Keys panel — physical layout + circuit overlay

**Files:**
- Modify: `src/ui/keys.rs`

**Interfaces:**
- Consumes: `Switch` (`pos`, `rot`, `is_expander`, `port`, `bit`, `gpio`), `EmuSession::press/release` + `press_expander/release_expander`, `Board.expander`.

- [ ] **Step 1: Lay keys out by position.** Replace the `egui::Grid` with absolute placement: allocate a canvas sized to the `pos` bounding box (scale mm→px, e.g. ×4, with margin), and `ui.put(rect, Button)` each key at its scaled `pos`. Keep the current hold/press edge-detection logic per key. For the 3 keys with `rot`, offset them along their diagonal (rotation is cosmetic; a painter-rotated label is optional).
- [ ] **Step 2: Route presses by switch kind.** Direct (`gpio` is `Some`): `session.press(gpio)`/`release(gpio)` as today. Expander (`is_expander()`): `session.press_expander(port, bit)` / `release_expander(port, bit)`, including the quick-tap `clicked()` synthesis path. Label expander keys `"{label}\nP{port}_{bit}"`, direct keys `"{label}\nGPIO{gpio}"`.
- [ ] **Step 3: Circuit overlay.** When the board has an `expander`, draw (with `ui.painter()`) a labelled "GPIO Expander" rounded-rect below/beside the board and a thin line from each expander key's rect to the box (optionally routing to a shared bus segment), plus a short stub from the box toward an "I²C/MCU" label. Subtle stroke/colour so it reads as context. Direct keys get no trace.
- [ ] **Step 4: Verify build + manual run.** `cargo build` → OK. `cargo run -- --firmware-left firmware-left.bin`: all 22 keys render in the staggered board layout with the diagonal thumb cluster and the GPIO Expander box + traces; direct keys still click. (Use the `run` skill to launch + screenshot.)
- [ ] **Step 5: Commit** — `feat(ui): physical key layout, expander keys, and GPIO-expander circuit overlay`.

---

### Task 6: End-to-end expander test (skips until firmware wires it)

**Files:**
- Create: `tests/expander.rs`
- Modify: `tests/common/mod.rs` (expose `press_expander`/`release_expander` + an `expander_addressed()` probe on `Harness`)

**Interfaces:**
- Consumes: `Harness` (Task adds thin wrappers over `EmuSession::press_expander`/`release_expander` and `Shared.expander_addressed`).

- [ ] **Step 1: Add `Harness` wrappers** in `tests/common/mod.rs`: `pub fn press_expander(&self, port: u8, bit: u8)`, `pub fn release_expander(&self, port: u8, bit: u8)`, and `pub fn expander_addressed(&self) -> bool` (reads `shared.expander_addressed`).
- [ ] **Step 2: Write `tests/expander.rs`:**

```rust
mod common;
use std::time::Duration;
use common::Harness;

#[test]
fn expander_key_round_trips() {
    let Some(h) = Harness::start() else { return; }; // esp-emu/firmware missing: skip
    if h.wait_for(&["log_level: info"], Duration::from_secs(90)).is_none() { return; }
    h.settle(Duration::from_secs(2));
    if !h.expander_addressed() {
        eprintln!("skipped: firmware does not read the GPIO expander (I2C) yet");
        return;
    }
    h.press_expander(0, 4); // S1
    assert!(h.wait_for(&["got event", "Press"], Duration::from_secs(30)).is_some(),
        "no Press event after expander press");
    h.release_expander(0, 4);
    assert!(h.wait_for(&["got event", "Release"], Duration::from_secs(30)).is_some(),
        "no Release event after expander release");
}
```

- [ ] **Step 3: Run** — `cargo test -p tk-pie-sim --test expander -- --test-threads=1`. Expected today: prints the skip line and passes (firmware doesn't address the expander). Confirm it does not fail.
- [ ] **Step 4: Commit** — `test: end-to-end expander keypress (skips until firmware reads it)`.

---

## Self-Review notes

- **Spec coverage:** device model (T2), I²C codec (T1), claim+answer (T4), board/expander config + mapping + layout (T3), UI keys + overlay (T5), right mirror (T3 step 6), unit tests (T2) + end-to-end skip test (T6). All goals mapped.
- **Type consistency:** `press_expander(port,bit)`/`release_expander` identical across session (T4), keys UI (T5), harness/test (T6); `ExpanderCfg.pressed: Arc<AtomicU16>`; `Pca9555::transaction(write, read_len, continues, pins)` identical in T2 and T4; `Board::gpios()`/`expander_switches()`/`Expander{address,scl,sda,int}` consistent T3↔T4.
- **Review Focus:** `continues`, auto-increment rollover, polarity → T2 tests; GPIO-mask exclusion → T3 test; foreign address → T4 `addr` guard.
- **Firmware dependency:** only T6 needs live firmware I²C, and it skips without it; everything else is unit-tested or build/manually verified now.
