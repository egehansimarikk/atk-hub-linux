# First live-write test plan: SetCurrentConfig and SetActiveStage

Goal: confirm on real hardware that the first two write opcodes behave as `PROTOCOL.md` predicts, using the smallest and most
reversible changes:
- **SetCurrentConfig `0x0F`**: switch the onboard profile.
- **SetEEPROM `0x07`** on block `0x0000`: change only the active DPI stage.

Do not test any other setting until both of these pass.

Every write goes through `atk-hub-core::ReadWriteBackend`, which works in this order:
1. Checks that the mouse is online.
2. Re-reads the target block fresh.
3. Drops the write if the device already has the value (no-op guard).
4. Builds a validated frame.
5. Writes it, waits 60 ms, then reads the block back and compares it byte for byte.

The state it reports after the write comes **only from that read-back**.

## Why these two first

- **Smallest change, easy to undo.** `0x0F` carries a single byte. Active stage is one field in a 10-byte block, and the button
  on the bottom of the mouse changes the same field in normal use. Both are undone by writing the old value back.
- **Visible on the desk.** A different DPI stage, and possibly a different profile, changes cursor speed immediately.
- **Inputs are validated before sending.** Profile must be 0..3. For the rate/DPI block: stage count must be 1..8, active
  stage must be below the count, the rate code must be one of the 1K rates, and every check byte must be valid. Anything else
  is refused before any byte is sent.

## Expected frames (pinned in `core/src/tests.rs`)

| Command | TX frame (hidraw, 17 bytes) |
|---|---|
| `--set-profile 1` | `08 0F 00 00 00 01 01 00 00 00 00 00 00 00 00 00 3C` |
| `--set-profile 0` | `08 0F 00 00 00 01 00 00 00 00 00 00 00 00 00 00 3D` |
| `--set-active-stage 0` (from the captured state: 1000 Hz, 4 stages) | `08 07 00 00 00 0A 01 54 04 51 00 55 00 55 00 55 93` |
| `--set-active-stage 1` | `08 07 00 00 00 0A 01 54 04 51 01 54 00 55 00 55 93` |

The set-active-stage frames are built from the block as freshly re-read, so bytes 6–15 will differ if your rate or stage count
differ.

## 0. Baseline (read-only)

1. Charge the mouse or plug it in, wake it with a click, and leave it on the pad.
2. Save the baseline:

```bash
cd ~/atk-hub-src && ./target/release/atk-hub-probe 2>&1 | tee baseline.log
```

3. Write down: `currentConfigFile`, `maxDpi`, `currentDpi`, and the four DPI blocks.
   The captured values were profile 0, 4 stages, active stage 1 (0-based).
4. Check that the write path refuses without the flag. This sends nothing and exits with code 64:

```bash
./target/release/atk-hub-probe --set-profile 1
```

## 1. SetCurrentConfig (`0x0F`)

**1a. No-op check:** sends only reads, no write.

```bash
./target/release/atk-hub-probe --enable-writes --set-profile 0
```

Expect `RESULT: NoOp` and no `WRITE op 0x0F` line in the log.

**1b. Switch to profile index 1 (Profile 2):**

```bash
./target/release/atk-hub-probe --enable-writes --set-profile 1 2>&1 | tee w1b.log
```

Expect:
- a `TX 08 0F 00 00 00 01 01 … 3C  (WRITE op 0x0F)` line.
- Then **one of**:
  - `ack ok`: record the RX frame; this is the first observed ack format.
  - `no ack frame; relying on read-back`.
- `VERIFIED by read-back`, followed by a full re-read, and `RESULT: Verified` with `AFTER : profile=Some(1)`.

Move the mouse and note whether the cursor speed or the DPI LED changed. Profile 2 may hold different settings. Compare
`w1b.log` with `baseline.log` to see which EEPROM blocks are per-profile.

**1c. Restore:**

```bash
./target/release/atk-hub-probe --enable-writes --set-profile 0
```

Expect `RESULT: Verified` and `profile=Some(0)`.

**1d. Confirm it matches the baseline:**

```bash
./target/release/atk-hub-probe 2>&1 | tee after1.log
```

The EEPROM values should match `baseline.log`.

## 2. SetActiveStage (SetEEPROM `0x07`, block `0x0000`)

**2a. Validator check:** with 4 stages, index 4 must be refused before anything is sent.

```bash
./target/release/atk-hub-probe --enable-writes --set-active-stage 4
```

Expect `RESULT: Aborted("stage 4 >= stage count 4")` and no `WRITE op 0x07` line.

**2b. Switch to stage 1** (index 0; 700 × 800 DPI on your mouse):

```bash
./target/release/atk-hub-probe --enable-writes --set-active-stage 0 2>&1 | tee w2b.log
```

Expect:
- the TX frame from the table above;
- `VERIFIED by read-back: SetEEPROM 0x0000 …`;
- `AFTER : active_stage=Some(0)`, with the stage count still 4 and the rate still 1000 Hz.

The cursor should get noticeably slower: 700/800 DPI instead of 1400.

**2c. Restore:**

```bash
./target/release/atk-hub-probe --enable-writes --set-active-stage 1
```

Expect `RESULT: Verified`, the cursor back at 1400 DPI, and everything else unchanged.

**2d. Button interplay (optional).** Press the DPI button on the mouse once, then repeat 2c. The fresh re-read must show the new
stage, and the write must restore stage 1 without touching the other fields.

## 3. The same two operations in the GUI

```bash
./target/release/atk-hub-linux --enable-writes
```

- The sidebar shows a red **LIVE WRITES** chip.
- **Profiles page:** press "Switch" on Profile 2. The status bar shows "Written and VERIFIED by read-back". The Activity log
  (on the Dashboard) shows TX, ack or "no ack", the read-back RX, and `VERIFIED`. Switch back to Profile 1.
- **DPI page:** select Stage 1, then press "Make active". The Active highlight should move only after verification. Restore
  Stage 2.
- **Spam check:** click "Make active" or "Switch" several times quickly. Only one write should appear in the log. Further
  clicks show "already set on the device, nothing sent".

## Stop conditions

Stop immediately if any of these happen. Keep the `tee` logs, do **not** retry, and do not test other settings:

- `LIVE MISMATCH`, `device rejected write`, or any status other than `0x00` in an ack.
- `no read-back reply` (the mouse may have gone to sleep; wake it, then re-read with the plain probe first).
- The mouse behaves unexpectedly (lost tracking, reconnect, LED fault). Power-cycle it, then run the plain probe and compare
  with `baseline.log`.

## Still unknown after this plan (record what you observe)

- What the ack frame for `0x07` / `0x0F` looks like, or whether there is one.
- How many profiles exist. Index 1 is the safest probe; do not try 2–3 until 1 behaves as expected.
- Whether the profile and active stage survive a power cycle. Optional: power-cycle after 1b or 2b, then re-read.
