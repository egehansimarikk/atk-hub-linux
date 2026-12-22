//! Profile snapshot export / import validation, the diff planner, "copy to
//! profile" with partial failures, and the zero-idle-traffic guarantee for
//! passive displays. Everything runs against the in-memory [`FakeDevice`].

use crate::backend::{plan_write, BlockStatus, DemoBackend, DeviceBackend, Snapshot, WriteCommand, WriteOutcome};
use crate::buttons::{ButtonAction, DpiButton, MouseButton};
use crate::dpi::{self, Sensor};
use crate::link::FakeDevice;
use crate::profile::{self, ProfileFile, ProfileSettings};
use crate::proto::{pair_crc, triple_crc};
use std::sync::{Arc, Mutex};

const LEFT: ButtonAction = ButtonAction::Mouse(MouseButton::Left);
const RIGHT: ButtonAction = ButtonAction::Mouse(MouseButton::Right);
type Dev = Arc<Mutex<FakeDevice>>;

fn demo(live: bool) -> (DemoBackend, Dev, Snapshot) {
    let dev: Dev = Arc::new(Mutex::new(FakeDevice::demo()));
    let mut b = DemoBackend::with_device(live, dev.clone());
    let s = b.read_snapshot().unwrap();
    (b, dev, s)
}

fn base(s: &Snapshot) -> ProfileSettings {
    ProfileSettings::from_snapshot(s).expect("demo device exports cleanly")
}

fn put_pairs(img: &mut [u8], addr: usize, vals: &[u8]) {
    for (i, v) in vals.iter().enumerate() {
        img[addr + 2 * i] = *v;
        img[addr + 2 * i + 1] = pair_crc(*v);
    }
}

fn errors(p: &ProfileSettings) -> Vec<String> {
    p.validate(Sensor::Paw3395Se)
}

fn has(errs: &[String], needle: &str) -> bool {
    errs.iter().any(|e| e.contains(needle))
}

// ---------------------------------------------------------------- export / import file

#[test]
fn export_roundtrips_through_toml_and_back() {
    let (_, _, s) = demo(false);
    let p = base(&s);
    assert_eq!((p.report_rate_hz, p.stage_count, p.active_stage, p.lod_raw, p.debounce_ms, p.sleep_ui), (1000, 4, 1, 1, 8, 60));
    assert_eq!((p.stages[0].x_dpi, p.stages[0].y_dpi), (700, 800));
    assert_eq!(p.stages[0].rgb, [0xE5, 0x39, 0x35]);
    assert_eq!(p.buttons[0], LEFT);
    assert_eq!(p.buttons[5], ButtonAction::Dpi(DpiButton::Cycle));

    let text = p.to_file(Some(profile::source_of(&s))).to_toml().unwrap();
    assert!(text.contains("format = \"r1se-profile\"") && text.contains("version = 1"), "{text}");
    assert!(text.contains("active_stage = 2"), "file is 1-based for humans: {text}");
    assert!(text.contains("[[settings.stages]]") && text.contains("color = \"#E53935\""), "{text}");
    // read-only / unconfirmed fields are not exported
    for banned in ["bhop", "sensor_sleep", "sensor_model", "button_mode"] {
        assert!(!text.contains(banned), "{banned} must not be exported");
    }
    let back = ProfileFile::parse(&text).unwrap();
    let again = ProfileSettings::from_file(&back, Sensor::Paw3395Se).unwrap();
    assert_eq!(again, p);
    assert_eq!(back.source.unwrap().profile, Some(1), "source profile is 1-based");
}

