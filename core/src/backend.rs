//! Device backends.
//!
//! * [`ReadOnlyBackend`] (default): live reads; `write` is a dry run that only
//!   plans and logs the frames.
//! * [`ReadWriteBackend`] (opt-in): live reads and real SetEEPROM (0x07) /
//!   SetCurrentConfig (0x0F) writes, each followed by a read-back that must
//!   match byte for byte. State is only ever updated from read-backs.
//! * [`DemoBackend`]: the same engine on an in-memory simulated device.
//!
//! Every write path first applies the no-op guard ([`WriteCommand::is_noop`]):
//! if the device already holds the requested value, nothing is sent.

use crate::buttons::{self, ButtonAction, BUTTON_COUNT};
use crate::decode::{self, Battery, CidMid, DpiLight, DpiLightMode, DpiSlot, FunctionBlock, KeySlot, Lod, RateDpi, Rgb, SensorPerf};
use crate::discover::ConnectionKind;
use crate::dpi::{self, Sensor};
use crate::macros::{self, MacroEvent, MacroImage, MacroMode};
use crate::link::{ok, Connector, FakeConnector, FakeDevice, HidrawConnector, Link, Payload};
use crate::profile::{self, ProfileSettings};
use crate::proto::{hex, pair_crc, EepromBlock, Query, WriteFrame, MACRO_SLOTS, MAX_PROFILES};
use std::fmt;
use std::mem::Discriminant;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MAX_STAGES: usize = 8;

