//! Macro read / encode / write / clear / bind tests against the in-memory FakeLink device.

use crate::backend::{plan_write, read_macro, DemoBackend, DeviceBackend, MacroSlotRead, MacroState, WriteCommand, WriteOutcome};
use crate::link::{Connector, FakeConnector, FakeDevice, Link};
use crate::macros::{self, Edge, EventKind, MacroError, MacroEvent, MacroImage, MacroMode};
use crate::proto::{macro_base, EepromBlock, Query, WriteFrame};
use std::sync::{Arc, Mutex};

fn dev() -> Arc<Mutex<FakeDevice>> {
    Arc::new(Mutex::new(FakeDevice::demo()))
}

fn backend(live: bool, d: &Arc<Mutex<FakeDevice>>) -> DemoBackend {
    DemoBackend::with_device(live, d.clone())
}

fn link(d: &Arc<Mutex<FakeDevice>>) -> Box<dyn Link> {
    FakeConnector { device: d.clone() }.connect().unwrap().0
}

fn sample() -> Vec<MacroEvent> {
    vec![
        MacroEvent::modifier(Edge::Down, 0x02, 5),
        MacroEvent::key(Edge::Down, 0x04, 12),
        MacroEvent::key(Edge::Up, 0x04, 12),
        MacroEvent::modifier(Edge::Up, 0x02, 300),
        MacroEvent::mouse(Edge::Down, 2, 40),
        MacroEvent::mouse(Edge::Up, 2, 40),
        MacroEvent::media(Edge::Down, 0xCD, 1),
        MacroEvent::media(Edge::Up, 0xCD, 65535),
        MacroEvent::scroll(0x01, 8),
        MacroEvent::scroll(0x00, 8),
        MacroEvent::scroll(0xFF, 8),
    ]
}

fn slot_bytes(d: &Arc<Mutex<FakeDevice>>, slot: u8, n: usize) -> Vec<u8> {
    let b = macro_base(slot) as usize;
    d.lock().unwrap().eeprom[b..b + n].to_vec()
}

// ------------------------------------------------------------ encode / decode

#[test]
fn event_roundtrip_every_kind() {
    for e in sample() {
        let b = e.encode().unwrap();
        assert_eq!(MacroEvent::decode(&b), e, "{e:?}");
    }
    // wire layout from §6.4: key down A, delay 0x0102
    assert_eq!(MacroEvent::key(Edge::Down, 4, 0x0102).encode().unwrap(), [0x81, 4, 0, 0x01, 0x02]);
    assert_eq!(MacroEvent::modifier(Edge::Up, 1, 1).encode().unwrap()[0], 0x40);
    assert_eq!(MacroEvent::mouse(Edge::Down, 1, 1).encode().unwrap()[0], 0x84);
    assert_eq!(MacroEvent::scroll(0xFF, 1).encode().unwrap()[0], 0x06);
}

#[test]
fn zero_delay_is_written_as_one_ms() {
    let b = MacroEvent::key(Edge::Down, 4, 0).encode().unwrap();
    assert_eq!((b[3], b[4]), (0, 1));
}

#[test]
fn invalid_event_fields_are_rejected() {
    let bad = [
        MacroEvent::key(Edge::Down, 0x03, 1),                        // below the first usage
        MacroEvent::key(Edge::Down, 0xE0, 1),                        // modifier usage is its own kind
        MacroEvent::key(Edge::Neutral, 4, 1),                        // no edge
        MacroEvent::modifier(Edge::Down, 0x03, 1),                   // two bits
        MacroEvent::modifier(Edge::Down, 0, 1),
        MacroEvent::mouse(Edge::Down, 3, 1),
        MacroEvent::mouse(Edge::Down, 32, 1),
        MacroEvent::media(Edge::Up, 0, 1),
        MacroEvent::new(EventKind::Scroll, Edge::Down, 1, 1),        // scroll has no edge
        MacroEvent::scroll(0x02, 1),
        MacroEvent::new(EventKind::Power, Edge::Down, 1, 1),         // never written
        MacroEvent::new(EventKind::Unknown(0xA5), Edge::Neutral, 1, 1),
        MacroEvent { value2: 1, ..MacroEvent::key(Edge::Down, 4, 1) },
    ];
    for e in bad {
        assert!(e.encode().is_err(), "should be refused: {e:?}");
    }
}