#[test]
fn export_refuses_what_a_file_cannot_describe() {
    let (_, dev, _) = demo(false);
    // slot 4 holds a keyboard shortcut (class 5): UNCONFIRMED encoding
    {
        let mut d = dev.lock().unwrap();
        d.eeprom[0x70..0x74].copy_from_slice(&[5, 0, 0, triple_crc(5, 0, 0)]);
    }
    let mut b = DemoBackend::with_device(false, dev.clone());
    let s = b.read_snapshot().unwrap();
    let e = ProfileSettings::from_snapshot(&s).unwrap_err();
    assert!(has(&e, "Yan 2") && has(&e, "not representable"), "{e:?}");
    // a snapshot that was never read at all
    assert!(ProfileSettings::from_snapshot(&Snapshot::default()).is_err());
    // corrupt check byte in the rate block
    dev.lock().unwrap().eeprom[0x70..0x74].copy_from_slice(&[1, 16, 0, triple_crc(1, 16, 0)]);
    dev.lock().unwrap().eeprom[1] ^= 1;
    let s = b.read_snapshot().unwrap();
    assert!(has(&ProfileSettings::from_snapshot(&s).unwrap_err(), "check bytes"));
}

#[test]
fn import_validation_is_strict() {
    let (_, _, s) = demo(false);
    let good = base(&s);
    assert!(errors(&good).is_empty());

    let mut p = good.clone();
    p.report_rate_hz = 8000;
    assert!(has(&errors(&p), "polling rate"), "8 kHz on the 1K dongle");
    let mut p = good.clone();
    p.stage_count = 9;
    assert!(has(&errors(&p), "stage count"));
    let mut p = good.clone();
    p.active_stage = 4;
    assert!(has(&errors(&p), "active stage"));
    let mut p = good.clone();
    p.stages.pop();
    assert!(has(&errors(&p), "stage entries"));
    let mut p = good.clone();
    p.lod_raw = 4;
    assert!(has(&errors(&p), "LOD"));
    let mut p = good.clone();
    p.debounce_ms = 31;
    assert!(has(&errors(&p), "debounce"));
    for bad in [0u16, 5, 15, 2560] {
        let mut p = good.clone();
        p.sleep_ui = bad;
        assert!(has(&errors(&p), "sleep timer"), "sleep {bad}");
    }
    // Left Click protection
    let mut p = good.clone();
    p.buttons[0] = RIGHT;
    let e = errors(&p);
    assert!(has(&e, "Sol Tık"), "{e:?}");
    p.buttons[3] = LEFT;
    assert!(errors(&p).is_empty(), "moving Left to another slot is fine");
    // unknown sensor: DPI cannot be checked, so refuse
    assert!(has(&good.validate(Sensor::Unknown), "sensor"));
}

#[test]
fn paw3395se_dpi_table_bounds_are_enforced() {
    let (_, _, s) = demo(false);
    for (dpi, ok) in [
        (50, true),
        (800, true),
        (10000, true),
        (10100, true),
        (18000, true),
        (25, false),
        (0, false),
        (1234, false),
        (10050, false), // above 10 000 only multiples of 100 are stored
        (18050, false),
        (26000, false),
    ] {
        assert_eq!(dpi::is_exact(Sensor::Paw3395Se, dpi), ok, "{dpi} DPI");
        let mut p = base(&s);
        p.stages[1].x_dpi = dpi;
        assert_eq!(errors(&p).is_empty(), ok, "{dpi} DPI via validate");
    }
    // the same value can be fine on another sensor
    assert!(dpi::is_exact(Sensor::Core26k, 26000));
    assert!(!dpi::is_exact(Sensor::Unknown, 800));
}

