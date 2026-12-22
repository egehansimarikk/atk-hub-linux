//! "Parsed guesses" for each read-only reply, per PROTOCOL.md. Every value is
//! printed next to its raw byte(s) so wrong guesses are easy to spot.

use atk_hub_core::proto::{pair_ok, EepromBlock, Query, REPORT_ID};

pub use atk_hub_core::dpi::{sensor_for, Sensor};

/// he(x, y, ex, sensor) via atk-hub-core.
pub fn decode_dpi(sensor: Sensor, x: u8, y: u8, ex: u8) -> String {
    match atk_hub_core::dpi::decode(sensor, x, y, ex) {
        Some((xd, yd)) => format!("{xd} x {yd} DPI ({})", sensor.name()),
        None => "sensor unknown (need CID/MID) -> raw only".into(),
    }
}

fn pair(name: &str, v: u8, crc: u8, meaning: String) {
    let chk = if pair_ok(v, crc) { "pair-check ok" } else { "pair-check MISMATCH" };
    println!("    {name:<22} raw=0x{v:02X} ({v:>3})  crc=0x{crc:02X} [{chk}]  -> {meaning}");
}

fn report_rate(v: u8) -> String {
    match v {
        0x01 => "1000 Hz".into(),
        0x02 => "500 Hz".into(),
        0x04 => "250 Hz".into(),
        0x08 => "125 Hz".into(),
        0x10 => "2000 Hz".into(),
        0x20 => "4000 Hz".into(),
        0x40 => "8000 Hz".into(),
        _ => "unknown code".into(),
    }
}

