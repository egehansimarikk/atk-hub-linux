//! Transport abstraction used by the backends: a real hidraw link, and an
//! in-memory fake COMPX device for `--demo` and tests. Both speak the exact
//! same 17-byte frames.

use crate::backend::BackendError;
use crate::decode;
use crate::discover::{self, ConnectionKind, HidrawNode};
use crate::dpi::{self, Sensor};
use crate::proto::{self, hex, EepromBlock, Query, WriteFrame, FRAME_LEN, PAYLOAD_LEN, REPORT_ID};
use crate::transport::{Exchange, Hidraw};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub type Payload = [u8; PAYLOAD_LEN];

/// One open connection to a device. Every call logs its TX/RX frames.
pub trait Link {
    /// Read-only Get query. Returns the matched reply payload (any status).
    fn query(&mut self, q: Query) -> Result<Option<Payload>, BackendError>;
    /// Validated write. Returns the acknowledgement payload, if one arrived.
    fn write(&mut self, f: &WriteFrame) -> Result<Option<Payload>, BackendError>;
    fn take_log(&mut self) -> Vec<String>;
    /// None = a `--device` override with an unknown USB ID.
    fn connection(&self) -> Option<ConnectionKind>;
}

/// Opens a [`Link`] on demand (discovery happens on every connect, so hot
/// plugging works).
pub trait Connector: Send {
    fn connect(&mut self) -> Result<(Box<dyn Link>, PathBuf, String), BackendError>;
}

// ---------------------------------------------------------------- hidraw

pub struct HidrawConnector {
    pub device_override: Option<PathBuf>,
    pub timeout: Duration,
}

fn find_node(over: &Option<PathBuf>) -> Result<HidrawNode, BackendError> {
    let nodes = discover::enumerate().map_err(|e| BackendError::Io(format!("/sys/class/hidraw: {e}")))?;
    discover::select_node(nodes, over.as_deref()).ok_or(BackendError::NotFound)
}

impl Connector for HidrawConnector {
    fn connect(&mut self) -> Result<(Box<dyn Link>, PathBuf, String), BackendError> {
        let node = find_node(&self.device_override)?;
        let dev = Hidraw::open(&node.dev_path).map_err(|e| {
            if e.kind() == ErrorKind::PermissionDenied {
                BackendError::Permission { path: node.dev_path.clone(), detail: e.to_string() }
            } else {
                BackendError::Io(format!("{}: {e}", node.dev_path.display()))
            }
        })?;
        let link = HidrawLink { dev, timeout: self.timeout, log: Vec::new(), connection: node.connection() };
        Ok((Box::new(link), node.dev_path, node.hid_name))
    }
}

pub struct HidrawLink {
    dev: Hidraw,
    timeout: Duration,
    log: Vec<String>,
    connection: Option<ConnectionKind>,
}

impl HidrawLink {
    fn digest(&mut self, ex: Exchange, label: String) -> Option<Payload> {
        self.log.push(format!("TX {}  ({label})", hex(&ex.tx)));
        let mut other = 0usize;
        for r in &ex.rx {
            if r.bytes.first() == Some(&REPORT_ID) {
                self.log.push(format!("RX {}", hex(&r.bytes)));
            } else {
                other += 1; // mouse movement / buttons on the same hidraw node
            }
        }
        if other > 0 {
            self.log.push(format!("   ({other} other input report(s) ignored)"));
        }
        let Some((idx, off)) = ex.matched else {
            self.log.push("   (no reply)".into());
            return None;
        };
        let b = &ex.rx[idx].bytes;
        let mut p = [0u8; PAYLOAD_LEN];
        let n = b.len().saturating_sub(off).min(PAYLOAD_LEN);
        p[..n].copy_from_slice(&b[off..off + n]);
        Some(p)
    }
}