#[test]
fn parsing_rejects_malformed_and_foreign_files() {
    let (_, _, s) = demo(false);
    let good = base(&s).to_file(None).to_toml().unwrap();
    let load = |text: &str| ProfileFile::parse(text).map_err(|e| vec![e]).and_then(|f| ProfileSettings::from_file(&f, Sensor::Paw3395Se));
    assert!(load(&good).is_ok());
    assert!(load("not toml at all [").is_err());
    assert!(load(&good.replace("r1se-profile", "other")).is_err(), "wrong format tag");
    let e = load(&good.replace("version = 1", "version = 2")).unwrap_err();
    assert!(has(&e, "newer"), "{e:?}");
    assert!(load(&good.replace("version = 1", "version = 0")).is_err());
    assert!(load(&format!("{good}\nsurprise = 1\n")).is_err(), "unknown top-level field");
    assert!(load(&good.replace("report_rate_hz = 1000", "report_rate_hz = 1000\nbhop = 5")).is_err(), "bhop is not part of the format");
    assert!(load(&good.replace("#E53935", "red")).is_err(), "colour must be #RRGGBB");
    assert!(load(&good.replace("#E53935", "#E5393")).is_err());
    assert!(load(&good.replace("lod = \"1mm\"", "lod = \"3mm\"")).is_err());
    assert!(load(&good.replace("left = \"left\"", "left = \"macro\"")).is_err(), "unsupported button action");
    assert!(load(&good.replace("active_stage = 2", "active_stage = 0")).is_err(), "1-based");
    assert!(load(&good.replace("x_dpi = 700", "x_dpi = 701")).is_err(), "inexact DPI");
    assert!(ProfileFile::parse(&"#".repeat(profile::MAX_FILE_BYTES + 1)).is_err(), "size cap");
    // several problems are all reported, not just the first
    let e = load(&good.replace("report_rate_hz = 1000", "report_rate_hz = 7").replace("debounce_ms = 8", "debounce_ms = 99")).unwrap_err();
    assert!(e.len() >= 2, "{e:?}");
}

#[test]
fn source_note_warns_on_sensor_mismatch() {
    let (_, _, s) = demo(false);
    let f = base(&s).to_file(Some(profile::source_of(&s)));
    assert!(f.source_note(Sensor::Paw3395Se).is_none());
    assert!(f.source_note(Sensor::Core26k).unwrap().contains("PAW3395SE"));
}

// ---------------------------------------------------------------- diff planner

#[test]
fn identical_profile_plans_nothing() {
    let (_, _, s) = demo(false);
    let p = base(&s);
    assert!(profile::plan_profile(&p, &s, true).unwrap().is_empty());
    assert!(WriteCommand::ApplyProfile(Box::new(p.clone())).is_noop(&s));
    // rewriting everything is the dry-run copy preview: 1 rate + 4 pairs x2... only touched pairs
    let all = profile::plan_profile(&p, &s, false).unwrap();
    // rate, slots 0-1, colours 0-1, lod, function, sensor perf, 6 buttons
    assert_eq!(all.len(), 1 + 2 * 2 + 1 + 1 + 1 + 6);
}

#[test]
fn only_differing_blocks_are_planned_and_other_fields_survive() {
    let (_, _, s) = demo(false);
    let mut p = base(&s);
    p.report_rate_hz = 500;
    let plan = profile::plan_profile(&p, &s, true).unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(&plan[0].frame.bytes()[1..6], &[0x07, 0x00, 0x00, 0x00, 0x0A]);

    let mut p = base(&s);
    p.stages[2].rgb = [1, 2, 3]; // pair 1 colours only
    p.debounce_ms = 2; // function block only
    let plan = profile::plan_profile(&p, &s, true).unwrap();
    let addrs: Vec<u16> = plan.iter().map(|f| u16::from_be_bytes([f.frame.bytes()[3], f.frame.bytes()[4]])).collect();
    assert_eq!(addrs, vec![0x0034, 0x00A9]);

    // sleep timer changes the function block AND the sensor sleep time
    let mut p = base(&s);
    p.sleep_ui = 120;
    let addrs: Vec<u16> =
        profile::plan_profile(&p, &s, true).unwrap().iter().map(|f| u16::from_be_bytes([f.frame.bytes()[3], f.frame.bytes()[4]])).collect();
    assert_eq!(addrs, vec![0x00A9, 0x00B5]);
}

