//! Onboard macros (PROTOCOL.md §6.4).
//!
//! A macro slot is 384 bytes at `0x0300 + 0x180·slot`:
//!
//! ```text
//! 0      0x08                  header constant
//! 1..8   0x02 × 8              header constant
//! 9..30  0xFF × 22             header padding
//! 31     count (1..=70)        number of events; anything else = empty slot
//! 32..   count × 5 bytes       [status|type, value1, value2, delay_hi, delay_lo]
//! next   checksum              0x55 - (count + sum(event bytes))  (mod 256)
//! ```
//!
//! Everything in this module is pure (no device I/O): event encoding/decoding,
//! the validated slot image ([`MacroImage`]) and its split into the 10-byte
//! SetEEPROM chunks. The write path in `backend.rs` only ever sends chunks
//! produced from a [`MacroImage`], so an unvalidated event cannot reach the
//! device.

use std::fmt;

/// Size of one macro slot in bytes.
pub const SLOT_BYTES: usize = 384;
pub const HEADER_LEN: usize = 31;
pub const COUNT_OFFSET: usize = 31;
pub const EVENTS_OFFSET: usize = 32;
pub const EVENT_LEN: usize = 5;
/// ATK HUB treats `count > 70` as an empty slot; 31 + 1 + 5·70 + 1 = 383 ≤ 384.
pub const MAX_EVENTS: usize = 70;
/// SetEEPROM / GetEEPROM carry at most 10 data bytes (`dataValidLen`).
pub const CHUNK_LEN: usize = 10;
/// Index of the chunk (offset 30..40) that holds the count byte.
pub const COUNT_CHUNK: usize = COUNT_OFFSET / CHUNK_LEN;

/// `08`, `02`×8, `FF`×22: the constants ATK HUB writes (verified on hardware for slot 0).
pub const HEADER: [u8; HEADER_LEN] = {
    let mut h = [0xFFu8; HEADER_LEN];
    h[0] = 0x08;
    let mut i = 1;
    while i < 9 {
        h[i] = 0x02;
        i += 1;
    }
    h
};

/// `0x55 - (count + sum(event bytes))`, mod 256.
pub fn macro_checksum(count: u8, event_bytes: &[u8]) -> u8 {
    let s = event_bytes.iter().fold(count as u32, |a, &b| a + b as u32);
    0x55u8.wrapping_sub((s & 0xFF) as u8)
}

// ---------------------------------------------------------------- events

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// value1 = modifier bit mask (0x01 LCtrl … 0x80 RGui)
    Modifier,
    /// value1 = HID keyboard usage
    Key,
    /// value1 = consumer usage (one byte; codes > 255 are UNCONFIRMED and not writable)
    Media,
    /// system power; decoded for display, never written
    Power,
    /// value1 = 1 L, 2 R, 4 M, 8 Back, 16 Forward
    Mouse,
    /// value1 = 0x01 up, 0xFF down, 0x00 stop (emitted as a pair by ATK HUB)
    Scroll,
    /// anything this crate cannot represent faithfully (raw status byte kept)
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// status bit 7
    Down,
    /// status bit 6
    Up,
    /// neither bit (scroll events)
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacroEvent {
    pub kind: EventKind,
    pub edge: Edge,
    pub value: u8,
    pub value2: u8,
    /// big-endian u16 on the wire; 0 is written as 1 (ATK HUB: `delay || 1`)
    pub delay_ms: u16,
}

impl MacroEvent {
    pub fn new(kind: EventKind, edge: Edge, value: u8, delay_ms: u16) -> Self {
        Self { kind, edge, value, value2: 0, delay_ms }
    }
    pub fn key(edge: Edge, usage: u8, delay_ms: u16) -> Self {
        Self::new(EventKind::Key, edge, usage, delay_ms)
    }
    pub fn modifier(edge: Edge, mask: u8, delay_ms: u16) -> Self {
        Self::new(EventKind::Modifier, edge, mask, delay_ms)
    }
    pub fn mouse(edge: Edge, button: u8, delay_ms: u16) -> Self {
        Self::new(EventKind::Mouse, edge, button, delay_ms)
    }
    pub fn media(edge: Edge, usage: u8, delay_ms: u16) -> Self {
        Self::new(EventKind::Media, edge, usage, delay_ms)
    }
    pub fn scroll(value: u8, delay_ms: u16) -> Self {
        Self::new(EventKind::Scroll, Edge::Neutral, value, delay_ms)
    }

