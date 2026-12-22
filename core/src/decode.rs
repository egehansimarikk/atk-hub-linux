//! Structured decoders for reply payloads. `p` is always the 16-byte payload
//! (p[0] = opcode echo, p[1] = status, p[5..15] = data).

use crate::proto::{pair_ok, triple_crc};

pub fn status(p: &[u8; 16]) -> u8 {
    p[1]
}

fn d(p: &[u8; 16]) -> &[u8] {
    &p[5..15]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Online {
    pub online: bool,
    pub raw: u8,
    pub rf_id: [u8; 3],
}
pub fn online(p: &[u8; 16]) -> Online {
    let d = d(p);
    Online { online: d[0] == 1, raw: d[0], rf_id: [d[1], d[2], d[3]] }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CidMid {
    pub cid: u8,
    pub mid: u8,
    pub unique_id: [u8; 4],
}
pub fn cid_mid(p: &[u8; 16]) -> CidMid {
    let d = d(p);
    CidMid { cid: d[0], mid: d[1], unique_id: [d[6], d[7], d[8], d[9]] }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    /// percent (confirmed plausible on hardware: 65)
    pub level: u8,
    /// charging flag (semantics UNCONFIRMED)
    pub charging: u8,
    /// big-endian u16, millivolts (hardware: 3952)
    pub millivolts: u16,
}
pub fn battery(p: &[u8; 16]) -> Battery {
    let d = d(p);
    Battery { level: d[0], charging: d[1], millivolts: u16::from_be_bytes([d[2], d[3]]) }
}

pub fn profile(p: &[u8; 16]) -> u8 {
    d(p)[0]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
    pub features: u8,
}
impl Version {
    pub fn text(&self) -> String {
        format!("{:x}.{:02x}", self.major, self.minor)
    }
}
pub fn version(p: &[u8; 16]) -> Version {
    let d = d(p);
    Version { major: d[0], minor: d[1], features: d[2] }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateDpi {
    pub report_rate_code: u8,
    pub stage_count: u8,
    /// 0-based active stage index
    pub active_stage: u8,
    pub bhop_raw: u8,
    pub button_mode: u8,
    pub checks_ok: bool,
}
impl RateDpi {
    pub fn report_rate_hz(&self) -> Option<u16> {
        rate_code_to_hz(self.report_rate_code)
    }
    pub fn to_bytes(self) -> [u8; 10] {
        let v = [self.report_rate_code, self.stage_count, self.active_stage, self.bhop_raw, self.button_mode];
        let mut out = [0u8; 10];
        for (i, x) in v.iter().enumerate() {
            out[2 * i] = *x;
            out[2 * i + 1] = crate::proto::pair_crc(*x);
        }
        out
    }
}
pub fn rate_dpi(p: &[u8; 16]) -> RateDpi {
    let d = d(p);
    RateDpi {
        report_rate_code: d[0],
        stage_count: d[2],
        active_stage: d[4],
        bhop_raw: d[6],
        button_mode: d[8],
        checks_ok: (0..5).all(|i| pair_ok(d[2 * i], d[2 * i + 1])),
    }
}

pub fn rate_code_to_hz(c: u8) -> Option<u16> {
    Some(match c {
        0x01 => 1000,
        0x02 => 500,
        0x04 => 250,
        0x08 => 125,
        0x10 => 2000,
        0x20 => 4000,
        0x40 => 8000,
        _ => return None,
    })
}
pub fn hz_to_rate_code(hz: u16) -> Option<u8> {
    Some(match hz {
        1000 => 0x01,
        500 => 0x02,
        250 => 0x04,
        125 => 0x08,
        2000 => 0x10,
        4000 => 0x20,
        8000 => 0x40,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DpiSlot {
    pub x: u8,
    pub y: u8,
    pub ex: u8,
    pub crc_ok: bool,
}
impl DpiSlot {
    pub fn to_bytes(self) -> [u8; 4] {
        [self.x, self.y, self.ex, triple_crc(self.x, self.y, self.ex)]
    }
}
pub fn dpi_slots(p: &[u8; 16]) -> [DpiSlot; 2] {
    let d = d(p);
    let s = |o: usize| DpiSlot {
        x: d[o],
        y: d[o + 1],
        ex: d[o + 2],
        crc_ok: d[o + 3] == triple_crc(d[o], d[o + 1], d[o + 2]),
    };
    [s(0), s(4)]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub crc_ok: bool,
}
pub fn dpi_colors(p: &[u8; 16]) -> [Rgb; 2] {
    let d = d(p);
    let c = |o: usize| Rgb { r: d[o], g: d[o + 1], b: d[o + 2], crc_ok: d[o + 3] == triple_crc(d[o], d[o + 1], d[o + 2]) };
    [c(0), c(4)]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lod {
    /// 1 = 1 mm, 2 = 2 mm, 3 = 0.7 mm
    pub raw: u8,
    pub crc_ok: bool,
}
impl Lod {
    pub fn label(&self) -> &'static str {
        lod_label(self.raw)
    }
}
pub fn lod_label(raw: u8) -> &'static str {
    match raw {
        1 => "1 mm",
        2 => "2 mm",
        3 => "0.7 mm",
        _ => "unknown",
    }
}
pub fn lod(p: &[u8; 16]) -> Lod {
    let d = d(p);
    Lod { raw: d[0], crc_ok: pair_ok(d[0], d[1]) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionBlock {
    pub debounce_ms: u8,
    pub motion_sync: u8,
    /// stored value; UI value = raw * 10 (unit UNCONFIRMED)
    pub sleep_raw: u8,
    /// "Straight Line Correction" = angle snapping
    pub linear_correction: u8,
    pub ripple_control: u8,
    pub checks_ok: bool,
}
impl FunctionBlock {
    pub fn to_bytes(self) -> [u8; 10] {
        let v = [self.debounce_ms, self.motion_sync, self.sleep_raw, self.linear_correction, self.ripple_control];
        let mut out = [0u8; 10];
        for (i, x) in v.iter().enumerate() {
            out[2 * i] = *x;
            out[2 * i + 1] = crate::proto::pair_crc(*x);
        }
        out
    }
}
pub fn function_block(p: &[u8; 16]) -> FunctionBlock {
    let d = d(p);
    FunctionBlock {
        debounce_ms: d[0],
        motion_sync: d[2],
        sleep_raw: d[4],
        linear_correction: d[6],
        ripple_control: d[8],
        checks_ok: (0..5).all(|i| pair_ok(d[2 * i], d[2 * i + 1])),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorPerf {
    pub sleep_enabled: u8,
    pub sleep_raw: u8,
    pub sensor_model: u8,
    pub checks_ok: bool,
}
impl SensorPerf {
    pub fn model_name(&self) -> &'static str {
        match self.sensor_model {
            0 => "Base",
            1 => "Athletics",
            2 => "AthleticsMax",
            3 => "AthleticsMax13K",
            4 => "FrameSync",
            _ => "unknown",
        }
    }
    pub fn to_bytes(self) -> [u8; 6] {
        let v = [self.sleep_enabled, self.sleep_raw, self.sensor_model];
        let mut out = [0u8; 6];
        for (i, x) in v.iter().enumerate() {
            out[2 * i] = *x;
            out[2 * i + 1] = crate::proto::pair_crc(*x);
        }
        out
    }
}
pub fn sensor_perf(p: &[u8; 16]) -> SensorPerf {
    let d = d(p);
    SensorPerf {
        sleep_enabled: d[0],
        sleep_raw: d[2],
        sensor_model: d[4],
        checks_ok: (0..3).all(|i| pair_ok(d[2 * i], d[2 * i + 1])),
    }
}

/// Requested DPI indicator lighting (PROTOCOL.md §5.9): the three choices of the panel card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiLightMode {
    /// `enabled = 0`; the stored mode, brightness and speed are left as read
    Off,
    /// `mode = 1`, `enabled = 1`
    Steady,
    /// `mode = 2`, `enabled = 1`
    Breathing,
}

/// `0x004C` len 8: four `[value, 0x55 - value]` pairs (mode, brightness, speed, enabled).
/// The raw bytes are kept so a rewrite preserves everything it does not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DpiLight {
    pub raw: [u8; 8],
}
/// Brightness codes ATK HUB writes (`K.Low/Medium/High`).
pub const DPI_LIGHT_BRIGHTNESS: [u8; 3] = [16, 128, 255];
/// Speed codes ATK HUB writes (`re.Slow/Medium/Fast`).
pub const DPI_LIGHT_SPEED: [u8; 3] = [1, 3, 5];

impl DpiLight {
    pub fn mode(&self) -> u8 {
        self.raw[0]
    }
    pub fn brightness(&self) -> u8 {
        self.raw[2]
    }
    pub fn speed(&self) -> u8 {
        self.raw[4]
    }
    pub fn enabled(&self) -> u8 {
        self.raw[6]
    }
    /// All four `[v, 0x55 - v]` pairs are consistent.
    pub fn checks_ok(&self) -> bool {
        self.raw.chunks(2).all(|c| pair_ok(c[0], c[1]))
    }
    /// What the block currently shows, or None when it holds a combination ATK HUB never writes.
    pub fn effect(&self) -> Option<DpiLightMode> {
        if !self.checks_ok() && !self.atk_hub_off_state() {
            return None;
        }
        match (self.enabled(), self.mode()) {
            (0, _) => Some(DpiLightMode::Off),
            (1, 1) => Some(DpiLightMode::Steady),
            (1, 2) => Some(DpiLightMode::Breathing),
            _ => None,
        }
    }
    /// ATK HUB's own "Off" leaves the mode pair at `[0, 0]` (its `create` never sets it).
    fn atk_hub_off_state(&self) -> bool {
        self.raw[0] == 0 && self.raw[1] == 0 && self.enabled() == 0 && self.raw[2..].chunks(2).all(|c| pair_ok(c[0], c[1]))
    }
    /// Is this block in a state the panel may rewrite (every value known, every check byte right)?
    pub fn verify(&self) -> Result<(), String> {
        let h = crate::proto::hex(&self.raw);
        let pairs = |i: usize| pair_ok(self.raw[i], self.raw[i + 1]);
        let mode_ok = (pairs(0) && matches!(self.mode(), 1 | 2)) || (self.enabled() == 0 && self.raw[0] == 0 && self.raw[1] == 0);
        if !mode_ok {
            return Err(format!("mode pair is neither 1/2 nor ATK HUB's off state [{h}]"));
        }
        if !pairs(2) || !DPI_LIGHT_BRIGHTNESS.contains(&self.brightness()) {
            return Err(format!("brightness is not 16/128/255 with a valid check byte [{h}]"));
        }
        if !pairs(4) || !DPI_LIGHT_SPEED.contains(&self.speed()) {
            return Err(format!("speed is not 1/3/5 with a valid check byte [{h}]"));
        }
        if !pairs(6) || self.enabled() > 1 {
            return Err(format!("enabled flag is not 0/1 with a valid check byte [{h}]"));
        }
        Ok(())
    }
    /// The block after switching to `m`; every byte the change does not own is copied as read.
    pub fn with_mode(mut self, m: DpiLightMode) -> Self {
        let put = |raw: &mut [u8; 8], i: usize, v: u8| {
            raw[i] = v;
            raw[i + 1] = crate::proto::pair_crc(v);
        };
        match m {
            DpiLightMode::Off => put(&mut self.raw, 6, 0),
            DpiLightMode::Steady | DpiLightMode::Breathing => {
                put(&mut self.raw, 0, if m == DpiLightMode::Steady { 1 } else { 2 });
                put(&mut self.raw, 6, 1);
            }
        }
        self
    }
    pub fn label(&self) -> &'static str {
        match self.effect() {
            Some(DpiLightMode::Off) => "Kapalı",
            Some(DpiLightMode::Steady) => "Sürekli Açık",
            Some(DpiLightMode::Breathing) => "Nefes Alma",
            None => "bilinmiyor",
        }
    }
}
pub fn dpi_light(p: &[u8; 16]) -> DpiLight {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&d(p)[..8]);
    DpiLight { raw }
}

/// One button slot: `[keyClass, v1, v2, crc]` (PROTOCOL.md §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeySlot {
    pub class: u8,
    pub v1: u8,
    pub v2: u8,
    pub crc_ok: bool,
}
impl KeySlot {
    pub fn to_bytes(self) -> [u8; 4] {
        [self.class, self.v1, self.v2, triple_crc(self.class, self.v1, self.v2)]
    }
}
/// A GetEEPROM 0x60/0x68/0x70 reply holds two slots, same layout as DPI colours.
pub fn key_slots(p: &[u8; 16]) -> [KeySlot; 2] {
    let d = d(p);
    let s = |o: usize| KeySlot { class: d[o], v1: d[o + 1], v2: d[o + 2], crc_ok: d[o + 3] == triple_crc(d[o], d[o + 1], d[o + 2]) };
    [s(0), s(4)]
}
