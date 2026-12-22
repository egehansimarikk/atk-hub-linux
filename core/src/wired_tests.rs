//! Wired mode (3554:F58F): discovery preference and writes.

use crate::backend::{DemoBackend, DeviceBackend, WriteCommand, WriteOutcome};
use crate::descriptor::Collection;
use crate::discover::{select_node, ConnectionKind, HidrawNode, MATCH_USAGE, MATCH_USAGE_PAGE};
use crate::link::FakeDevice;
use crate::proto::hex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn node(name: &str, vid: u32, pid: u32, command_interface: bool) -> HidrawNode {
    let (usage_page, usage) = if command_interface { (MATCH_USAGE_PAGE, MATCH_USAGE) } else { (0x0001, 0x06) };
    HidrawNode {
        name: name.into(),
        dev_path: PathBuf::from("/dev").join(name),
        bus: 3,
        vid,
        pid,
        hid_name: String::new(),
        phys: String::new(),
        collections: vec![Collection { usage_page, usage, reports: Default::default() }],
        descriptor_error: None,
    }
}

/// Interface layout seen on hardware: input0 keyboard, input1 commands, input2 mouse.
fn wired() -> Vec<HidrawNode> {
    vec![node("hidraw0", 0x3554, 0xF58F, false), node("hidraw1", 0x3554, 0xF58F, true), node("hidraw5", 0x3554, 0xF58F, false)]
}

fn dongle() -> Vec<HidrawNode> {
    vec![node("hidraw6", 0x373B, 0x1085, false), node("hidraw7", 0x373B, 0x1085, true)]
}

fn picked(nodes: Vec<HidrawNode>) -> Option<String> {
    select_node(nodes, None).map(|n| n.name)
}

#[test]
fn connection_kind_comes_from_the_usb_id() {
    assert_eq!(ConnectionKind::from_ids(0x373B, 0x1085), Some(ConnectionKind::Wireless));
    assert_eq!(ConnectionKind::from_ids(0x3554, 0xF58F), Some(ConnectionKind::Wired));
    assert_eq!(ConnectionKind::from_ids(0x3554, 0x1085), None);
    assert_eq!(ConnectionKind::from_ids(0x373B, 0xF58F), None);
}

#[test]
fn only_the_command_interface_is_picked() {
    assert_eq!(picked(wired()).as_deref(), Some("hidraw1"));
    assert_eq!(picked(dongle()).as_deref(), Some("hidraw7"));
    assert_eq!(picked(vec![node("hidraw0", 0x3554, 0xF58F, false)]), None);
    assert_eq!(picked(vec![node("hidraw3", 0x28E9, 0x3256, true)]), None);
}

#[test]
fn wired_wins_over_the_dongle_in_any_order() {
    assert_eq!(picked(dongle().into_iter().chain(wired()).collect()).as_deref(), Some("hidraw1"));
    assert_eq!(picked(wired().into_iter().chain(dongle()).collect()).as_deref(), Some("hidraw1"));
}

#[test]
fn explicit_device_path_is_not_overridden_by_the_wired_preference() {
    let all = wired().into_iter().chain(dongle()).collect();
    assert_eq!(select_node(all, Some(Path::new("/dev/hidraw7"))).unwrap().name, "hidraw7");
}

fn wired_device() -> Arc<Mutex<FakeDevice>> {
    Arc::new(Mutex::new(FakeDevice { connection: ConnectionKind::Wired, ..FakeDevice::demo() }))
}

#[test]
fn snapshot_reports_the_connection_and_logs_the_replying_node() {
    let s = DemoBackend::with_device(false, wired_device()).read_snapshot().unwrap();
    assert_eq!(s.connection, Some(ConnectionKind::Wired));
    assert_eq!(s.online, Some(true));
    assert!(s.log.iter().any(|l| l.contains("wired") && l.contains(&s.dongle_path.display().to_string())), "{:?}", s.log);
    let s = DemoBackend::new(false).read_snapshot().unwrap();
    assert_eq!(s.connection, Some(ConnectionKind::Wireless));
}

/// Verified on hardware on 2026-12-22 with the active DPI stage; `--enable-writes` (`live`) is the only guard.
#[test]
fn live_writes_work_on_wired_and_restore_the_exact_block() {
    let dev = wired_device();
    let original = dev.lock().unwrap().eeprom.clone();
    let mut b = DemoBackend::with_device(true, dev.clone());
    let s = b.read_snapshot().unwrap();
    let stage = s.rate_dpi.unwrap().active_stage;
    assert_eq!(stage, 1);
    let rep = b.write(&WriteCommand::SetActiveStage(0), &s).unwrap();
    assert_eq!(rep.outcome, WriteOutcome::Verified);
    let after = rep.snapshot.unwrap();
    assert_eq!(after.rate_dpi.unwrap().active_stage, 0);
    assert_eq!(b.write(&WriteCommand::SetActiveStage(stage), &after).unwrap().outcome, WriteOutcome::Verified);
    let d = dev.lock().unwrap();
    // the two frames sent to the real mouse
    let sent: Vec<String> = d.writes.iter().map(|w| hex(w)).collect();
    assert_eq!(sent, ["08 07 00 00 00 0A 01 54 04 51 00 55 00 55 00 55 93", "08 07 00 00 00 0A 01 54 04 51 01 54 00 55 00 55 93"]);
    assert_eq!(d.eeprom, original);
    assert_eq!(d.open_links, 0);
}

#[test]
fn a_snapshot_from_the_dongle_stays_valid_for_a_wired_write() {
    let dev = Arc::new(Mutex::new(FakeDevice::demo()));
    let mut b = DemoBackend::with_device(true, dev.clone());
    let wireless = b.read_snapshot().unwrap();
    dev.lock().unwrap().connection = ConnectionKind::Wired;
    assert_eq!(b.write(&WriteCommand::SetReportRate(500), &wireless).unwrap().outcome, WriteOutcome::Verified);
}

#[test]
fn dry_run_still_only_plans_on_wired() {
    let dev = wired_device();
    let mut b = DemoBackend::with_device(false, dev.clone());
    let s = b.read_snapshot().unwrap();
    assert_eq!(b.write(&WriteCommand::SetReportRate(500), &s).unwrap().outcome, WriteOutcome::DryRun);
    assert!(dev.lock().unwrap().writes.is_empty());
}
