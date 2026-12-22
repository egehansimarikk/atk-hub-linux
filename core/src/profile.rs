//! Profile snapshots: a versioned, human-readable file holding every
//! *confirmed writable* setting of one onboard profile, plus the planner that
//! turns such a snapshot into validated EEPROM frames.
//!
//! Included: polling rate, DPI stage count / active stage / per-stage X, Y and
//! LED colour, LOD, debounce, sleep timer, Motion Sync, Angle Snapping, Ripple
//! Control and the six button slots.
//!
//! Deliberately **not** included (UNCONFIRMED or read-only): bhop, the button
//! operation mode byte, sensor sleep enable flag and sensor model, sensor
//! angle, and button slots that hold keyboard shortcuts / macros / other
//! classes. Export refuses a profile containing such a button, because the
//! file could not describe it.
//!
//! The planner works on whole blocks, read-modify-write on the freshest
//! snapshot, so fields outside this file (bhop, button mode, ...) are carried
//! through unchanged.

use crate::backend::{BackendError, PlannedFrame, Snapshot, Stage, MAX_STAGES};
use crate::buttons::{self, ButtonAction, BUTTON_COUNT};
use crate::decode::{self, DpiSlot, KeySlot};
use crate::dpi::{self, Sensor};
use crate::proto::{pair_crc, triple_crc, EepromBlock, Query, WriteFrame};
use serde::{Deserialize, Serialize};
use std::fmt;

pub const FORMAT: &str = "r1se-profile";
pub const VERSION: u32 = 1;
/// Files larger than this are rejected before parsing.
pub const MAX_FILE_BYTES: usize = 64 * 1024;

pub const RATES_HZ: [u16; 4] = [125, 250, 500, 1000];
pub const MAX_DEBOUNCE_MS: u8 = 30;
/// Sleep timer in the UI unit (raw x 10); raw 0 is rejected by the block validator.
pub const SLEEP_UI_MIN: u16 = 10;
pub const SLEEP_UI_MAX: u16 = 2550;

// ---------------------------------------------------------------- typed form

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageSettings {
    pub x_dpi: u32,
    pub y_dpi: u32,
    pub rgb: [u8; 3],
}

/// All confirmed writable settings of one profile, already typed.
#[derive(Clone, PartialEq, Eq)]
pub struct ProfileSettings {
    pub report_rate_hz: u16,
    /// 1..=8, and `stages.len() == stage_count`
    pub stage_count: u8,
    /// 0-based
    pub active_stage: u8,
    pub stages: Vec<StageSettings>,
    /// raw LOD code: 1 = 1 mm, 2 = 2 mm, 3 = 0.7 mm
    pub lod_raw: u8,
    pub debounce_ms: u8,
    /// UI value (raw x 10); unit UNCONFIRMED
    pub sleep_ui: u16,
    pub motion_sync: bool,
    pub angle_snap: bool,
    pub ripple: bool,
    pub buttons: [ButtonAction; BUTTON_COUNT],
}

impl fmt::Debug for ProfileSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ProfileSettings {{ {} Hz, {} stages (active {}), LOD {}, debounce {} ms, sleep {}, buttons [{}] }}",
            self.report_rate_hz,
            self.stage_count,
            self.active_stage + 1,
            lod_id(self.lod_raw),
            self.debounce_ms,
            self.sleep_ui,
            self.buttons.iter().map(|b| b.id()).collect::<Vec<_>>().join(",")
        )
    }
}

pub fn lod_id(raw: u8) -> &'static str {
    match raw {
        1 => "1mm",
        2 => "2mm",
        3 => "0.7mm",
        _ => "invalid",
    }
}

pub fn lod_from_id(id: &str) -> Option<u8> {
    Some(match id {
        "1mm" => 1,
        "2mm" => 2,
        "0.7mm" => 3,
        _ => return None,
    })
}