#[test]
fn button_order_keeps_a_left_click_at_every_step() {
    let (_, _, s) = demo(false);
    let mut p = base(&s);
    p.buttons[0] = RIGHT; // old Left becomes Right...
    p.buttons[1] = ButtonAction::Disabled;
    p.buttons[3] = LEFT; // ...and Side 1 becomes Left
    let plan = profile::plan_profile(&p, &s, true).unwrap();
    let slot_addrs: Vec<u8> = plan.iter().map(|f| f.frame.bytes()[4]).collect();
    // Side 1 (0x6C) is written first, so Left never disappears
    assert_eq!(slot_addrs[0], 0x6C, "{slot_addrs:02X?}");
    assert_eq!(slot_addrs.len(), 3);
    // simulate the sequence and check the invariant after every frame
    let mut work = s.buttons;
    for f in &plan {
        let i = ((f.frame.bytes()[4] - 0x60) / 4) as usize;
        let b = &f.frame.bytes()[6..10];
        work[i] = Some(crate::decode::KeySlot { class: b[0], v1: b[1], v2: b[2], crc_ok: true });
        assert!(work.iter().flatten().any(|k| (k.class, k.v1) == (1, 1)), "no Left Click after writing slot {i}");
    }
}

#[test]
fn planner_refuses_unsafe_neighbours_and_unknown_state() {
    let (_, _, s) = demo(false);
    let mut p = base(&s);
    p.stage_count = 3; // stage 4 is the unused sibling in pair 1
    p.stages.pop();
    p.stages[2].x_dpi = 1600;
    let mut bad = s.clone();
    bad.stages[3].raw.crc_ok = false;
    assert!(profile::plan_profile(&p, &bad, true).is_err(), "unused neighbour with a bad check byte");
    assert!(profile::plan_profile(&p, &Snapshot::default(), true).is_err());
    let mut bad = s.clone();
    bad.buttons[1] = None;
    assert!(profile::plan_profile(&base(&s), &bad, true).is_err());
}

#[test]
fn change_lines_describe_the_diff() {
    let (_, _, s) = demo(false);
    let mut p = base(&s);
    assert!(p.change_lines(&s).is_empty());
    p.report_rate_hz = 250;
    p.stages[0].rgb = [0, 0, 255];
    p.buttons[5] = ButtonAction::Disabled;
    let lines = p.change_lines(&s);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("Raporlama hızı") && l.contains("1000 Hz → 250 Hz")));
    assert!(lines.iter().any(|l| l.contains("Aşama 1 rengi") && l.contains("#0000FF")));
    assert!(lines.iter().any(|l| l.contains("DPI tuşu") && l.contains("Devre dışı")));
}

// ---------------------------------------------------------------- applying to the active profile