    /// Whether the writer can encode this event.
    pub fn writable(&self) -> bool {
        self.encode().is_ok()
    }

    /// Validate every field and produce the 5 wire bytes.
    pub fn encode(&self) -> Result<[u8; EVENT_LEN], String> {
        let ty: u8 = match self.kind {
            EventKind::Modifier => 0,
            EventKind::Key => 1,
            EventKind::Media => 2,
            EventKind::Mouse => 4,
            EventKind::Scroll => 6,
            EventKind::Power => return Err("power events are decoded for display only and are never written".into()),
            EventKind::Unknown(s) => return Err(format!("unknown event type (status 0x{s:02X}) cannot be written")),
        };
        let scroll = self.kind == EventKind::Scroll;
        let edge_bits = match (self.edge, scroll) {
            (Edge::Down, false) => 0x80,
            (Edge::Up, false) => 0x40,
            (Edge::Neutral, true) => 0x00,
            (_, false) => return Err("this event needs a press (down) or release (up) edge".into()),
            (_, true) => return Err("scroll events have no press/release edge".into()),
        };
        match self.kind {
            EventKind::Modifier if self.value.count_ones() != 1 => {
                return Err(format!("modifier mask 0x{:02X} must have exactly one bit set", self.value))
            }
            EventKind::Key if !(0x04..=0xDF).contains(&self.value) => {
                return Err(format!("key usage 0x{:02X} outside 0x04..=0xDF (modifiers are separate events)", self.value))
            }
            EventKind::Media if self.value == 0 => return Err("media usage 0 is not a key".into()),
            EventKind::Mouse if !matches!(self.value, 1 | 2 | 4 | 8 | 16) => {
                return Err(format!("mouse button code {} is not one of 1, 2, 4, 8, 16", self.value))
            }
            EventKind::Scroll if !matches!(self.value, 0x00 | 0x01 | 0xFF) => {
                return Err(format!("scroll value 0x{:02X} is not 0x01 (up), 0xFF (down) or 0x00 (stop)", self.value))
            }
            _ => {}
        }
        if self.value2 != 0 {
            return Err(format!("value2 0x{:02X}: ATK HUB always writes 0", self.value2));
        }
        let [hi, lo] = self.delay_ms.max(1).to_be_bytes();
        Ok([ty | edge_bits, self.value, 0, hi, lo])
    }

    /// Decode 5 wire bytes. Anything not exactly well-formed becomes
    /// [`EventKind::Unknown`] (kept for display, refused by the writer).
    pub fn decode(b: &[u8; EVENT_LEN]) -> Self {
        let st = b[0];
        let delay_ms = u16::from_be_bytes([b[3], b[4]]);
        let unknown = Self { kind: EventKind::Unknown(st), edge: Edge::Neutral, value: b[1], value2: b[2], delay_ms };
        if st & 0x38 != 0 {
            return unknown;
        }
        let edge = match (st & 0x80 != 0, st & 0x40 != 0) {
            (true, false) => Edge::Down,
            (false, true) => Edge::Up,
            (false, false) => Edge::Neutral,
            (true, true) => return unknown,
        };
        let kind = match st & 0x07 {
            0 => EventKind::Modifier,
            1 => EventKind::Key,
            2 => EventKind::Media,
            3 => EventKind::Power,
            4 => EventKind::Mouse,
            6 => EventKind::Scroll,
            _ => return unknown,
        };
        if (kind == EventKind::Scroll) != (edge == Edge::Neutral) {
            return unknown;
        }
        Self { kind, edge, value: b[1], value2: b[2], delay_ms }
    }

    /// Human text (Turkish, like the rest of the panel's labels).
    pub fn describe(&self) -> String {
        let edge = match self.edge {
            Edge::Down => "Bas",
            Edge::Up => "Bırak",
            Edge::Neutral => "",
        };
        match self.kind {
            EventKind::Modifier => format!("{edge} · {}", modifier_name(self.value)),
            EventKind::Key => format!("{edge} · {}", key_name(self.value)),
            EventKind::Media => format!("{edge} · Medya: {}", media_name(self.value)),
            EventKind::Power => format!("{edge} · Güç tuşu (yazılamaz)"),
            EventKind::Mouse => format!("{edge} · Fare {}", mouse_name(self.value)),
            EventKind::Scroll => match self.value {
                0x01 => "Tekerlek yukarı".into(),
                0xFF => "Tekerlek aşağı".into(),
                0x00 => "Tekerlek dur".into(),
                v => format!("Tekerlek 0x{v:02X}"),
            },
            EventKind::Unknown(s) => format!("Bilinmeyen olay (durum 0x{s:02X}, değer {:02X} {:02X})", self.value, self.value2),
        }
    }
}

