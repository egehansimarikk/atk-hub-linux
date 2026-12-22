//! COMPX protocol framing (see ../../PROTOCOL.md).
//!
//! Safety design:
//! * The only frames that can reach the device are built by [`Query::frame`],
//!   and every [`Query`] variant maps to a *Get* opcode. GetEEPROM is limited to
//!   the fixed [`EepromBlock`] table.
//! * Writes go through [`WriteFrame`], whose only constructors are
//!   [`WriteFrame::set_eeprom`] (allowlisted blocks, length and every field
//!   range/check-byte validated) and [`WriteFrame::set_current_config`]. The
//!   transport accepts a `WriteFrame`, never raw bytes.

pub const REPORT_ID: u8 = 0x08;
pub const PAYLOAD_LEN: usize = 16;
pub const FRAME_LEN: usize = 1 + PAYLOAD_LEN;

pub const OP_SET_EEPROM: u8 = 0x07;
pub const OP_SET_CURRENT_CONFIG: u8 = 0x0F;

/// Read-only EEPROM blocks that may be requested with GetEEPROM (0x08).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EepromBlock {
    /// 0x0000 len 10: report rate, stage count, active stage, bhop, button mode
    RateDpi,
    /// 0x000A len 2: LOD ("silentHeight")
    Lod,
    /// 0x000C + 8*n len 8: DPI stages 2n+1 and 2n+2 (n = 0..=3)
    DpiSlots(u8),
    /// 0x002C + 8*n len 8: DPI colours for stages 2n+1 and 2n+2 (n = 0..=3)
    DpiColors(u8),
    /// 0x00A9 len 10: debounce, motion sync, sleep, linear correction, ripple
    FunctionBlock,
    /// 0x00B5 len 6: sensor sleep enable/time, sensor mode
    SensorPerf,
    /// 0x004C len 8: DPI indicator lighting, four `[v, 0x55-v]` pairs: mode, brightness, speed, enabled
    DpiLight,
    /// 0x0060 + 8*n len 8: button slots 2n and 2n+1 (n = 0..=2). Read only.
    Buttons(u8),
    /// 0x0060 + 4*n len 4: ONE button slot (n = 0..=5). Write only (PROTOCOL.md
    /// §6.1: "A write is SetEEPROM to the slot address with len 4"); never
    /// used in a Get query.
    ButtonSlot(u8),
    /// 0x0300 + 0x180*n len 10 (n = 0..=11): first 10 bytes of macro slot n. Read only
    /// (PROTOCOL.md §6.4): expected `08 02×8 FF`; lets the panel verify the header constants.
    MacroHeader(u8),
    /// 0x0300 + 0x180*n + 31 len 1: event count of macro slot n. Read only.
    MacroCount(u8),
    /// 0x0300 + 0x180*slot + off, len 1..=10, inside the 384-byte slot. Read only;
    /// used by the on-demand full macro read and by write read-back (PROTOCOL.md §6.4).
    MacroData { slot: u8, off: u16, len: u8 },
}

/// Number of macro slots ATK HUB reads/writes for this controller (PROTOCOL.md §6.4).
pub const MACRO_SLOTS: u8 = 12;
/// First byte address of macro slot `n`.
pub fn macro_base(n: u8) -> u16 {
    0x0300 + 0x0180 * n.min(MACRO_SLOTS - 1) as u16
}

