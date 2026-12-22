use crate::buttons::{self, ButtonAction, DpiButton, MouseButton};
use crate::backend::{plan_write, DemoBackend, DeviceBackend, Snapshot, Stage, WriteCommand, WriteOutcome, MAX_STAGES};
use crate::link::FakeDevice;
use crate::proto::WriteFrame;
use std::sync::{Arc, Mutex};
use crate::decode;
use crate::descriptor;
use crate::dpi::Sensor;
use crate::proto::{EepromBlock, Query};
use crate::transport::guess_payload_offset;

/// 16-byte payload from a 17-byte hidraw frame captured in probe/probe.log
fn payload(frame_hex: &str) -> [u8; 16] {
    let b: Vec<u8> = frame_hex.split_whitespace().map(|h| u8::from_str_radix(h, 16).unwrap()).collect();
    assert_eq!(b.len(), 17);
    let mut p = [0u8; 16];
    p.copy_from_slice(&b[1..]);
    p
}

fn all_queries() -> Vec<Query> {
    let mut v = vec![
        Query::WirelessOnline,
        Query::Battery,
        Query::CurrentProfile,
        Query::CidMid,
        Query::MouseVersion,
        Query::DongleVersion,
        Query::Eeprom(EepromBlock::RateDpi),
        Query::Eeprom(EepromBlock::Lod),
        Query::Eeprom(EepromBlock::FunctionBlock),
        Query::Eeprom(EepromBlock::SensorPerf),
    ];
    for n in 0..4 {
        v.push(Query::Eeprom(EepromBlock::DpiSlots(n)));
        v.push(Query::Eeprom(EepromBlock::DpiColors(n)));
    }
    v
}

#[test]
fn battery_frame_matches_protocol_md_example() {
    let f = Query::Battery.frame();
    assert_eq!(f[..2], [0x08, 0x04]);
    assert!(f[2..16].iter().all(|&b| b == 0));
    assert_eq!(f[16], 0x49);
}

#[test]
fn every_query_is_read_only_and_checksummed() {
    for q in all_queries() {
        let f = q.frame();
        let s: u32 = f.iter().map(|&b| b as u32).sum();
        assert_eq!(s & 0xFF, 0x55, "{q:?}");
        assert!(matches!(f[1], 0x03 | 0x04 | 0x08 | 0x0E | 0x10 | 0x12 | 0x1D), "{q:?}");
    }
}

#[test]
fn eeprom_addresses() {
    assert_eq!(&Query::Eeprom(EepromBlock::FunctionBlock).frame()[1..6], &[0x08, 0x00, 0x00, 0xA9, 0x0A]);
    assert_eq!(EepromBlock::DpiSlots(3).addr_len(), (0x0024, 8));
    assert_eq!(EepromBlock::DpiColors(0).addr_len(), (0x002C, 8));
}

#[test]
fn decodes_live_capture() {
    let c = decode::cid_mid(&payload("08 10 00 00 00 03 02 1F 34 00 00 00 00 00 00 00 E5"));
    assert_eq!((c.cid, c.mid), (2, 31));
    let b = decode::battery(&payload("08 04 00 00 00 02 41 00 0F 70 00 00 00 00 00 00 87"));
    assert_eq!((b.level, b.millivolts), (65, 3952));
    assert_eq!(decode::version(&payload("08 12 00 00 00 02 03 15 00 00 00 00 00 00 00 00 21")).text(), "3.15");
    let r = decode::rate_dpi(&payload("08 08 00 00 00 0A 01 54 04 51 01 54 00 55 00 55 92"));
    assert_eq!((r.report_rate_hz(), r.stage_count, r.active_stage, r.checks_ok), (Some(1000), 4, 1, true));
    let f = decode::function_block(&payload("08 08 00 00 A9 0A 08 4D 01 54 06 4F 00 55 00 55 E9"));
    assert_eq!((f.debounce_ms, f.motion_sync, f.sleep_raw, f.linear_correction, f.ripple_control), (8, 1, 6, 0, 0));
    assert!(f.checks_ok);
    let l = decode::lod(&payload("08 08 00 00 0A 02 01 54 00 00 00 00 00 00 00 00 E4"));
    assert_eq!(l.label(), "1 mm");
    let s = decode::dpi_slots(&payload("08 08 00 00 0C 08 10 12 00 33 20 20 00 15 00 00 87"));
    assert!(s[0].crc_ok && s[1].crc_ok);
    assert!(decode::online(&payload("08 03 00 00 00 01 01 8B E3 41 00 00 00 00 00 00 99")).online);
    assert!(!decode::online(&payload("08 03 00 00 00 01 00 8B E3 41 00 00 00 00 00 00 9A")).online);
}

#[test]
fn encoders_roundtrip_live_blocks() {
    let r = decode::rate_dpi(&payload("08 08 00 00 00 0A 01 54 04 51 01 54 00 55 00 55 92"));
    assert_eq!(r.to_bytes(), [0x01, 0x54, 0x04, 0x51, 0x01, 0x54, 0x00, 0x55, 0x00, 0x55]);
    let f = decode::function_block(&payload("08 08 00 00 A9 0A 08 4D 01 54 06 4F 00 55 00 55 E9"));
    assert_eq!(f.to_bytes(), [0x08, 0x4D, 0x01, 0x54, 0x06, 0x4F, 0x00, 0x55, 0x00, 0x55]);
}

fn live_snapshot() -> Snapshot {
    let mut s = Snapshot {
        sensor: Some(Sensor::Paw3395Se),
        rate_dpi: Some(decode::rate_dpi(&payload("08 08 00 00 00 0A 01 54 04 51 01 54 00 55 00 55 92"))),
        function: Some(decode::function_block(&payload("08 08 00 00 A9 0A 08 4D 01 54 06 4F 00 55 00 55 E9"))),
        sensor_perf: Some(decode::sensor_perf(&payload("08 08 00 00 B5 06 00 55 06 4F 00 55 00 00 00 00 8B"))),
        ..Default::default()
    };
    let slots = decode::dpi_slots(&payload("08 08 00 00 0C 08 10 12 00 33 20 20 00 15 00 00 87"));
    s.stages = vec![Stage { raw: Default::default(), x_dpi: None, y_dpi: None, color: None }; MAX_STAGES];
    s.stages[0].raw = slots[0];
    s.stages[1].raw = slots[1];
    s
}

#[test]
fn planned_writes_are_well_formed() {
    let s = live_snapshot();
    let p = plan_write(&WriteCommand::SetReportRate(500), &s).unwrap();
    assert_eq!(&p[0].frame.bytes()[..8], &[0x08, 0x07, 0x00, 0x00, 0x00, 0x0A, 0x02, 0x53]);
    let p = plan_write(&WriteCommand::SetMotionSync(false), &s).unwrap();
    assert_eq!(&p[0].frame.bytes()[1..10], &[0x07, 0x00, 0x00, 0xA9, 0x0A, 0x08, 0x4D, 0x00, 0x55]);
    // changing stage 2 keeps stage 1's raw bytes
    let p = plan_write(&WriteCommand::SetStageDpi { index: 1, x: 1600, y: 1600 }, &s).unwrap();
    assert_eq!(&p[0].frame.bytes()[1..10], &[0x07, 0x00, 0x00, 0x0C, 0x08, 0x10, 0x12, 0x00, 0x33]);
    assert_eq!(plan_write(&WriteCommand::SetSleep(120), &s).unwrap().len(), 2);
    let p = plan_write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(&p[0].frame.bytes()[..7], &[0x08, 0x0F, 0, 0, 0, 1, 1]);
    for f in plan_write(&WriteCommand::SetLod(2), &s).unwrap() {
        let sum: u32 = f.frame.bytes().iter().map(|&b| b as u32).sum();
        assert_eq!(sum & 0xFF, 0x55);
    }
    assert!(plan_write(&WriteCommand::SetActiveStage(4), &s).is_err());
    assert!(plan_write(&WriteCommand::SetReportRate(5), &s).is_err());
}