// ---------------------------------------------------------------- slot image

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroError {
    /// count outside 1..=70 (empty slot)
    CountOutOfRange(u8),
    Truncated { need: usize, have: usize },
    BadChecksum { stored: u8, expected: u8 },
    BadHeader,
}

impl fmt::Display for MacroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MacroError::CountOutOfRange(c) => write!(f, "event count {c} outside 1..={MAX_EVENTS}"),
            MacroError::Truncated { need, have } => write!(f, "macro data truncated: need {need} bytes, have {have}"),
            MacroError::BadChecksum { stored, expected } => {
                write!(f, "macro checksum 0x{stored:02X} does not match the events (expected 0x{expected:02X})")
            }
            MacroError::BadHeader => write!(f, "macro header differs from 08 02×8 FF×22"),
        }
    }
}

impl std::error::Error for MacroError {}

fn parse_events(count: u8, data: &[u8]) -> Vec<MacroEvent> {
    data.as_chunks::<EVENT_LEN>().0.iter().take(count as usize).map(MacroEvent::decode).collect()
}

/// Strict decode of `data` = `count × 5` event bytes followed by the checksum.
/// Rejects an out-of-range count, short data and a wrong checksum.
pub fn decode_events(count: u8, data: &[u8]) -> Result<Vec<MacroEvent>, MacroError> {
    if !(1..=MAX_EVENTS as u8).contains(&count) {
        return Err(MacroError::CountOutOfRange(count));
    }
    let n = count as usize * EVENT_LEN;
    if data.len() < n + 1 {
        return Err(MacroError::Truncated { need: n + 1, have: data.len() });
    }
    let expected = macro_checksum(count, &data[..n]);
    if data[n] != expected {
        return Err(MacroError::BadChecksum { stored: data[n], expected });
    }
    Ok(parse_events(count, data))
}

/// Best-effort decode that ignores the checksum (for showing a damaged slot).
pub fn decode_events_lossy(count: u8, data: &[u8]) -> Vec<MacroEvent> {
    if (1..=MAX_EVENTS as u8).contains(&count) {
        parse_events(count, data)
    } else {
        Vec::new()
    }
}

/// Strict decode of a whole slot image (`header, count, events, checksum`).
pub fn decode_image(image: &[u8]) -> Result<Vec<MacroEvent>, MacroError> {
    if image.len() < EVENTS_OFFSET {
        return Err(MacroError::Truncated { need: EVENTS_OFFSET, have: image.len() });
    }
    if image[..HEADER_LEN] != HEADER {
        return Err(MacroError::BadHeader);
    }
    decode_events(image[COUNT_OFFSET], &image[EVENTS_OFFSET..])
}

/// One SetEEPROM chunk of a slot image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// byte offset inside the slot, always a multiple of 10
    pub offset: u16,
    pub data: Vec<u8>,
}

/// A fully validated slot image: `HEADER, count, events, checksum`
/// (`33 + 5·count` bytes, at most [`SLOT_BYTES`]). Only constructible from
/// valid events, so everything derived from it is safe to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroImage {
    bytes: Vec<u8>,
}