#[test]
fn malformed_wire_events_decode_as_unknown_and_are_not_writable() {
    for st in [0xC1u8, 0x49 /* reserved bit */, 0x85, 0x87, 0x86 /* scroll with an edge */, 0x01 /* key without edge */] {
        let e = MacroEvent::decode(&[st, 4, 0, 0, 1]);
        assert!(matches!(e.kind, EventKind::Unknown(s) if s == st), "{st:#04x} -> {e:?}");
        assert!(!e.writable());
    }
    assert_eq!(MacroEvent::decode(&[0x01, 0xAA, 0, 0, 0]).kind, EventKind::Unknown(0x01));
    // power is decoded but not writable
    let p = MacroEvent::decode(&[0x83, 1, 0, 0, 1]);
    assert_eq!(p.kind, EventKind::Power);
    assert!(!p.writable());
}

#[test]
fn image_layout_checksum_and_roundtrip() {
    let ev = sample();
    let img = MacroImage::from_events(&ev).unwrap();
    let b = img.bytes();
    assert_eq!(b.len(), 33 + 5 * ev.len());
    assert_eq!(&b[..9], &[0x08, 2, 2, 2, 2, 2, 2, 2, 2]);
    assert!(b[9..31].iter().all(|&x| x == 0xFF));
    assert_eq!(b[31], ev.len() as u8);
    let sum: u32 = b[31..b.len() - 1].iter().map(|&x| x as u32).sum();
    assert_eq!(*b.last().unwrap(), 0x55u8.wrapping_sub(sum as u8));
    // decode(encode(x)) == x (delays are non-zero here, so no normalisation)
    assert_eq!(macros::decode_image(b).unwrap(), ev);
    assert_eq!(img.events(), ev);
}

#[test]
fn bad_checksum_truncated_and_bad_counts_are_rejected() {
    let img = MacroImage::from_events(&sample()).unwrap();
    let mut b = img.bytes().to_vec();
    *b.last_mut().unwrap() ^= 0x01;
    assert!(matches!(macros::decode_image(&b), Err(MacroError::BadChecksum { .. })));
    // a flipped event byte also breaks the checksum
    let mut b = img.bytes().to_vec();
    b[33] ^= 0x10;
    assert!(matches!(macros::decode_image(&b), Err(MacroError::BadChecksum { .. })));
    // truncated
    let b = img.bytes();
    assert!(matches!(macros::decode_image(&b[..b.len() - 1]), Err(MacroError::Truncated { .. })));
    // bad header
    let mut b = img.bytes().to_vec();
    b[0] = 0x09;
    assert_eq!(macros::decode_image(&b), Err(MacroError::BadHeader));
    // counts outside 1..=70
    for c in [0u8, 71, 0xFF] {
        assert_eq!(macros::decode_events(c, &[0; 400]), Err(MacroError::CountOutOfRange(c)));
    }
}

#[test]
fn oversize_and_empty_macros_are_rejected_and_70_events_fit_the_slot() {
    let ev = |n: usize| vec![MacroEvent::key(Edge::Down, 4, 1); n];
    assert!(MacroImage::from_events(&ev(0)).is_err());
    assert!(MacroImage::from_events(&ev(71)).is_err());
    let max = MacroImage::from_events(&ev(70)).unwrap();
    assert_eq!(max.bytes().len(), 383);
    assert!(max.bytes().len() <= macros::SLOT_BYTES);
    // no chunk may reach past the 384-byte slot, and the chunks rebuild the image
    let chunks = max.chunks();
    let mut rebuilt = Vec::new();
    for c in &chunks {
        assert_eq!(c.offset as usize % 10, 0);
        assert!(c.offset as usize + c.data.len() <= macros::SLOT_BYTES, "chunk at {} spills out of the slot", c.offset);
        rebuilt.extend_from_slice(&c.data);
    }
    assert_eq!(&rebuilt[..383], max.bytes());
    // a plan for 71 events never exists
    let cmd = WriteCommand::SetMacro { slot: 0, events: ev(71) };
    assert!(plan_write(&cmd, &Default::default()).is_err());
    assert!(cmd.static_guard(&Default::default()).is_err());
}