#[test]
fn sensor_model_write_changes_only_byte_9() {
    use crate::decode::SensorPerf;
    let mut s = live_snapshot();
    let perf = SensorPerf { sleep_enabled: 0, sleep_raw: 6, sensor_model: 0, checks_ok: true };
    s.sensor_perf = Some(perf);
    let p = plan_write(&WriteCommand::SetSensorModel(1), &s).unwrap();
    assert_eq!(p.len(), 1);
    // 08 07 00 00 B5 06 | 00 55 06 4F 01 54 | ... cks
    assert_eq!(&p[0].frame.bytes()[1..13], &[0x07, 0x00, 0x00, 0xB5, 0x06, 0x00, 0x55, 0x06, 0x4F, 0x01, 0x54, 0x00][..12].to_vec()[..]);
    assert!(plan_write(&WriteCommand::SetSensorModel(2), &s).is_err(), "AthleticsMax is not offered for 2,31");
    s.sensor_perf = None;
    assert!(plan_write(&WriteCommand::SetSensorModel(1), &s).is_err());
}

#[test]
fn write_frame_validator_rejects_bad_values() {
    use crate::proto::pair_crc;
    let pairs = |v: &[u8]| v.iter().flat_map(|&x| [x, pair_crc(x)]).collect::<Vec<u8>>();
    assert!(WriteFrame::set_eeprom(EepromBlock::RateDpi, &pairs(&[0x01, 4, 1, 0, 0])).is_ok());
    assert!(WriteFrame::set_eeprom(EepromBlock::RateDpi, &pairs(&[0x40, 4, 1, 0, 0])).is_err(), "8 kHz on 1K dongle");
    assert!(WriteFrame::set_eeprom(EepromBlock::RateDpi, &pairs(&[0x01, 4, 4, 0, 0])).is_err(), "active >= count");
    assert!(WriteFrame::set_eeprom(EepromBlock::RateDpi, &pairs(&[0x01, 9, 1, 0, 0])).is_err(), "9 stages");
    let mut bad = pairs(&[0x01, 4, 1, 0, 0]);
    bad[1] ^= 1;
    assert!(WriteFrame::set_eeprom(EepromBlock::RateDpi, &bad).is_err(), "bad check byte");
    assert!(WriteFrame::set_eeprom(EepromBlock::Lod, &pairs(&[4])).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::FunctionBlock, &pairs(&[8, 2, 6, 0, 0])).is_err(), "motion sync 2");
    assert!(WriteFrame::set_eeprom(EepromBlock::FunctionBlock, &pairs(&[8, 1, 0, 0, 0])).is_err(), "sleep 0");
    assert!(WriteFrame::set_eeprom(EepromBlock::Lod, &pairs(&[1, 1])).is_err(), "wrong length");
    assert!(WriteFrame::set_current_config(3).is_ok());
    assert!(WriteFrame::set_current_config(4).is_err());
}

#[test]
fn noop_guard() {
    let s = live_snapshot();
    assert!(WriteCommand::SetReportRate(1000).is_noop(&s));
    assert!(WriteCommand::SetActiveStage(1).is_noop(&s));
    assert!(!WriteCommand::SetActiveStage(0).is_noop(&s));
    assert!(WriteCommand::SetStageDpi { index: 1, x: 1400, y: 1400 }.is_noop(&s));
    assert!(WriteCommand::SetStageDpi { index: 1, x: 1410, y: 1390 }.is_noop(&s), "snaps to 1400");
    assert!(!WriteCommand::SetStageDpi { index: 1, x: 1600, y: 1600 }.is_noop(&s));
    assert!(WriteCommand::SetMotionSync(true).is_noop(&s));
    assert!(WriteCommand::SetDebounce(8).is_noop(&s));
    assert!(!WriteCommand::SetSleep(60).is_noop(&s), "sensor sleep disabled on device -> not a no-op");
    assert!(!WriteCommand::SetProfile(0).is_noop(&s), "profile unknown in this snapshot");
}

fn demo(live: bool) -> (DemoBackend, Arc<Mutex<FakeDevice>>) {
    let dev = Arc::new(Mutex::new(FakeDevice::demo()));
    (DemoBackend::with_device(live, dev.clone()), dev)
}

