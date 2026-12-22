# Audit: VXE R1 SE+ (373B:1085 dongle, CID/MID 2,31, PAW3395SE) — 2026-12-21

Scope: ATK HUB 3.2.37 bundles in `main/static/` versus `PROTOCOL.md` and `atk-hub-core`.
Method: static reading only. **Nothing was sent to any `/dev/hidraw*` node and no opcode was invented.** Every byte below is read out of a bundle or marked UNCONFIRMED.
Source anchors use the split-copy recipe in the `PROTOCOL.md` header (`L####` numbers) plus stable class/function names.
Live evidence already in the repo (`baseline.log`): CID/MID `2,31`, mouse FW `3.15`, dongle FW `0.00`, sensor sleep `enabled 0 / raw 6 / model 0`, bhop raw 0.

## 0. Headline findings

1. **PROTOCOL.md §1.2 was wrong about 2,31.** The bundle gives the `2,31 / 2,32 / 2,116` entries *no* `deviceFeatures` (`filter-BBP-ukXM.js` L3735-3746). `DpiRgb` and `FarDistance` are opt-out features, so ATK HUB **shows both** for this mouse. `atk-hub-core` still ships a "DpiRgb listed disabled" warning (`backend.rs:92-97`, `tests.rs:780`, `README.md:46`, `state.slint:83`) that rests on the wrong table.
2. **Keyboard shortcuts are fully specified** (area address, 2-write layout, checksum, event encoding, write order). `buttons.rs`' claim that §6.3 "leaves the layout unspecified" is no longer true. Source-confirmed, **not hardware-confirmed**.
3. **Macros are fully specified** except three header constants and media codes > 255. Source-confirmed, not hardware-confirmed.
4. **bhop is not exposed by ATK HUB for 2,31** (hidden by a version map that only lists 2,134 / 2,135). Do not add a write.
5. **Sensor sleep is one feature, not two.** The only UI control writes `0xA9` byte 9, `0xB5` byte 7 *and* forces `0xB5` byte 5 = 1. There is no "disable" path in the app. Units are **seconds** (8 fixed options).
6. **LOD raw 3 (0.7 mm) is never offered for PAW3395SE**; the panel offers it.

## 1. Feature matrix for CID/MID 2,31

Legend: **SHOWN** = ATK HUB UI offers it; **HIDDEN** = gated off; **REMOTE** = depends on a server-side JSON absent from the bundle; **HW?** = needs live evidence.

### 1.1 Settings, flags and modes

