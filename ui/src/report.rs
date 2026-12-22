//! "Copy Report": a Markdown summary for the GitHub device-report form.
//!
//! Everything comes from sysfs, `/proc` and `/etc/os-release`; no `/dev/hidraw*` node is ever
//! opened. The report is always English, whatever the interface language, because it is
//! pasted into an issue. Bus paths, serial numbers, the host name, the user name and home
//! directories are left out.

use crate::devices;
use atk_hub_core::discover::{self, ConnectionKind};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_FIELD: usize = 300;

/// One hidraw node, reduced to what may appear in a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub vid: u32,
    pub pid: u32,
    pub hid_name: String,
    /// `hidraw3`
    pub node: String,
    /// `input1`: the USB interface part of `HID_PHYS`, without the bus path.
    pub interface: String,
}

#[derive(Debug, Clone, Default)]
pub struct Input {
    pub nodes: Vec<Node>,
    pub scan_error: Option<String>,
    pub app_version: String,
    pub kernel: String,
    pub distro: String,
    pub last_read: String,
    pub state: String,
    pub error: String,
    pub home: String,
    pub user: String,
}

/// Fill in the parts that come from the system (sysfs, /proc, /etc). Read-only.
pub fn collect(last_read: String, state: String, error: String) -> Input {
    let (nodes, scan_error) = match discover::enumerate() {
        Ok(n) => (
            n.into_iter()
                .filter(|n| devices::is_known_vendor(n.vid))
                .map(|n| Node {
                    vid: n.vid,
                    pid: n.pid,
                    interface: n.phys.rsplit_once('/').map(|(_, i)| i.to_string()).unwrap_or_default(),
                    hid_name: n.hid_name,
                    node: n.name,
                })
                .collect(),
            None,
        ),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    Input {
        nodes,
        scan_error,
        app_version: env!("CARGO_PKG_VERSION").into(),
        kernel: std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default(),
        distro: std::fs::read_to_string("/etc/os-release").map(|s| pretty_name(&s)).unwrap_or_default(),
        last_read,
        state,
        error,
        home: env("HOME"),
        user: env("USER"),
    }
}

fn pretty_name(os_release: &str) -> String {
    let get = |key: &str| os_release.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().trim_matches(['"', '\'']).to_string());
    get("PRETTY_NAME=").or_else(|| get("NAME=")).unwrap_or_default()
}

/// Drop home directories and the user name from free text.
fn redact(text: &str, home: &str, user: &str) -> String {
    let mut s = text.to_string();
    if home.len() > 1 {
        s = s.replace(home.trim_end_matches('/'), "~");
    }
    // any other /home/<name>
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.find("/home/") {
        out.push_str(&rest[..i]);
        out.push('~');
        let tail = &rest[i + "/home/".len()..];
        rest = &tail[tail.find(['/', ' ', ':', '"', '\'']).unwrap_or(tail.len())..];
    }
    out.push_str(rest);
    if user.is_empty() {
        return out;
    }
    // the bare user name, whole words only
    let mut s = String::with_capacity(out.len());
    let mut word = String::new();
    for c in out.chars().chain(['\0']) {
        if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') {
            word.push(c);
        } else {
            s.push_str(if word == user { "<user>" } else { &word });
            word.clear();
            if c != '\0' {
                s.push(c);
            }
        }
    }
    s
}

/// Inline code that cannot break out of its backticks or its line.
fn code(text: &str) -> String {
    let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else if c == '`' { '\'' } else { c }).take(MAX_FIELD).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "unknown".into()
    } else {
        format!("`{clean}`")
    }
}