#[test]
fn dry_run_sends_nothing() {
    let (mut b, dev) = demo(false);
    let s = b.read_snapshot().unwrap();
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert!(dev.lock().unwrap().writes.is_empty());
    let r = b.write(&WriteCommand::SetProfile(0), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
}

#[test]
fn live_set_profile_and_active_stage_verified() {
    let (mut b, dev) = demo(true);
    let s = b.read_snapshot().unwrap();
    assert_eq!(s.profile, Some(0));
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    let s = r.snapshot.unwrap();
    assert_eq!(s.profile, Some(1));
    assert_eq!(dev.lock().unwrap().profile, 1);
    assert!(r.log.iter().any(|l| l.contains("VERIFIED")));

    let r = b.write(&WriteCommand::SetActiveStage(0), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(r.snapshot.as_ref().unwrap().rate_dpi.unwrap().active_stage, 0);
    assert_eq!(dev.lock().unwrap().eeprom[4], 0);
    assert_eq!(dev.lock().unwrap().writes.len(), 2);

    // repeating the same command is a no-op: nothing new is written
    let s = r.snapshot.unwrap();
    let r = b.write(&WriteCommand::SetActiveStage(0), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(dev.lock().unwrap().writes.len(), 2);
}

#[test]
fn live_write_uses_fresh_device_state() {
    let (mut b, dev) = demo(true);
    let stale = b.read_snapshot().unwrap();
    // user presses the DPI button on the mouse: active stage 1 -> 3
    {
        let mut d = dev.lock().unwrap();
        d.eeprom[4] = 3;
        d.eeprom[5] = crate::proto::pair_crc(3);
    }
    let r = b.write(&WriteCommand::SetReportRate(500), &stale).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified);
    let rd = r.snapshot.unwrap().rate_dpi.unwrap();
    assert_eq!((rd.report_rate_hz(), rd.active_stage), (Some(500), 3), "must not revert the button press");
    // and SetActiveStage(3) from the stale view is now a no-op
    let r = b.write(&WriteCommand::SetActiveStage(3), &stale).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
}

#[test]
fn live_write_detects_readback_mismatch() {
    let (mut b, dev) = demo(true);
    let s = b.read_snapshot().unwrap();
    dev.lock().unwrap().ignore_writes = true;
    let r = b.write(&WriteCommand::SetActiveStage(2), &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    // UI state comes from the read-back: still the old value
    assert_eq!(r.snapshot.unwrap().rate_dpi.unwrap().active_stage, 1);
}

#[test]
fn live_write_aborts_when_mouse_offline() {
    let (mut b, dev) = demo(true);
    let s = b.read_snapshot().unwrap();
    dev.lock().unwrap().online = false;
    let r = b.write(&WriteCommand::SetProfile(2), &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(dev.lock().unwrap().writes.is_empty());
}

#[test]
fn demo_snapshot_matches_capture() {
    let (mut b, _) = demo(false);
    let s = b.read_snapshot().unwrap();
    assert_eq!(s.cid_mid.map(|c| (c.cid, c.mid)), Some((2, 31)));
    assert_eq!(s.battery.map(|b| b.millivolts), Some(3952));
    assert_eq!((s.stages[0].x_dpi, s.stages[0].y_dpi), (Some(700), Some(800)));
    assert_eq!(s.stages[3].x_dpi, Some(6400));
    assert_eq!(s.mouse_fw.as_deref(), Some("3.15"));
    assert!(s.rate_dpi.unwrap().checks_ok && s.function.unwrap().checks_ok);
}

#[test]
fn parses_real_dongle_interface1_descriptor() {
    let d: Vec<u8> = "05 01 09 02 a1 01 85 01 09 01 a1 00 05 09 19 01 29 05 15 00 25 01 95 05 75 01 81 02 95 01 75 03 \
81 01 05 01 09 30 09 31 16 01 80 26 ff 7f 75 10 95 02 81 06 09 38 15 81 25 7f 75 08 95 01 81 06 \
05 0c 0a 38 02 95 01 81 06 c0 c0 06 03 ff 09 00 a1 01 85 02 09 00 15 00 26 ff 00 75 08 95 07 81 \
02 c0 05 0c 09 01 a1 01 85 05 26 14 05 19 00 2a 14 05 75 10 95 01 81 00 c0 05 01 09 80 a1 01 85 \
03 19 81 29 83 25 01 95 03 75 01 81 02 95 01 75 05 81 01 c0 06 02 ff 09 02 a1 01 85 08 26 ff 00 \
75 08 95 10 09 02 81 00 09 02 91 00 c0 06 04 ff 09 02 a1 01 85 06 09 02 95 07 b1 02 c0"
        .split_whitespace()
        .map(|h| u8::from_str_radix(h, 16).unwrap())
        .collect();
    let cols = descriptor::parse(&d);
    let ff02 = cols.iter().find(|c| c.usage_page == 0xFF02 && c.usage == 2).unwrap();
    assert_eq!(descriptor::bytes(ff02.reports[&8].input_bits), 16);
    assert_eq!(descriptor::bytes(ff02.reports[&8].output_bits), 16);
    let ff04 = cols.iter().find(|c| c.usage_page == 0xFF04 && c.usage == 2).unwrap();
    assert_eq!(descriptor::bytes(ff04.reports[&6].feature_bits), 7);
}

#[test]
fn reply_offset_heuristic() {
    let mut with_id = vec![0x08, 0x04];
    with_id.resize(17, 0);
    assert_eq!(guess_payload_offset(&with_id, 0x04), Some(1));
    let mut status = vec![0x08, 0x0A];
    status.resize(17, 0);
    assert_eq!(guess_payload_offset(&status, 0x04), None);
    assert_eq!(guess_payload_offset(&[0x01, 0x04, 0, 0, 0, 0, 0, 0], 0x04), None);
}

/// Frames for the first hardware write tests (WRITE_TEST_PLAN.md), computed
/// independently; the live test must send exactly these bytes.
#[test]
fn first_hardware_write_frames_are_pinned() {
    let h = |b: &[u8]| crate::proto::hex(b);
    let s = live_snapshot();
    let f = |c: WriteCommand| h(plan_write(&c, &s).unwrap()[0].frame.bytes());
    assert_eq!(f(WriteCommand::SetProfile(1)), "08 0F 00 00 00 01 01 00 00 00 00 00 00 00 00 00 3C");
    assert_eq!(f(WriteCommand::SetProfile(0)), "08 0F 00 00 00 01 00 00 00 00 00 00 00 00 00 00 3D");
    assert_eq!(f(WriteCommand::SetActiveStage(0)), "08 07 00 00 00 0A 01 54 04 51 00 55 00 55 00 55 93");
}

// ---------------------------------------------------------------- HID traffic / handle lifetime

/// Commands in one full read: 2 dongle-side + 20 mouse-side (17 + 3 button reads).
const FULL_READ_COMMANDS: u64 = 22;

#[test]
fn full_read_command_count_is_pinned() {
    let (mut b, dev) = demo(false);
    b.read_snapshot().unwrap();
    assert_eq!(dev.lock().unwrap().requests, FULL_READ_COMMANDS);
}

#[test]
fn handle_is_released_after_every_operation() {
    let (mut b, dev) = demo(true);
    let open = || dev.lock().unwrap().open_links;
    let s = b.read_snapshot().unwrap();
    assert_eq!(open(), 0, "after read_snapshot");
    b.status().unwrap();
    assert_eq!(open(), 0, "after status");
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified);
    assert_eq!(open(), 0, "after verified write");
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(open(), 0, "after no-op write");
    dev.lock().unwrap().online = false;
    let r = b.write(&WriteCommand::SetProfile(2), &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert_eq!(open(), 0, "after aborted write");
    // a dry run never opens the device for writing at all, but must not leak either
    let (mut ro, dev2) = demo(false);
    let s2 = ro.read_snapshot().unwrap();
    ro.write(&WriteCommand::SetProfile(1), &s2).unwrap();
    assert_eq!(dev2.lock().unwrap().open_links, 0);
    assert!(dev2.lock().unwrap().connects >= 1);
}

#[test]
fn mouse_going_quiet_mid_read_stops_early() {
    let (mut b, dev) = demo(false);
    dev.lock().unwrap().mute_mouse_after = Some(3);
    let s = b.read_snapshot().unwrap();
    // 2 dongle-side + 3 answered + MAX_SILENT_QUERIES unanswered, then it stops
    let sent = dev.lock().unwrap().requests;
    assert_eq!(sent, 2 + 3 + crate::backend::MAX_SILENT_QUERIES as u64, "sent {sent}, not the full {FULL_READ_COMMANDS}");
    assert_eq!(s.online, Some(false), "reported as asleep, not as a half-read device");
    assert!(s.log.iter().any(|l| l.contains("stopped answering")));
}

#[test]
fn offline_mouse_read_costs_two_commands() {
    let (mut b, dev) = demo(false);
    dev.lock().unwrap().online = false;
    let s = b.read_snapshot().unwrap();
    assert_eq!(s.online, Some(false));
    assert_eq!(dev.lock().unwrap().requests, 2);
}

#[test]
fn lean_profile_switch_skips_full_reread() {
    // normal (panel) mode: switch + verify + full re-read of every setting
    let dev = Arc::new(Mutex::new(FakeDevice::demo()));
    let mut b = DemoBackend::with_device(true, dev.clone());
    let s = b.read_snapshot().unwrap();
    let base = dev.lock().unwrap().requests;
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified);
    assert_eq!(dev.lock().unwrap().requests - base, 4 + FULL_READ_COMMANDS);

    // lean (daemon) mode: online + profile + write + read-back only
    let dev = Arc::new(Mutex::new(FakeDevice::demo()));
    let mut b = DemoBackend::with_device(true, dev.clone()).lean();
    let s = b.read_snapshot().unwrap();
    let base = dev.lock().unwrap().requests;
    let r = b.write(&WriteCommand::SetProfile(1), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified);
    assert_eq!(dev.lock().unwrap().requests - base, 4);
    assert_eq!(dev.lock().unwrap().profile, 1);
}

#[test]
fn status_is_two_commands_online_and_one_offline() {
    let (mut b, dev) = demo(false);
    assert!(b.status().unwrap().online);
    assert_eq!(dev.lock().unwrap().requests, 2);
    dev.lock().unwrap().online = false;
    let before = dev.lock().unwrap().requests;
    assert!(!b.status().unwrap().online);
    assert_eq!(dev.lock().unwrap().requests - before, 1);
}

// ---------------------------------------------------------------- buttons (PROTOCOL.md §6)

const LEFT: ButtonAction = ButtonAction::Mouse(MouseButton::Left);
const RIGHT: ButtonAction = ButtonAction::Mouse(MouseButton::Right);

fn seeded(live: bool) -> (DemoBackend, Arc<Mutex<FakeDevice>>, Snapshot) {
    let (mut b, dev) = demo(live);
    let s = b.read_snapshot().unwrap();
    (b, dev, s)
}

fn slot_bytes(dev: &Arc<Mutex<FakeDevice>>, slot: usize) -> [u8; 4] {
    let d = dev.lock().unwrap();
    d.eeprom[0x60 + 4 * slot..0x60 + 4 * slot + 4].try_into().unwrap()
}

fn button_write_count(dev: &Arc<Mutex<FakeDevice>>) -> usize {
    dev.lock().unwrap().writes.len()
}

#[test]
fn button_block_addresses() {
    assert_eq!(EepromBlock::Buttons(0).addr_len(), (0x60, 8));
    assert_eq!(EepromBlock::Buttons(1).addr_len(), (0x68, 8));
    assert_eq!(EepromBlock::Buttons(2).addr_len(), (0x70, 8));
    for (n, a) in [0x60u16, 0x64, 0x68, 0x6C, 0x70, 0x74].into_iter().enumerate() {
        assert_eq!(EepromBlock::ButtonSlot(n as u8).addr_len(), (a, 4));
    }
    // GetEEPROM frames from PROTOCOL.md §8
    assert_eq!(&Query::Eeprom(EepromBlock::Buttons(0)).frame()[1..6], &[0x08, 0x00, 0x00, 0x60, 0x08]);
    assert_eq!(&Query::Eeprom(EepromBlock::Buttons(2)).frame()[1..6], &[0x08, 0x00, 0x00, 0x70, 0x08]);
    assert_eq!(crate::link::block_of(0x68), Some(EepromBlock::Buttons(1)));
}

#[test]
#[should_panic(expected = "write-only")]
fn button_slot_can_never_be_queried() {
    let _ = Query::Eeprom(EepromBlock::ButtonSlot(0)).frame();
}

#[test]
fn decodes_button_pairs_with_check_bytes() {
    // defaults from §6.1: left [1,1,0] + right [1,2,0]; crc = 0x55 - sum
    let p = payload("08 08 00 00 60 08 01 01 00 53 01 02 00 52 00 00 6B");
    let k = decode::key_slots(&p);
    assert_eq!((k[0].class, k[0].v1, k[0].v2, k[0].crc_ok), (1, 1, 0, true));
    assert_eq!((k[1].class, k[1].v1, k[1].v2, k[1].crc_ok), (1, 2, 0, true));
    assert_eq!(k[0].to_bytes(), [1, 1, 0, 0x53]);
    // flip one check byte: only that slot is flagged
    let mut bad = p;
    bad[5 + 7] ^= 0x01;
    let k = decode::key_slots(&bad);
    assert!(k[0].crc_ok && !k[1].crc_ok);
}

#[test]
fn button_action_encoding_matches_protocol() {
    assert_eq!(LEFT.to_bytes(), [1, 1, 0, 0x53]);
    assert_eq!(ButtonAction::Mouse(MouseButton::Back).to_raw(), [1, 8, 0]);
    assert_eq!(ButtonAction::Mouse(MouseButton::Forward).to_raw(), [1, 16, 0]);
    assert_eq!(ButtonAction::Dpi(DpiButton::Cycle).to_raw(), [2, 1, 0]);
    assert_eq!(ButtonAction::Dpi(DpiButton::Plus).to_raw(), [2, 2, 0]);
    assert_eq!(ButtonAction::Dpi(DpiButton::Minus).to_raw(), [2, 3, 0]);
    assert_eq!(ButtonAction::Disabled.to_raw(), [0, 0, 0]);
    for a in ButtonAction::ASSIGNABLE {
        let [c, v1, v2] = a.to_raw();
        assert_eq!(ButtonAction::from_raw(c, v1, v2), Some(a), "{a:?}");
        assert_eq!(ButtonAction::ASSIGNABLE[a.assignable_index()], a);
    }
    // "Mouse v1 = 0" is also documented as disable
    assert_eq!(ButtonAction::from_raw(1, 0, 0), Some(ButtonAction::Disabled));
    // not confirmed -> not writable
    assert_eq!(ButtonAction::from_raw(5, 0, 0), None, "keyboard shortcut is UNCONFIRMED");
    assert_eq!(ButtonAction::from_raw(6, 1, 0xFE), None, "macro");
    assert_eq!(ButtonAction::from_raw(1, 3, 0), None, "no such mouse button code");
    assert_eq!(ButtonAction::from_raw(2, 4, 0), None);
}

#[test]
fn button_write_validator() {
    let slot = |n: u8, raw: [u8; 3]| {
        let c = crate::proto::triple_crc(raw[0], raw[1], raw[2]);
        WriteFrame::set_eeprom(EepromBlock::ButtonSlot(n), &[raw[0], raw[1], raw[2], c])
    };
    let f = slot(5, [2, 3, 0]).unwrap();
    // [report 08][07][00][addr 0x74][len 4][2 3 0 crc][..]
    assert_eq!(&f.bytes()[..11], &[0x08, 0x07, 0x00, 0x00, 0x74, 0x04, 0x02, 0x03, 0x00, 0x50, 0x00]);
    let sum: u32 = f.bytes().iter().map(|&b| b as u32).sum();
    assert_eq!(sum & 0xFF, 0x55);
    assert!(slot(0, [1, 1, 0]).is_ok());
    assert!(slot(0, [0, 0, 0]).is_ok());
    assert!(slot(6, [1, 1, 0]).is_err(), "slot out of range");
    assert!(slot(0, [5, 0, 0]).is_err(), "keyboard shortcut not confirmed");
    assert!(slot(0, [6, 1, 0xFE]).is_err(), "macro not supported");
    assert!(slot(0, [1, 3, 0]).is_err());
    assert!(slot(0, [2, 9, 0]).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::ButtonSlot(0), &[1, 1, 0, 0x00]).is_err(), "bad check byte");
    assert!(WriteFrame::set_eeprom(EepromBlock::ButtonSlot(0), &[1, 1, 0]).is_err(), "wrong length");
    assert!(WriteFrame::set_eeprom(EepromBlock::Buttons(0), &[0; 8]).is_err(), "8-byte read block is not writable");
}

#[test]
fn full_read_decodes_all_six_slots() {
    let (_, _, s) = seeded(false);
    assert!(s.buttons.iter().all(|b| b.is_some_and(|k| k.crc_ok)));
    let acts: Vec<_> = s.buttons.iter().map(|b| b.unwrap()).map(|k| ButtonAction::from_raw(k.class, k.v1, k.v2)).collect();
    assert_eq!(
        acts,
        [
            Some(LEFT),
            Some(RIGHT),
            Some(ButtonAction::Mouse(MouseButton::Middle)),
            Some(ButtonAction::Mouse(MouseButton::Back)),
            Some(ButtonAction::Mouse(MouseButton::Forward)),
            Some(ButtonAction::Dpi(DpiButton::Cycle)),
        ]
    );
}

#[test]
fn left_click_guard_rules() {
    let (_, _, s) = seeded(false);
    // the only Left slot cannot be remapped away...
    let e = buttons::left_click_guard(&s.buttons, 0, RIGHT).unwrap_err();
    assert!(e.contains("Sol Tık"), "{e}");
    assert!(buttons::left_click_guard(&s.buttons, 0, ButtonAction::Disabled).is_err());
    assert!(buttons::left_click_guard(&s.buttons, 0, ButtonAction::Dpi(DpiButton::Cycle)).is_err());
    // ...but keeping it Left is fine, and other slots are free
    assert!(buttons::left_click_guard(&s.buttons, 0, LEFT).is_ok());
    assert!(buttons::left_click_guard(&s.buttons, 5, ButtonAction::Disabled).is_ok());
    // once another slot is Left, slot 0 may be remapped
    let mut two = s.buttons;
    two[3] = Some(decode::KeySlot { class: 1, v1: 1, v2: 0, crc_ok: true });
    assert!(buttons::left_click_guard(&two, 0, RIGHT).is_ok());
    // an unreadable (bad check byte) Left slot does not count as a second Left
    let mut bad = s.buttons;
    bad[3] = Some(decode::KeySlot { class: 1, v1: 1, v2: 0, crc_ok: false });
    assert!(buttons::left_click_guard(&bad, 0, RIGHT).is_err());
}

#[test]
fn button_plan_frames_and_guards() {
    let (_, _, s) = seeded(false);
    // remap DPI button (slot 5, in pair 2 next to Side 2) to Middle click
    let p = plan_write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Mouse(MouseButton::Middle) }, &s).unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(&p[0].frame.bytes()[1..10], &[0x07, 0x00, 0x00, 0x74, 0x04, 0x01, 0x04, 0x00, 0x50]);
    assert_eq!(p[0].verify, Query::Eeprom(EepromBlock::Buttons(2)));
    // read-back expectation = whole pair: Side 2 untouched + the new slot
    assert_eq!(p[0].expected, vec![1, 16, 0, crate::proto::triple_crc(1, 16, 0), 1, 4, 0, crate::proto::triple_crc(1, 4, 0)]);
    // refusals
    let left_away = plan_write(&WriteCommand::SetButton { slot: 0, action: RIGHT }, &s);
    assert!(left_away.unwrap_err().to_string().contains("Sol Tık"));
    assert!(plan_write(&WriteCommand::SetButton { slot: 6, action: LEFT }, &s).is_err());
    // unknown state
    let mut unread = s.clone();
    unread.buttons[2] = None;
    assert!(matches!(
        plan_write(&WriteCommand::SetButton { slot: 5, action: LEFT }, &unread),
        Err(crate::BackendError::NeedsSnapshot(_))
    ));
    // corrupt neighbour in the same pair: refuse
    let mut corrupt = s.clone();
    corrupt.buttons[4].as_mut().unwrap().crc_ok = false;
    assert!(plan_write(&WriteCommand::SetButton { slot: 5, action: LEFT }, &corrupt).is_err());
    // static guard (UI thread) agrees
    assert!(WriteCommand::SetButton { slot: 0, action: RIGHT }.static_guard(&s).is_err());
    assert!(WriteCommand::SetButton { slot: 1, action: LEFT }.static_guard(&s).is_ok());
    assert!(WriteCommand::SetReportRate(500).static_guard(&s).is_ok());
}