impl ProfileSettings {
    /// Every rule an imported profile must satisfy for a mouse with `sensor`.
    /// Returns all problems, not just the first.
    pub fn validate(&self, sensor: Sensor) -> Vec<String> {
        let mut e = Vec::new();
        if !RATES_HZ.contains(&self.report_rate_hz) {
            e.push(format!("polling rate {} Hz is not one of {RATES_HZ:?} (1K dongle)", self.report_rate_hz));
        }
        if !(1..=MAX_STAGES as u8).contains(&self.stage_count) {
            e.push(format!("stage count {} out of 1..=8", self.stage_count));
        }
        if self.stages.len() != self.stage_count as usize {
            e.push(format!("{} stage entries for stage count {}", self.stages.len(), self.stage_count));
        }
        if self.active_stage >= self.stage_count {
            e.push(format!("active stage {} (1-based) is beyond stage count {}", self.active_stage as u32 + 1, self.stage_count));
        }
        if sensor == Sensor::Unknown {
            e.push("the mouse's sensor is unknown (CID/MID not read), so DPI values cannot be checked".into());
        } else {
            let (min, max, step) = sensor.dpi_range();
            for (i, s) in self.stages.iter().enumerate() {
                for (axis, v) in [("X", s.x_dpi), ("Y", s.y_dpi)] {
                    if !dpi::is_exact(sensor, v) {
                        e.push(format!(
                            "stage {} {axis} = {v} DPI is not storable on {} (range {min}..={max}, step {step}, table-backed)",
                            i + 1,
                            sensor.name()
                        ));
                    }
                }
            }
        }
        if !(1..=3).contains(&self.lod_raw) {
            e.push(format!("LOD code {} invalid", self.lod_raw));
        }
        if self.debounce_ms > MAX_DEBOUNCE_MS {
            e.push(format!("debounce {} ms above {MAX_DEBOUNCE_MS}", self.debounce_ms));
        }
        if !(SLEEP_UI_MIN..=SLEEP_UI_MAX).contains(&self.sleep_ui) || !self.sleep_ui.is_multiple_of(10) {
            e.push(format!("sleep timer {} must be a multiple of 10 in {SLEEP_UI_MIN}..={SLEEP_UI_MAX}", self.sleep_ui));
        }
        // Left Click protection: some slot must be Left Click.
        if !self.buttons.contains(&ButtonAction::Mouse(buttons::MouseButton::Left)) {
            e.push("hiçbir tuşa Sol Tık atanmamış (reddedildi: fare ana tuşunu kaybederdi)".into());
        }
        e
    }

    /// Read the profile that `s` currently holds. Fails (with every reason)
    /// when something cannot be represented faithfully in a file.
    pub fn from_snapshot(s: &Snapshot) -> Result<Self, Vec<String>> {
        let mut e = Vec::new();
        let sensor = s.sensor();
        if sensor == Sensor::Unknown {
            e.push("sensor unknown (CID/MID not read)".into());
        }
        let (mut rate, mut count, mut active) = (0u16, 0u8, 0u8);
        match s.rate_dpi {
            Some(r) if r.checks_ok => match r.report_rate_hz() {
                Some(hz) if RATES_HZ.contains(&hz) => {
                    rate = hz;
                    count = r.stage_count;
                    active = r.active_stage;
                }
                other => e.push(format!("polling rate code 0x{:02X} ({other:?} Hz) is not supported by the file format", r.report_rate_code)),
            },
            Some(_) => e.push("rate/DPI block fails its check bytes".into()),
            None => e.push("rate/DPI block not read".into()),
        }
        let mut stages = Vec::new();
        for i in 0..(count as usize).min(MAX_STAGES) {
            let Some(st) = s.stages.get(i) else {
                e.push(format!("stage {} not read", i + 1));
                continue;
            };
            match (st.x_dpi, st.y_dpi, st.raw.crc_ok, st.color) {
                (Some(x), Some(y), true, Some(c)) if c.crc_ok => stages.push(StageSettings { x_dpi: x, y_dpi: y, rgb: [c.r, c.g, c.b] }),
                _ => e.push(format!("stage {} DPI or colour is unreadable or fails its check byte", i + 1)),
            }
        }
        let lod_raw = match s.lod {
            Some(l) if l.crc_ok && (1..=3).contains(&l.raw) => l.raw,
            _ => {
                e.push("LOD not read or invalid".into());
                0
            }
        };
        let (mut debounce_ms, mut sleep_ui, mut ms, mut asn, mut rip) = (0, 0, false, false, false);
        match s.function {
            Some(f) if f.checks_ok => {
                debounce_ms = f.debounce_ms;
                sleep_ui = f.sleep_raw as u16 * 10;
                ms = f.motion_sync != 0;
                asn = f.linear_correction != 0;
                rip = f.ripple_control != 0;
            }
            Some(_) => e.push("function block fails its check bytes".into()),
            None => e.push("function block not read".into()),
        }
        let mut btns = [ButtonAction::Disabled; BUTTON_COUNT];
        for (i, slot) in s.buttons.iter().enumerate() {
            match slot {
                Some(k) if k.crc_ok => match ButtonAction::from_raw(k.class, k.v1, k.v2) {
                    Some(a) => btns[i] = a,
                    None => e.push(format!("button {} holds {}: not representable in a profile file", buttons::SLOT_NAMES[i], buttons::describe(k))),
                },
                _ => e.push(format!("button {} not read or fails its check byte", buttons::SLOT_NAMES[i])),
            }
        }
        if !e.is_empty() {
            return Err(e);
        }
        let p = ProfileSettings {
            report_rate_hz: rate,
            stage_count: count,
            active_stage: active,
            stages,
            lod_raw,
            debounce_ms,
            sleep_ui,
            motion_sync: ms,
            angle_snap: asn,
            ripple: rip,
            buttons: btns,
        };
        let v = p.validate(sensor);
        if v.is_empty() {
            Ok(p)
        } else {
            Err(v)
        }
    }