impl Link for HidrawLink {
    fn query(&mut self, q: Query) -> Result<Option<Payload>, BackendError> {
        let ex = self.dev.exchange(q, self.timeout).map_err(|e| BackendError::Io(e.to_string()))?;
        Ok(self.digest(ex, q.label()))
    }
    fn write(&mut self, f: &WriteFrame) -> Result<Option<Payload>, BackendError> {
        let ex = self.dev.exchange_write(f, self.timeout).map_err(|e| BackendError::Io(e.to_string()))?;
        Ok(self.digest(ex, format!("WRITE op 0x{:02X}", f.opcode())))
    }
    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
    fn connection(&self) -> Option<ConnectionKind> {
        self.connection
    }
}

// ---------------------------------------------------------------- fake device

/// In-memory COMPX mouse + dongle seeded with frames captured on real
/// hardware (probe/probe.log). Stages 3–8 and all colours are invented.
#[derive(Debug, Clone)]
pub struct FakeDevice {
    pub eeprom: Vec<u8>,
    pub profile: u8,
    pub online: bool,
    /// level %, charging, mV (BE)
    pub battery: [u8; 4],
    /// simulate firmware that acks but does not store writes
    pub ignore_writes: bool,
    /// every write frame received, for tests
    pub writes: Vec<[u8; FRAME_LEN]>,
    /// total frames received (reads + writes): HID traffic counter
    pub requests: u64,
    /// times a link was opened / links currently open (handle lifetime checks)
    pub connects: u64,
    pub open_links: u32,
    /// simulate the mouse going to sleep mid-read: after this many mouse-side
    /// requests, mouse-side requests get no reply (None = never)
    pub mute_mouse_after: Option<u32>,
    pub mouse_requests: u32,
    /// EEPROM image of each onboard profile that is not the active one
    /// (None = never customised: starts as a copy of the active image when
    /// first switched to). Real profiles hold their own EEPROM data (PROTOCOL.md §8b).
    pub profile_images: [Option<Vec<u8>>; 4],
    /// SetEEPROM writes to these addresses are acknowledged but not stored
    /// (simulates one block failing while others succeed)
    pub ignore_writes_at: Vec<u16>,
    /// SetCurrentConfig to this profile is acknowledged but ignored
    pub ignore_switch_to: Option<u8>,
    /// how the simulated mouse is connected
    pub connection: ConnectionKind,
}