#[test]
fn apply_profile_live_writes_only_differences_and_verifies() {
    let (mut b, dev, s) = demo(true);
    dev.lock().unwrap().eeprom[6] = 5; // bhop raw: must survive the rate-block rewrite
    dev.lock().unwrap().eeprom[7] = pair_crc(5);
    let s = {
        let _ = s;
        b.read_snapshot().unwrap()
    };
    let mut p = base(&s);
    p.report_rate_hz = 500;
    p.debounce_ms = 3;
    p.buttons[0] = RIGHT;
    p.buttons[3] = LEFT;
    let cmd = WriteCommand::ApplyProfile(Box::new(p.clone()));
    let r = b.write(&cmd, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(r.blocks.len(), 4, "rate, function, 2 buttons: {:?}", r.block_lines());
    assert!(r.blocks.iter().all(|b| b.status == BlockStatus::Verified));
    {
        let d = dev.lock().unwrap();
        assert_eq!(d.writes.len(), 4);
        assert_eq!(d.writes[2][4], 0x6C, "Side 1 -> Left first");
        assert_eq!(d.writes[3][4], 0x60);
        assert_eq!(d.eeprom[6], 5, "bhop untouched");
        assert_eq!(d.open_links, 0);
    }
    let ns = r.snapshot.unwrap();
    assert_eq!(base(&ns), p, "state read back equals the applied profile");
    // applying again is a no-op: nothing is sent
    let r = b.write(&cmd, &ns).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(dev.lock().unwrap().writes.len(), 4);
}

#[test]
fn apply_profile_dry_run_and_guards() {
    let (mut ro, dev, s) = demo(false);
    let mut p = base(&s);
    p.report_rate_hz = 250;
    let r = ro.write(&WriteCommand::ApplyProfile(Box::new(p.clone())), &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert_eq!(r.frames.len(), 1);
    assert!(dev.lock().unwrap().writes.is_empty());
    // Left Click protection, on the UI thread and in the planner
    let mut nol = p;
    nol.buttons[0] = RIGHT;
    let cmd = WriteCommand::ApplyProfile(Box::new(nol));
    assert!(cmd.static_guard(&s).is_err());
    assert!(plan_write(&cmd, &s).is_err());
}

#[test]
fn apply_profile_reports_partial_failure_per_block() {
    let (mut b, dev, s) = demo(true);
    let mut p = base(&s);
    p.report_rate_hz = 500; // 0x0000
    p.debounce_ms = 3; // 0x00A9 (will not be stored)
    p.buttons[5] = ButtonAction::Disabled; // 0x74
    dev.lock().unwrap().ignore_writes_at = vec![0x00A9];
    let r = b.write(&WriteCommand::ApplyProfile(Box::new(p)), &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    let st: Vec<_> = r.blocks.iter().map(|b| std::mem::discriminant(&b.status)).collect();
    assert_eq!(st.len(), 3);
    assert_eq!(r.blocks[0].status, BlockStatus::Verified);
    assert!(matches!(r.blocks[1].status, BlockStatus::Failed(_)));
    assert_eq!(r.blocks[2].status, BlockStatus::NotAttempted);
    assert_eq!((r.verified_blocks(), r.failed_blocks()), (1, 1));
    assert_eq!(dev.lock().unwrap().writes.len(), 2, "stopped after the failing block");
    // state reflects what the device really holds
    let ns = r.snapshot.unwrap();
    assert_eq!(ns.rate_dpi.unwrap().report_rate_hz(), Some(500));
    assert_eq!(ns.function.unwrap().debounce_ms, 8);
}

// ---------------------------------------------------------------- copy to profile

/// Profile 1 (index 1) holds different data than profile 0.
fn with_distinct_target(dev: &Dev) -> Vec<u8> {
    let mut img = dev.lock().unwrap().eeprom.clone();
    put_pairs(&mut img, 0x0000, &[0x02, 4, 0, 5, 0]); // 500 Hz, active stage 1, bhop 5
    put_pairs(&mut img, 0x00A9, &[4, 0, 9, 1, 1]); // debounce, motion off, sleep 90, angle snap, ripple
    put_pairs(&mut img, 0x00B5, &[0, 9, 0]);
    put_pairs(&mut img, 0x000A, &[2]);
    img[0x34..0x38].copy_from_slice(&[9, 9, 9, triple_crc(9, 9, 9)]); // stage 3 colour
    img[0x48..0x4C].copy_from_slice(&[7, 7, 7, triple_crc(7, 7, 7)]); // stage 8 colour (unused, must survive)
    img[0x74..0x78].copy_from_slice(&[0, 0, 0, triple_crc(0, 0, 0)]); // DPI button disabled
    dev.lock().unwrap().profile_images[1] = Some(img.clone());
    img
}

#[test]
fn copy_to_profile_switches_writes_differences_and_switches_back() {
    let (mut b, dev, s) = demo(true);
    let target_before = with_distinct_target(&dev);
    let src = base(&s);
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(src.clone()) }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}\n{:?}", r.outcome, r.log);
    // switch + (rate, colours 0-1, lod, function, sensor perf, button 5) + restore
    assert_eq!(r.blocks.len(), 1 + 6 + 1, "{:#?}", r.block_lines());
    assert!(r.blocks.iter().all(|b| b.status == BlockStatus::Verified), "{:#?}", r.block_lines());
    let d = dev.lock().unwrap();
    assert_eq!(d.profile, 0, "back on the original profile");
    assert_eq!(d.open_links, 0);
    // profile 1 now holds the source settings...
    let img = d.profile_images[1].clone().expect("profile 1 stored");
    let mut tb = DemoBackend::with_device(false, Arc::new(Mutex::new(FakeDevice { eeprom: img.clone(), ..FakeDevice::demo() })));
    let t = tb.read_snapshot().unwrap();
    assert_eq!(base(&t), src);
    // ...while fields outside the file and unused slots are the target's own
    assert_eq!(img[6], 5, "bhop of the target kept");
    assert_eq!(&img[0x48..0x4C], &target_before[0x48..0x4C], "unused stage 8 colour kept");
    // the source profile is untouched
    assert_eq!(base(&r.snapshot.unwrap()), src);
}

#[test]
fn copy_to_an_identical_profile_writes_no_blocks() {
    let (mut b, dev, s) = demo(true);
    let r = b.write(&WriteCommand::CopyToProfile { target: 2, settings: Box::new(base(&s)) }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(r.blocks.len(), 2, "only the switch and the switch back: {:?}", r.block_lines());
    assert_eq!(dev.lock().unwrap().writes.len(), 2);
    assert_eq!(dev.lock().unwrap().profile, 0);
}

#[test]
fn copy_reports_which_blocks_succeeded_and_which_failed() {
    let (mut b, dev, s) = demo(true);
    with_distinct_target(&dev);
    dev.lock().unwrap().ignore_writes_at = vec![0x00A9]; // function block never sticks
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    let WriteOutcome::Mismatch(why) = &r.outcome else { panic!("{:?}", r.outcome) };
    assert!(why.contains("incomplete") && why.contains("profile 2"), "{why}");
    let statuses: Vec<&BlockStatus> = r.blocks.iter().map(|b| &b.status).collect();
    // switch ok, rate ok, colours ok, lod ok, FUNCTION FAILED, sensor perf + button not attempted, restore ok
    assert_eq!(statuses[0], &BlockStatus::Verified);
    assert!(statuses[1..4].iter().all(|s| **s == BlockStatus::Verified), "{:#?}", r.block_lines());
    assert!(matches!(statuses[4], BlockStatus::Failed(_)), "{:#?}", r.block_lines());
    assert_eq!(statuses[5], &BlockStatus::NotAttempted);
    assert_eq!(statuses[6], &BlockStatus::NotAttempted);
    assert_eq!(statuses[7], &BlockStatus::Verified, "restore still ran");
    assert_eq!(r.failed_blocks(), 1);
    let lines = r.block_lines();
    assert!(lines.iter().any(|l| l.starts_with('✗')) && lines.iter().any(|l| l.starts_with('–')));
    assert_eq!(dev.lock().unwrap().profile, 0, "returned to the original profile despite the failure");
}

#[test]
fn copy_stops_before_any_block_when_the_switch_is_not_confirmed() {
    let (mut b, dev, s) = demo(true);
    with_distinct_target(&dev);
    dev.lock().unwrap().ignore_switch_to = Some(1);
    let image = dev.lock().unwrap().eeprom.clone();
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    assert!(matches!(r.blocks[0].status, BlockStatus::Failed(_)), "{:#?}", r.block_lines());
    // only the switch attempt and the switch back were sent: no data block touched the active profile
    let d = dev.lock().unwrap();
    assert!(d.writes.iter().all(|w| w[1] == 0x0F), "only SetCurrentConfig frames were sent");
    assert_eq!(d.eeprom, image);
    assert_eq!(d.profile, 0);
}

#[test]
fn copy_reports_a_failed_switch_back() {
    let (mut b, dev, s) = demo(true);
    with_distinct_target(&dev);
    dev.lock().unwrap().ignore_switch_to = Some(0); // the mouse will not return to profile 1
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    let WriteOutcome::Mismatch(why) = &r.outcome else { panic!("{:?}", r.outcome) };
    assert!(why.contains("could not switch back to profile 1") && why.contains("may still be on profile 2"), "{why}");
    // the data blocks themselves were written and verified
    assert!(r.verified_blocks() >= 7, "{:#?}", r.block_lines());
    assert!(matches!(r.blocks.last().unwrap().status, BlockStatus::Failed(_)));
    // and the refreshed snapshot tells the truth about where the mouse is
    assert_eq!(r.snapshot.unwrap().profile, Some(1));
}

#[test]
fn copy_aborts_without_writing_when_it_cannot_start() {
    let (mut b, dev, s) = demo(true);
    // target == active
    let r = b.write(&WriteCommand::CopyToProfile { target: 0, settings: Box::new(base(&s)) }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)), "{:?}", r.outcome);
    // invalid settings (no Left Click)
    let mut p = base(&s);
    p.buttons[0] = RIGHT;
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(p) }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    // mouse offline
    dev.lock().unwrap().online = false;
    let r = b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(dev.lock().unwrap().writes.is_empty());
    // out-of-range target is refused before any traffic
    assert!(WriteCommand::CopyToProfile { target: 4, settings: Box::new(base(&s)) }.static_guard(&s).is_err());
    assert!(WriteCommand::CopyToProfile { target: 0, settings: Box::new(base(&s)) }.static_guard(&s).is_err());
}