impl EepromBlock {
    pub fn addr_len(self) -> (u16, u8) {
        match self {
            EepromBlock::RateDpi => (0x0000, 10),
            EepromBlock::Lod => (0x000A, 2),
            EepromBlock::DpiSlots(n) => (0x000C + 8 * (n.min(3) as u16), 8),
            EepromBlock::DpiColors(n) => (0x002C + 8 * (n.min(3) as u16), 8),
            EepromBlock::FunctionBlock => (0x00A9, 10),
            EepromBlock::SensorPerf => (0x00B5, 6),
            EepromBlock::DpiLight => (0x004C, 8),
            EepromBlock::Buttons(n) => (0x0060 + 8 * (n.min(2) as u16), 8),
            EepromBlock::ButtonSlot(n) => (0x0060 + 4 * (n.min(5) as u16), 4),
            EepromBlock::MacroHeader(n) => (macro_base(n), 10),
            EepromBlock::MacroCount(n) => (macro_base(n) + 31, 1),
            EepromBlock::MacroData { slot, off, len } => (macro_base(slot) + off, len),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    WirelessOnline,      // 0x03
    Battery,             // 0x04
    CurrentProfile,      // 0x0E
    CidMid,              // 0x10
    MouseVersion,        // 0x12
    DongleVersion,       // 0x1D
    Eeprom(EepromBlock), // 0x08 GetEEPROM
}

impl Query {
    pub fn opcode(self) -> u8 {
        match self {
            Query::WirelessOnline => 0x03,
            Query::Battery => 0x04,
            Query::CurrentProfile => 0x0E,
            Query::CidMid => 0x10,
            Query::MouseVersion => 0x12,
            Query::DongleVersion => 0x1D,
            Query::Eeprom(_) => 0x08,
        }
    }

    pub fn label(self) -> String {
        match self {
            Query::WirelessOnline => "GetWirelessMouseOnline".into(),
            Query::Battery => "GetBatteryLevel".into(),
            Query::CurrentProfile => "GetCurrentConfig (onboard profile)".into(),
            Query::CidMid => "GetMouseCIDMID".into(),
            Query::MouseVersion => "GetMouseVersion".into(),
            Query::DongleVersion => "GetDongleVersion".into(),
            Query::Eeprom(b) => {
                let (a, l) = b.addr_len();
                format!("GetEEPROM {b:?} addr=0x{a:04X} len={l}")
            }
        }
    }

    /// The 17-byte hidraw write: [report_id, 16-byte payload].
    pub fn frame(self) -> [u8; FRAME_LEN] {
        if let Query::Eeprom(EepromBlock::DpiSlots(n) | EepromBlock::DpiColors(n)) = self {
            assert!(n <= 3, "DPI block index out of range: {n}");
        }
        if let Query::Eeprom(EepromBlock::Buttons(n)) = self {
            assert!(n <= 2, "button block index out of range: {n}");
        }
        if let Query::Eeprom(EepromBlock::MacroData { slot, off, len }) = self {
            assert!(slot < MACRO_SLOTS, "macro slot out of range: {slot}");
            assert!((1..=10).contains(&len), "macro read length out of range: {len}");
            assert!(off as usize + len as usize <= crate::macros::SLOT_BYTES, "macro read crosses the slot boundary");
        }
        assert!(
            !matches!(self, Query::Eeprom(EepromBlock::ButtonSlot(_))),
            "ButtonSlot is a write-only block (PROTOCOL.md §6.1 documents only 8-byte button reads)"
        );
        let mut p = [0u8; PAYLOAD_LEN];
        p[0] = self.opcode();
        if let Query::Eeprom(b) = self {
            let (addr, len) = b.addr_len();
            p[2..4].copy_from_slice(&addr.to_be_bytes()); // big-endian
            p[4] = len;
        }
        p[15] = checksum(&p);
        assert!(
            matches!(p[0], 0x03 | 0x04 | 0x08 | 0x0E | 0x10 | 0x12 | 0x1D),
            "refusing to build non read-only opcode 0x{:02X}",
            p[0]
        );
        let mut f = [0u8; FRAME_LEN];
        f[0] = REPORT_ID;
        f[1..].copy_from_slice(&p);
        f
    }
}

/// Ge.toUint8Array(): cks = 0x55 - ((0x08 + sum(b0..b14)) & 0xFF), mod 256.
pub fn checksum(p: &[u8; PAYLOAD_LEN]) -> u8 {
    let s = p[..15].iter().fold(REPORT_ID as u32, |a, &b| a + b as u32);
    0x55u8.wrapping_sub((s & 0xFF) as u8)
}

/// Per-field EEPROM check byte: (0x55 - v) & 0xFF.
pub fn pair_crc(v: u8) -> u8 {
    0x55u8.wrapping_sub(v)
}

pub fn pair_ok(v: u8, crc: u8) -> bool {
    crc == pair_crc(v)
}

/// Check byte for a 3-byte group (DPI slot, colour, key slot).
pub fn triple_crc(a: u8, b: u8, c: u8) -> u8 {
    0x55u8.wrapping_sub(a.wrapping_add(b).wrapping_add(c))
}

/// Onboard profiles assumed by the UI (count UNCONFIRMED on hardware); the
/// write validator refuses profile indexes outside 0..MAX_PROFILES.
pub const MAX_PROFILES: u8 = 4;

/// A validated write frame. Cannot be built from arbitrary bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteFrame {
    bytes: [u8; FRAME_LEN],
}

impl WriteFrame {
    pub fn bytes(&self) -> &[u8; FRAME_LEN] {
        &self.bytes
    }
    pub fn opcode(&self) -> u8 {
        self.bytes[1]
    }