impl FakeDevice {
    pub fn demo() -> Self {
        let mut d = FakeDevice {
            eeprom: vec![0xFF; 0x2000],
            profile: 0,
            online: true,
            battery: [0x41, 0x00, 0x0F, 0x70],
            ignore_writes: false,
            writes: Vec::new(),
            requests: 0,
            connects: 0,
            open_links: 0,
            mute_mouse_after: None,
            mouse_requests: 0,
            profile_images: [None, None, None, None],
            ignore_writes_at: Vec::new(),
            ignore_switch_to: None,
            connection: ConnectionKind::Wireless,
        };
        let put = |d: &mut FakeDevice, addr: usize, bytes: &[u8]| d.eeprom[addr..addr + bytes.len()].copy_from_slice(bytes);
        // captured blocks
        put(&mut d, 0x0000, &[0x01, 0x54, 0x04, 0x51, 0x01, 0x54, 0x00, 0x55, 0x00, 0x55]);
        put(&mut d, 0x000A, &[0x01, 0x54]);
        put(&mut d, 0x000C, &[0x10, 0x12, 0x00, 0x33, 0x20, 0x20, 0x00, 0x15]);
        put(&mut d, 0x00A9, &[0x08, 0x4D, 0x01, 0x54, 0x06, 0x4F, 0x00, 0x55, 0x00, 0x55]);
        put(&mut d, 0x00B5, &[0x00, 0x55, 0x06, 0x4F, 0x00, 0x55]);
        // 0x004C is INVENTED (not captured): steady, medium brightness, medium speed, enabled
        put(&mut d, 0x004C, &[0x01, 0x54, 0x80, 0xD5, 0x03, 0x52, 0x01, 0x54]);
        // button defaults from PROTOCOL.md §6.1 (not captured on hardware)
        for (i, (c, v1)) in [(1u8, 1u8), (1, 2), (1, 4), (1, 8), (1, 16), (2, 1)].into_iter().enumerate() {
            put(&mut d, 0x0060 + 4 * i, &[c, v1, 0, proto::triple_crc(c, v1, 0)]);
        }
        // invented stages 3..8 and colours
        for (i, dpi_v) in [3200u32, 6400, 800, 1600, 2400, 12000].iter().enumerate() {
            let (x, y, ex) = dpi::encode(Sensor::Paw3395Se, *dpi_v, *dpi_v).expect("encodable");
            put(&mut d, 0x000C + 4 * (i + 2), &[x, y, ex, proto::triple_crc(x, y, ex)]);
        }
        let colors = [(0xE5, 0x39, 0x35), (0x1E, 0x88, 0xE5), (0x43, 0xA0, 0x47), (0xFB, 0x8C, 0x00)];
        for i in 0..8 {
            let (r, g, b) = colors[i % 4];
            put(&mut d, 0x002C + 4 * i, &[r, g, b, proto::triple_crc(r, g, b)]);
        }
        // macro slots (PROTOCOL.md §6.4): factory header `08 02×8 FF×22`, count 0; slot 2 holds 6 invented events
        for n in 0..proto::MACRO_SLOTS {
            let base = proto::macro_base(n) as usize;
            let mut header = vec![0x08u8];
            header.extend([2u8; 8]);
            header.extend([0xFFu8; 22]);
            put(&mut d, base, &header);
            put(&mut d, base + 31, &[0]);
        }
        // slot 2 holds a valid invented macro (Ctrl+C, then a left click): 6 events + checksum
        {
            use crate::macros::{Edge, MacroEvent, MacroImage};
            let ev = [
                MacroEvent::modifier(Edge::Down, 0x01, 10),
                MacroEvent::key(Edge::Down, 0x06, 10),
                MacroEvent::key(Edge::Up, 0x06, 10),
                MacroEvent::modifier(Edge::Up, 0x01, 20),
                MacroEvent::mouse(Edge::Down, 1, 10),
                MacroEvent::mouse(Edge::Up, 1, 10),
            ];
            let image = MacroImage::from_events(&ev).expect("demo macro is valid");
            put(&mut d, proto::macro_base(2) as usize, image.bytes());
        }
        d
    }

    /// Answer one 17-byte request like the dongle does. `None` = no reply.
    pub fn handle(&mut self, frame: &[u8; FRAME_LEN]) -> Option<[u8; FRAME_LEN]> {
        let p = &frame[1..];
        let op = p[0];
        let mut r = [0u8; PAYLOAD_LEN];
        r[0] = op;
        self.requests += 1;
        let mouse_side = !matches!(op, 0x03 | 0x1D);
        if mouse_side && !self.online {
            return None; // observed: mouse-side requests get no reply at all
        }
        if mouse_side {
            self.mouse_requests += 1;
            if self.mute_mouse_after.is_some_and(|n| self.mouse_requests > n) {
                return None;
            }
        }
        match op {
            0x03 => {
                r[4] = 1;
                r[5] = self.online as u8;
                r[6..9].copy_from_slice(&[0x8B, 0xE3, 0x41]);
            }
            0x04 => r[5..9].copy_from_slice(&self.battery),
            0x0E => {
                r[4] = 1;
                r[5] = self.profile;
            }
            0x10 => {
                r[4] = 3;
                r[5] = 2;
                r[6] = 31;
            }
            0x12 => {
                r[4] = 2;
                r[5] = 0x03;
                r[6] = 0x15;
            }
            0x1D => r[1] = 1, // observed: dongle version -> status Fail
            0x08 | 0x07 => {
                let addr = u16::from_be_bytes([p[2], p[3]]) as usize;
                let len = (p[4] as usize).min(10);
                r[2..5].copy_from_slice(&p[2..5]);
                if addr + len > self.eeprom.len() {
                    r[1] = 2; // EEPROMError
                } else if op == 0x08 {
                    r[5..5 + len].copy_from_slice(&self.eeprom[addr..addr + len]);
                } else {
                    self.writes.push(*frame);
                    if !self.ignore_writes && !self.ignore_writes_at.contains(&(addr as u16)) {
                        self.eeprom[addr..addr + len].copy_from_slice(&p[5..5 + len]);
                    }
                }
            }
            0x0F => {
                self.writes.push(*frame);
                if !self.ignore_writes && self.ignore_switch_to != Some(p[5]) && p[5] < 4 && p[5] != self.profile {
                    let old = self.profile as usize;
                    let new = p[5] as usize;
                    self.profile_images[old] = Some(self.eeprom.clone());
                    if let Some(img) = self.profile_images[new].take() {
                        self.eeprom = img;
                    }
                    self.profile = p[5];
                } else if !self.ignore_writes && self.ignore_switch_to != Some(p[5]) {
                    self.profile = p[5];
                }
            }
            _ => r[1] = 0xFF, // NotSupport
        }
        r[15] = proto::checksum(&r);
        let mut out = [0u8; FRAME_LEN];
        out[0] = REPORT_ID;
        out[1..].copy_from_slice(&r);
        Some(out)
    }
}

