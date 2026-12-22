# atk-hub-probe

Linux probe, read-only by default, for the VXE R1 SE+ connected through the **1K dongle `373B:1085`**.
It implements the read-only subset of [`../PROTOCOL.md`](../PROTOCOL.md), plus two opt-in write tests behind `--enable-writes`.

- **No external crates.** It uses only Rust `std` plus the in-workspace `atk-hub-core`, `/dev/hidraw*` and `/sys/class/hidraw/*/device/{uevent,report_descriptor}`.
- **Read-only by default.** Without `--enable-writes` it sends only these opcodes:
  - `0x10` CID/MID
  - `0x03` online status
  - `0x04` battery
  - `0x0E` current profile
  - `0x12` and `0x1D` firmware versions
  - `0x08` GetEEPROM, limited to a fixed allowlist of 5 blocks

  `Query::frame()` also asserts the opcode before every read request is sent.
- **Writes exist, but only behind `--enable-writes`.** Two single-shot tests are available. Each does one write, reads it back, then exits:
  - `--set-profile N`: SetCurrentConfig `0x0F`
  - `--set-active-stage N`: SetEEPROM `0x07` on the rate/DPI block `0x0000`

  Without the flag, both options are refused and nothing is sent. The probe has no option for macro writes, factory reset or pairing.
  Follow [`../WRITE_TEST_PLAN.md`](../WRITE_TEST_PLAN.md) before using them.
- For every request it prints:
  - the exact TX frame;
  - **every** RX frame that arrives, with its length and first byte (possibly the report ID);
  - which frame it believes is the reply, and the payload offset it guessed;
  - the reply checksum byte, logged but **not validated**;
  - parsed guesses with the raw byte next to each value.

## Build

```bash
cd ~/atk-hub-src
```

```bash
cargo build --release -p atk-hub-probe
```

```bash
cargo test -p atk-hub-core
```

## Run

List hidraw nodes and their parsed report descriptors. This reads sysfs only and sends nothing:

```bash
./target/release/atk-hub-probe --list
```

Auto-discover the interface (VID `0x373B`, PID `0x1085`, collection usage page `0xFF04`, usage `0x02`) and probe it:

```bash
./target/release/atk-hub-probe
```

Force a node or change the reply timeout (the default is 1000 ms per request):

```bash
./target/release/atk-hub-probe --device /dev/hidraw1 --timeout-ms 2000
```

Save a log to share:

```bash
./target/release/atk-hub-probe 2>&1 | tee probe-$(date +%Y%m%d-%H%M%S).log
```

**Switch the mouse on** before probing. With the mouse off, the dongle may answer its own commands (`0x1D`, `0x03`) but not the mouse-side ones.
Do not move the mouse during the probe. Movement reports arrive on the same hidraw node; the tool ignores them, but they clutter the log.

## Permissions

The probe opens the node **read+write**, because sending a Get request is an output-report write. Check access:

```bash
ls -l /dev/hidraw*
```

If you get `Permission denied`, either run once with `sudo`, or add a udev rule:

```bash
echo 'KERNEL=="hidraw*", ATTRS{idVendor}=="373b", ATTRS{idProduct}=="1085", MODE="0660", TAG+="uaccess"' | sudo tee /etc/udev/rules.d/70-r1se-dongle.rules
```

```bash
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Then re-plug the dongle.

## Interface notes

On the dongle tested so far, the descriptor of `input1` (for example `/dev/hidraw1`) shows two vendor collections:
- `0xFF04/0x02`, which holds only feature report 6 (7 bytes). ATK HUB's WebHID filter matches this collection.
- `0xFF02/0x02`, which holds **report ID 8, with 16-byte input and 16-byte output**. This is the actual command channel.

Both are on the same hidraw node. Discovery therefore matches on `0xFF04` but sends on report ID 8, and it prints the report-8
lengths found in the descriptor. `input0` is the boot keyboard (macro output) and is never touched.

## Output codes

- `0`: ran; check the log.
- `2`: no matching interface, or sysfs unreadable.
- `3`: cannot open the node (permissions).
- `64`: bad arguments.