#[test]
fn button_noop_guard() {
    let (_, _, s) = seeded(false);
    assert!(WriteCommand::SetButton { slot: 0, action: LEFT }.is_noop(&s));
    assert!(WriteCommand::SetButton { slot: 5, action: ButtonAction::Dpi(DpiButton::Cycle) }.is_noop(&s));
    assert!(!WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }.is_noop(&s));
    assert!(!WriteCommand::SetButton { slot: 0, action: LEFT }.is_noop(&Snapshot::default()), "unknown state is never a no-op");
    // distinct slots debounce independently
    assert_ne!(WriteCommand::SetButton { slot: 1, action: LEFT }.key(), WriteCommand::SetButton { slot: 2, action: LEFT }.key());
}

#[test]
fn live_button_remap_is_verified_and_touches_one_slot() {
    let (mut b, dev, s) = seeded(true);
    let before: Vec<_> = (0..6).map(|i| slot_bytes(&dev, i)).collect();
    let r = b.write(&WriteCommand::SetButton { slot: 3, action: ButtonAction::Dpi(DpiButton::Plus) }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert!(r.log.iter().any(|l| l.contains("VERIFIED")));
    for (i, orig) in before.iter().enumerate() {
        let want = if i == 3 { ButtonAction::Dpi(DpiButton::Plus).to_bytes() } else { *orig };
        assert_eq!(slot_bytes(&dev, i), want, "slot {i}");
    }
    // exactly one SetEEPROM, len 4, at 0x6C
    let d = dev.lock().unwrap();
    assert_eq!(d.writes.len(), 1);
    assert_eq!(&d.writes[0][1..6], &[0x07, 0x00, 0x00, 0x6C, 0x04]);
    drop(d);
    // state comes from the read-back
    let ns = r.snapshot.unwrap();
    assert_eq!(ns.buttons[3].unwrap().to_bytes(), ButtonAction::Dpi(DpiButton::Plus).to_bytes());
    // repeating is a no-op, nothing more is written
    let r = b.write(&WriteCommand::SetButton { slot: 3, action: ButtonAction::Dpi(DpiButton::Plus) }, &ns).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(button_write_count(&dev), 1);
    assert_eq!(dev.lock().unwrap().open_links, 0, "handle closed after each transaction");
}

#[test]
fn live_button_swap_left_then_remap_is_allowed() {
    let (mut b, dev, s) = seeded(true);
    // 1. Left on Side 1 too
    let r = b.write(&WriteCommand::SetButton { slot: 3, action: LEFT }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    // 2. now the original Left may be remapped
    let s = r.snapshot.unwrap();
    let r = b.write(&WriteCommand::SetButton { slot: 0, action: RIGHT }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(slot_bytes(&dev, 0), RIGHT.to_bytes());
    assert_eq!(slot_bytes(&dev, 3), LEFT.to_bytes());
}

#[test]
fn live_left_click_unbind_is_refused_on_fresh_data_without_writing() {
    let (mut b, dev, s) = seeded(true);
    let r = b.write(&WriteCommand::SetButton { slot: 0, action: ButtonAction::Disabled }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(ref w) if w.contains("Sol Tık")), "{:?}", r.outcome);
    assert_eq!(button_write_count(&dev), 0);
    // a stale snapshot that shows a second Left is not trusted: the device (fresh read) has only one
    let mut stale = s.clone();
    stale.buttons[1] = Some(decode::KeySlot { class: 1, v1: 1, v2: 0, crc_ok: true });
    let r = b.write(&WriteCommand::SetButton { slot: 0, action: RIGHT }, &stale).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)), "{:?}", r.outcome);
    assert_eq!(button_write_count(&dev), 0);
    assert_eq!(slot_bytes(&dev, 0), LEFT.to_bytes());
}

