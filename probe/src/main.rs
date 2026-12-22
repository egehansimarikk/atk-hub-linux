//! atk-hub-probe: probe for the VXE R1 SE+ behind the 373B:1085 1K dongle.
//! See ../PROTOCOL.md. By default sends ONLY Get* requests. The single-shot
//! write tests (--set-profile / --set-active-stage) require --enable-writes and
//! go through atk-hub-core's ReadWriteBackend (validated frame + read-back).

mod decode;

use atk_hub_core::dpi::Sensor;
use atk_hub_core::proto::{self, hex, EepromBlock, Query};
use atk_hub_core::{descriptor, discover, transport, DeviceBackend, ReadWriteBackend, WriteCommand, WriteOutcome};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
atk-hub-probe - read-only HID probe for VXE R1 SE+ (dongle 373B:1085, wired 3554:F58F)

USAGE:
    atk-hub-probe [--list] [--device /dev/hidrawN] [--timeout-ms N]
    atk-hub-probe --read-dpi-light [--device /dev/hidrawN] [--timeout-ms N]
    atk-hub-probe --enable-writes (--set-profile N | --set-active-stage N) [--device /dev/hidrawN]

OPTIONS:
    --list            Only enumerate hidraw nodes and parse report descriptors
                      (reads sysfs only; sends nothing to any device)
    --device PATH     Use this hidraw node instead of auto-discovery
    --timeout-ms N    Per-request reply timeout (default 1000)
    --read-dpi-light  Read-only: ask only 'online?' and GetEEPROM 0x004C len 8 (DPI light),
                      print the raw 8 bytes and what they decode to. Sends no write.
    -h, --help        Show this help

SINGLE-SHOT WRITE TESTS (opt-in, one write + read-back, then exit):
    --set-profile N       SetCurrentConfig (0x0F), N = 0-based profile index (0..3)
    --set-active-stage N  SetEEPROM 0x0000 (rate/DPI block), N = 0-based stage
    --enable-writes       required for the two options above
    Exit code: 0 verified or no-op, 1 mismatch/aborted/refused, 3 read error.
";

struct Args {
    list: bool,
    dpi_light_only: bool,
    enable_writes: bool,
    write: Option<WriteCommand>,
    device: Option<PathBuf>,
    timeout: Duration,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args { list: false, dpi_light_only: false, enable_writes: false, write: None, device: None, timeout: Duration::from_millis(1000) };
    let num = |v: Option<String>, what: &str| -> Result<u8, String> {
        let v = v.ok_or(format!("{what} needs a number"))?;
        v.parse().map_err(|_| format!("bad {what}: {v}"))
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--list" => a.list = true,
            "--read-dpi-light" => a.dpi_light_only = true,
            "--enable-writes" => a.enable_writes = true,
            "--set-profile" => a.write = Some(WriteCommand::SetProfile(num(it.next(), "--set-profile")?)),
            "--set-active-stage" => a.write = Some(WriteCommand::SetActiveStage(num(it.next(), "--set-active-stage")?)),
            "--device" => a.device = Some(it.next().ok_or("--device needs a path")?.into()),
            "--timeout-ms" => {
                let v = it.next().ok_or("--timeout-ms needs a number")?;
                a.timeout = Duration::from_millis(v.parse().map_err(|_| format!("bad timeout: {v}"))?);
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    if a.write.is_some() && !a.enable_writes {
        return Err("write options require --enable-writes (nothing was sent)".into());
    }
    Ok(a)
}

/// One write + read-back through the core ReadWriteBackend.
fn run_write_test(cmd: WriteCommand, device: Option<PathBuf>) -> ExitCode {
    let mut b = ReadWriteBackend::new(device);
    let before = match b.read_snapshot() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot read device: {e}");
            return ExitCode::from(3);
        }
    };
    let rd = before.rate_dpi;
    println!(
        "BEFORE: online={:?} profile={:?} stage_count={:?} active_stage={:?} (0-based)",
        before.online,
        before.profile,
        rd.map(|r| r.stage_count),
        rd.map(|r| r.active_stage)
    );
    println!("WRITE : {cmd:?}  (LIVE)");
    let rep = match b.write(&cmd, &before) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("refused: {e}");
            return ExitCode::from(1);
        }
    };
    for l in &rep.log {
        println!("  {l}");
    }
    if let Some(after) = &rep.snapshot {
        let rd = after.rate_dpi;
        println!(
            "AFTER : profile={:?} stage_count={:?} active_stage={:?} (from read-back)",
            after.profile,
            rd.map(|r| r.stage_count),
            rd.map(|r| r.active_stage)
        );
    }
    println!("RESULT: {:?}", rep.outcome);
    match rep.outcome {
        WriteOutcome::Verified | WriteOutcome::NoOp => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    }
}