    pub fn to_file(&self, source: Option<ProfileSource>) -> ProfileFile {
        let b = |i: usize| self.buttons[i].id().to_string();
        ProfileFile {
            format: FORMAT.into(),
            version: VERSION,
            source,
            settings: SettingsFile {
                report_rate_hz: self.report_rate_hz,
                stage_count: self.stage_count,
                active_stage: self.active_stage as u32 + 1,
                lod: lod_id(self.lod_raw).into(),
                debounce_ms: self.debounce_ms,
                sleep_time_ui: self.sleep_ui,
                motion_sync: self.motion_sync,
                angle_snapping: self.angle_snap,
                ripple_control: self.ripple,
                buttons: ButtonsFile { left: b(0), right: b(1), middle: b(2), side1: b(3), side2: b(4), dpi_button: b(5) },
                stages: self
                    .stages
                    .iter()
                    .map(|s| StageFile { x_dpi: s.x_dpi, y_dpi: s.y_dpi, color: format!("#{:02X}{:02X}{:02X}", s.rgb[0], s.rgb[1], s.rgb[2]) })
                    .collect(),
            },
        }
    }

    /// Strictly convert a parsed file. `sensor` is the *target* mouse's sensor.
    pub fn from_file(f: &ProfileFile, sensor: Sensor) -> Result<Self, Vec<String>> {
        let mut e = Vec::new();
        if f.format != FORMAT {
            e.push(format!("not a {FORMAT} file (format = {:?})", f.format));
        }
        if f.version != VERSION {
            e.push(if f.version > VERSION {
                format!("file version {} is newer than this program understands ({VERSION})", f.version)
            } else {
                format!("unsupported file version {}", f.version)
            });
        }
        let s = &f.settings;
        if s.active_stage == 0 {
            e.push("active_stage is 1-based and must be >= 1".into());
        }
        let lod_raw = lod_from_id(&s.lod).unwrap_or_else(|| {
            e.push(format!("lod {:?} must be \"0.7mm\", \"1mm\" or \"2mm\"", s.lod));
            0
        });
        let mut stages = Vec::new();
        for (i, st) in s.stages.iter().enumerate() {
            match parse_color(&st.color) {
                Some(rgb) => stages.push(StageSettings { x_dpi: st.x_dpi, y_dpi: st.y_dpi, rgb }),
                None => e.push(format!("stage {} colour {:?} must be \"#RRGGBB\"", i + 1, st.color)),
            }
        }
        let mut parse_btn = |slot: usize, id: &str| {
            ButtonAction::from_id(id).unwrap_or_else(|| {
                e.push(format!("button {} = {id:?} is not a supported action", buttons::SLOT_NAMES[slot]));
                ButtonAction::Disabled
            })
        };
        let b = &s.buttons;
        let btns = [
            parse_btn(0, &b.left),
            parse_btn(1, &b.right),
            parse_btn(2, &b.middle),
            parse_btn(3, &b.side1),
            parse_btn(4, &b.side2),
            parse_btn(5, &b.dpi_button),
        ];
        let p = ProfileSettings {
            report_rate_hz: s.report_rate_hz,
            stage_count: s.stage_count,
            active_stage: (s.active_stage.saturating_sub(1)).min(255) as u8,
            stages,
            lod_raw,
            debounce_ms: s.debounce_ms,
            sleep_ui: s.sleep_time_ui,
            motion_sync: s.motion_sync,
            angle_snap: s.angle_snapping,
            ripple: s.ripple_control,
            buttons: btns,
        };
        if s.stages.len() == p.stages.len() {
            e.extend(p.validate(sensor));
        }
        if e.is_empty() {
            Ok(p)
        } else {
            Err(e)
        }
    }