#[derive(Debug, Clone)]
pub enum BackendError {
    /// No hidraw node for 373B:1085 or 3554:F58F with the 0xFF04/0x02 collection.
    NotFound,
    /// The node exists but cannot be opened read/write.
    Permission { path: PathBuf, detail: String },
    Io(String),
    /// A write needs data that has not been read yet.
    NeedsSnapshot(&'static str),
    Invalid(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::NotFound => write!(f, "no 373B:1085 dongle or 3554:F58F wired mouse found"),
            BackendError::Permission { path, detail } => write!(f, "cannot open {}: {detail}", path.display()),
            BackendError::Io(e) => write!(f, "I/O error: {e}"),
            BackendError::NeedsSnapshot(what) => write!(f, "read the device first ({what} unknown)"),
            BackendError::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BackendError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stage {
    pub raw: DpiSlot,
    pub x_dpi: Option<u32>,
    pub y_dpi: Option<u32>,
    pub color: Option<Rgb>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub dongle_path: PathBuf,
    pub dongle_name: String,
    pub connection: Option<ConnectionKind>,
    /// None = dongle did not answer the online query
    pub online: Option<bool>,
    pub cid_mid: Option<CidMid>,
    pub sensor: Option<Sensor>,
    pub model: Option<String>,
    pub mouse_fw: Option<String>,
    /// None also when the dongle answers with status Fail (observed)
    pub dongle_fw: Option<String>,
    pub battery: Option<Battery>,
    pub profile: Option<u8>,
    pub rate_dpi: Option<RateDpi>,
    /// all 8 hardware slots (raw), regardless of the configured stage count
    pub stages: Vec<Stage>,
    pub lod: Option<Lod>,
    pub function: Option<FunctionBlock>,
    pub sensor_perf: Option<SensorPerf>,
    /// DPI indicator lighting block 0x004C (None = not read)
    pub dpi_light: Option<DpiLight>,
    /// the six button slots in wire order (None = not read)
    pub buttons: [Option<KeySlot>; BUTTON_COUNT],
    /// TX/RX hex log of this read
    pub log: Vec<String>,
}

impl Snapshot {
    pub fn sensor(&self) -> Sensor {
        self.sensor.unwrap_or(Sensor::Unknown)
    }
}

/// Settings changes the UI can request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteCommand {
    SetReportRate(u16),
    SetStageCount(u8),
    /// 0-based
    SetActiveStage(u8),
    SetStageDpi { index: u8, x: u32, y: u32 },
    /// raw LOD code: 1 = 1 mm, 2 = 2 mm, 3 = 0.7 mm
    SetLod(u8),
    SetDebounce(u8),
    /// UI value (raw * 10)
    SetSleep(u16),
    /// Sensor model byte of the 0xB5 block (PROTOCOL.md §5.5): 0 = Base ("Temel Mod"),
    /// 1 = Athletics (competitive firmware). 2..=4 are refused (need remote data, no 2,31 entry).
    SetSensorModel(u8),
    SetMotionSync(bool),
    SetAngleSnap(bool),
    SetRipple(bool),
    /// 0-based
    SetProfile(u8),
    /// DPI stage LED colour (0-based stage, 0..=7)
    SetDpiColor { index: u8, r: u8, g: u8, b: u8 },
    /// DPI indicator lighting (0x004C): Off / steady / breathing. Read-modify-write; brightness and speed stay as read.
    SetDpiLight(DpiLightMode),
    /// Remap one button slot (0..=5, wire order, see [`crate::buttons::SLOT_NAMES`])
    SetButton { slot: u8, action: ButtonAction },
    /// Bring the ACTIVE profile to these settings, writing only the blocks that differ.
    ApplyProfile(Box<ProfileSettings>),
    /// Write a whole macro slot (0-based) from these events, then read every chunk
    /// back (PROTOCOL.md §6.4). Needs 1..=70 writable events.
    SetMacro { slot: u8, events: Vec<MacroEvent> },
    /// Empty a macro slot: its count byte becomes 0xFF (how empty slots read on hardware).
    ClearMacro { slot: u8 },
    /// Bind an onboard macro to a button: `[6, macro_slot, mode]` (0-based macro index).
    /// Refused for the sole Left Click button and for an empty macro slot.
    BindMacro { button: u8, macro_slot: u8, mode: MacroMode },
    /// Copy these settings into another onboard profile: switch to `target`
    /// (verified), write only the blocks that differ there (each verified),
    /// then switch back to the profile that was active (verified).
    CopyToProfile { target: u8, settings: Box<ProfileSettings> },
}

/// Identifies "the same setting" for debouncing/deduplication.
pub type CommandKey = (Discriminant<WriteCommand>, u8);

impl WriteCommand {
    pub fn key(&self) -> CommandKey {
        let idx = match self {
            WriteCommand::SetStageDpi { index, .. } | WriteCommand::SetDpiColor { index, .. } => *index,
            WriteCommand::SetButton { slot, .. } => *slot,
            WriteCommand::SetMacro { slot, .. } | WriteCommand::ClearMacro { slot } => *slot,
            WriteCommand::BindMacro { button, .. } => *button,
            WriteCommand::CopyToProfile { target, .. } => *target,
            _ => 0,
        };
        (std::mem::discriminant(self), idx)
    }

    /// True for the two commands that rewrite macro slot memory.
    pub fn is_macro_write(&self) -> bool {
        matches!(self, WriteCommand::SetMacro { .. } | WriteCommand::ClearMacro { .. })
    }

    /// True when the device state in `s` already equals the request, so no
    /// frame must be sent. Unknown state is never a no-op.
    pub fn is_noop(&self, s: &Snapshot) -> bool {
        let rd = s.rate_dpi;
        let f = s.function;
        match *self {
            WriteCommand::SetReportRate(hz) => rd.and_then(|r| r.report_rate_hz()) == Some(hz),
            WriteCommand::SetStageCount(n) => rd.map(|r| r.stage_count) == Some(n),
            WriteCommand::SetActiveStage(i) => rd.map(|r| r.active_stage) == Some(i),
            WriteCommand::SetStageDpi { index, x, y } => {
                let Some(st) = s.stages.get(index as usize) else { return false };
                st.raw.crc_ok && dpi::encode(s.sensor(), x, y) == Some((st.raw.x, st.raw.y, st.raw.ex))
            }
            WriteCommand::SetLod(raw) => s.lod.map(|l| l.raw) == Some(raw),
            WriteCommand::SetDebounce(ms) => f.map(|f| f.debounce_ms) == Some(ms),
            WriteCommand::SetSleep(ui) => {
                let raw = (ui / 10) as u8;
                f.map(|f| f.sleep_raw) == Some(raw)
                    && s.sensor_perf.map(|p| (p.sleep_enabled, p.sleep_raw)) == Some((1, raw))
            }
            WriteCommand::SetSensorModel(m) => s.sensor_perf.map(|p| p.sensor_model) == Some(m),
            WriteCommand::SetMotionSync(on) => f.map(|f| f.motion_sync) == Some(on as u8),
            WriteCommand::SetAngleSnap(on) => f.map(|f| f.linear_correction) == Some(on as u8),
            WriteCommand::SetRipple(on) => f.map(|f| f.ripple_control) == Some(on as u8),
            WriteCommand::SetProfile(i) => s.profile == Some(i),
            WriteCommand::SetDpiLight(m) => s.dpi_light.is_some_and(|l| l.verify().is_ok() && l.effect() == Some(m)),
            WriteCommand::SetDpiColor { index, r, g, b } => {
                s.stages.get(index as usize).and_then(|st| st.color).is_some_and(|c| c.crc_ok && (c.r, c.g, c.b) == (r, g, b))
            }
            WriteCommand::SetButton { slot, action } => {
                let [c, v1, v2] = action.to_raw();
                s.buttons.get(slot as usize).copied().flatten().is_some_and(|k| k.crc_ok && (k.class, k.v1, k.v2) == (c, v1, v2))
            }
            WriteCommand::ApplyProfile(ref p) => profile::plan_profile(p, s, true).is_ok_and(|f| f.is_empty()),
            // macro slot contents are not part of the snapshot: the engine checks them on the device
            WriteCommand::SetMacro { .. } | WriteCommand::ClearMacro { .. } => false,
            WriteCommand::BindMacro { button, macro_slot, mode } => s
                .buttons
                .get(button as usize)
                .copied()
                .flatten()
                .is_some_and(|k| k.crc_ok && (k.class, k.v1, k.v2) == (6, macro_slot, mode.code())),
            // a copy always switches profiles, so it is never a no-op
            WriteCommand::CopyToProfile { .. } => false,
        }
    }

    /// Checks that need no device traffic and can run on the UI thread before
    /// anything is queued. Only the Left Click protection lives here; it is
    /// checked again on fresh data inside [`plan_write`].
    pub fn static_guard(&self, s: &Snapshot) -> Result<(), String> {
        match *self {
            WriteCommand::SetButton { slot, action } if (slot as usize) < BUTTON_COUNT && s.buttons.iter().all(|b| b.is_some()) => {
                buttons::left_click_guard(&s.buttons, slot as usize, action)
            }
            WriteCommand::SetMacro { slot, ref events } => {
                macro_slot_ok(slot)?;
                MacroImage::from_events(events).map(|_| ())
            }
            WriteCommand::ClearMacro { slot } => macro_slot_ok(slot),
            WriteCommand::BindMacro { button, macro_slot, .. } => {
                macro_slot_ok(macro_slot)?;
                if button as usize >= BUTTON_COUNT {
                    return Err(format!("button slot {button} out of range 0..=5"));
                }
                if s.buttons.iter().all(|b| b.is_some()) {
                    // a macro is never Left Click, so any other action stands in for it
                    buttons::left_click_guard(&s.buttons, button as usize, ButtonAction::Disabled)?;
                }
                Ok(())
            }
            WriteCommand::ApplyProfile(ref p) | WriteCommand::CopyToProfile { settings: ref p, .. } => {
                if let WriteCommand::CopyToProfile { target, .. } = *self {
                    if target >= MAX_PROFILES {
                        return Err(format!("profile {target} out of 0..{MAX_PROFILES}"));
                    }
                    if s.profile == Some(target) {
                        return Err("the target is the active profile; use Apply instead of Copy".into());
                    }
                }
                let e = p.validate(s.sensor());
                if e.is_empty() {
                    Ok(())
                } else {
                    Err(e.join("; "))
                }
            }
            _ => Ok(()),
        }
    }

    /// Get queries that refresh exactly the state this command rewrites.
    pub fn fresh_reads(&self) -> Vec<Query> {
        use EepromBlock::*;
        match *self {
            WriteCommand::SetReportRate(_) | WriteCommand::SetStageCount(_) | WriteCommand::SetActiveStage(_) => {
                vec![Query::Eeprom(RateDpi)]
            }
            WriteCommand::SetStageDpi { index, .. } => vec![Query::Eeprom(DpiSlots(index.min(7) / 2))],
            WriteCommand::SetLod(_) => vec![Query::Eeprom(Lod)],
            WriteCommand::SetDebounce(_)
            | WriteCommand::SetMotionSync(_)
            | WriteCommand::SetAngleSnap(_)
            | WriteCommand::SetRipple(_) => vec![Query::Eeprom(FunctionBlock)],
            WriteCommand::SetSleep(_) => vec![Query::Eeprom(FunctionBlock), Query::Eeprom(SensorPerf)],
            WriteCommand::SetSensorModel(_) => vec![Query::Eeprom(SensorPerf)],
            WriteCommand::SetProfile(_) => vec![Query::CurrentProfile],
            WriteCommand::SetDpiColor { index, .. } => vec![Query::Eeprom(DpiColors(index.min(7) / 2))],
            WriteCommand::SetDpiLight(_) => vec![Query::Eeprom(EepromBlock::DpiLight)],
            // all three: the Left Click guard looks at every slot
            WriteCommand::SetButton { .. } => (0..3).map(|n| Query::Eeprom(Buttons(n))).collect(),
            WriteCommand::ApplyProfile(_) => profile::profile_queries(),
            // the engine reads the macro slot itself
            WriteCommand::SetMacro { .. } | WriteCommand::ClearMacro { .. } => vec![],
            WriteCommand::BindMacro { .. } => (0..3).map(|n| Query::Eeprom(Buttons(n))).collect(),
            // read from the target profile after the switch, inside write_copy
            WriteCommand::CopyToProfile { .. } => vec![Query::CurrentProfile],
        }
    }
}

fn macro_slot_ok(slot: u8) -> Result<(), String> {
    if slot >= MACRO_SLOTS {
        return Err(format!("macro slot {slot} out of 0..{MACRO_SLOTS}"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PlannedFrame {
    pub description: String,
    pub frame: WriteFrame,
    /// Get query whose reply must contain `expected` at payload bytes 5..
    pub verify: Query,
    pub expected: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Device already had the value; nothing sent.
    NoOp,
    /// Planned and logged only.
    DryRun,
    /// Written and confirmed by read-back.
    Verified,
    /// Written, but the read-back differs (or the device rejected it).
    Mismatch(String),
    /// Nothing written (mouse offline, re-read failed, validation refused, …).
    Aborted(String),
}

/// Result of one planned frame in a multi-block write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockStatus {
    /// Written and confirmed by byte-exact read-back.
    Verified,
    /// Sent (or attempted) but not confirmed, or the device refused it.
    Failed(String),
    /// Not sent because an earlier step failed.
    NotAttempted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockResult {
    pub what: String,
    pub status: BlockStatus,
}

#[derive(Debug, Clone)]
pub struct WriteReport {
    pub command: WriteCommand,
    pub outcome: WriteOutcome,
    pub frames: Vec<PlannedFrame>,
    /// Per-frame outcome of a live write, in order (empty for dry runs / no-ops).
    pub blocks: Vec<BlockResult>,
    pub log: Vec<String>,
    /// Device state after the operation, built only from read-backs.
    /// None for dry runs (state unchanged).
    pub snapshot: Option<Snapshot>,
    /// Macro slot as it now reads on the device, after a verified (or no-op)
    /// SetMacro / ClearMacro. None otherwise.
    pub macro_read: Option<MacroSlotRead>,
}

impl WriteReport {
    /// One line per block: "ok", "FAILED" or "not attempted".
    pub fn block_lines(&self) -> Vec<String> {
        self.blocks
            .iter()
            .map(|b| match &b.status {
                BlockStatus::Verified => format!("✓ doğrulandı  {}", b.what),
                BlockStatus::Failed(why) => format!("✗ BAŞARISIZ  {}: {why}", b.what),
                BlockStatus::NotAttempted => format!("– denenmedi  {}", b.what),
            })
            .collect()
    }
    pub fn failed_blocks(&self) -> usize {
        self.blocks.iter().filter(|b| matches!(b.status, BlockStatus::Failed(_))).count()
    }
    pub fn verified_blocks(&self) -> usize {
        self.blocks.iter().filter(|b| b.status == BlockStatus::Verified).count()
    }
}

/// Cheap link state: 1–2 queries (online, then current profile if online).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    pub path: PathBuf,
    pub online: bool,
    /// 0-based; None when offline or not answered
    pub profile: Option<u8>,
}

pub trait DeviceBackend: Send {
    /// Live read of everything the UI shows.
    fn read_snapshot(&mut self) -> Result<Snapshot, BackendError>;
    /// Online flag + current onboard profile only (for the auto-switch daemon).
    fn status(&mut self) -> Result<LinkStatus, BackendError>;
    /// Apply a settings change (dry-run or live, see [`Self::writes_enabled`]).
    fn write(&mut self, cmd: &WriteCommand, current: &Snapshot) -> Result<WriteReport, BackendError>;
    fn writes_enabled(&self) -> bool;
    /// On-demand, read-only survey of the onboard macro slots (PROTOCOL.md §6.4).
    /// Not part of the normal read: it costs 13 mouse-side queries.
    fn read_macros(&mut self) -> Result<MacroSurvey, BackendError> {
        Err(BackendError::Invalid("macro survey not supported by this backend".into()))
    }
    /// On-demand, read-only full read of ONE macro slot: header, count, events and
    /// checksum (4 + ceil((5·count+1)/10) queries).
    fn read_macro_slot(&mut self, _slot: u8) -> Result<MacroSlotRead, BackendError> {
        Err(BackendError::Invalid("macro read not supported by this backend".into()))
    }
}

/// Expected first 10 bytes of every macro slot: `08`, `02`×8, `FF` (PROTOCOL.md §6.4).
pub const MACRO_HEADER_EXPECTED: [u8; 10] = [0x08, 2, 2, 2, 2, 2, 2, 2, 2, 0xFF];

/// Longest macro ATK HUB accepts when reading (`count > 70` is treated as empty).
pub const MACRO_MAX_EVENTS: u8 = 70;

/// What one macro slot holds, from its count byte only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroSlot {
    /// The mouse did not answer for this slot.
    Unread,
    /// Count 0, or outside 1..=70 (ATK HUB treats both as empty).
    Empty { raw: u8 },
    /// 1..=70 events recorded.
    Events(u8),
}

impl MacroSlot {
    pub fn from_count(raw: u8) -> Self {
        if (1..=MACRO_MAX_EVENTS).contains(&raw) {
            MacroSlot::Events(raw)
        } else {
            MacroSlot::Empty { raw }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MacroSurvey {
    pub slots: [Option<MacroSlot>; MACRO_SLOTS as usize],
    /// First 10 bytes of slot 0, if answered.
    pub header0: Option<[u8; 10]>,
    pub log: Vec<String>,
}

/// Verdict on one fully read macro slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroState {
    /// count outside 1..=70
    Empty,
    /// checksum matches
    Valid,
    /// events were read but the stored checksum disagrees
    BadChecksum { stored: u8, expected: u8 },
}

/// One macro slot read in full (PROTOCOL.md §6.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroSlotRead {
    pub slot: u8,
    /// the 31 header bytes as read (empty if not read)
    pub header: Vec<u8>,
    /// header equals `08 02×8 FF×22`
    pub header_ok: bool,
    /// raw count byte
    pub count: u8,
    pub state: MacroState,
    /// decoded events (empty for an empty slot)
    pub events: Vec<MacroEvent>,
    pub log: Vec<String>,
}

impl MacroSlotRead {
    /// The slot as it reads after `image` was written and verified byte for byte.
    fn from_image(slot: u8, image: &MacroImage) -> Self {
        Self {
            slot,
            header: macros::HEADER.to_vec(),
            header_ok: true,
            count: image.count(),
            state: MacroState::Valid,
            events: image.events(),
            log: Vec::new(),
        }
    }
    /// The slot as it reads after a verified clear.
    fn cleared(slot: u8) -> Self {
        Self { slot, header: Vec::new(), header_ok: true, count: 0xFF, state: MacroState::Empty, events: Vec::new(), log: Vec::new() }
    }
}

impl MacroSurvey {
    /// `Some(true)` when slot 0's header equals [`MACRO_HEADER_EXPECTED`].
    pub fn header_matches(&self) -> Option<bool> {
        self.header0.map(|h| h == MACRO_HEADER_EXPECTED)
    }
}

// ---------------------------------------------------------------- reading

/// Decode one successful reply into the snapshot.
pub fn apply_reply(s: &mut Snapshot, q: Query, p: &Payload) {
    if s.stages.len() < MAX_STAGES {
        s.stages.resize(MAX_STAGES, Stage::default());
    }
    match q {
        Query::WirelessOnline => s.online = Some(decode::online(p).online),
        Query::DongleVersion => s.dongle_fw = Some(decode::version(p).text()),
        Query::CidMid => {
            let c = decode::cid_mid(p);
            let (sensor, model) = dpi::sensor_for(c.cid, c.mid);
            s.cid_mid = Some(c);
            s.sensor = Some(sensor);
            s.model = Some(model.to_string());
        }
        Query::Battery => s.battery = Some(decode::battery(p)),
        Query::CurrentProfile => s.profile = Some(decode::profile(p)),
        Query::MouseVersion => s.mouse_fw = Some(decode::version(p).text()),
        Query::Eeprom(b) => match b {
            EepromBlock::RateDpi => s.rate_dpi = Some(decode::rate_dpi(p)),
            EepromBlock::Lod => s.lod = Some(decode::lod(p)),
            EepromBlock::FunctionBlock => s.function = Some(decode::function_block(p)),
            EepromBlock::SensorPerf => s.sensor_perf = Some(decode::sensor_perf(p)),
            EepromBlock::DpiLight => s.dpi_light = Some(decode::dpi_light(p)),
            EepromBlock::Buttons(n) => {
                for (k, slot) in decode::key_slots(p).into_iter().enumerate() {
                    s.buttons[(2 * n as usize + k).min(BUTTON_COUNT - 1)] = Some(slot);
                }
            }
            EepromBlock::ButtonSlot(_) => {} // write-only block, never queried
            EepromBlock::MacroHeader(_) | EepromBlock::MacroCount(_) | EepromBlock::MacroData { .. } => {} // read on demand (`read_macros`, `read_macro`)
            EepromBlock::DpiSlots(n) => {
                let sensor = s.sensor();
                for (k, slot) in decode::dpi_slots(p).into_iter().enumerate() {
                    let st = &mut s.stages[(2 * n as usize + k).min(MAX_STAGES - 1)];
                    st.raw = slot;
                    let d = dpi::decode(sensor, slot.x, slot.y, slot.ex);
                    st.x_dpi = d.map(|v| v.0);
                    st.y_dpi = d.map(|v| v.1);
                }
            }
            EepromBlock::DpiColors(n) => {
                for (k, c) in decode::dpi_colors(p).into_iter().enumerate() {
                    s.stages[(2 * n as usize + k).min(MAX_STAGES - 1)].color = Some(c);
                }
            }
        },
    }
}

/// Consecutive unanswered mouse-side queries after which a read is abandoned.
pub const MAX_SILENT_QUERIES: u32 = 2;

fn read_all(link: &mut dyn Link, path: PathBuf, name: String) -> Result<Snapshot, BackendError> {
    let mut snap = Snapshot { dongle_path: path, dongle_name: name, connection: link.connection(), ..Default::default() };
    // Ok(true) = the device answered, Ok(false) = no reply at all.
    let mut ask = |snap: &mut Snapshot, q: Query| -> Result<bool, BackendError> {
        match link.query(q)? {
            None => Ok(false),
            Some(p) => {
                if decode::status(&p) == 0 {
                    apply_reply(snap, q, &p);
                }
                Ok(true)
            }
        }
    };
    // Dongle-side queries (answer even when the mouse is off).
    ask(&mut snap, Query::WirelessOnline)?;
    ask(&mut snap, Query::DongleVersion)?;
    let mut gave_up = false;
    if snap.online == Some(true) {
        let mut qs = vec![Query::CidMid, Query::Battery, Query::CurrentProfile, Query::MouseVersion, Query::Eeprom(EepromBlock::RateDpi)];
        for n in 0..4 {
            qs.push(Query::Eeprom(EepromBlock::DpiSlots(n)));
            qs.push(Query::Eeprom(EepromBlock::DpiColors(n)));
        }
        qs.extend([
            Query::Eeprom(EepromBlock::Lod),
            Query::Eeprom(EepromBlock::FunctionBlock),
            Query::Eeprom(EepromBlock::SensorPerf),
            Query::Eeprom(EepromBlock::DpiLight),
        ]);
        for n in 0..3 {
            qs.push(Query::Eeprom(EepromBlock::Buttons(n)));
        }
        // If the mouse stops answering (went to sleep mid-read), stop after a
        // couple of unanswered queries instead of sending the rest to a mouse
        // that is not listening (each would also wait out the full timeout).
        let mut silent = 0;
        for q in qs {
            if ask(&mut snap, q)? {
                silent = 0;
            } else {
                silent += 1;
                if silent >= MAX_SILENT_QUERIES {
                    gave_up = true;
                    break;
                }
            }
        }
    }
    snap.log = link.take_log();
    if snap.connection == Some(ConnectionKind::Wired) {
        let verdict = if snap.online.is_some() { "replied" } else { "did NOT reply" };
        snap.log.push(format!("wired mode (3554:F58F): {} {verdict}", snap.dongle_path.display()));
    }
    if gave_up {
        snap.online = Some(false);
        snap.log.push(format!("mouse stopped answering ({MAX_SILENT_QUERIES} queries in a row); read aborted, treating mouse as asleep"));
    }
    Ok(snap)
}

/// One GetEEPROM inside a macro slot; an unanswered or failed query is an error.
fn read_macro_chunk(link: &mut dyn Link, slot: u8, off: u16, len: u8) -> Result<Vec<u8>, BackendError> {
    let q = Query::Eeprom(EepromBlock::MacroData { slot, off, len });
    match ok(link.query(q)?) {
        Some(p) => Ok(p[5..5 + len as usize].to_vec()),
        None => Err(BackendError::Io(format!("mouse did not answer reading macro {} +{off} (asleep?)", slot + 1))),
    }
}

/// Read ONE macro slot in full (PROTOCOL.md §6.4): the 31 header bytes, the
/// count, `ceil((5·count + 1)/10)` reads of events + checksum. An empty slot
/// (count outside 1..=70) stops after the header and count. Read only.
pub fn read_macro(link: &mut dyn Link, slot: u8) -> Result<MacroSlotRead, BackendError> {
    if slot >= MACRO_SLOTS {
        return Err(BackendError::Invalid(format!("macro slot {slot} out of 0..{MACRO_SLOTS}")));
    }
    let mut header = Vec::with_capacity(macros::HEADER_LEN);
    for off in [0u16, 10, 20] {
        header.extend(read_macro_chunk(link, slot, off, 10)?);
    }
    let tail = read_macro_chunk(link, slot, 30, 2)?; // header byte 30 + the count byte
    header.push(tail[0]);
    let count = tail[1];
    let header_ok = header == macros::HEADER;
    let (state, events) = if !(1..=macros::MAX_EVENTS as u8).contains(&count) {
        (MacroState::Empty, Vec::new())
    } else {
        let need = count as usize * macros::EVENT_LEN + 1; // events + checksum
        let mut data = Vec::with_capacity(need);
        while data.len() < need {
            let len = (need - data.len()).min(macros::CHUNK_LEN) as u8;
            data.extend(read_macro_chunk(link, slot, (macros::EVENTS_OFFSET + data.len()) as u16, len)?);
        }
        match macros::decode_events(count, &data) {
            Ok(ev) => (MacroState::Valid, ev),
            Err(macros::MacroError::BadChecksum { stored, expected }) => {
                (MacroState::BadChecksum { stored, expected }, macros::decode_events_lossy(count, &data))
            }
            Err(e) => return Err(BackendError::Invalid(e.to_string())),
        }
    };
    Ok(MacroSlotRead { slot, header, header_ok, count, state, events, log: link.take_log() })
}

// ---------------------------------------------------------------- planning

/// Build the validated frames for `cmd` from the device state in `cur`
/// (whole blocks are rewritten, as ATK HUB does). Refuses to rewrite a block
/// whose current contents fail their check bytes.
pub fn plan_write(cmd: &WriteCommand, cur: &Snapshot) -> Result<Vec<PlannedFrame>, BackendError> {
    let frame = |block: EepromBlock, data: Vec<u8>, what: String| -> Result<PlannedFrame, BackendError> {
        let (addr, len) = block.addr_len();
        Ok(PlannedFrame {
            description: format!("SetEEPROM 0x{addr:04X} len {len}: {what}"),
            frame: WriteFrame::set_eeprom(block, &data).map_err(BackendError::Invalid)?,
            verify: Query::Eeprom(block),
            expected: data,
        })
    };
    let rate_block = |f: &dyn Fn(&mut RateDpi)| -> Result<PlannedFrame, BackendError> {
        let mut r = cur.rate_dpi.ok_or(BackendError::NeedsSnapshot("rate/DPI block"))?;
        if !r.checks_ok {
            return Err(BackendError::Invalid("rate/DPI block on device fails its check bytes; refusing to rewrite".into()));
        }
        f(&mut r);
        frame(EepromBlock::RateDpi, r.to_bytes().to_vec(), format!("{r:?}"))
    };
    let func_block = |f: &dyn Fn(&mut FunctionBlock)| -> Result<PlannedFrame, BackendError> {
        let mut b = cur.function.ok_or(BackendError::NeedsSnapshot("function block"))?;
        if !b.checks_ok {
            return Err(BackendError::Invalid("function block on device fails its check bytes; refusing to rewrite".into()));
        }
        f(&mut b);
        frame(EepromBlock::FunctionBlock, b.to_bytes().to_vec(), format!("{b:?}"))
    };

    Ok(match *cmd {
        WriteCommand::SetReportRate(hz) => {
            let code = decode::hz_to_rate_code(hz).ok_or_else(|| BackendError::Invalid(format!("unsupported rate {hz} Hz")))?;
            vec![rate_block(&|r| r.report_rate_code = code)?]
        }
        WriteCommand::SetStageCount(n) => {
            if !(1..=MAX_STAGES as u8).contains(&n) {
                return Err(BackendError::Invalid(format!("stage count {n} out of 1..=8")));
            }
            vec![rate_block(&|r| {
                r.stage_count = n;
                if r.active_stage >= n {
                    r.active_stage = n - 1;
                }
            })?]
        }
        WriteCommand::SetActiveStage(i) => {
            let count = cur.rate_dpi.map(|r| r.stage_count).ok_or(BackendError::NeedsSnapshot("stage count"))?;
            if i >= count {
                return Err(BackendError::Invalid(format!("stage {i} >= stage count {count}")));
            }
            vec![rate_block(&|r| r.active_stage = i)?]
        }
        WriteCommand::SetStageDpi { index, x, y } => {
            let idx = index as usize;
            if idx >= MAX_STAGES || cur.stages.len() < MAX_STAGES {
                return Err(BackendError::NeedsSnapshot("DPI stages"));
            }
            let sensor = cur.sensor();
            let (rx, ry, rex) = dpi::encode(sensor, x, y)
                .ok_or_else(|| BackendError::Invalid(format!("cannot encode {x}x{y} for sensor {}", sensor.name())))?;
            let pair = idx / 2;
            let mut data = vec![0u8; 8];
            for k in 0..2 {
                let slot = if 2 * pair + k == idx {
                    DpiSlot { x: rx, y: ry, ex: rex, crc_ok: true }
                } else {
                    let sib = cur.stages[2 * pair + k].raw;
                    if !sib.crc_ok {
                        return Err(BackendError::Invalid(format!(
                            "neighbouring DPI slot {} fails its check byte; refusing to rewrite the pair",
                            2 * pair + k + 1
                        )));
                    }
                    sib
                };
                data[4 * k..4 * k + 4].copy_from_slice(&slot.to_bytes());
            }
            let (sx, sy) = (dpi::snap(sensor, x), dpi::snap(sensor, y));
            vec![frame(EepromBlock::DpiSlots(pair as u8), data, format!("stage {} = {sx} x {sy} DPI", idx + 1))?]
        }
        WriteCommand::SetLod(raw) => {
            vec![frame(EepromBlock::Lod, vec![raw, pair_crc(raw)], format!("LOD {}", decode::lod_label(raw)))?]
        }
        WriteCommand::SetDebounce(ms) => vec![func_block(&|b| b.debounce_ms = ms)?],
        WriteCommand::SetMotionSync(on) => vec![func_block(&|b| b.motion_sync = on as u8)?],
        WriteCommand::SetAngleSnap(on) => vec![func_block(&|b| b.linear_correction = on as u8)?],
        WriteCommand::SetRipple(on) => vec![func_block(&|b| b.ripple_control = on as u8)?],
        WriteCommand::SetSleep(ui) => {
            let raw = u8::try_from(ui / 10).map_err(|_| BackendError::Invalid(format!("sleep {ui} too large")))?;
            // ATK HUB setMouseSleepTime: function block + sensor perf (enabled=1, same time)
            let mut perf = cur.sensor_perf.ok_or(BackendError::NeedsSnapshot("sensor perf block"))?;
            if !perf.checks_ok {
                return Err(BackendError::Invalid("sensor perf block fails its check bytes; refusing to rewrite".into()));
            }
            perf.sleep_enabled = 1;
            perf.sleep_raw = raw;
            vec![
                func_block(&|b| b.sleep_raw = raw)?,
                frame(EepromBlock::SensorPerf, perf.to_bytes().to_vec(), format!("{perf:?}"))?,
            ]
        }
        WriteCommand::SetSensorModel(m) => {
            if m > 1 {
                return Err(BackendError::Invalid(format!("sensor model {m} is not offered for 2,31 (only 0 Base / 1 Athletics)")));
            }
            let mut perf = cur.sensor_perf.ok_or(BackendError::NeedsSnapshot("sensor perf block"))?;
            if !perf.checks_ok {
                return Err(BackendError::Invalid("sensor perf block fails its check bytes; refusing to rewrite".into()));
            }
            // only byte 9 changes; enabled flag and sleep time are written back as read
            perf.sensor_model = m;
            vec![frame(EepromBlock::SensorPerf, perf.to_bytes().to_vec(), format!("{perf:?}"))?]
        }
        WriteCommand::SetDpiLight(mode) => {
            let cur_l = cur.dpi_light.ok_or(BackendError::NeedsSnapshot("DPI light block"))?;
            cur_l.verify().map_err(|e| BackendError::Invalid(format!("DPI light block on device is not in a verified state ({e}); refusing to rewrite")))?;
            let new = cur_l.with_mode(mode);
            vec![frame(EepromBlock::DpiLight, new.raw.to_vec(), format!("DPI light {mode:?}: {} -> {}", crate::proto::hex(&cur_l.raw), crate::proto::hex(&new.raw)))?]
        }
        WriteCommand::SetDpiColor { index, r, g, b } => {
            let idx = index as usize;
            if idx >= MAX_STAGES || cur.stages.len() < MAX_STAGES {
                return Err(BackendError::NeedsSnapshot("DPI stage colours"));
            }
            let pair = idx / 2;
            let mut data = vec![0u8; 8];
            for k in 0..2 {
                let rgb = if 2 * pair + k == idx {
                    Rgb { r, g, b, crc_ok: true }
                } else {
                    match cur.stages[2 * pair + k].color {
                        Some(c) if c.crc_ok => c,
                        Some(_) => {
                            return Err(BackendError::Invalid(format!(
                                "neighbouring colour slot {} fails its check byte; refusing to rewrite the pair",
                                2 * pair + k + 1
                            )))
                        }
                        None => return Err(BackendError::NeedsSnapshot("neighbouring DPI colour")),
                    }
                };
                data[4 * k..4 * k + 4].copy_from_slice(&[rgb.r, rgb.g, rgb.b, crate::proto::triple_crc(rgb.r, rgb.g, rgb.b)]);
            }
            vec![frame(EepromBlock::DpiColors(pair as u8), data, format!("stage {} LED colour = #{r:02X}{g:02X}{b:02X}", idx + 1))?]
        }
        WriteCommand::SetButton { slot, action } => {
            let idx = slot as usize;
            if idx >= BUTTON_COUNT {
                return Err(BackendError::Invalid(format!("button slot {slot} out of range 0..=5")));
            }
            if cur.buttons.iter().any(|b| b.is_none()) {
                return Err(BackendError::NeedsSnapshot("button slots"));
            }
            buttons::left_click_guard(&cur.buttons, idx, action).map_err(BackendError::Invalid)?;
            let expected = button_pair_expected(cur, idx, action.to_bytes())?;
            let pair = idx / 2;
            let new = action.to_bytes();
            let (addr, _) = EepromBlock::ButtonSlot(slot).addr_len();
            vec![PlannedFrame {
                description: format!("SetEEPROM 0x{addr:04X} len 4: button {} ({}) = {}", idx + 1, buttons::SLOT_NAMES[idx], action.label()),
                frame: WriteFrame::set_eeprom(EepromBlock::ButtonSlot(slot), &new).map_err(BackendError::Invalid)?,
                verify: Query::Eeprom(EepromBlock::Buttons(pair as u8)),
                expected,
            }]
        }
        WriteCommand::SetMacro { slot, ref events } => {
            macro_slot_ok(slot).map_err(BackendError::Invalid)?;
            let image = MacroImage::from_events(events).map_err(BackendError::Invalid)?;
            macro_set_plan(slot, &image)?
        }
        WriteCommand::ClearMacro { slot } => {
            macro_slot_ok(slot).map_err(BackendError::Invalid)?;
            vec![macro_frame(slot, macros::COUNT_CHUNK as u16 * macros::CHUNK_LEN as u16, vec![0xFF; macros::CHUNK_LEN], "clear (count 0xFF)")?]
        }
        WriteCommand::BindMacro { button, macro_slot, mode } => {
            let idx = button as usize;
            if idx >= BUTTON_COUNT {
                return Err(BackendError::Invalid(format!("button slot {button} out of range 0..=5")));
            }
            macro_slot_ok(macro_slot).map_err(BackendError::Invalid)?;
            if cur.buttons.iter().any(|b| b.is_none()) {
                return Err(BackendError::NeedsSnapshot("button slots"));
            }
            // same Left Click protection as SetButton (a macro is not Left Click)
            buttons::left_click_guard(&cur.buttons, idx, ButtonAction::Disabled).map_err(BackendError::Invalid)?;
            let new = [6, macro_slot, mode.code(), crate::proto::triple_crc(6, macro_slot, mode.code())];
            let expected = button_pair_expected(cur, idx, new)?;
            let (addr, _) = EepromBlock::ButtonSlot(button).addr_len();
            vec![PlannedFrame {
                description: format!(
                    "SetEEPROM 0x{addr:04X} len 4: button {} ({}) = Makro {} · {}",
                    idx + 1,
                    buttons::SLOT_NAMES[idx],
                    macro_slot + 1,
                    mode.label().to_lowercase()
                ),
                frame: WriteFrame::set_button_macro(button, macro_slot, mode).map_err(BackendError::Invalid)?,
                verify: Query::Eeprom(EepromBlock::Buttons((idx / 2) as u8)),
                expected,
            }]
        }
        WriteCommand::ApplyProfile(ref p) => profile::plan_profile(p, cur, true)?,
        WriteCommand::CopyToProfile { target, ref settings } => {
            // Dry-run view. The target profile's own data cannot be read without
            // switching to it (a write), so this lists every block; a real run
            // diffs against the target and writes only what differs.
            let origin = cur.profile.ok_or(BackendError::NeedsSnapshot("active profile"))?;
            if target == origin {
                return Err(BackendError::Invalid("the target is the active profile; use Apply instead of Copy".into()));
            }
            let mut v = vec![switch_frame(target)?];
            v.extend(profile::plan_profile(settings, cur, false)?);
            v.push(switch_frame(origin)?);
            v
        }
        WriteCommand::SetProfile(i) => vec![PlannedFrame {
            description: format!("SetCurrentConfig profile index {i}"),
            frame: WriteFrame::set_current_config(i).map_err(BackendError::Invalid)?,
            verify: Query::CurrentProfile,
            expected: vec![i],
        }],
    })
}

/// The 8 bytes the button pair holding `idx` must read back as once slot `idx`
/// is `new`. The sibling in the same 8-byte read pair must be intact: the
/// read-back compares the whole pair, so a corrupt sibling would make a good
/// write look like a mismatch (and is a sign the block cannot be trusted).
fn button_pair_expected(cur: &Snapshot, idx: usize, new: [u8; 4]) -> Result<Vec<u8>, BackendError> {
    let pair = idx / 2;
    let mut expected = Vec::with_capacity(8);
    for k in 0..2 {
        let i = 2 * pair + k;
        let ks = cur.buttons[i].ok_or(BackendError::NeedsSnapshot("button slots"))?;
        if i == idx {
            expected.extend_from_slice(&new);
        } else if ks.crc_ok {
            expected.extend_from_slice(&ks.to_bytes());
        } else {
            return Err(BackendError::Invalid(format!(
                "neighbouring button slot {} ({}) fails its check byte; refusing to write next to it",
                i + 1,
                buttons::SLOT_NAMES[i]
            )));
        }
    }
    Ok(expected)
}

fn macro_frame(slot: u8, offset: u16, data: Vec<u8>, what: &str) -> Result<PlannedFrame, BackendError> {
    let frame = WriteFrame::set_macro_chunk(slot, offset, &data).map_err(BackendError::Invalid)?;
    let (addr, len) = (crate::proto::macro_base(slot) + offset, data.len() as u8);
    Ok(PlannedFrame {
        description: format!("SetEEPROM 0x{addr:04X} len {len}: macro {} +{offset}: {what}", slot + 1),
        frame,
        verify: Query::Eeprom(EepromBlock::MacroData { slot, off: offset, len }),
        expected: data,
    })
}

/// Frames that write `image` into `slot`, ordered so that an interrupted write
/// leaves the slot *empty* rather than half-valid: (1) the count chunk with
/// count = 0xFF, (2) every other chunk, (3) the real count chunk last. Each
/// frame is verified by reading the same chunk back.
fn macro_set_plan(slot: u8, image: &MacroImage) -> Result<Vec<PlannedFrame>, BackendError> {
    let chunks = image.chunks();
    let count_chunk = &chunks[macros::COUNT_CHUNK]; // images are ≥ 38 bytes, so it always exists
    let mut out = Vec::with_capacity(chunks.len() + 1);
    let mut invalid = count_chunk.data.clone();
    invalid[macros::COUNT_OFFSET - count_chunk.offset as usize] = 0xFF;
    out.push(macro_frame(slot, count_chunk.offset, invalid, "invalidate (count 0xFF while the slot is rewritten)")?);
    for (i, c) in chunks.iter().enumerate() {
        if i != macros::COUNT_CHUNK {
            out.push(macro_frame(slot, c.offset, c.data.clone(), &format!("chunk {}/{}", i + 1, chunks.len()))?);
        }
    }
    out.push(macro_frame(slot, count_chunk.offset, count_chunk.data.clone(), &format!("commit (count {})", image.count()))?);
    Ok(out)
}

fn switch_frame(i: u8) -> Result<PlannedFrame, BackendError> {
    Ok(PlannedFrame {
        description: format!("SetCurrentConfig profile index {i}"),
        frame: WriteFrame::set_current_config(i).map_err(BackendError::Invalid)?,
        verify: Query::CurrentProfile,
        expected: vec![i],
    })
}

// ---------------------------------------------------------------- engine

struct Engine {
    connector: Box<dyn Connector>,
    live: bool,
    verify_delay: Duration,
    /// After a verified profile switch, re-read every setting (profiles hold
    /// their own EEPROM data, so a UI must refresh). A headless caller that
    /// only needs the switch itself turns this off ("lean"): it saves 18
    /// commands, 16 of them forwarded over RF to the mouse.
    reread_after_profile: bool,
}

fn note(rep: &mut WriteReport, link: &mut dyn Link, msg: String) {
    rep.log.extend(link.take_log());
    rep.log.push(msg);
}

fn abort(mut rep: WriteReport, link: &mut dyn Link, why: String) -> Result<WriteReport, BackendError> {
    rep.log.extend(link.take_log());
    rep.log.push(format!("ABORTED, nothing written: {why}"));
    rep.outcome = WriteOutcome::Aborted(why);
    Ok(rep)
}

impl Engine {
    fn read_snapshot(&mut self) -> Result<Snapshot, BackendError> {
        let (mut link, path, name) = self.connector.connect()?;
        read_all(link.as_mut(), path, name)
    }

    fn read_macros(&mut self) -> Result<MacroSurvey, BackendError> {
        let (mut link, _, _) = self.connector.connect()?;
        let mut out = MacroSurvey::default();
        if !ok(link.query(Query::WirelessOnline)?).is_some_and(|p| decode::online(&p).online) {
            out.log = link.take_log();
            return Ok(out);
        }
        // header of slot 0 first (verifies the §6.4 constants), then the 12 count bytes
        if let Some(p) = ok(link.query(Query::Eeprom(EepromBlock::MacroHeader(0)))?) {
            let mut h = [0u8; 10];
            h.copy_from_slice(&p[5..15]);
            out.header0 = Some(h);
        }
        let mut silent = 0;
        for n in 0..MACRO_SLOTS {
            match ok(link.query(Query::Eeprom(EepromBlock::MacroCount(n)))?) {
                Some(p) => {
                    silent = 0;
                    out.slots[n as usize] = Some(MacroSlot::from_count(p[5]));
                }
                None => {
                    silent += 1;
                    if silent >= MAX_SILENT_QUERIES {
                        break;
                    }
                }
            }
        }
        out.log = link.take_log();
        Ok(out)
    }

    fn read_macro_slot(&mut self, slot: u8) -> Result<MacroSlotRead, BackendError> {
        let (mut link, _, _) = self.connector.connect()?;
        if !ok(link.query(Query::WirelessOnline)?).is_some_and(|p| decode::online(&p).online) {
            return Err(BackendError::Io("mouse is offline or not answering".into()));
        }
        read_macro(link.as_mut(), slot)
    }

    /// SetMacro / ClearMacro (live). Preconditions are checked on the device
    /// right before anything is written: the mouse is online and slot 0's
    /// header still equals the §6.4 constants (so the layout assumption holds).
    /// The no-op guard reads the slot first; frames are the validated plan.
    fn write_macro(&mut self, cmd: &WriteCommand, current: &Snapshot, mut rep: WriteReport) -> Result<WriteReport, BackendError> {
        let (mut link, path, _) = self.connector.connect()?;
        let link = link.as_mut();
        let mut snap = current.clone();
        snap.log.clear();
        snap.dongle_path = path;
        match ok(link.query(Query::WirelessOnline)?) {
            Some(p) if decode::online(&p).online => snap.online = Some(true),
            _ => return abort(rep, link, "mouse is offline or not answering".into()),
        }
        match ok(link.query(Query::Eeprom(EepromBlock::MacroHeader(0)))?) {
            Some(p) if p[5..15] == MACRO_HEADER_EXPECTED => {}
            Some(p) => {
                return abort(rep, link, format!("macro slot 0 header is [{}], not 08 02×8 FF; the macro layout is not the verified one", hex(&p[5..15])))
            }
            None => return abort(rep, link, "could not read the macro header to verify the layout".into()),
        }
        // validated plan first: nothing is read or written for an invalid macro
        let plan = match plan_write(cmd, &snap) {
            Ok(p) => p,
            Err(e) => return abort(rep, link, e.to_string()),
        };
        // no-op guard on the device's own bytes
        let (slot, image) = match cmd {
            WriteCommand::SetMacro { slot, events } => (*slot, Some(MacroImage::from_events(events).map_err(BackendError::Invalid)?)),
            WriteCommand::ClearMacro { slot } => (*slot, None),
            _ => unreachable!("write_macro only handles macro slot writes"),
        };
        let noop = match &image {
            Some(img) => {
                let cur = read_macro(link, slot)?;
                rep.log.extend(cur.log.iter().cloned());
                cur.header_ok && cur.state == MacroState::Valid && cur.events == img.events()
            }
            None => {
                let count = read_macro_chunk(link, slot, macros::COUNT_OFFSET as u16, 1)?[0];
                !(1..=macros::MAX_EVENTS as u8).contains(&count)
            }
        };
        if noop {
            note(&mut rep, link, "no-op: macro slot already holds this content, nothing sent".into());
            rep.outcome = WriteOutcome::NoOp;
            rep.macro_read = Some(match &image {
                Some(img) => MacroSlotRead::from_image(slot, img),
                None => MacroSlotRead::cleared(slot),
            });
            return Ok(rep);
        }
        rep.frames = plan.clone();
        rep.outcome = match self.run_plan(link, &plan, &mut snap, &mut rep) {
            None => WriteOutcome::Verified,
            Some(why) => WriteOutcome::Mismatch(format!(
                "{why}. The slot may be left empty or incomplete; write it again before binding it to a button."
            )),
        };
        if rep.outcome == WriteOutcome::Verified {
            // every chunk was read back byte for byte, so the image IS what the device holds
            rep.macro_read = Some(match &image {
                Some(img) => MacroSlotRead::from_image(slot, img),
                None => MacroSlotRead::cleared(slot),
            });
        }
        rep.log.extend(link.take_log());
        Ok(rep)
    }

    fn status(&mut self) -> Result<LinkStatus, BackendError> {
        let (mut link, path, _) = self.connector.connect()?;
        let online = ok(link.query(Query::WirelessOnline)?).is_some_and(|p| decode::online(&p).online);
        let profile = if online { ok(link.query(Query::CurrentProfile)?).map(|p| decode::profile(&p)) } else { None };
        Ok(LinkStatus { path, online, profile })
    }

    fn write(&mut self, cmd: &WriteCommand, current: &Snapshot) -> Result<WriteReport, BackendError> {
        let mut rep = WriteReport {
            command: cmd.clone(),
            outcome: WriteOutcome::DryRun,
            frames: vec![],
            blocks: vec![],
            log: vec![],
            snapshot: None,
            macro_read: None,
        };
        if self.live {
            return self.write_live(cmd, current, rep);
        }
        if cmd.is_noop(current) {
            rep.outcome = WriteOutcome::NoOp;
            return Ok(rep);
        }
        rep.frames = plan_write(cmd, current)?;
        println!("[atk-hub-core DRY-RUN] {cmd:?}: {} frame(s) planned, NOT sent", rep.frames.len());
        for f in &rep.frames {
            println!("[atk-hub-core DRY-RUN]   {}  {}", hex(f.frame.bytes()), f.description);
        }
        Ok(rep)
    }

    /// Write each planned frame, wait, read the block back and compare byte
    /// for byte. Stops at the first problem; every frame gets a [`BlockResult`]
    /// (frames after the failure are "not attempted"). `None` = all verified.
    fn run_plan(&self, link: &mut dyn Link, plan: &[PlannedFrame], snap: &mut Snapshot, rep: &mut WriteReport) -> Option<String> {
        let mut failure: Option<String> = None;
        for f in plan {
            if failure.is_some() {
                rep.blocks.push(BlockResult { what: f.description.clone(), status: BlockStatus::NotAttempted });
                continue;
            }
            println!("[atk-hub-core LIVE] {}  {}", hex(f.frame.bytes()), f.description);
            let mut fail = |rep: &mut WriteReport, link: &mut dyn Link, why: String| {
                note(rep, link, why.clone());
                rep.blocks.push(BlockResult { what: f.description.clone(), status: BlockStatus::Failed(why.clone()) });
                failure = Some(why);
            };
            match link.write(&f.frame) {
                Err(e) => {
                    fail(rep, link, format!("write failed: {e}"));
                    continue;
                }
                Ok(Some(p)) if decode::status(&p) != 0 => {
                    let why = format!("device rejected write (status 0x{:02X}): {}", decode::status(&p), f.description);
                    fail(rep, link, why);
                    continue;
                }
                Ok(Some(_)) => note(rep, link, format!("ack ok: {}", f.description)),
                Ok(None) => note(rep, link, "no ack frame; relying on read-back".into()),
            }
            std::thread::sleep(self.verify_delay);
            let rb = match link.query(f.verify) {
                Ok(p) => ok(p),
                Err(e) => {
                    fail(rep, link, format!("read-back failed: {e}"));
                    continue;
                }
            };
            let Some(rb) = rb else {
                let why = format!("no read-back reply for {}", f.verify.label());
                fail(rep, link, why);
                continue;
            };
            apply_reply(snap, f.verify, &rb);
            let got = &rb[5..5 + f.expected.len()];
            if got != f.expected.as_slice() {
                let why = format!("read-back mismatch: expected [{}], device has [{}]", hex(&f.expected), hex(got));
                fail(rep, link, why);
                continue;
            }
            note(rep, link, format!("VERIFIED by read-back: {}", f.description));
            rep.blocks.push(BlockResult { what: f.description.clone(), status: BlockStatus::Verified });
        }
        failure
    }

    /// Copy `settings` into onboard profile `target` (see [`WriteCommand::CopyToProfile`]).
    fn write_copy(&mut self, target: u8, settings: &ProfileSettings, current: &Snapshot, mut rep: WriteReport) -> Result<WriteReport, BackendError> {
        let (mut link, path, name) = self.connector.connect()?;
        let link = link.as_mut();
        let mut snap = current.clone();
        snap.log.clear();
        snap.dongle_path = path.clone();

        // preconditions: nothing has been written yet, so any failure just aborts
        match ok(link.query(Query::WirelessOnline)?) {
            Some(p) if decode::online(&p).online => snap.online = Some(true),
            _ => return abort(rep, link, "mouse is offline or not answering".into()),
        }
        let origin = match ok(link.query(Query::CurrentProfile)?) {
            Some(p) => decode::profile(&p),
            None => return abort(rep, link, "could not read the active profile".into()),
        };
        snap.profile = Some(origin);
        if target == origin {
            return abort(rep, link, "the target is the active profile; use Apply instead of Copy".into());
        }
        let errs = settings.validate(snap.sensor());
        if !errs.is_empty() {
            return abort(rep, link, errs.join("; "));
        }
        let (switch, restore) = match (switch_frame(target), switch_frame(origin)) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => return abort(rep, link, e.to_string()),
        };

        // 1. switch to the target (verified)
        rep.frames.push(switch.clone());
        let mut failure = self.run_plan(link, std::slice::from_ref(&switch), &mut snap, &mut rep);
        // 2. read the target profile's own data and plan the differing blocks
        let mut plan = Vec::new();
        if failure.is_none() {
            for q in profile::profile_queries() {
                match ok(link.query(q)?) {
                    Some(p) => apply_reply(&mut snap, q, &p),
                    None => {
                        let why = format!("could not read {} on profile {}", q.label(), target + 1);
                        rep.blocks.push(BlockResult { what: "read target profile".into(), status: BlockStatus::Failed(why.clone()) });
                        failure = Some(why);
                        break;
                    }
                }
            }
        }
        if failure.is_none() {
            match profile::plan_profile(settings, &snap, true) {
                Ok(p) => plan = p,
                Err(e) => {
                    let why = format!("plan refused: {e}");
                    rep.blocks.push(BlockResult { what: "plan blocks for target profile".into(), status: BlockStatus::Failed(why.clone()) });
                    failure = Some(why);
                }
            }
        }
        // 3. write only the differing blocks (each verified; stops at the first failure)
        if failure.is_none() {
            if plan.is_empty() {
                note(&mut rep, link, format!("profile {} already holds these settings; no block written", target + 1));
            }
            rep.frames.extend(plan.iter().cloned());
            failure = self.run_plan(link, &plan, &mut snap, &mut rep);
        }
        // 4. always go back to the profile that was active (verified)
        rep.frames.push(restore.clone());
        let restored = self.run_plan(link, std::slice::from_ref(&restore), &mut snap, &mut rep);

        rep.outcome = match (&failure, &restored) {
            (None, None) => WriteOutcome::Verified,
            (Some(why), None) => WriteOutcome::Mismatch(format!("copy to profile {} incomplete: {why}", target + 1)),
            (f, Some(why)) => WriteOutcome::Mismatch(format!(
                "{}could not switch back to profile {}: {why}. The mouse may still be on profile {}.",
                f.as_ref().map(|w| format!("copy incomplete: {w}; ")).unwrap_or_default(),
                origin + 1,
                target + 1
            )),
        };
        // full re-read: shows the profile the mouse is really on now
        rep.log.extend(link.take_log());
        snap = match read_all(link, path, name) {
            Ok(full) => {
                rep.log.push("full re-read after copy:".into());
                rep.log.extend(full.log.iter().cloned());
                Snapshot { log: Vec::new(), ..full }
            }
            Err(e) => {
                rep.log.push(format!("re-read after copy failed: {e}"));
                snap
            }
        };
        rep.snapshot = Some(snap);
        Ok(rep)
    }

    fn write_live(&mut self, cmd: &WriteCommand, current: &Snapshot, mut rep: WriteReport) -> Result<WriteReport, BackendError> {
        if let WriteCommand::CopyToProfile { target, settings } = cmd {
            return self.write_copy(*target, settings, current, rep);
        }
        if cmd.is_macro_write() {
            return self.write_macro(cmd, current, rep);
        }
        let (mut link, path, _) = self.connector.connect()?;
        let link = link.as_mut();
        let mut snap = current.clone();
        snap.log.clear();
        snap.dongle_path = path;

        // 1. the mouse must be online right now
        match ok(link.query(Query::WirelessOnline)?) {
            Some(p) if decode::online(&p).online => snap.online = Some(true),
            _ => return abort(rep, link, "mouse is offline or not answering".into()),
        }
        // 2. read-modify-write on *fresh* device data (the user may have pressed
        //    the DPI button on the mouse since the last refresh)
        for q in cmd.fresh_reads() {
            match ok(link.query(q)?) {
                Some(p) => apply_reply(&mut snap, q, &p),
                None => return abort(rep, link, format!("could not re-read {}", q.label())),
            }
        }
        // 2b. never bind a button to an empty or damaged macro slot
        if let WriteCommand::BindMacro { macro_slot, .. } = cmd {
            let m = read_macro(link, *macro_slot)?;
            rep.log.extend(m.log.iter().cloned());
            if m.state != MacroState::Valid || !m.header_ok {
                return abort(rep, link, format!("macro slot {} is empty or damaged; write it first", macro_slot + 1));
            }
        }
        // 3. no-op guard on the fresh state
        if cmd.is_noop(&snap) {
            note(&mut rep, link, "no-op: device already has this value, nothing sent".into());
            rep.outcome = WriteOutcome::NoOp;
            rep.snapshot = Some(snap);
            return Ok(rep);
        }
        // 4. validated plan
        let plan = match plan_write(cmd, &snap) {
            Ok(p) => p,
            Err(e) => return abort(rep, link, e.to_string()),
        };
        rep.frames = plan.clone();
        // 5. write -> wait -> read back, one frame at a time; stop at the first problem
        rep.outcome = match self.run_plan(link, &plan, &mut snap, &mut rep) {
            None => WriteOutcome::Verified,
            Some(why) => WriteOutcome::Mismatch(why),
        };
        // 6. a profile switch can change every setting: re-read everything
        if self.reread_after_profile && rep.outcome == WriteOutcome::Verified && matches!(cmd, WriteCommand::SetProfile(_)) {
            rep.log.extend(link.take_log());
            let full = read_all(link, snap.dongle_path.clone(), snap.dongle_name.clone())?;
            rep.log.push("full re-read after profile switch:".into());
            rep.log.extend(full.log.iter().cloned());
            snap = full;
            snap.log.clear();
        }
        rep.log.extend(link.take_log());
        rep.snapshot = Some(snap);
        Ok(rep)
    }
}

const READ_TIMEOUT: Duration = Duration::from_millis(400);
const VERIFY_DELAY: Duration = Duration::from_millis(60);

macro_rules! delegate_backend {
    ($t:ty) => {
        impl $t {
            /// Headless mode: no full re-read after a profile switch (the
            /// switch itself is still verified by a read-back).
            pub fn lean(mut self) -> Self {
                self.0.reread_after_profile = false;
                self
            }
        }
        impl DeviceBackend for $t {
            fn read_snapshot(&mut self) -> Result<Snapshot, BackendError> {
                self.0.read_snapshot()
            }
            fn status(&mut self) -> Result<LinkStatus, BackendError> {
                self.0.status()
            }
            fn write(&mut self, cmd: &WriteCommand, current: &Snapshot) -> Result<WriteReport, BackendError> {
                self.0.write(cmd, current)
            }
            fn writes_enabled(&self) -> bool {
                self.0.live
            }
            fn read_macros(&mut self) -> Result<MacroSurvey, BackendError> {
                self.0.read_macros()
            }
            fn read_macro_slot(&mut self, slot: u8) -> Result<MacroSlotRead, BackendError> {
                self.0.read_macro_slot(slot)
            }
        }
    };
}

/// Default backend: live reads, dry-run writes.
pub struct ReadOnlyBackend(Engine);
impl ReadOnlyBackend {
    pub fn new(device_override: Option<PathBuf>) -> Self {
        Self(Engine {
            connector: Box::new(HidrawConnector { device_override, timeout: READ_TIMEOUT }),
            live: false,
            verify_delay: VERIFY_DELAY,
            reread_after_profile: true,
        })
    }
}
delegate_backend!(ReadOnlyBackend);

/// Opt-in backend: real SetEEPROM / SetCurrentConfig with read-back verification.
pub struct ReadWriteBackend(Engine);
impl ReadWriteBackend {
    pub fn new(device_override: Option<PathBuf>) -> Self {
        Self(Engine {
            connector: Box::new(HidrawConnector { device_override, timeout: READ_TIMEOUT }),
            live: true,
            verify_delay: VERIFY_DELAY,
            reread_after_profile: true,
        })
    }
}
delegate_backend!(ReadWriteBackend);

/// Simulated device (no hardware). `live = true` exercises the full
/// write + read-back path against the fake device.
pub struct DemoBackend(Engine);
impl DemoBackend {
    pub fn new(live: bool) -> Self {
        Self::with_device(live, FakeConnector::demo().device)
    }
    pub fn with_device(live: bool, device: Arc<Mutex<FakeDevice>>) -> Self {
        Self(Engine { connector: Box::new(FakeConnector { device }), live, verify_delay: Duration::ZERO, reread_after_profile: true })
    }
}
delegate_backend!(DemoBackend);