#[test]
fn macro_frame_builders_refuse_bad_geometry() {
    assert!(WriteFrame::set_macro_chunk(12, 0, &[0]).is_err(), "slot out of range");
    assert!(WriteFrame::set_macro_chunk(0, 5, &[0]).is_err(), "unaligned");
    assert!(WriteFrame::set_macro_chunk(0, 0, &[]).is_err());
    assert!(WriteFrame::set_macro_chunk(0, 0, &[0; 11]).is_err());
    assert!(WriteFrame::set_macro_chunk(0, 380, &[0; 5]).is_err(), "crosses into the next slot");
    assert!(WriteFrame::set_macro_chunk(0, 380, &[0; 4]).is_ok());
    assert!(WriteFrame::set_macro_chunk(0, 384, &[0]).is_err());
    assert!(WriteFrame::set_eeprom(EepromBlock::MacroData { slot: 0, off: 0, len: 10 }, &[0; 10]).is_err());
    let f = WriteFrame::set_macro_chunk(1, 30, &[0xFF; 10]).unwrap();
    let b = f.bytes();
    assert_eq!((b[1], b[3], b[4], b[5]), (0x07, 0x04, 0x9E, 10)); // 0x0480 + 30 = 0x049E
    assert_eq!((b.iter().skip(1).map(|&x| x as u32).sum::<u32>() + 8) & 0xFF, 0x55, "frame checksum");
    assert!(WriteFrame::set_button_macro(6, 0, MacroMode::StopOnRelease).is_err());
    assert!(WriteFrame::set_button_macro(0, 12, MacroMode::StopOnRelease).is_err());
    let f = WriteFrame::set_button_macro(3, 2, MacroMode::RepeatUntilNextPress).unwrap();
    let b = f.bytes();
    assert_eq!(&b[1..9], &[0x07, 0, 0, 0x6C, 4, 6, 2, 0xFD]); // op, addr 0x006C, len 4, [6, 2, 0xFD, ..]
    assert_eq!(b[9], crate::proto::triple_crc(6, 2, 0xFD));
}

#[test]
fn macro_data_queries_are_get_frames() {
    let q = Query::Eeprom(EepromBlock::MacroData { slot: 11, off: 374, len: 10 });
    let f = q.frame();
    assert_eq!(f[1], 0x08);
    assert_eq!(f.iter().map(|&b| b as u32).sum::<u32>() & 0xFF, 0x55);
    let r = std::panic::catch_unwind(|| Query::Eeprom(EepromBlock::MacroData { slot: 0, off: 380, len: 10 }).frame());
    assert!(r.is_err(), "a read crossing the slot boundary must not be built");
}

// ------------------------------------------------------------ full read

#[test]
fn full_read_decodes_header_count_events_and_checksum() {
    let d = dev();
    let mut l = link(&d);
    let m = read_macro(l.as_mut(), 2).unwrap();
    assert!(m.header_ok);
    assert_eq!(m.header, macros::HEADER.to_vec());
    assert_eq!(m.count, 6);
    assert_eq!(m.state, MacroState::Valid);
    assert_eq!(m.events.len(), 6);
    assert_eq!(m.events[0], MacroEvent::modifier(Edge::Down, 0x01, 10));
    assert_eq!(m.events[1], MacroEvent::key(Edge::Down, 0x06, 10));
    assert_eq!(m.events[5], MacroEvent::mouse(Edge::Up, 1, 10));
    // 3 header chunks + header tail/count + ceil(31/10) = 4 event chunks
    assert_eq!(d.lock().unwrap().requests, 3 + 1 + 4);
    assert!(d.lock().unwrap().writes.is_empty(), "reading never writes");
}