#[test]
fn live_button_write_detects_readback_mismatch() {
    let (mut b, dev, s) = seeded(true);
    dev.lock().unwrap().ignore_writes = true;
    let r = b.write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    // UI state stays the device's real (old) value
    assert_eq!(r.snapshot.unwrap().buttons[5].unwrap().to_bytes(), ButtonAction::Dpi(DpiButton::Cycle).to_bytes());
}

#[test]
fn button_write_aborts_offline_and_dry_run_sends_nothing() {
    let (mut b, dev, s) = seeded(true);
    dev.lock().unwrap().online = false;
    let r = b.write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert_eq!(button_write_count(&dev), 0);

    let (mut ro, dev, s) = seeded(false);
    let r = ro.write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert_eq!(r.frames.len(), 1);
    assert!(dev.lock().unwrap().writes.is_empty());
    assert_eq!(slot_bytes(&dev, 5), ButtonAction::Dpi(DpiButton::Cycle).to_bytes());
    // dry run still enforces the Left guard
    assert!(ro.write(&WriteCommand::SetButton { slot: 0, action: RIGHT }, &s).is_err());
}

#[test]
fn button_write_refuses_corrupt_neighbour_on_device() {
    let (mut b, dev, s) = seeded(true);
    dev.lock().unwrap().eeprom[0x73] ^= 0x01; // Side 2 check byte
    let r = b.write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)), "{:?}", r.outcome);
    assert_eq!(button_write_count(&dev), 0);
}