#[test]
fn copy_dry_run_lists_switch_blocks_and_switch_back_but_sends_nothing() {
    let (mut ro, dev, s) = demo(false);
    let r = ro.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    let first = r.frames.first().unwrap();
    let last = r.frames.last().unwrap();
    assert_eq!(first.frame.opcode(), 0x0F);
    assert_eq!(first.expected, vec![1]);
    assert_eq!(last.frame.opcode(), 0x0F);
    assert_eq!(last.expected, vec![0]);
    assert!(r.frames.len() > 3);
    assert!(dev.lock().unwrap().writes.is_empty());
    assert_eq!(dev.lock().unwrap().profile, 0);
}

#[test]
fn copy_traffic_is_bounded() {
    // online + profile + switch(+readback) + 15 reads + [blocks] + restore(+readback) + 21-command re-read
    let (mut b, dev, s) = demo(true);
    let before = dev.lock().unwrap().requests;
    b.write(&WriteCommand::CopyToProfile { target: 1, settings: Box::new(base(&s)) }, &s).unwrap();
    let used = dev.lock().unwrap().requests - before;
    assert_eq!(used, 2 + 2 + 15 + 2 + 22, "identical target: no block frames");
}

// ---------------------------------------------------------------- passive displays

#[test]
fn passive_summaries_send_nothing_to_the_device() {
    let (_, dev, s) = demo(false);
    let requests = dev.lock().unwrap().requests;
    let connects = dev.lock().unwrap().connects;
    for _ in 0..1000 {
        let sum = crate::summary::device_summary(&s, "12:00:00");
        assert!(sum.online && sum.battery.contains("%65") && sum.last_read.contains("12:00:00"));
        assert_eq!(sum.active_profile, Some(0));
    }
    let _ = (profile::source_of(&s), base(&s).change_lines(&s));
    assert_eq!(dev.lock().unwrap().requests, requests, "tray text is built from the cached snapshot only");
    assert_eq!(dev.lock().unwrap().connects, connects, "no handle is even opened");
    // unknown / offline snapshots degrade gracefully
    let empty = crate::summary::device_summary(&Snapshot::default(), "never");
    assert!(!empty.online && empty.battery == "Pil bilinmiyor" && empty.active_profile.is_none());
}