impl MacroImage {
    pub fn from_events(events: &[MacroEvent]) -> Result<Self, String> {
        if events.is_empty() {
            return Err("a macro needs at least one event (use \"clear slot\" to empty it)".into());
        }
        if events.len() > MAX_EVENTS {
            return Err(format!("{} events exceed the limit of {MAX_EVENTS} (384-byte slot)", events.len()));
        }
        let count = events.len() as u8;
        let mut bytes = Vec::with_capacity(EVENTS_OFFSET + events.len() * EVENT_LEN + 1);
        bytes.extend_from_slice(&HEADER);
        bytes.push(count);
        for (i, e) in events.iter().enumerate() {
            bytes.extend_from_slice(&e.encode().map_err(|m| format!("event {}: {m}", i + 1))?);
        }
        let cks = macro_checksum(count, &bytes[EVENTS_OFFSET..]);
        bytes.push(cks);
        assert!(bytes.len() <= SLOT_BYTES, "validated image must fit the slot");
        Ok(Self { bytes })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn count(&self) -> u8 {
        self.bytes[COUNT_OFFSET]
    }
    /// The events exactly as they will read back (delay 0 normalised to 1).
    pub fn events(&self) -> Vec<MacroEvent> {
        decode_image(&self.bytes).expect("an image built by from_events always decodes")
    }

    /// The image cut into 10-byte chunks at `10·k`. The last chunk is
    /// zero-padded to 10 bytes like ATK HUB does, but never past the end of
    /// the slot (a 70-event macro would otherwise spill 6 bytes into the next slot).
    pub fn chunks(&self) -> Vec<Chunk> {
        (0..self.bytes.len())
            .step_by(CHUNK_LEN)
            .map(|off| {
                let end = (off + CHUNK_LEN).min(self.bytes.len());
                let mut data = self.bytes[off..end].to_vec();
                data.resize(CHUNK_LEN.min(SLOT_BYTES - off), 0);
                Chunk { offset: off as u16, data }
            })
            .collect()
    }
}

// ---------------------------------------------------------------- trigger mode

/// What a button does with a bound macro (`[6, slot, mode]`, PROTOCOL.md §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroMode {
    /// 0xFE: stop immediately when the button is released
    StopOnRelease,
    /// 0xFD: repeat until the next press of this button
    RepeatUntilNextPress,
    /// 0xFF: repeat until any button is pressed
    RepeatUntilAnyPress,
}

impl MacroMode {
    pub const ALL: [MacroMode; 3] = [MacroMode::StopOnRelease, MacroMode::RepeatUntilNextPress, MacroMode::RepeatUntilAnyPress];

    pub fn code(self) -> u8 {
        match self {
            MacroMode::StopOnRelease => 0xFE,
            MacroMode::RepeatUntilNextPress => 0xFD,
            MacroMode::RepeatUntilAnyPress => 0xFF,
        }
    }
    pub fn from_code(c: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.code() == c)
    }
    pub fn label(self) -> &'static str {
        match self {
            MacroMode::StopOnRelease => "Bırakınca dur",
            MacroMode::RepeatUntilNextPress => "Sonraki basışa kadar tekrarla",
            MacroMode::RepeatUntilAnyPress => "Herhangi bir tuşa kadar tekrarla",
        }
    }
    /// Label for a raw mode byte, including loop counts (UNCONFIRMED on compx).
    pub fn label_of_code(c: u8) -> String {
        match Self::from_code(c) {
            Some(m) => m.label().to_lowercase(),
            None => format!("{c} kez tekrarla"),
        }
    }
}

// ---------------------------------------------------------------- names

const NAMED_KEYS: &[(u8, &str)] = &[
    (40, "Enter"),
    (41, "Esc"),
    (42, "Backspace"),
    (43, "Tab"),
    (44, "Space"),
    (45, "-"),
    (46, "="),
    (47, "["),
    (48, "]"),
    (49, "\\"),
    (51, ";"),
    (52, "'"),
    (53, "`"),
    (54, ","),
    (55, "."),
    (56, "/"),
    (57, "CapsLock"),
    (70, "PrintScreen"),
    (71, "ScrollLock"),
    (72, "Pause"),
    (73, "Insert"),
    (74, "Home"),
    (75, "PageUp"),
    (76, "Delete"),
    (77, "End"),
    (78, "PageDown"),
    (79, "Right"),
    (80, "Left"),
    (81, "Down"),
    (82, "Up"),
    (83, "NumLock"),
];

const KEY_ALIASES: &[(&str, u8)] = &[
    ("return", 40),
    ("escape", 41),
    ("bksp", 42),
    ("boşluk", 44),
    ("del", 76),
    ("ins", 73),
    ("pgup", 75),
    ("pgdn", 78),
    ("prtsc", 70),
    ("caps", 57),
];

/// HID keyboard usage → display name (`0xNN` when unnamed).
pub fn key_name(u: u8) -> String {
    match u {
        4..=29 => ((b'A' + u - 4) as char).to_string(),
        30..=38 => ((b'1' + u - 30) as char).to_string(),
        39 => "0".into(),
        58..=69 => format!("F{}", u - 57),
        _ => NAMED_KEYS.iter().find(|(c, _)| *c == u).map(|(_, n)| n.to_string()).unwrap_or_else(|| format!("0x{u:02X}")),
    }
}

