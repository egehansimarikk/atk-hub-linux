//! Find the hidraw node of the R1 SE+ (1K dongle 373B:1085, or the mouse itself on
//! its USB cable, 3554:F58F) whose report descriptor contains the vendor collection
//! usage page 0xFF04 / usage 0x02 (the WebHID filter used by ATK HUB). Only reads
//! sysfs; never touches /dev/hidraw*.

use crate::descriptor::{self, Collection};
use std::fs;
use std::path::{Path, PathBuf};

pub const VID: u32 = 0x373B;
pub const PID: u32 = 0x1085;
/// The mouse itself when connected by USB cable (`Compx VXE R1SE+`).
pub const WIRED_VID: u32 = 0x3554;
pub const WIRED_PID: u32 = 0xF58F;
/// Every USB ID the tools talk to.
pub const TARGETS: &[(u32, u32, ConnectionKind)] =
    &[(VID, PID, ConnectionKind::Wireless), (WIRED_VID, WIRED_PID, ConnectionKind::Wired)];
pub const MATCH_USAGE_PAGE: u32 = 0xFF04;
pub const MATCH_USAGE: u32 = 0x02;

/// How the mouse is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    /// Through the 1K dongle.
    Wireless,
    /// Directly over the USB cable.
    Wired,
}

impl ConnectionKind {
    pub fn from_ids(vid: u32, pid: u32) -> Option<Self> {
        TARGETS.iter().find(|t| (t.0, t.1) == (vid, pid)).map(|t| t.2)
    }
}

#[derive(Debug)]
pub struct HidrawNode {
    pub name: String,
    pub dev_path: PathBuf,
    pub bus: u32,
    pub vid: u32,
    pub pid: u32,
    pub hid_name: String,
    pub phys: String,
    pub collections: Vec<Collection>,
    pub descriptor_error: Option<String>,
}

impl HidrawNode {
    pub fn is_target_device(&self) -> bool {
        self.connection().is_some()
    }
    pub fn connection(&self) -> Option<ConnectionKind> {
        ConnectionKind::from_ids(self.vid, self.pid)
    }
    pub fn has_match_collection(&self) -> bool {
        self.collections
            .iter()
            .any(|c| c.usage_page == MATCH_USAGE_PAGE && c.usage == MATCH_USAGE)
    }
}

/// The one node to open: `device_override` if given, else the command interface of a
/// supported device. With both the cable and the dongle plugged in, the cable wins;
/// the other one is never opened.
pub fn select_node(nodes: Vec<HidrawNode>, device_override: Option<&Path>) -> Option<HidrawNode> {
    match device_override {
        Some(p) => nodes.into_iter().find(|n| n.dev_path == p),
        None => nodes
            .into_iter()
            .filter(|n| n.is_target_device() && n.has_match_collection())
            .min_by_key(|n| n.connection() != Some(ConnectionKind::Wired)),
    }
}

/// Parse `HID_ID=0003:0000373B:00001085`.
fn parse_hid_id(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.split(':');
    let bus = u32::from_str_radix(it.next()?, 16).ok()?;
    let vid = u32::from_str_radix(it.next()?, 16).ok()?;
    let pid = u32::from_str_radix(it.next()?, 16).ok()?;
    Some((bus, vid, pid))
}

pub fn enumerate() -> std::io::Result<Vec<HidrawNode>> {
    let mut nodes = Vec::new();
    let mut entries: Vec<_> = fs::read_dir("/sys/class/hidraw")?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let dev_dir = e.path().join("device");
        let uevent = match fs::read_to_string(dev_dir.join("uevent")) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let (mut bus, mut vid, mut pid) = (0, 0, 0);
        let (mut hid_name, mut phys) = (String::new(), String::new());
        for line in uevent.lines() {
            if let Some(v) = line.strip_prefix("HID_ID=") {
                if let Some((b, v2, p)) = parse_hid_id(v) {
                    bus = b;
                    vid = v2;
                    pid = p;
                }
            } else if let Some(v) = line.strip_prefix("HID_NAME=") {
                hid_name = v.to_string();
            } else if let Some(v) = line.strip_prefix("HID_PHYS=") {
                phys = v.to_string();
            }
        }
        let (collections, descriptor_error) = match fs::read(dev_dir.join("report_descriptor")) {
            Ok(d) => (descriptor::parse(&d), None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        nodes.push(HidrawNode {
            dev_path: PathBuf::from("/dev").join(&name),
            name,
            bus,
            vid,
            pid,
            hid_name,
            phys,
            collections,
            descriptor_error,
        });
    }
    Ok(nodes)
}

pub fn print_node(n: &HidrawNode) {
    println!(
        "{} ({})  bus={:04X} {:04X}:{:04X}  \"{}\"  phys={}",
        n.dev_path.display(),
        n.name,
        n.bus,
        n.vid,
        n.pid,
        n.hid_name,
        n.phys
    );
    if let Some(e) = &n.descriptor_error {
        println!("    (report_descriptor unreadable: {e})");
    }
    for c in &n.collections {
        let mark = if c.usage_page == MATCH_USAGE_PAGE && c.usage == MATCH_USAGE { "  <== match" } else { "" };
        println!("    collection usage_page=0x{:04X} usage=0x{:02X}{}", c.usage_page, c.usage, mark);
        for (id, l) in &c.reports {
            println!(
                "      report_id={:<3} input={}B output={}B feature={}B",
                id,
                descriptor::bytes(l.input_bits),
                descriptor::bytes(l.output_bits),
                descriptor::bytes(l.feature_bits)
            );
        }
    }
}

/// Report lengths for a report ID across all collections of the node.
pub fn report_lens(n: &HidrawNode, id: u8) -> Option<descriptor::ReportLens> {
    let mut acc: Option<descriptor::ReportLens> = None;
    for c in &n.collections {
        if let Some(l) = c.reports.get(&id) {
            let a = acc.get_or_insert_with(Default::default);
            a.input_bits += l.input_bits;
            a.output_bits += l.output_bits;
            a.feature_bits += l.feature_bits;
        }
    }
    acc
}