#[test]
fn full_read_handles_odd_counts_and_empty_slots() {
    let d = dev();
    // 3 events: 5*3+1 = 16 bytes -> chunks of 10 + 6 (no garbage trailing event)
    let ev = vec![MacroEvent::key(Edge::Down, 4, 7), MacroEvent::key(Edge::Up, 4, 7), MacroEvent::mouse(Edge::Down, 8, 9)];
    let img = MacroImage::from_events(&ev).unwrap();
    let b = macro_base(5) as usize;
    d.lock().unwrap().eeprom[b..b + img.bytes().len()].copy_from_slice(img.bytes());
    let mut l = link(&d);
    let m = read_macro(l.as_mut(), 5).unwrap();
    assert_eq!(m.events, ev);
    // empty slot (factory count 0) and a hardware-style 0xFF count: header + count only
    for (slot, raw) in [(0u8, 0u8), (1, 0xFF)] {
        d.lock().unwrap().eeprom[macro_base(slot) as usize + 31] = raw;
        let before = d.lock().unwrap().requests;
        let m = read_macro(l.as_mut(), slot).unwrap();
        assert_eq!((m.state, m.count, m.events.len()), (MacroState::Empty, raw, 0));
        assert_eq!(d.lock().unwrap().requests - before, 4);
    }
}

#[test]
fn full_read_reports_a_bad_checksum_but_still_shows_the_events() {
    let d = dev();
    let b = macro_base(2) as usize;
    d.lock().unwrap().eeprom[b + 32 + 30] ^= 0xFF; // checksum byte of the 6-event demo macro
    let mut l = link(&d);
    let m = read_macro(l.as_mut(), 2).unwrap();
    assert!(matches!(m.state, MacroState::BadChecksum { .. }));
    assert_eq!(m.events.len(), 6);
}

#[test]
fn full_read_flags_a_foreign_header_and_stops_when_the_mouse_is_silent() {
    let d = dev();
    d.lock().unwrap().eeprom[macro_base(2) as usize + 3] = 0x00;
    let mut l = link(&d);
    assert!(!read_macro(l.as_mut(), 2).unwrap().header_ok);
    // asleep mouse: an error, not a half-decoded slot
    d.lock().unwrap().mute_mouse_after = Some(0);
    assert!(read_macro(l.as_mut(), 2).is_err());
    assert!(read_macro(l.as_mut(), 12).is_err(), "slot out of range");
}

#[test]
fn backend_read_macro_slot_is_read_only() {
    let d = dev();
    let mut b = backend(false, &d);
    let m: MacroSlotRead = b.read_macro_slot(2).unwrap();
    assert_eq!(m.events.len(), 6);
    assert!(d.lock().unwrap().writes.is_empty());
}

// ------------------------------------------------------------ write + verify

fn snap(b: &mut DemoBackend) -> crate::Snapshot {
    b.read_snapshot().unwrap()
}

#[test]
fn dry_run_macro_write_plans_but_sends_nothing() {
    let d = dev();
    let mut b = backend(false, &d);
    let s = snap(&mut b);
    let before = slot_bytes(&d, 4, 100);
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: sample() }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::DryRun);
    assert!(!r.frames.is_empty());
    assert!(d.lock().unwrap().writes.is_empty());
    assert_eq!(slot_bytes(&d, 4, 100), before);
    let r = b.write(&WriteCommand::ClearMacro { slot: 2 }, &s).unwrap();
    assert_eq!((r.outcome, r.frames.len()), (WriteOutcome::DryRun, 1));
    assert!(d.lock().unwrap().writes.is_empty());
}

#[test]
fn live_macro_write_is_chunked_ordered_and_verified() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let ev = sample();
    let img = MacroImage::from_events(&ev).unwrap();
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: ev.clone() }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(r.failed_blocks(), 0);
    // device holds exactly the image
    assert_eq!(slot_bytes(&d, 4, img.bytes().len()), img.bytes());
    // frames: invalidate + one per chunk; invalidate first, the count chunk (commit) last
    let chunks = img.chunks();
    let w = d.lock().unwrap().writes.clone();
    assert_eq!(w.len(), chunks.len() + 1);
    let addr = |f: &[u8; 17]| u16::from_be_bytes([f[3], f[4]]);
    let base = macro_base(4);
    assert_eq!(addr(&w[0]), base + 30);
    assert_eq!(w[0][5], 10); // len
    assert_eq!(w[0][7], 0xFF, "count byte (data[1]) invalidated first");
    assert_eq!(addr(w.last().unwrap()), base + 30);
    assert_eq!(w.last().unwrap()[7], ev.len() as u8, "count committed last");
    assert!(w.iter().all(|f| f[1] == 0x07 && addr(f) >= base && (addr(f) - base).is_multiple_of(10) && addr(f) < base + 384));
    // other slots untouched
    assert_eq!(slot_bytes(&d, 2, 33 + 30), FakeDevice::demo().eeprom[macro_base(2) as usize..][..63].to_vec());
    // report carries the decoded slot, and reading it back agrees
    let mr = r.macro_read.unwrap();
    assert_eq!(mr.events, ev);
    let mut l = link(&d);
    assert_eq!(read_macro(l.as_mut(), 4).unwrap().events, ev);
}

