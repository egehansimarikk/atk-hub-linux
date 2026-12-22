//! Supported-device registry and the manual "Add device" scan.
//!
//! Adding a future ATK / VXE model that speaks the same protocol is one entry in
//! [`SUPPORTED`]. The scan only reads `/sys/class/hidraw/*/device/uevent` (via
//! `atk_hub_core::discover`); it never opens a `/dev/hidraw*` node and never sends a
//! frame, so an unknown device can not receive an R1 SE+ command from here.

use atk_hub_core::discover;
use std::collections::BTreeMap;

/// One device model the panel knows how to talk to.
pub struct DeviceSpec {
    pub vid: u32,
    pub pid: u32,
    /// Name shown in the sidebar, the device flyout and the Home page.
    pub name: &'static str,
    /// Receiver / chip family, shown under the name in the Add Device dialog.
    pub chip: &'static str,
}

pub const SUPPORTED: &[DeviceSpec] = &[
    DeviceSpec { vid: 0x373B, pid: 0x1085, name: "VXE R1SE+", chip: "1K dongle" },
    // the same mouse on its USB cable
    DeviceSpec { vid: 0x3554, pid: 0xF58F, name: "VXE R1SE+", chip: "USB" },
];

/// Vendor IDs whose unknown products are listed as "not supported yet".
pub const VENDOR_IDS: &[u32] = &[0x373B];

/// Vendor IDs worth naming in a report or reading in the Testing page: ATK's own, plus the
/// Compx ID the mice use on their USB cable (shared with other brands, so it is not part of
/// the Add Device list).
pub fn is_known_vendor(vid: u32) -> bool {
    VENDOR_IDS.contains(&vid) || vid == discover::WIRED_VID
}

pub fn find(vid: u32, pid: u32) -> Option<(usize, &'static DeviceSpec)> {
    SUPPORTED.iter().enumerate().find(|(_, s)| s.vid == vid && s.pid == pid)
}

pub fn vid_pid(vid: u32, pid: u32) -> String {
    format!("{vid:04X}:{pid:04X}")
}

/// Config value that pins a device (`"373B:1085"`).
pub fn spec_key(s: &DeviceSpec) -> String {
    vid_pid(s.vid, s.pid)
}

/// Spec pinned in the config; falls back to the first supported device.
pub fn pinned_or_default(key: &str) -> &'static DeviceSpec {
    SUPPORTED.iter().find(|s| spec_key(s).eq_ignore_ascii_case(key)).unwrap_or(&SUPPORTED[0])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Index into [`SUPPORTED`].
    Supported(usize),
    /// Matching vendor ID, product not in the registry.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanEntry {
    pub vid: u32,
    pub pid: u32,
    /// Product string from the kernel, may be empty.
    pub hid_name: String,
    /// Number of hidraw nodes (interfaces) with this VID:PID.
    pub nodes: usize,
    pub found: Found,
}

/// Classify raw `(vid, pid, hid_name)` triples: dedupe per VID:PID, drop foreign vendors.
pub fn classify(raw: impl IntoIterator<Item = (u32, u32, String)>) -> Vec<ScanEntry> {
    let mut map: BTreeMap<(u32, u32), ScanEntry> = BTreeMap::new();
    for (vid, pid, hid_name) in raw {
        let found = match find(vid, pid) {
            Some((i, _)) => Found::Supported(i),
            None if VENDOR_IDS.contains(&vid) => Found::Unsupported,
            None => continue,
        };
        map.entry((vid, pid)).and_modify(|e| e.nodes += 1).or_insert(ScanEntry { vid, pid, hid_name, nodes: 1, found });
    }
    map.into_values().collect()
}

/// One sysfs pass over the hidraw class. Supported devices sort first.
pub fn scan() -> std::io::Result<Vec<ScanEntry>> {
    let mut out = classify(discover::enumerate()?.into_iter().map(|n| (n.vid, n.pid, n.hid_name)));
    out.sort_by_key(|e| matches!(e.found, Found::Unsupported));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_the_r1se_dongle() {
        assert_eq!(SUPPORTED[0].vid, discover::VID);
        assert_eq!(SUPPORTED[0].pid, discover::PID);
        assert!(find(0x373B, 0x1085).is_some());
    }

    #[test]
    fn registry_and_core_agree_on_every_supported_id() {
        for s in SUPPORTED {
            assert!(discover::ConnectionKind::from_ids(s.vid, s.pid).is_some(), "{}", spec_key(s));
        }
        assert_eq!(SUPPORTED.len(), discover::TARGETS.len());
        assert!(find(0x3554, 0xF58F).is_some());
    }

    #[test]
    fn dongle_and_cable_are_listed_separately() {
        let r = classify([(0x373B, 0x1085, String::new()), (0x3554, 0xF58F, String::new()), (0x3554, 0xF58F, String::new())]);
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|e| matches!(e.found, Found::Supported(_))));
    }

    #[test]
    fn classify_dedupes_and_filters() {
        let raw = vec![
            (0x373B, 0x1085, "dongle".to_string()),
            (0x373B, 0x1085, "dongle".to_string()),
            (0x373B, 0x2222, "future".to_string()),
            (0x046D, 0xC52B, "other vendor".to_string()),
        ];
        let r = classify(raw);
        assert_eq!(r.len(), 2);
        let sup = r.iter().find(|e| e.pid == 0x1085).unwrap();
        assert_eq!((sup.nodes, &sup.found), (2, &Found::Supported(0)));
        let unk = r.iter().find(|e| e.pid == 0x2222).unwrap();
        assert_eq!(unk.found, Found::Unsupported);
    }

    #[test]
    fn empty_scan_is_empty() {
        assert!(classify(Vec::new()).is_empty());
    }

    #[test]
    fn pinned_key_roundtrip_and_fallback() {
        assert_eq!(spec_key(&SUPPORTED[0]), "373B:1085");
        assert_eq!(pinned_or_default("373b:1085").pid, 0x1085);
        assert_eq!(pinned_or_default("").pid, SUPPORTED[0].pid);
        assert_eq!(vid_pid(0x373B, 0x12), "373B:0012");
    }
}