    /// Human-readable list of what applying this profile would change on `cur`.
    pub fn change_lines(&self, cur: &Snapshot) -> Vec<String> {
        let mut out = Vec::new();
        let mut diff = |label: String, old: Option<String>, new: String| {
            if old.as_deref() != Some(new.as_str()) {
                out.push(format!("{label}: {} → {new}", old.unwrap_or_else(|| "(bilinmiyor)".into())));
            }
        };
        let rd = cur.rate_dpi;
        diff("Raporlama hızı".into(), rd.and_then(|r| r.report_rate_hz()).map(|h| format!("{h} Hz")), format!("{} Hz", self.report_rate_hz));
        diff("Aşama sayısı".into(), rd.map(|r| r.stage_count.to_string()), self.stage_count.to_string());
        diff("Aktif aşama".into(), rd.map(|r| (r.active_stage as u32 + 1).to_string()), (self.active_stage as u32 + 1).to_string());
        for (i, s) in self.stages.iter().enumerate() {
            let st: Option<&Stage> = cur.stages.get(i);
            let fmt_dpi = |x: Option<u32>, y: Option<u32>| match (x, y) {
                (Some(x), Some(y)) => Some(format!("{x} × {y} DPI")),
                _ => None,
            };
            diff(format!("Aşama {} DPI", i + 1), st.and_then(|t| fmt_dpi(t.x_dpi, t.y_dpi)), format!("{} × {} DPI", s.x_dpi, s.y_dpi));
            diff(
                format!("Aşama {} rengi", i + 1),
                st.and_then(|t| t.color).map(|c| format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)),
                format!("#{:02X}{:02X}{:02X}", s.rgb[0], s.rgb[1], s.rgb[2]),
            );
        }
        diff("Kalkış mesafesi".into(), cur.lod.map(|l| l.label().to_string()), decode::lod_label(self.lod_raw).to_string());
        let f = cur.function;
        diff("Debounce".into(), f.map(|f| format!("{} ms", f.debounce_ms)), format!("{} ms", self.debounce_ms));
        diff("Uyku zamanlayıcısı".into(), f.map(|f| (f.sleep_raw as u16 * 10).to_string()), self.sleep_ui.to_string());
        let onoff = |b: bool| if b { "açık" } else { "kapalı" }.to_string();
        diff("Motion Sync".into(), f.map(|f| onoff(f.motion_sync != 0)), onoff(self.motion_sync));
        diff("Açı Yakalama".into(), f.map(|f| onoff(f.linear_correction != 0)), onoff(self.angle_snap));
        diff("Ripple Kontrolü".into(), f.map(|f| onoff(f.ripple_control != 0)), onoff(self.ripple));
        for (i, a) in self.buttons.iter().enumerate() {
            let old = cur.buttons[i].filter(|k| k.crc_ok).map(|k| buttons::describe(&k));
            diff(format!("Tuş {}", buttons::SLOT_NAMES[i]), old, a.label().to_string());
        }
        out
    }
}