#[test]
fn button_remap_traffic_is_bounded() {
    // online + 3 fresh button reads + write + read-back
    let (mut b, dev, s) = seeded(true);
    let base = dev.lock().unwrap().requests;
    b.write(&WriteCommand::SetButton { slot: 5, action: ButtonAction::Disabled }, &s).unwrap();
    assert_eq!(dev.lock().unwrap().requests - base, 1 + 3 + 1 + 1);
}

// ---------------------------------------------------------------- DPI colours (PROTOCOL.md §5.3)

fn color_of(dev: &Arc<Mutex<FakeDevice>>, stage: usize) -> [u8; 4] {
    dev.lock().unwrap().eeprom[0x2C + 4 * stage..0x2C + 4 * stage + 4].try_into().unwrap()
}

#[test]
fn dpi_color_validator_and_frame() {
    let t = |r, g, b| [r, g, b, crate::proto::triple_crc(r, g, b)];
    let mut data = t(0x11, 0x22, 0x33).to_vec();
    data.extend(t(0xFF, 0x00, 0x80));
    let f = WriteFrame::set_eeprom(EepromBlock::DpiColors(1), &data).unwrap();
    assert_eq!(&f.bytes()[1..6], &[0x07, 0x00, 0x00, 0x34, 0x08]);
    assert_eq!(&f.bytes()[6..10], &[0x11, 0x22, 0x33, crate::proto::triple_crc(0x11, 0x22, 0x33)]);
    let sum: u32 = f.bytes().iter().map(|&b| b as u32).sum();
    assert_eq!(sum & 0xFF, 0x55);
    data[3] ^= 1;
    assert!(WriteFrame::set_eeprom(EepromBlock::DpiColors(1), &data).is_err(), "bad check byte");
    assert!(WriteFrame::set_eeprom(EepromBlock::DpiColors(4), &[0; 8]).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::DpiColors(0), &[0; 4]).is_err(), "wrong length");
}

#[test]
fn dpi_color_plan_keeps_sibling_and_guards() {
    let (_, _, s) = seeded(false);
    // stage 3 (index 2) lives in pair 1 at 0x34 together with stage 4
    let p = plan_write(&WriteCommand::SetDpiColor { index: 2, r: 1, g: 2, b: 3 }, &s).unwrap();
    assert_eq!(&p[0].frame.bytes()[1..6], &[0x07, 0x00, 0x00, 0x34, 0x08]);
    let sib = s.stages[3].color.unwrap();
    let want = [1, 2, 3, crate::proto::triple_crc(1, 2, 3), sib.r, sib.g, sib.b, crate::proto::triple_crc(sib.r, sib.g, sib.b)];
    assert_eq!(p[0].expected, want);
    assert_eq!(&p[0].frame.bytes()[6..14], &want);
    assert_eq!(p[0].verify, Query::Eeprom(EepromBlock::DpiColors(1)));
    // out of range / unknown / corrupt neighbour
    assert!(plan_write(&WriteCommand::SetDpiColor { index: 8, r: 0, g: 0, b: 0 }, &s).is_err());
    let mut unread = s.clone();
    unread.stages[3].color = None;
    assert!(matches!(
        plan_write(&WriteCommand::SetDpiColor { index: 2, r: 0, g: 0, b: 0 }, &unread),
        Err(crate::BackendError::NeedsSnapshot(_))
    ));
    let mut corrupt = s.clone();
    corrupt.stages[3].color.as_mut().unwrap().crc_ok = false;
    assert!(plan_write(&WriteCommand::SetDpiColor { index: 2, r: 0, g: 0, b: 0 }, &corrupt).is_err());
    assert_ne!(
        WriteCommand::SetDpiColor { index: 1, r: 0, g: 0, b: 0 }.key(),
        WriteCommand::SetDpiColor { index: 2, r: 0, g: 0, b: 0 }.key()
    );
}

#[test]
fn dpi_color_noop_guard() {
    let (_, _, s) = seeded(false);
    let c = s.stages[0].color.unwrap();
    assert!(WriteCommand::SetDpiColor { index: 0, r: c.r, g: c.g, b: c.b }.is_noop(&s));
    assert!(!WriteCommand::SetDpiColor { index: 0, r: c.r ^ 1, g: c.g, b: c.b }.is_noop(&s));
    assert!(!WriteCommand::SetDpiColor { index: 0, r: 0, g: 0, b: 0 }.is_noop(&Snapshot::default()));
}