    fn build(op: u8, addr: u16, data: &[u8]) -> Self {
        let mut p = [0u8; PAYLOAD_LEN];
        p[0] = op;
        p[2..4].copy_from_slice(&addr.to_be_bytes());
        p[4] = data.len() as u8;
        p[5..5 + data.len()].copy_from_slice(data);
        p[15] = checksum(&p);
        let mut bytes = [0u8; FRAME_LEN];
        bytes[0] = REPORT_ID;
        bytes[1..].copy_from_slice(&p);
        Self { bytes }
    }

    /// SetEEPROM (0x07) of one whole allowlisted block. `data` must be exactly
    /// the block length, carry valid per-field check bytes, and every value
    /// must be inside the range PROTOCOL.md documents.
    pub fn set_eeprom(block: EepromBlock, data: &[u8]) -> Result<Self, String> {
        let (addr, len) = block.addr_len();
        if let EepromBlock::DpiSlots(n) | EepromBlock::DpiColors(n) = block {
            if n > 3 {
                return Err(format!("DPI block index {n} out of range"));
            }
        }
        match block {
            EepromBlock::Buttons(_) => return Err("Buttons is a read-only block; write one ButtonSlot at a time".into()),
            EepromBlock::MacroHeader(_) | EepromBlock::MacroCount(_) | EepromBlock::MacroData { .. } => {
                return Err("macro slots are written with set_macro_chunk (validated MacroImage chunks), not set_eeprom".into())
            }
            EepromBlock::ButtonSlot(n) if n > 5 => return Err(format!("button slot {n} out of range 0..=5")),
            _ => {}
        }
        if data.len() != len as usize {
            return Err(format!("{block:?}: expected {len} bytes, got {}", data.len()));
        }
        let pairs_ok = || data.chunks(2).all(|c| pair_ok(c[0], c[1]));
        let triples_ok = || data.chunks(4).all(|c| c[3] == triple_crc(c[0], c[1], c[2]));
        let bool_ok = |v: u8| v <= 1;
        match block {
            EepromBlock::RateDpi => {
                if !pairs_ok() {
                    return Err("RateDpi: bad check byte".into());
                }
                let (rate, count, active) = (data[0], data[2], data[4]);
                if !matches!(rate, 0x01 | 0x02 | 0x04 | 0x08) {
                    return Err(format!("RateDpi: report rate code 0x{rate:02X} not allowed on the 1K dongle"));
                }
                if !(1..=8).contains(&count) || active >= count {
                    return Err(format!("RateDpi: stage count {count} / active {active} invalid"));
                }
            }
            EepromBlock::Lod => {
                // 0.7 mm (raw 3) is never offered for the PAW3395SE (AUDIT_2_31.md §1.1)
                if !pairs_ok() || !(1..=2).contains(&data[0]) {
                    return Err(format!("Lod: invalid value {:?}", data));
                }
            }
            EepromBlock::FunctionBlock => {
                if !pairs_ok() {
                    return Err("FunctionBlock: bad check byte".into());
                }
                if data[0] > 30 || data[4] == 0 || ![data[2], data[6], data[8]].into_iter().all(bool_ok) {
                    return Err(format!("FunctionBlock: value out of range {:?}", data));
                }
            }
            EepromBlock::SensorPerf => {
                if !pairs_ok() || !bool_ok(data[0]) || data[2] == 0 || data[4] > 4 {
                    return Err(format!("SensorPerf: value out of range {:?}", data));
                }
            }
            EepromBlock::DpiLight => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(data);
                crate::decode::DpiLight { raw }.verify().map_err(|e| format!("DpiLight: {e}"))?;
            }
            EepromBlock::DpiSlots(_) | EepromBlock::DpiColors(_) => {
                if !triples_ok() {
                    return Err(format!("{block:?}: bad check byte"));
                }
            }
            EepromBlock::ButtonSlot(_) => {
                if !triples_ok() {
                    return Err(format!("{block:?}: bad check byte"));
                }
                // Only the encodings PROTOCOL.md §6.2 confirms are writable:
                // disabled, standard mouse buttons, DPI cycle/plus/minus.
                if crate::buttons::ButtonAction::from_raw(data[0], data[1], data[2]).is_none() {
                    return Err(format!(
                        "{block:?}: [class {}, v1 {}, v2 {}] is not a supported (confirmed) button encoding",
                        data[0], data[1], data[2]
                    ));
                }
            }
            EepromBlock::Buttons(_) | EepromBlock::MacroHeader(_) | EepromBlock::MacroCount(_) | EepromBlock::MacroData { .. } => {
                unreachable!("rejected above")
            }
        }
        Ok(Self::build(OP_SET_EEPROM, addr, data))
    }