fn parse_color(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

// ---------------------------------------------------------------- file form

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFile {
    pub format: String,
    pub version: u32,
    /// informational only; never used to decide anything but a warning
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ProfileSource>,
    pub settings: SettingsFile,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_firmware: Option<String>,
    /// 1-based onboard profile the data was read from
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsFile {
    pub report_rate_hz: u16,
    pub stage_count: u8,
    /// 1-based
    pub active_stage: u32,
    /// "0.7mm", "1mm" or "2mm"
    pub lod: String,
    pub debounce_ms: u8,
    /// UI value (stored raw x 10); unit UNCONFIRMED
    pub sleep_time_ui: u16,
    pub motion_sync: bool,
    pub angle_snapping: bool,
    pub ripple_control: bool,
    pub buttons: ButtonsFile,
    pub stages: Vec<StageFile>,
}

/// Action ids: left, right, middle, back, forward, dpi_cycle, dpi_plus, dpi_minus, disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ButtonsFile {
    pub left: String,
    pub right: String,
    pub middle: String,
    pub side1: String,
    pub side2: String,
    pub dpi_button: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageFile {
    pub x_dpi: u32,
    pub y_dpi: u32,
    /// "#RRGGBB"
    pub color: String,
}

impl ProfileFile {
    pub fn to_toml(&self) -> Result<String, String> {
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        Ok(format!(
            "# atk-hub-linux profile (format version {VERSION}). Edit with care: every value is validated on import.\n\
             # buttons: left right middle back forward dpi_cycle dpi_plus dpi_minus disabled\n{body}"
        ))
    }

    /// Parse only (syntax, unknown fields, size); semantic checks are in
    /// [`ProfileSettings::from_file`].
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err(format!("file is larger than {MAX_FILE_BYTES} bytes"));
        }
        toml::from_str(text).map_err(|e| format!("not a valid profile file: {e}"))
    }

    /// Warning when the file came from a different sensor than the target.
    pub fn source_note(&self, target: Sensor) -> Option<String> {
        let src = self.source.as_ref()?.sensor.as_deref()?;
        (src != target.name()).then(|| format!("{src} sensörlü bir fareden aktarılmış, bu fare {}: DPI değerleri bu sensöre göre denetlenir", target.name()))
    }
}

pub fn source_of(s: &Snapshot) -> ProfileSource {
    ProfileSource {
        model: s.model.clone(),
        sensor: s.cid_mid.is_some().then(|| s.sensor().name().to_string()),
        mouse_firmware: s.mouse_fw.clone(),
        profile: s.profile.map(|p| p + 1),
    }
}

// ---------------------------------------------------------------- planner

/// The GetEEPROM blocks a full profile apply reads fresh before planning.
pub fn profile_queries() -> Vec<Query> {
    use EepromBlock::*;
    let mut v = vec![Query::Eeprom(RateDpi)];
    for n in 0..4 {
        v.push(Query::Eeprom(DpiSlots(n)));
        v.push(Query::Eeprom(DpiColors(n)));
    }
    v.extend([Query::Eeprom(Lod), Query::Eeprom(FunctionBlock), Query::Eeprom(SensorPerf)]);
    for n in 0..3 {
        v.push(Query::Eeprom(Buttons(n)));
    }
    v
}

fn eeprom_frame(block: EepromBlock, data: Vec<u8>, what: String) -> Result<PlannedFrame, BackendError> {
    let (addr, len) = block.addr_len();
    Ok(PlannedFrame {
        description: format!("SetEEPROM 0x{addr:04X} len {len}: {what}"),
        frame: WriteFrame::set_eeprom(block, &data).map_err(BackendError::Invalid)?,
        verify: Query::Eeprom(block),
        expected: data,
    })
}