/// Parse a key name ("A", "5", "F7", "Enter", "0x28") into a HID usage.
pub fn parse_key(s: &str) -> Option<u8> {
    let t = s.trim();
    let l = t.to_lowercase();
    if let Some(h) = l.strip_prefix("0x") {
        return u8::from_str_radix(h, 16).ok();
    }
    let mut chars = t.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let c = c.to_ascii_lowercase();
        match c {
            'a'..='z' => return Some(4 + (c as u8 - b'a')),
            '1'..='9' => return Some(30 + (c as u8 - b'1')),
            '0' => return Some(39),
            _ => {}
        }
    }
    if let Some(n) = l.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        if (1..=12).contains(&n) {
            return Some(57 + n);
        }
    }
    NAMED_KEYS
        .iter()
        .find(|(_, n)| n.to_lowercase() == l)
        .map(|(c, _)| *c)
        .or_else(|| KEY_ALIASES.iter().find(|(a, _)| *a == l).map(|(_, c)| *c))
}

const MODIFIERS: &[(u8, &str)] =
    &[(0x01, "Ctrl"), (0x02, "Shift"), (0x04, "Alt"), (0x08, "Win"), (0x10, "RCtrl"), (0x20, "RShift"), (0x40, "AltGr"), (0x80, "RWin")];

pub fn modifier_name(mask: u8) -> String {
    let names: Vec<&str> = MODIFIERS.iter().filter(|(m, _)| mask & m != 0).map(|(_, n)| *n).collect();
    if names.is_empty() {
        format!("0x{mask:02X}")
    } else {
        names.join("+")
    }
}

pub fn parse_modifier(s: &str) -> Option<u8> {
    Some(match s.trim().to_lowercase().as_str() {
        "ctrl" | "lctrl" | "control" => 0x01,
        "shift" | "lshift" => 0x02,
        "alt" | "lalt" => 0x04,
        "win" | "lwin" | "super" | "meta" | "gui" => 0x08,
        "rctrl" => 0x10,
        "rshift" => 0x20,
        "altgr" | "ralt" => 0x40,
        "rwin" | "rgui" => 0x80,
        _ => return None,
    })
}

const MEDIA: &[(u8, &str)] = &[
    (0xCD, "Oynat/Duraklat"),
    (0xB5, "Sonraki parça"),
    (0xB6, "Önceki parça"),
    (0xB7, "Durdur"),
    (0xE2, "Sessiz"),
    (0xE9, "Ses +"),
    (0xEA, "Ses −"),
    (0x6F, "Parlaklık +"),
    (0x70, "Parlaklık −"),
];

pub fn media_name(u: u8) -> String {
    MEDIA.iter().find(|(c, _)| *c == u).map(|(_, n)| n.to_string()).unwrap_or_else(|| format!("0x{u:02X}"))
}

pub fn parse_media(s: &str) -> Option<u8> {
    let l = s.trim().to_lowercase();
    if let Some(h) = l.strip_prefix("0x") {
        return u8::from_str_radix(h, 16).ok();
    }
    Some(match l.as_str() {
        "oynat/duraklat" | "play" | "playpause" | "oynat" => 0xCD,
        "sonraki parça" | "sonraki" | "next" => 0xB5,
        "önceki parça" | "önceki" | "prev" | "previous" => 0xB6,
        "durdur" | "stop" => 0xB7,
        "sessiz" | "mute" => 0xE2,
        "ses +" | "ses+" | "vol+" | "volup" => 0xE9,
        "ses −" | "ses -" | "ses-" | "vol-" | "voldown" => 0xEA,
        "parlaklık +" | "parlaklık+" => 0x6F,
        "parlaklık −" | "parlaklık -" | "parlaklık-" => 0x70,
        _ => return None,
    })
}

pub fn mouse_name(v: u8) -> String {
    match v {
        1 => "sol".into(),
        2 => "sağ".into(),
        4 => "orta".into(),
        8 => "geri".into(),
        16 => "ileri".into(),
        v => format!("0x{v:02X}"),
    }
}

pub fn parse_mouse(s: &str) -> Option<u8> {
    Some(match s.trim().to_lowercase().as_str() {
        "sol" | "left" | "l" => 1,
        "sağ" | "sag" | "right" | "r" => 2,
        "orta" | "middle" | "m" => 4,
        "geri" | "back" => 8,
        "ileri" | "forward" => 16,
        _ => return None,
    })
}

pub fn parse_scroll(s: &str) -> Option<u8> {
    Some(match s.trim().to_lowercase().as_str() {
        "yukarı" | "yukari" | "up" => 0x01,
        "aşağı" | "asagi" | "down" => 0xFF,
        "dur" | "stop" => 0x00,
        _ => return None,
    })
}