| Feature | ATK HUB for 2,31 | Wire format | Source | `atk-hub-core` today |
|---|---|---|---|---|
| Polling rate | SHOWN: 125/250/500/1000 (1K dongle) | `0x0000` byte 5: 1, 2, 4, 8 | `H0e` L98249; `tt` L1448 | read + write ✔ (rejects 0x10+) |
| DPI stages / active / count | SHOWN | `0x0000` bytes 7, 9 (0-based, confirmed live) | `tt` | ✔ |
| DPI values | SHOWN, **X and Y locked together** (XyDpi false for PAW3395SE) | `0x0C/0x14/0x1C/0x24`, table | `getMouseFeatureSupport` L2596; `it` L1589 | ✔, but core accepts X != Y (see 3.4) |
| DPI stage colours | SHOWN | `0x2C..0x44` | `nt` | ✔ |
| **DPI lighting effect** (mode, brightness, speed, on/off) | **SHOWN** (`MQe`) | `0x004C` len 8, see PROTOCOL §5.8 | `ut` L1615; `MQe` L94923 | ✗ not read, not written |
| LOD | SHOWN: **1 mm, 2 mm only** | `0x000A` raw 1, 2 | `SilenceHeight` L101098 | read ✔, write allows 3 ✗ |
| Key debounce | SHOWN: 0, 1, 2, 4, 8, 15, 20 ms (<4 ms asks to confirm) | `0xA9` byte 5 | `a8e` L100181 | write allows 0..30 |
| Motion sync | SHOWN | `0xA9` byte 7 | `s3e` L100880 | ✔ |
| Angle snapping ("straight line correction") | SHOWN | `0xA9` byte 11 | `s3e` | ✔ |
| Ripple correction | SHOWN | `0xA9` byte 13 | `s3e` | ✔ |
| Sleep time | SHOWN: 30, 60, 120, 180, 300, 1200, 1500, 1800 **seconds** | `0xA9` byte 9 = s/10 **and** `0xB5` bytes 5 (=1), 7 (=s/10) | `I3e` L101058, `i8e` L100207; `setMouseSleepTime` L2961 | `SetSleep` writes both ✔, accepts any value |
| `sensorSleepEnabled` | **No independent control**; forced to 1 by the sleep control | `0xB5` byte 5 | L2961-2970 | read-only display; written via `SetSleep` |
| `sensorSleepTime` | same control | `0xB5` byte 7 | same | same |
| Sensor mode | SHOWN: Base (0), Athletics (1). AthleticsMax (2/3): **REMOTE**, no local row | `0xB5` byte 9 | `$` L98440, `W` L98419 | read ✔; validator accepts 0..4 |
| `bhop` | **HIDDEN** | `0x0000` byte 11 | L2856, L2566, `FQe` L94952 | read-only ✔ (correct) |
| Far distance / "long distance" | **SHOWN** (opt-out) | dongle opcode `0x16` set / `0x17` get, byte 5 | `Ze` L1322; L100894 | ✗ (blocked opcode) |
| Sensor angle (tuning) | **REMOTE** (needs `sensorAngle` version row) | `0xBD` len 4 | `OQe` L94930 | ✗ |
| Rolling delay | read by the controller, no UI control found | `0xE3` len 2 | `vt` L2032 | ✗ |
| DPI-toggle button mode / fast trigger | **HIDDEN** (opt-in) | `0x0000` byte 13 bits 7 / 0 / 1 | L94910-94915 | preserved, not written ✔ |
| Scroll reverse | HIDDEN | n/a for compx | L100879 | ✗ |
| Logo / side / front / decoration / zone lights, slider | HIDDEN (opt-in) | n/a | L94930, L3796 | ✗ |
| Dongle LED opcodes `0x14/0x15/0x18/0x19` | not applicable (1K dongle, `noDongleRGB`) | | `LQe` L94926 | ✗ |
| 2K / 4K / 8K rates, 13K/20K modes | not applicable | | `H0e`, `q0e` | ✗ |
| Onboard profile switch | SHOWN (also host-side game link) | `0x0F` | §7 | ✔ |
| Turn-around | firmware bit + UI bind **hard-disabled** in this build (`je = !1`) | class 12; opcode block at `0xC3` len 5 | `Pt` L2094; L97337 | ✗ (correctly) |

### 1.2 Button classes (slot = `[class, v1, v2, crc]`, `0x60 + 4*n`)

| Class | Meaning | Offered for compx by the UI? | Audit status |
|---|---|---|---|
| 0 Close | disable | yes | writable in core ✔ |
| 1 Mouse | `1 L, 2 R, 4 M, 8 Back, 16 Fwd` | yes | ✔ |
| 2 Dpi | `1 cycle, 2 +, 3 -` | yes | ✔ |
| 4 FirepowerKey | `v1 = interval` (UI default 255), `v2 = count` (default 1) | yes (`Ze`, L97410) | encoding known, interval **unit and range UNCONFIRMED** |
| 5 ShortcutKey | `[5,0,0]` + area (§2) | yes (`Qe`) | **fully decoded**, §2 |
| 6 Macro | `[6, slot, mode]` (§3) | yes | **fully decoded**, §3 |
| 3 RollSideToSide, 7 ReportRate, 9 ConfigFile, 10 DpiLock, 11 Wheel, 12 TurnAround | classes exist in the shared enum | **not audited for compx exposure** | stays read-only |

Note on "media keys, system actions": there is **no standalone media/system button class**. Media (`010`), power (`011`), mouse (`100`) and scroll (`110`) events exist only inside macros. The UI's compx "combination" builder only emits modifier (`000`) and key (`001`) events.