#[test]
fn live_macro_write_of_a_full_70_event_slot_stays_inside_the_slot() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let ev = vec![MacroEvent::key(Edge::Down, 4, 3); 70];
    // the next slot's first bytes must survive
    let next = slot_bytes(&d, 5, 16);
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: ev.clone() }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    assert_eq!(slot_bytes(&d, 5, 16), next);
    let mut l = link(&d);
    assert_eq!(read_macro(l.as_mut(), 4).unwrap().events, ev);
}

#[test]
fn rewriting_identical_content_is_a_noop() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let cmd = WriteCommand::SetMacro { slot: 4, events: sample() };
    assert_eq!(b.write(&cmd, &s).unwrap().outcome, WriteOutcome::Verified);
    let n = d.lock().unwrap().writes.len();
    let r = b.write(&cmd, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::NoOp);
    assert_eq!(d.lock().unwrap().writes.len(), n, "nothing sent the second time");
}

#[test]
fn macro_write_detects_a_chunk_that_does_not_stick() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    // the chunk at offset 40 (event bytes; a fresh slot holds 0xFF there) is acknowledged but never stored
    d.lock().unwrap().ignore_writes_at.push(macro_base(4) + 40);
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: sample() }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)), "{:?}", r.outcome);
    assert_eq!(r.failed_blocks(), 1);
    assert!(r.block_lines().iter().any(|l| l.contains("denenmedi")), "later chunks are not attempted");
    assert!(r.macro_read.is_none());
    // the count is not committed: the slot reads empty, not half-valid
    assert_eq!(slot_bytes(&d, 4, 32)[31], 0xFF);
}

#[test]
fn macro_write_refuses_when_slot_zero_header_is_not_the_verified_one() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    d.lock().unwrap().eeprom[macro_base(0) as usize + 2] = 0x07;
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: sample() }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(d.lock().unwrap().writes.is_empty());
}

#[test]
fn macro_write_aborts_when_offline_and_rejects_invalid_events_before_any_traffic() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let bad = vec![MacroEvent::mouse(Edge::Down, 3, 1)];
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: bad }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(d.lock().unwrap().writes.is_empty());
    d.lock().unwrap().online = false;
    let r = b.write(&WriteCommand::SetMacro { slot: 4, events: sample() }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(d.lock().unwrap().writes.is_empty());
}

// ------------------------------------------------------------ clear

#[test]
fn clear_writes_one_count_chunk_and_verifies_empty() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let before = slot_bytes(&d, 2, 30);
    let r = b.write(&WriteCommand::ClearMacro { slot: 2 }, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    let w = d.lock().unwrap().writes.clone();
    assert_eq!(w.len(), 1, "a single 10-byte chunk");
    assert_eq!(slot_bytes(&d, 2, 30), before, "header bytes before the chunk are untouched");
    assert_eq!(slot_bytes(&d, 2, 40)[30..], [0xFF; 10]);
    let mut l = link(&d);
    let m = read_macro(l.as_mut(), 2).unwrap();
    assert_eq!((m.state, m.count), (MacroState::Empty, 0xFF));
    assert!(r.macro_read.unwrap().events.is_empty());
    // clearing an already empty slot sends nothing
    let n = d.lock().unwrap().writes.len();
    assert_eq!(b.write(&WriteCommand::ClearMacro { slot: 2 }, &s).unwrap().outcome, WriteOutcome::NoOp);
    assert_eq!(b.write(&WriteCommand::ClearMacro { slot: 7 }, &s).unwrap().outcome, WriteOutcome::NoOp);
    assert_eq!(d.lock().unwrap().writes.len(), n);
}

#[test]
fn clear_detects_a_write_that_does_not_stick() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    d.lock().unwrap().ignore_writes_at.push(macro_base(2) + 30);
    let r = b.write(&WriteCommand::ClearMacro { slot: 2 }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Mismatch(_)));
}