/// `p` is the 16-byte payload (p[0] = opcode echo).
pub fn print_parsed(q: Query, p: &[u8], sensor: Sensor) {
    let status = p[1];
    let st = match status {
        0 => "Success",
        1 => "Fail",
        2 => "EEPROMError",
        0xFF => "NotSupport",
        _ => "?",
    };
    println!("    status                 raw=0x{status:02X} ({st})");
    let sum_with_id = p.iter().fold(REPORT_ID as u32, |a, &b| a + b as u32) & 0xFF;
    let sum_without = p.iter().fold(0u32, |a, &b| a + b as u32) & 0xFF;
    println!(
        "    reply cks byte         0x{:02X}   (logged only, not validated: (0x08+Σp0..15)&FF=0x{sum_with_id:02X}, Σp0..15&FF=0x{sum_without:02X}; TX convention gives 0x55)",
        p[15]
    );
    let d = &p[5..15];
    match q {
        Query::CidMid => {
            let (s, name) = sensor_for(d[0], d[1]);
            println!("    cid,mid                {},{}  -> {name}  sensor={s:?}", d[0], d[1]);
            println!("    uniqueId               {:02x}.{:02x}.{:02x}.{:02x}", d[6], d[7], d[8], d[9]);
        }
        Query::Battery => {
            println!("    batteryLevel           raw={}  -> {}% (guess: percent)", d[0], d[0]);
            println!("    batteryCharge          raw={}  -> charging flag (guess)", d[1]);
            let mv = u16::from_be_bytes([d[2], d[3]]);
            println!("    batteryVoltage         raw=0x{:02X}{:02X} BE -> {mv} (guess: mV)", d[2], d[3]);
        }
        Query::CurrentProfile => {
            println!("    currentConfigFile      raw={}  (index base 0/1 UNCONFIRMED)", d[0]);
        }
        Query::WirelessOnline => {
            println!("    mouseStatus            raw={}  -> {}", d[0], if d[0] == 1 { "online" } else { "offline?" });
            println!("    rfId3/2/1              {:02X} {:02X} {:02X}", d[1], d[2], d[3]);
        }
        Query::MouseVersion | Query::DongleVersion => {
            println!("    version                {:x}.{:02x}", d[0], d[1]);
            if q == Query::MouseVersion {
                println!("    features               0x{:02X} (bit0 = TurnAround/FPS13K)", d[2]);
            }
        }
        Query::Eeprom(b) => {
            let addr = u16::from_be_bytes([p[2], p[3]]);
            let (ea, el) = b.addr_len();
            println!(
                "    echoed addr/len        0x{addr:04X}/{}  (requested 0x{ea:04X}/{el}){}",
                p[4],
                if addr == ea { "" } else { "  ! address echo differs" }
            );
            match b {
                EepromBlock::RateDpi => {
                    pair("reportRate", d[0], d[1], report_rate(d[0]));
                    pair("maxDpi (stage count?)", d[2], d[3], format!("{} stages (guess)", d[2]));
                    pair("currentDpi (active)", d[4], d[5], "active stage index (0/1-based UNCONFIRMED)".into());
                    pair("bhop", d[6], d[7], format!("{} ms", d[6] as u32 * 10));
                    pair(
                        "buttonOperationMode",
                        d[8],
                        d[9],
                        format!("dpiToggle={} ftLeft={} ftRight={}", d[8] >> 7 & 1, d[8] & 1, d[8] >> 1 & 1),
                    );
                }
                EepromBlock::Lod => {
                    let m = match d[0] {
                        1 => "1 mm",
                        2 => "2 mm",
                        3 => "0.7 mm",
                        _ => "unknown",
                    };
                    pair("silentHeight (LOD)", d[0], d[1], m.into());
                }
                EepromBlock::DpiSlots(_) => {
                    for k in 0..2 {
                        let s = &d[4 * k..4 * k + 4];
                        let crc_ok = s[3] == 0x55u8.wrapping_sub(s[0].wrapping_add(s[1]).wrapping_add(s[2]));
                        println!(
                            "    DPI slot {}             x=0x{:02X} y=0x{:02X} ex=0x{:02X} crc=0x{:02X} [{}]  -> {}",
                            k + 1,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            if crc_ok { "pair-check ok" } else { "pair-check MISMATCH" },
                            decode_dpi(sensor, s[0], s[1], s[2])
                        );
                    }
                }
                EepromBlock::FunctionBlock => {
                    pair("debounce", d[0], d[1], format!("{} ms", d[0]));
                    pair("motionSync", d[2], d[3], on_off(d[2]));
                    pair(
                        "sleep (closeLedTime)",
                        d[4],
                        d[5],
                        format!("UI value {} (raw*10; unit UNCONFIRMED)", d[4] as u32 * 10),
                    );
                    pair("angleSnap (linearCorr)", d[6], d[7], on_off(d[6]));
                    pair("rippleControl", d[8], d[9], on_off(d[8]));
                }
                EepromBlock::DpiLight => {
                    pair("mode (1 steady / 2 breathing)", d[0], d[1], (match d[0] { 1 => "steady", 2 => "breathing", 0 => "0 (ATK HUB 'off' leaves 00)", _ => "UNKNOWN" }).to_string());
                    pair("brightness (16/128/255)", d[2], d[3], (match d[2] { 16 => "low", 128 => "medium", 255 => "high", _ => "UNKNOWN" }).to_string());
                    pair("speed (1/3/5)", d[4], d[5], (match d[4] { 1 => "slow", 3 => "medium", 5 => "fast", _ => "UNKNOWN" }).to_string());
                    pair("enabled (0/1)", d[6], d[7], on_off(d[6]));
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(&d[..8]);
                    let l = atk_hub_core::decode::DpiLight { raw };
                    println!("    raw 8 bytes            {}", atk_hub_core::proto::hex(&raw));
                    match l.verify() {
                        Ok(()) => println!("    verdict                writable baseline; shows: {}", l.label()),
                        Err(e) => println!("    verdict                NOT a verified baseline, panel will refuse to write: {e}"),
                    }
                }
                EepromBlock::DpiColors(_) => {
                    for k in 0..2 {
                        let s = &d[4 * k..4 * k + 4];
                        println!("    colour {}               #{:02X}{:02X}{:02X} crc=0x{:02X}", k + 1, s[0], s[1], s[2], s[3]);
                    }
                }
                EepromBlock::SensorPerf => {
                    pair("sensorSleepEnabled", d[0], d[1], on_off(d[0]));
                    pair(
                        "sensorSleepTime",
                        d[2],
                        d[3],
                        format!("UI value {} (raw*10; unit UNCONFIRMED)", d[2] as u32 * 10),
                    );
                    let m = match d[4] {
                        0 => "Base",
                        1 => "Athletics",
                        2 => "AthleticsMax",
                        3 => "AthleticsMax13K",
                        4 => "FrameSync",
                        _ => "unknown",
                    };
                    pair("sensorModel", d[4], d[5], m.into());
                }
                EepromBlock::Buttons(n) => {
                    for k in 0..2 {
                        let c = &d[4 * k..4 * k + 4];
                        let slot = atk_hub_core::decode::KeySlot {
                            class: c[0],
                            v1: c[1],
                            v2: c[2],
                            crc_ok: c[3] == atk_hub_core::proto::triple_crc(c[0], c[1], c[2]),
                        };
                        println!(
                            "    button slot {}          [{:02X} {:02X} {:02X}] [{}]  -> {}",
                            2 * n as usize + k + 1,
                            slot.class,
                            slot.v1,
                            slot.v2,
                            if slot.crc_ok { "pair-check ok" } else { "pair-check MISMATCH" },
                            atk_hub_core::buttons::describe(&slot)
                        );
                    }
                }
                EepromBlock::ButtonSlot(_) => println!("    (write-only block, never queried)"),
                EepromBlock::MacroHeader(_) | EepromBlock::MacroCount(_) | EepromBlock::MacroData { .. } => {
                    println!("    macro slot bytes (read only, PROTOCOL.md §6.4): {}", atk_hub_core::proto::hex(&d[..p[4].min(10) as usize]))
                }
            }
        }
    }
}

fn on_off(v: u8) -> String {
    match v {
        0 => "off".into(),
        1 => "on".into(),
        _ => format!("unexpected value {v}"),
    }
}