/// "373B:1085 / 3554:F58F"
fn target_ids() -> String {
    discover::TARGETS.iter().map(|(v, p, _)| format!("{v:04X}:{p:04X}")).collect::<Vec<_>>().join(" / ")
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(64);
        }
    };

    if let Some(cmd) = args.write.clone() {
        return run_write_test(cmd, args.device);
    }

    let nodes = match discover::enumerate() {
        Ok(n) => n,
        Err(e) => {
            eprintln!("WARNING: cannot read /sys/class/hidraw: {e}");
            return ExitCode::from(2);
        }
    };

    println!("== hidraw nodes for {} ==", target_ids());
    let targets: Vec<_> = nodes.iter().filter(|n| n.is_target_device()).collect();
    if targets.is_empty() {
        println!("  (none)");
    }
    for n in &targets {
        discover::print_node(n);
    }

    if args.list {
        println!("\n== all other hidraw nodes ==");
        for n in nodes.iter().filter(|n| !n.is_target_device()) {
            discover::print_node(n);
        }
        return ExitCode::SUCCESS;
    }

    // Pick the node.
    let node = if let Some(dev) = &args.device {
        match nodes.iter().find(|n| &n.dev_path == dev) {
            Some(n) => {
                if !n.is_target_device() || !n.has_match_collection() {
                    eprintln!(
                        "WARNING: {} is not a {} node with a 0x{:04X}/0x{:02X} collection; continuing because --device was given.",
                        dev.display(),
                        target_ids(),
                        discover::MATCH_USAGE_PAGE,
                        discover::MATCH_USAGE
                    );
                }
                n
            }
            None => {
                eprintln!("WARNING: {} not found under /sys/class/hidraw", dev.display());
                return ExitCode::from(2);
            }
        }
    } else {
        let mut matches: Vec<_> = targets.iter().filter(|n| n.has_match_collection()).collect();
        // same preference as discover::select_node: cable first
        matches.sort_by_key(|n| n.connection() != Some(discover::ConnectionKind::Wired));
        match matches.len() {
            0 => {
                eprintln!(
                    "\nWARNING: no hidraw interface found for {} with usage page 0x{:04X} / usage 0x{:02X}.",
                    target_ids(),
                    discover::MATCH_USAGE_PAGE,
                    discover::MATCH_USAGE
                );
                eprintln!("  - Is the 1K dongle or the USB cable plugged in?  Check `lsusb | grep -iE '373b|3554'`.");
                eprintln!("  - Run `atk-hub-probe --list` to see every hidraw node and its collections.");
                eprintln!("  - Use --device /dev/hidrawN to force a node.");
                return ExitCode::from(2);
            }
            1 => matches[0],
            _ => {
                eprintln!("WARNING: {} matching interfaces; using the first ({})", matches.len(), matches[0].dev_path.display());
                matches[0]
            }
        }
    };

    println!("\n== using {} ({:?}) ==", node.dev_path.display(), node.connection());
    match discover::report_lens(node, proto::REPORT_ID) {
        Some(l) => {
            let (i, o) = (descriptor::bytes(l.input_bits), descriptor::bytes(l.output_bits));
            println!("descriptor: report ID 0x08 input={i}B output={o}B (hidraw frames = 1 + len)");
            if o as usize != proto::PAYLOAD_LEN {
                eprintln!("WARNING: descriptor output report 0x08 is {o}B, expected 16B; sending 16B anyway.");
            }
        }
        None => eprintln!("WARNING: descriptor declares no report ID 0x08 on this node; sending per PROTOCOL.md anyway."),
    }

    let mut dev = match transport::Hidraw::open(&node.dev_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("WARNING: cannot open {} read/write: {e}", node.dev_path.display());
            eprintln!("  Check permissions: `ls -l {}` (see README.md for a udev rule).", node.dev_path.display());
            return ExitCode::from(3);
        }
    };

    let full = [
        Query::WirelessOnline,
        Query::CidMid,
        Query::Battery,
        Query::CurrentProfile,
        Query::MouseVersion,
        Query::DongleVersion,
        Query::Eeprom(EepromBlock::RateDpi),
        Query::Eeprom(EepromBlock::DpiSlots(0)),
        Query::Eeprom(EepromBlock::Lod),
        Query::Eeprom(EepromBlock::FunctionBlock),
        Query::Eeprom(EepromBlock::SensorPerf),
    ];
    // --read-dpi-light: two queries only (online flag, then the 8 bytes at 0x004C)
    let light_only = [Query::WirelessOnline, Query::Eeprom(EepromBlock::DpiLight)];
    let queries: &[Query] = if args.dpi_light_only { &light_only } else { &full };

    let mut sensor = Sensor::Unknown;
    let mut answered = 0;
    let mut mouse_online: Option<bool> = None;
    for &q in queries {
        println!("\n-- {} (opcode 0x{:02X}) --", q.label(), q.opcode());
        let ex = match dev.exchange(q, args.timeout) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("  ! I/O error: {e}");
                continue;
            }
        };
        for s in &ex.stale {
            println!("  stale RX len={:<3} {}", s.bytes.len(), hex(&s.bytes));
        }
        println!("  TX       len={:<3} {}", ex.tx.len(), hex(&ex.tx));
        if ex.rx.is_empty() {
            println!("  RX       (nothing within {} ms)", args.timeout.as_millis());
        }
        for (i, r) in ex.rx.iter().enumerate() {
            let tag = match ex.matched {
                Some((m, _)) if m == i => "RX*",
                _ => "RX ",
            };
            println!(
                "  {tag} +{:>4}ms len={:<3} first-byte(report ID?)=0x{:02X}  {}",
                r.at_ms,
                r.bytes.len(),
                r.bytes.first().copied().unwrap_or(0),
                hex(&r.bytes)
            );
        }
        match ex.matched {
            Some((idx, off)) => {
                answered += 1;
                let b = &ex.rx[idx].bytes;
                println!(
                    "  matched reply: payload offset guess = {off} ({})",
                    if off == 1 { "report ID byte present" } else { "no report ID byte" }
                );
                let mut p = [0u8; proto::PAYLOAD_LEN];
                let avail = b.len().saturating_sub(off).min(proto::PAYLOAD_LEN);
                p[..avail].copy_from_slice(&b[off..off + avail]);
                if avail < proto::PAYLOAD_LEN {
                    println!("  ! reply shorter than 16 payload bytes ({avail}); missing bytes shown as 0");
                }
                if q == Query::CidMid {
                    sensor = decode::sensor_for(p[5], p[6]).0;
                }
                if q == Query::WirelessOnline && p[1] == 0 {
                    mouse_online = Some(p[5] == 1);
                    if p[5] != 1 {
                        eprintln!("  WARNING: dongle reports the mouse OFFLINE (mouseStatus={}). Mouse-side requests will likely time out; switch the mouse on / wake it and re-run.", p[5]);
                    }
                }
                decode::print_parsed(q, &p, sensor);
            }
            None => println!("  no frame matched opcode 0x{:02X}", q.opcode()),
        }
    }

    println!("\n== done: {answered}/{} requests got a matching reply from {} ({:?}) ==", queries.len(), node.dev_path.display(), node.connection());
    if answered == 0 {
        eprintln!("WARNING: no replies. Is the mouse switched on and paired to this dongle?");
    } else if mouse_online == Some(false) {
        eprintln!("WARNING: only the dongle answered; the mouse was offline. Switch it on (move/click to wake it) and re-run.");
    }
    ExitCode::SUCCESS
}