## 2. Keyboard shortcuts (class 5) — decoded

* Slot: `[5, 0, 0, 0x50]` at `0x60 + 4*n` (`Fe.create`).
* Area: `0x0100 + 0x20*n`, `n` = physical button index 0..5 (`setShortcutAction` L2725).
* Layout (two 10-byte SetEEPROMs, `ct` L1742):
  `area`: `[count, ev0..ev8]` · `area+10`: `[ev9..ev18]` (second write only if `count >= 3`).
  Events = `count × [status|type, v1, v2]`, then `cks = 0x55 - (count + Σ event bytes)` (mod 256) directly after the last event.
* Event byte 0: `0x80` down, `0x40` up, low 3 bits = type (`000` modifier, `001` key).
* Modifiers: `v1` = bit mask `LCtrl 01, LShift 02, LAlt 04, LGui 08, RCtrl 10, RShift 20, RAlt 40, RGui 80`.
* Key: `v1` = HID keyboard usage (A = 4 … Enter = 40, Esc = 41; table in `keyboard.code-map-B2gNuznn.js`).
* Order the UI emits: all downs (modifiers, then key), then all ups (modifiers in same order, then key). Max 6 events ⇒ **1 key + at most 2 modifiers**.
* Write order: area first (verify), slot last (`handleUpdateShortcuts` L96919).

Worked example, `Ctrl+Shift+T` on button 3 (area `0x0160`): events `80 01 00 | 80 02 00 | 81 17 00 | 40 01 00 | 40 02 00 | 41 17 00`, count 6, `cks = 0xD9`. Payload 1 (`0x0160`): `06 80 01 00 80 02 00 81 17 00`; payload 2 (`0x016A`): `40 01 00 40 02 00 41 17 00 D9`. (Computed offline, never sent.)

## 3. Macros — decoded

* 12 usable slots (16 in the enum), `0x0300 + 0x180*i`, 384 bytes each.
* Slot bytes: `08 · 02×8 · FF×22` (31-byte header, meaning UNCONFIRMED) · `count` · `count × 5-byte event` · `cks`.
  `count ≤ 70`; event = `[status|type, v1, v2, delay_hi, delay_lo]`; delay big-endian ms, min effectively 1.
* Written as 10-byte chunks at `base + 10k`, last chunk zero-padded. Not atomic.
* Bind: write the slot, then slot button `[6, id, mode]`, `id` 0-based, `mode`: `0xFE` stop on release, `0xFD` repeat until next press, `0xFF` repeat until any key, else loop count N.
* Event types: modifier (mask), key (HID usage), media, power, mouse (`1,2,4,8,16`), scroll (two events: `01`/`FF`, then `00`).

## 4. Discrepancies between `PROTOCOL.md` / code and the bundle

| # | Where | Was | Is |
|---|---|---|---|
| 1 | PROTOCOL §1.2 table | 2,31/32/116: FarDistance + DpiRgb disabled; 2,136: SensorAngle | no overrides for 2,31/32/116/136; 2,130 FarDistance; 2,137 SensorAngle |
| 2 | `backend.rs:92`, README:46, `state.slint:83`, `tests.rs:780-785` | "DpiRgb listed disabled" warning | wrong premise; DPI lighting is *shown* |
| 3 | PROTOCOL §6.3 / `buttons.rs:1-10` | shortcut layout unspecified | decoded (§2 above) |
| 4 | PROTOCOL §5.5 | sleep unit UNCONFIRMED | seconds, 8 options |
| 5 | `proto.rs` Lod validator `1..=3`; `main.rs:55` `LOD_CODES` | 0.7 mm writable | not offered for PAW3395SE |
| 6 | `proto.rs` FunctionBlock `data[0] > 30` | any debounce 0..30 | UI set {0,1,2,4,8,15,20} |
| 7 | `proto.rs` SensorPerf `data[4] > 4` | models 0..4 | 0..1 offered; 2/3 REMOTE-gated |

## 5. Implementation plan