#[test]
fn live_dpi_color_write_verified_and_sibling_untouched() {
    let (mut b, dev, s) = seeded(true);
    let sib = color_of(&dev, 1);
    let r = b.write(&WriteCommand::SetDpiColor { index: 0, r: 0x12, g: 0x34, b: 0x56 }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(color_of(&dev, 0), [0x12, 0x34, 0x56, crate::proto::triple_crc(0x12, 0x34, 0x56)]);
    assert_eq!(color_of(&dev, 1), sib);
    let ns = r.snapshot.unwrap();
    let c = ns.stages[0].color.unwrap();
    assert_eq!((c.r, c.g, c.b, c.crc_ok), (0x12, 0x34, 0x56, true));
    // stage 8 (last pair) too
    let r = b.write(&WriteCommand::SetDpiColor { index: 7, r: 9, g: 8, b: 7 }, &ns).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(color_of(&dev, 7), [9, 8, 7, crate::proto::triple_crc(9, 8, 7)]);
    // no-op: nothing more sent
    let n = button_write_count(&dev);
    let r = b.write(&WriteCommand::SetDpiColor { index: 7, r: 9, g: 8, b: 7 }, &r.snapshot.unwrap()).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(button_write_count(&dev), n);
    assert_eq!(dev.lock().unwrap().open_links, 0);
}

#[test]
fn dpi_color_readback_mismatch_offline_and_dry_run() {
    let (mut b, dev, s) = seeded(true);
    dev.lock().unwrap().ignore_writes = true;
    let old = color_of(&dev, 0);
    let r = b.write(&WriteCommand::SetDpiColor { index: 0, r: 1, g: 1, b: 1 }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    let c = r.snapshot.unwrap().stages[0].color.unwrap();
    assert_eq!([c.r, c.g, c.b], [old[0], old[1], old[2]]);

    dev.lock().unwrap().ignore_writes = false;
    dev.lock().unwrap().online = false;
    let n = button_write_count(&dev);
    let r = b.write(&WriteCommand::SetDpiColor { index: 0, r: 1, g: 1, b: 1 }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert_eq!(button_write_count(&dev), n);

    let (mut ro, dev, s) = seeded(false);
    let r = ro.write(&WriteCommand::SetDpiColor { index: 0, r: 1, g: 1, b: 1 }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert!(dev.lock().unwrap().writes.is_empty());
}

// ---------------------------------------------------------------- sensor sleep / bhop (read-only fields)

#[test]
fn sensor_sleep_and_bhop_raw_fields_decode() {
    let sp = decode::sensor_perf(&payload("08 08 00 00 B5 06 01 54 06 4F 02 53 00 00 00 00 00"));
    assert_eq!((sp.sleep_enabled, sp.sleep_raw, sp.sensor_model, sp.checks_ok), (1, 6, 2, true));
    assert_eq!(sp.model_name(), "AthleticsMax");
    let r = decode::rate_dpi(&payload("08 08 00 00 00 0A 01 54 04 51 01 54 05 50 00 55 00"));
    assert_eq!(r.bhop_raw, 5, "bhop raw = time_ms / 10");
    assert!(r.checks_ok);
    // bhop is carried through unchanged by every RateDpi rewrite
    let (mut b, dev) = demo(true);
    {
        let mut d = dev.lock().unwrap();
        d.eeprom[6] = 5;
        d.eeprom[7] = crate::proto::pair_crc(5);
    }
    let s = b.read_snapshot().unwrap();
    let r = b.write(&WriteCommand::SetReportRate(500), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified);
    assert_eq!(r.snapshot.unwrap().rate_dpi.unwrap().bhop_raw, 5);
}

// ---------------------------------------------------------------- macro survey (read only)

#[test]
fn macro_blocks_are_read_only_and_addressed_per_audit() {
    use crate::proto::{macro_base, MACRO_SLOTS};
    assert_eq!(EepromBlock::MacroHeader(0).addr_len(), (0x0300, 10));
    assert_eq!(EepromBlock::MacroCount(0).addr_len(), (0x031F, 1));
    assert_eq!(EepromBlock::MacroCount(11).addr_len(), (0x0300 + 0x180 * 11 + 31, 1));
    assert_eq!(macro_base(1), 0x0480);
    assert_eq!(MACRO_SLOTS, 12);
    assert!(WriteFrame::set_eeprom(EepromBlock::MacroHeader(0), &[0; 10]).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::MacroCount(0), &[0]).is_err());
    // both are Get queries with a valid checksum
    for q in [Query::Eeprom(EepromBlock::MacroHeader(3)), Query::Eeprom(EepromBlock::MacroCount(3))] {
        let f = q.frame();
        assert_eq!(f[1], 0x08);
        assert_eq!(f.iter().map(|&b| b as u32).sum::<u32>() & 0xFF, 0x55);
    }
}

#[test]
fn read_macros_reports_slots_and_header_without_writing() {
    let dev = Arc::new(Mutex::new(FakeDevice::demo()));
    let mut b = DemoBackend::with_device(false, dev.clone());
    let m = b.read_macros().unwrap();
    assert_eq!(m.header_matches(), Some(true));
    assert_eq!(m.slots[0], Some(crate::MacroSlot::Empty { raw: 0 }));
    assert_eq!(m.slots[2], Some(crate::MacroSlot::Events(6)));
    assert!(m.slots.iter().all(|s| s.is_some()));
    let d = dev.lock().unwrap();
    assert!(d.writes.is_empty(), "survey is read only");
    assert_eq!(d.requests, 1 + 1 + 12, "online + header + 12 counts");
}

#[test]
fn macro_count_outside_1_to_70_is_empty() {
    use crate::MacroSlot;
    assert_eq!(MacroSlot::from_count(0xFF), MacroSlot::Empty { raw: 0xFF });
    assert_eq!(MacroSlot::from_count(71), MacroSlot::Empty { raw: 71 });
    assert_eq!(MacroSlot::from_count(70), MacroSlot::Events(70));
}

#[test]
fn macro_survey_stops_when_the_mouse_goes_silent() {
    let dev = Arc::new(Mutex::new(FakeDevice { mute_mouse_after: Some(1), ..FakeDevice::demo() }));
    let mut b = DemoBackend::with_device(false, dev.clone());
    let m = b.read_macros().unwrap();
    assert!(m.slots.iter().all(|s| s.is_none()));
    assert!(dev.lock().unwrap().mouse_requests <= 4, "gave up after two silent queries");
}

#[test]
fn lod_zero_point_seven_is_refused() {
    assert!(WriteFrame::set_eeprom(EepromBlock::Lod, &[3, crate::proto::pair_crc(3)]).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::Lod, &[2, crate::proto::pair_crc(2)]).is_ok());
}

// ---------------------------------------------------------------- DPI light 0x004C (PROTOCOL.md §5.9)

use crate::decode::{DpiLight, DpiLightMode};

fn light(raw: [u8; 8]) -> DpiLight {
    DpiLight { raw }
}
/// steady, medium brightness, medium speed, enabled (= the FakeDevice seed)
const LIGHT_STEADY: [u8; 8] = [0x01, 0x54, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54];

#[test]
fn dpi_light_layout_matches_atk_hub() {
    assert_eq!(EepromBlock::DpiLight.addr_len(), (0x004C, 8));
    // GetEEPROM frame: addr big-endian 00 4C, len 8
    let f = Query::Eeprom(EepromBlock::DpiLight).frame();
    assert_eq!(&f[1..6], &[0x08, 0x00, 0x00, 0x4C, 0x08]);
    let l = light(LIGHT_STEADY);
    assert!(l.checks_ok() && l.verify().is_ok());
    assert_eq!((l.mode(), l.brightness(), l.speed(), l.enabled()), (1, 128, 3, 1));
    assert_eq!(l.effect(), Some(DpiLightMode::Steady));
}

#[test]
fn dpi_light_mode_change_touches_only_its_bytes() {
    let l = light(LIGHT_STEADY);
    let b = l.with_mode(DpiLightMode::Breathing);
    assert_eq!(b.raw, [0x02, 0x53, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54]);
    let off = l.with_mode(DpiLightMode::Off);
    assert_eq!(off.raw, [0x01, 0x54, 0x80, 0xD5, 0x03, 0x52, 0x00, 0x55], "off only clears the enabled pair");
    // off -> steady re-enables and keeps brightness/speed
    assert_eq!(off.with_mode(DpiLightMode::Steady).raw, LIGHT_STEADY);
}

#[test]
fn dpi_light_atk_hub_off_state_is_a_valid_baseline() {
    // what ATK HUB itself leaves behind after "Off": mode pair 00 00
    let off = light([0, 0, 0xFF, 0x56, 0x05, 0x50, 0, 0x55]);
    assert!(off.verify().is_ok());
    assert_eq!(off.effect(), Some(DpiLightMode::Off));
    assert_eq!(off.with_mode(DpiLightMode::Off), off, "off over off changes nothing");
    let on = off.with_mode(DpiLightMode::Breathing);
    assert_eq!(on.raw, [2, 0x53, 0xFF, 0x56, 0x05, 0x50, 1, 0x54]);
    assert!(on.verify().is_ok());
}

#[test]
fn dpi_light_unknown_baselines_are_refused() {
    let mut s = live_snapshot();
    for bad in [
        [0xFF; 8],                                              // erased
        [0x03, 0x52, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54],       // mode 3
        [0x01, 0x54, 0x81, 0xD4, 0x03, 0x52, 0x01, 0x54],       // brightness 129
        [0x01, 0x54, 0x80, 0xD5, 0x02, 0x53, 0x01, 0x54],       // speed 2
        [0x01, 0x54, 0x80, 0xD5, 0x03, 0x52, 0x02, 0x53],       // enabled 2
        [0x01, 0x54, 0x80, 0xD6, 0x03, 0x52, 0x01, 0x54],       // bad check byte
        [0x00, 0x00, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54],       // mode 00 only valid while disabled
    ] {
        s.dpi_light = Some(light(bad));
        assert!(plan_write(&WriteCommand::SetDpiLight(DpiLightMode::Breathing), &s).is_err(), "{bad:02X?}");
    }
    s.dpi_light = None;
    assert!(plan_write(&WriteCommand::SetDpiLight(DpiLightMode::Off), &s).is_err(), "not read yet");
}

#[test]
fn dpi_light_frame_validator_rejects_unknown_values() {
    let ok = |b: [u8; 8]| WriteFrame::set_eeprom(EepromBlock::DpiLight, &b);
    assert!(ok(LIGHT_STEADY).is_ok());
    assert!(ok([0x02, 0x53, 0xFF, 0x56, 0x05, 0x50, 0x00, 0x55]).is_ok());
    assert!(ok([0x01, 0x54, 0x40, 0x15, 0x03, 0x52, 0x01, 0x54]).is_err(), "brightness 64");
    assert!(ok([0x01, 0x54, 0x80, 0xD5, 0x04, 0x51, 0x01, 0x54]).is_err(), "speed 4");
    assert!(WriteFrame::set_eeprom(EepromBlock::DpiLight, &LIGHT_STEADY[..6]).is_err(), "wrong length");
    let f = ok(LIGHT_STEADY).unwrap();
    assert_eq!(&f.bytes()[1..14], &[0x07, 0x00, 0x00, 0x4C, 0x08, 0x01, 0x54, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54]);
}

#[test]
fn dpi_light_noop_and_dry_run() {
    let (mut b, dev) = demo(false);
    let s = b.read_snapshot().unwrap();
    assert_eq!(s.dpi_light.map(|l| l.raw), Some(LIGHT_STEADY));
    assert!(WriteCommand::SetDpiLight(DpiLightMode::Steady).is_noop(&s));
    assert!(!WriteCommand::SetDpiLight(DpiLightMode::Off).is_noop(&s));
    let r = b.write(&WriteCommand::SetDpiLight(DpiLightMode::Breathing), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert_eq!(r.frames.len(), 1);
    assert!(dev.lock().unwrap().writes.is_empty(), "dry run must not send");
    assert_eq!(b.write(&WriteCommand::SetDpiLight(DpiLightMode::Steady), &s).unwrap().outcome, WriteOutcome::NoOp);
}

#[test]
fn live_dpi_light_write_is_verified_byte_for_byte() {
    let (mut b, dev) = demo(true);
    let s = b.read_snapshot().unwrap();
    let before = dev.lock().unwrap().eeprom.clone();
    let r = b.write(&WriteCommand::SetDpiLight(DpiLightMode::Breathing), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    let d = dev.lock().unwrap();
    assert_eq!(d.writes.len(), 1);
    assert_eq!(&d.eeprom[0x4C..0x54], &[0x02, 0x53, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54]);
    // nothing outside 0x004C..0x0054 changed
    for (i, (a, b)) in before.iter().zip(d.eeprom.iter()).enumerate() {
        if !(0x4C..0x54).contains(&i) {
            assert_eq!(a, b, "byte 0x{i:04X} changed");
        }
    }
    drop(d);
    assert_eq!(r.snapshot.unwrap().dpi_light.unwrap().effect(), Some(DpiLightMode::Breathing));
    // then off: only the enabled pair changes
    let s = b.read_snapshot().unwrap();
    let r = b.write(&WriteCommand::SetDpiLight(DpiLightMode::Off), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(&dev.lock().unwrap().eeprom[0x4C..0x54], &[0x02, 0x53, 0x80, 0xD5, 0x03, 0x52, 0x00, 0x55]);
}

#[test]
fn live_dpi_light_write_detects_readback_mismatch() {
    let (mut b, dev) = demo(true);
    let s = b.read_snapshot().unwrap();
    dev.lock().unwrap().ignore_writes_at.push(0x004C);
    let r = b.write(&WriteCommand::SetDpiLight(DpiLightMode::Off), &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    assert_eq!(r.snapshot.unwrap().dpi_light.unwrap().raw, LIGHT_STEADY, "UI state comes from the read-back");
}

#[test]
fn live_dpi_light_refuses_erased_block_without_writing() {
    let (mut b, dev) = demo(true);
    dev.lock().unwrap().eeprom[0x4C..0x54].fill(0xFF);
    let s = b.read_snapshot().unwrap();
    let r = b.write(&WriteCommand::SetDpiLight(DpiLightMode::Steady), &s);
    assert!(!matches!(r, Ok(ref rep) if rep.outcome == WriteOutcome::Verified), "{r:?}");
    assert!(dev.lock().unwrap().writes.is_empty());
}