#[derive(Clone)]
pub struct FakeConnector {
    pub device: Arc<Mutex<FakeDevice>>,
}

impl FakeConnector {
    pub fn demo() -> Self {
        Self { device: Arc::new(Mutex::new(FakeDevice::demo())) }
    }
}

impl Connector for FakeConnector {
    fn connect(&mut self) -> Result<(Box<dyn Link>, PathBuf, String), BackendError> {
        if let Ok(mut d) = self.device.lock() {
            d.connects += 1;
            d.open_links += 1;
        }
        let link = FakeLink { device: self.device.clone(), log: Vec::new() };
        Ok((Box::new(link), PathBuf::from("demo (simulated device)"), "demo".into()))
    }
}

pub struct FakeLink {
    device: Arc<Mutex<FakeDevice>>,
    log: Vec<String>,
}

impl Drop for FakeLink {
    fn drop(&mut self) {
        if let Ok(mut d) = self.device.lock() {
            d.open_links = d.open_links.saturating_sub(1);
        }
    }
}

impl FakeLink {
    fn send(&mut self, tx: [u8; FRAME_LEN], label: String) -> Option<Payload> {
        self.log.push(format!("TX {}  ({label})", hex(&tx)));
        let reply = self.device.lock().ok()?.handle(&tx);
        match reply {
            Some(rx) => {
                self.log.push(format!("RX {}", hex(&rx)));
                let mut p = [0u8; PAYLOAD_LEN];
                p.copy_from_slice(&rx[1..]);
                Some(p)
            }
            None => {
                self.log.push("   (no reply)".into());
                None
            }
        }
    }
}

impl Link for FakeLink {
    fn query(&mut self, q: Query) -> Result<Option<Payload>, BackendError> {
        Ok(self.send(q.frame(), q.label()))
    }
    fn write(&mut self, f: &WriteFrame) -> Result<Option<Payload>, BackendError> {
        Ok(self.send(*f.bytes(), format!("WRITE op 0x{:02X}", f.opcode())))
    }
    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
    fn connection(&self) -> Option<ConnectionKind> {
        self.device.lock().ok().map(|d| d.connection)
    }
}

/// Ok payload helper: matched reply with status Success.
pub fn ok(p: Option<Payload>) -> Option<Payload> {
    p.filter(|p| decode::status(p) == 0)
}

/// EepromBlock that a GetEEPROM payload belongs to (from its echoed address).
pub fn block_of(addr: u16) -> Option<EepromBlock> {
    Some(match addr {
        0x0000 => EepromBlock::RateDpi,
        0x000A => EepromBlock::Lod,
        0x000C | 0x0014 | 0x001C | 0x0024 => EepromBlock::DpiSlots(((addr - 0x000C) / 8) as u8),
        0x002C | 0x0034 | 0x003C | 0x0044 => EepromBlock::DpiColors(((addr - 0x002C) / 8) as u8),
        0x00A9 => EepromBlock::FunctionBlock,
        0x00B5 => EepromBlock::SensorPerf,
        0x004C => EepromBlock::DpiLight,
        0x0060 | 0x0068 | 0x0070 => EepromBlock::Buttons(((addr - 0x0060) / 8) as u8),
        _ => return None,
    })
}