Rules for all items: dry-run by default (`ReadOnlyBackend`), `FakeLink`/`FakeDevice` tests pin exact frames, the validator in `proto.rs` stays the only way to build a frame, and **no live write of any new class without an explicit go-ahead and the `WRITE_TEST_PLAN.md` procedure**.

### A. Add now: read-only (safe to run live, no write opcode)

| # | Work | Tests |
|---|---|---|
| A1 | `EepromBlock::DpiRgb` (`0x004C`, len 8): decode mode / brightness / speed / enabled with pair checks; show in the panel. | FakeDevice image, decode, bad-CRC case |
| A2 | `EepromBlock::ShortcutArea(n)` (two 10-byte reads) + decoder (count, events, checksum, modifier/key naming). | FakeDevice with a known area; `count 0`, `count 7`, bad checksum |
| A3 | `EepromBlock::MacroHeader(i)` (`base .. base+32`) and `MacroEvents(i, k)`; decoder with `ceil` loop. **Reading factory macro slots verifies the header constants `08 02×8 FF×22` without writing anything.** | FakeDevice with empty and filled slot |
| A4 | `probe --read-extra`: one-shot capture of A1-A3 plus `0x17` (GetFarDistanceMode) into a log. `0x17` is a Get opcode; add it to the read-only allowlist (`proto.rs:118`) only inside the probe. | allowlist test |
| A5 | Remove the "DpiRgb disabled" warning; update README; drop LOD raw 3 from the writable list and `LOD_CODES`. | adjust `tests.rs:780`, add LOD refusal test |
| A6 | Tighten validators to the UI sets: debounce {0,1,2,4,8,15,20}, sleep {30,60,120,180,300,1200,1500,1800}, sensor model {0,1}; optionally force X = Y for PAW3395SE. | refusal tests per value |

### B. Add next: write support, dry-run only until a live capture agrees

| # | Work | Gate before any live write |
|---|---|---|
| B1 | `WriteFrame::set_shortcut(n, ShortcutSpec{key, mods ≤ 2})` → 1–2 area frames + slot frame; `WriteCommand::SetShortcut`; verify each frame by read-back; slot written last. | A2 live read shows the area layout matches on this unit; then one reversible binding on a non-primary button (e.g. side button → `Ctrl+C`), revert by rewriting the default slot |
| B2 | `MacroSpec` encoder/decoder with round-trip test; `WriteCommand::SetMacro` + bind step. Guards: ≤ 70 events, delay ≥ 1, never bind an empty slot, never touch slot while bound. | A3 live read confirms header bytes; plus one captured ATK HUB write of a tiny macro (2 events) to compare byte for byte |
| B3 | DPI lighting write (`0x004C`): mode {1,2}, brightness {16,128,255}, speed {1,3,5}, enabled {0,1}. | A1 live read returns CRC-valid values; verify the LED exists |
| B4 | Class 4 firepower slot `[4, interval, count]`. | capture to learn interval unit/range |

### C. Blocked or not applicable to 2,31 (do not implement)

* **bhop** write (hidden by ATK HUB for this model).
* **Far-distance write `0x16`**: UI shows the toggle but the opcode is dongle-side; read `0x17` first (A4). Needs a capture of ATK HUB toggling it.
* **Sensor angle `0xBD`**, **AthleticsMax**: remote-gated, no local evidence.
* DPI-toggle / fast-trigger bits, logo/side/decor lights, dongle-LED opcodes, 2K/4K/8K rates, turn-around, scroll reverse, RestoreFactory `0x09`, firmware upgrade opcodes.
* Media/power/mouse events *as standalone buttons*: no class exists. Media codes > 255 in macros: encoding UNCONFIRMED.

### D. What genuinely needs live capture

1. A1-A4 reads on the real mouse (read-only; safe).
2. One ATK HUB-originated shortcut write and one tiny macro write (USB capture of the Windows app, or the user's go-ahead for a single reversible `r1se` write) to confirm B1/B2 byte for byte.
3. A `0x16/0x17` exchange to define far-distance semantics.
4. Power-cycle persistence of any write class.