    /// SetEEPROM (0x07) of one chunk of a macro slot (PROTOCOL.md §6.4): `offset`
    /// is a multiple of 10 inside the slot, `data` is 1..=10 bytes and must not
    /// cross the 384-byte slot boundary. Content validity (events, checksum) is
    /// guaranteed by only feeding it chunks of a [`crate::macros::MacroImage`]
    /// or the clear chunk.
    pub fn set_macro_chunk(slot: u8, offset: u16, data: &[u8]) -> Result<Self, String> {
        if slot >= MACRO_SLOTS {
            return Err(format!("macro slot {slot} out of 0..{MACRO_SLOTS}"));
        }
        if !(offset as usize).is_multiple_of(crate::macros::CHUNK_LEN) {
            return Err(format!("macro chunk offset {offset} is not a multiple of 10"));
        }
        if data.is_empty() || data.len() > crate::macros::CHUNK_LEN {
            return Err(format!("macro chunk must be 1..=10 bytes, got {}", data.len()));
        }
        if offset as usize + data.len() > crate::macros::SLOT_BYTES {
            return Err(format!("macro chunk at {offset} (+{}) would cross the {}-byte slot boundary", data.len(), crate::macros::SLOT_BYTES));
        }
        Ok(Self::build(OP_SET_EEPROM, macro_base(slot) + offset, data))
    }

    /// SetEEPROM of one button slot to `[6, macro_slot, mode, crc]` (0-based macro index).
    pub fn set_button_macro(button: u8, macro_slot: u8, mode: crate::macros::MacroMode) -> Result<Self, String> {
        if button > 5 {
            return Err(format!("button slot {button} out of range 0..=5"));
        }
        if macro_slot >= MACRO_SLOTS {
            return Err(format!("macro slot {macro_slot} out of 0..{MACRO_SLOTS}"));
        }
        let v2 = mode.code();
        let data = [6, macro_slot, v2, triple_crc(6, macro_slot, v2)];
        Ok(Self::build(OP_SET_EEPROM, 0x0060 + 4 * button as u16, &data))
    }

    /// SetCurrentConfig (0x0F): byte 5 = 0-based profile index, no check byte.
    pub fn set_current_config(profile: u8) -> Result<Self, String> {
        if profile >= MAX_PROFILES {
            return Err(format!("profile {profile} out of 0..{MAX_PROFILES}"));
        }
        Ok(Self::build(OP_SET_CURRENT_CONFIG, 0, &[profile]))
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}