pub fn build(i: &Input) -> String {
    let safe = |s: &str| code(&redact(s, &i.home, &i.user));
    let mut out = String::from("### ATK Hub Linux device report\n\n");
    let _ = writeln!(out, "- App version: {}", code(&i.app_version));
    let _ = writeln!(out, "- Kernel: Linux {}", code(&i.kernel));
    let _ = writeln!(out, "- Distribution: {}", code(&i.distro));
    let _ = writeln!(out, "- Last successful read: {}", safe(&i.last_read));
    let _ = writeln!(out, "- State: {}", safe(&i.state));
    let _ = writeln!(out, "- Last read error: {}", if i.error.trim().is_empty() { "none".into() } else { safe(&i.error) });

    out.push_str("\n#### Devices\n\n");
    if let Some(e) = &i.scan_error {
        let _ = writeln!(out, "Scan failed: {}", safe(e));
        return out;
    }
    let mut by_id: BTreeMap<(u32, u32), Vec<&Node>> = BTreeMap::new();
    for n in &i.nodes {
        by_id.entry((n.vid, n.pid)).or_default().push(n);
    }
    if by_id.is_empty() {
        out.push_str("No ATK / VXE device found.\n");
    }
    for ((vid, pid), nodes) in by_id {
        let link = match ConnectionKind::from_ids(vid, pid) {
            Some(ConnectionKind::Wireless) => "wireless (receiver)",
            Some(ConnectionKind::Wired) => "wired (USB cable)",
            None => "unknown",
        };
        let ifaces: Vec<String> =
            nodes.iter().map(|n| if n.interface.is_empty() { n.node.clone() } else { format!("{} ({})", n.node, n.interface) }).collect();
        let _ = writeln!(out, "- **{}**", devices::vid_pid(vid, pid));
        let _ = writeln!(out, "  - HID_NAME: {}", safe(&nodes[0].hid_name));
        let _ = writeln!(out, "  - Support: {}", if devices::find(vid, pid).is_some() { "supported" } else { "not supported yet" });
        let _ = writeln!(out, "  - Connection: {link}");
        let _ = writeln!(out, "  - hidraw interfaces: {} · {}", nodes.len(), code(&ifaces.join(", ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(vid: u32, pid: u32, name: &str, n: &str, i: &str) -> Node {
        Node { vid, pid, hid_name: name.into(), node: n.into(), interface: i.into() }
    }

    #[test]
    fn report_groups_interfaces_per_device() {
        let r = build(&Input {
            nodes: vec![
                node(0x373B, 0x1085, "CX dongle", "hidraw3", "input0"),
                node(0x373B, 0x1085, "CX dongle", "hidraw4", "input1"),
                node(0x373B, 0x2222, "Future", "hidraw7", ""),
            ],
            app_version: "0.1.0".into(),
            kernel: "7.3.9\n".into(),
            distro: "PikaOS 4".into(),
            ..Default::default()
        });
        assert!(r.contains("- **373B:1085**\n  - HID_NAME: `CX dongle`\n  - Support: supported\n  - Connection: wireless (receiver)\n  - hidraw interfaces: 2 · `hidraw3 (input0), hidraw4 (input1)`"), "{r}");
        assert!(r.contains("- **373B:2222**\n  - HID_NAME: `Future`\n  - Support: not supported yet\n  - Connection: unknown\n  - hidraw interfaces: 1 · `hidraw7`"), "{r}");
        assert!(r.contains("Linux `7.3.9`") && r.contains("- Last read error: none"), "{r}");
    }

    #[test]
    fn personal_data_is_removed() {
        let r = build(&Input {
            error: "/home/alice/x.toml and /home/bob/y: denied for alice, not malice".into(),
            home: "/home/alice".into(),
            user: "alice".into(),
            ..Default::default()
        });
        assert!(r.contains("`~/x.toml and ~/y: denied for <user>, not malice`"), "{r}");
        assert!(!r.contains("/home/") && !r.contains("bob"));
    }

    #[test]
    fn device_strings_cannot_break_the_markdown() {
        let r = build(&Input { nodes: vec![node(0x373B, 1, "a`b\n# c", "hidraw0", "input0")], ..Default::default() });
        assert!(r.contains("HID_NAME: `a'b # c`"), "{r}");
        assert!(build(&Input::default()).contains("No ATK / VXE device found."));
    }

    #[test]
    fn distro_name() {
        assert_eq!(pretty_name("NAME=\"X\"\nPRETTY_NAME=\"X 4\"\n"), "X 4");
        assert_eq!(pretty_name("NAME=X\n"), "X");
    }
}