// ------------------------------------------------------------ bind to button

#[test]
fn bind_macro_writes_class_6_slot_and_verifies_the_pair() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    let cmd = WriteCommand::BindMacro { button: 4, macro_slot: 2, mode: MacroMode::RepeatUntilAnyPress };
    assert!(!cmd.is_noop(&s));
    let r = b.write(&cmd, &s).unwrap();
    assert_eq!(r.outcome, WriteOutcome::Verified, "{:?}", r.log);
    let w = d.lock().unwrap().writes.clone();
    assert_eq!(w.len(), 1);
    assert_eq!(&w[0][1..9], &[0x07, 0, 0, 0x70, 4, 6, 2, 0xFF]); // op, addr 0x0070, len 4, [6, 2, 0xFF, ..]
    let sn = r.snapshot.unwrap();
    let k = sn.buttons[4].unwrap();
    assert_eq!((k.class, k.v1, k.v2, k.crc_ok), (6, 2, 0xFF, true));
    assert!(crate::buttons::describe(&k).starts_with("Makro 3"));
    // the sibling slot and the other pairs are unchanged
    assert_eq!(sn.buttons[5], s.buttons[5]);
    assert!(cmd.is_noop(&sn));
}

#[test]
fn bind_macro_refuses_empty_slots_and_the_sole_left_click() {
    let d = dev();
    let mut b = backend(true, &d);
    let s = snap(&mut b);
    // slot 3 is empty: refused on the device, nothing written
    let r = b.write(&WriteCommand::BindMacro { button: 4, macro_slot: 3, mode: MacroMode::StopOnRelease }, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)), "{:?}", r.outcome);
    assert!(d.lock().unwrap().writes.is_empty());
    // button 0 is the only Left Click
    let cmd = WriteCommand::BindMacro { button: 0, macro_slot: 2, mode: MacroMode::StopOnRelease };
    assert!(cmd.static_guard(&s).is_err());
    assert!(plan_write(&cmd, &s).is_err());
    let r = b.write(&cmd, &s).unwrap();
    assert!(matches!(r.outcome, WriteOutcome::Aborted(_)));
    assert!(d.lock().unwrap().writes.is_empty());
    // out-of-range indexes
    assert!(WriteCommand::BindMacro { button: 6, macro_slot: 2, mode: MacroMode::StopOnRelease }.static_guard(&s).is_err());
    assert!(WriteCommand::BindMacro { button: 2, macro_slot: 12, mode: MacroMode::StopOnRelease }.static_guard(&s).is_err());
}

#[test]
fn bind_macro_dry_run_plans_one_frame() {
    let d = dev();
    let mut b = backend(false, &d);
    let s = snap(&mut b);
    let r = b.write(&WriteCommand::BindMacro { button: 3, macro_slot: 2, mode: MacroMode::StopOnRelease }, &s).unwrap();
    assert_eq!((r.outcome, r.frames.len()), (WriteOutcome::DryRun, 1));
    assert!(d.lock().unwrap().writes.is_empty());
}

#[test]
fn macro_mode_codes() {
    assert_eq!(MacroMode::StopOnRelease.code(), 0xFE);
    assert_eq!(MacroMode::RepeatUntilNextPress.code(), 0xFD);
    assert_eq!(MacroMode::RepeatUntilAnyPress.code(), 0xFF);
    assert_eq!(MacroMode::from_code(5), None);
}

#[test]
fn key_names_round_trip() {
    for u in 0x04..=0xDFu8 {
        let n = macros::key_name(u);
        assert_eq!(macros::parse_key(&n), Some(u), "{u:#04x} {n}");
    }
    assert_eq!(macros::parse_key("f12"), Some(69));
    assert_eq!(macros::parse_key("enter"), Some(40));
    assert_eq!(macros::parse_key("nonsense"), None);
    assert_eq!(macros::parse_modifier("ctrl"), Some(1));
    assert_eq!(macros::parse_mouse("Sağ"), Some(2));
    assert_eq!(macros::parse_media("ses +"), Some(0xE9));
    assert_eq!(macros::parse_scroll("aşağı"), Some(0xFF));
}