/// Frames that bring the device state `cur` to `p`. With `only_diff` a block
/// that already holds the wanted bytes is skipped (so an identical profile
/// plans zero frames); without it every block is rewritten (dry-run preview of
/// a copy, where the target's data cannot be read without switching profiles).
pub fn plan_profile(p: &ProfileSettings, cur: &Snapshot, only_diff: bool) -> Result<Vec<PlannedFrame>, BackendError> {
    let sensor = cur.sensor();
    let errs = p.validate(sensor);
    if !errs.is_empty() {
        return Err(BackendError::Invalid(errs.join("; ")));
    }
    let mut out: Vec<PlannedFrame> = Vec::new();
    let keep = |current: &Option<Vec<u8>>, new: &[u8]| only_diff && current.as_deref() == Some(new);

    // ---- rate / stage count / active stage (bhop and button mode carried over)
    let mut r = cur.rate_dpi.ok_or(BackendError::NeedsSnapshot("rate/DPI block"))?;
    if !r.checks_ok {
        return Err(BackendError::Invalid("rate/DPI block on device fails its check bytes; refusing to rewrite".into()));
    }
    let before = Some(r.to_bytes().to_vec());
    r.report_rate_code = crate::decode::hz_to_rate_code(p.report_rate_hz).expect("validated");
    r.stage_count = p.stage_count;
    r.active_stage = p.active_stage;
    if !keep(&before, &r.to_bytes()) {
        out.push(eeprom_frame(
            EepromBlock::RateDpi,
            r.to_bytes().to_vec(),
            format!("{} Hz, {} stages, active stage {}", p.report_rate_hz, p.stage_count, p.active_stage as u32 + 1),
        )?);
    }

    // ---- DPI stages and colours, two per block; stages beyond the count are kept
    if cur.stages.len() < MAX_STAGES {
        return Err(BackendError::NeedsSnapshot("DPI stages"));
    }
    for pair in 0..4usize {
        if 2 * pair >= p.stage_count as usize {
            break;
        }
        let mut slots = Vec::with_capacity(8);
        let mut colors = Vec::with_capacity(8);
        let (mut slots_now, mut colors_now) = (Some(Vec::new()), Some(Vec::new()));
        for k in 0..2 {
            let idx = 2 * pair + k;
            let c = &cur.stages[idx];
            match c.raw.crc_ok {
                true => slots_now.as_mut().map(|v| v.extend_from_slice(&c.raw.to_bytes())),
                false => {
                    slots_now = None;
                    None
                }
            };
            match c.color {
                Some(col) if col.crc_ok => colors_now.as_mut().map(|v| v.extend_from_slice(&[col.r, col.g, col.b, triple_crc(col.r, col.g, col.b)])),
                _ => {
                    colors_now = None;
                    None
                }
            };
            if let Some(s) = p.stages.get(idx) {
                let (x, y, ex) = dpi::encode(sensor, s.x_dpi, s.y_dpi).ok_or_else(|| BackendError::Invalid(format!("cannot encode stage {}", idx + 1)))?;
                slots.extend_from_slice(&DpiSlot { x, y, ex, crc_ok: true }.to_bytes());
                colors.extend_from_slice(&[s.rgb[0], s.rgb[1], s.rgb[2], triple_crc(s.rgb[0], s.rgb[1], s.rgb[2])]);
            } else {
                if !c.raw.crc_ok {
                    return Err(BackendError::Invalid(format!("unused neighbouring DPI slot {} fails its check byte; refusing to rewrite the pair", idx + 1)));
                }
                let Some(col) = c.color.filter(|c| c.crc_ok) else {
                    return Err(BackendError::Invalid(format!("unused neighbouring colour slot {} unreadable; refusing to rewrite the pair", idx + 1)));
                };
                slots.extend_from_slice(&c.raw.to_bytes());
                colors.extend_from_slice(&[col.r, col.g, col.b, triple_crc(col.r, col.g, col.b)]);
            }
        }
        let range = format!("stages {}–{}", 2 * pair + 1, 2 * pair + 2);
        if !keep(&slots_now, &slots) {
            out.push(eeprom_frame(EepromBlock::DpiSlots(pair as u8), slots, format!("{range} DPI"))?);
        }
        if !keep(&colors_now, &colors) {
            out.push(eeprom_frame(EepromBlock::DpiColors(pair as u8), colors, format!("{range} LED colour"))?);
        }
    }

    // ---- LOD
    let lod_now = cur.lod.filter(|l| l.crc_ok).map(|l| vec![l.raw, pair_crc(l.raw)]);
    let lod_new = vec![p.lod_raw, pair_crc(p.lod_raw)];
    if !keep(&lod_now, &lod_new) {
        out.push(eeprom_frame(EepromBlock::Lod, lod_new, format!("LOD {}", decode::lod_label(p.lod_raw)))?);
    }

    // ---- debounce / motion sync / sleep / angle snap / ripple
    let mut f = cur.function.ok_or(BackendError::NeedsSnapshot("function block"))?;
    if !f.checks_ok {
        return Err(BackendError::Invalid("function block on device fails its check bytes; refusing to rewrite".into()));
    }
    let before = Some(f.to_bytes().to_vec());
    f.debounce_ms = p.debounce_ms;
    f.motion_sync = p.motion_sync as u8;
    f.sleep_raw = (p.sleep_ui / 10) as u8;
    f.linear_correction = p.angle_snap as u8;
    f.ripple_control = p.ripple as u8;
    if !keep(&before, &f.to_bytes()) {
        out.push(eeprom_frame(EepromBlock::FunctionBlock, f.to_bytes().to_vec(), format!("{f:?}"))?);
    }

    // ---- sensor sleep time follows the sleep timer (as ATK HUB does); the
    //      enable flag and sensor model are UNCONFIRMED and left untouched
    let mut sp = cur.sensor_perf.ok_or(BackendError::NeedsSnapshot("sensor perf block"))?;
    if !sp.checks_ok {
        return Err(BackendError::Invalid("sensor perf block on device fails its check bytes; refusing to rewrite".into()));
    }
    let before = Some(sp.to_bytes().to_vec());
    sp.sleep_raw = (p.sleep_ui / 10) as u8;
    if !keep(&before, &sp.to_bytes()) {
        out.push(eeprom_frame(EepromBlock::SensorPerf, sp.to_bytes().to_vec(), format!("sensor sleep time raw {}", sp.sleep_raw))?);
    }

    // ---- buttons, one 4-byte slot per write. Slots that become Left Click go
    //      first so every intermediate state still has a Left Click button.
    if cur.buttons.iter().any(|b| b.is_none()) {
        return Err(BackendError::NeedsSnapshot("button slots"));
    }
    let mut work = cur.buttons;
    let left = ButtonAction::Mouse(buttons::MouseButton::Left);
    let mut order: Vec<usize> = (0..BUTTON_COUNT).collect();
    order.sort_by_key(|&i| p.buttons[i] != left);
    for i in order {
        let want = p.buttons[i];
        let have = work[i].expect("checked above");
        if only_diff && have.crc_ok && (have.class, have.v1, have.v2) == (want.to_raw()[0], want.to_raw()[1], want.to_raw()[2]) {
            continue;
        }
        buttons::left_click_guard(&work, i, want).map_err(BackendError::Invalid)?;
        let pair = i / 2;
        let mut expected = Vec::with_capacity(8);
        for k in 0..2 {
            let j = 2 * pair + k;
            if j == i {
                expected.extend_from_slice(&want.to_bytes());
            } else {
                let s = work[j].expect("checked above");
                if !s.crc_ok {
                    return Err(BackendError::Invalid(format!("neighbouring button slot {} ({}) fails its check byte; refusing to write next to it", j + 1, buttons::SLOT_NAMES[j])));
                }
                expected.extend_from_slice(&s.to_bytes());
            }
        }
        let (addr, _) = EepromBlock::ButtonSlot(i as u8).addr_len();
        out.push(PlannedFrame {
            description: format!("SetEEPROM 0x{addr:04X} len 4: button {} ({}) = {}", i + 1, buttons::SLOT_NAMES[i], want.label()),
            frame: WriteFrame::set_eeprom(EepromBlock::ButtonSlot(i as u8), &want.to_bytes()).map_err(BackendError::Invalid)?,
            verify: Query::Eeprom(EepromBlock::Buttons(pair as u8)),
            expected,
        });
        let [c, v1, v2] = want.to_raw();
        work[i] = Some(KeySlot { class: c, v1, v2, crc_ok: true });
    }
    Ok(out)
}
