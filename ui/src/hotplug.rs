//! USB hotplug detection through the kernel's `NETLINK_KOBJECT_UEVENT` socket.
//!
//! One dedicated thread blocks in `poll(2)` with an infinite timeout on two fds: the
//! netlink socket and an eventfd used only to wake it for shutdown. There is no polling
//! loop and no timer; the thread sleeps until the kernel actually emits an event.
//!
//! Only kernel-originated (`nl_pid == 0`) messages with `SUBSYSTEM=hidraw` are looked
//! at, and nothing here ever opens `/dev/hidraw*` or sends HID traffic: the caller
//! decides what to do with an [`Event`].

use atk_hub_core::discover::TARGETS;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const NETLINK_KOBJECT_UEVENT: libc::c_int = 15;
/// Multicast group 1 = events straight from the kernel (group 2 is udev's re-broadcast).
const KERNEL_GROUP: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Added,
    Removed,
}

/// The fields of a uevent we care about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Uevent {
    pub action: String,
    pub subsystem: String,
    pub devpath: String,
    pub devname: String,
}

/// Parse `add@/devices/...\0KEY=value\0KEY=value\0...`. Messages without a `KEY=value`
/// body (e.g. libudev's binary framing) yield `None`.
pub fn parse_uevent(buf: &[u8]) -> Option<Uevent> {
    let mut ev = Uevent::default();
    let mut any = false;
    for part in buf.split(|&b| b == 0).skip(1) {
        let Ok(s) = std::str::from_utf8(part) else { continue };
        let Some((k, v)) = s.split_once('=') else { continue };
        any = true;
        match k {
            "ACTION" => ev.action = v.to_string(),
            "SUBSYSTEM" => ev.subsystem = v.to_string(),
            "DEVPATH" => ev.devpath = v.to_string(),
            "DEVNAME" => ev.devname = v.to_string(),
            _ => {}
        }
    }
    any.then_some(ev)
}

/// Decide whether a uevent is an `add` / `remove` of our dongle or wired mouse. The hid parent of a
/// hidraw node is named `0003:373B:1085.XXXX` in `DEVPATH`; for `remove` the node that
/// is currently open in the panel (`active`, e.g. `hidraw3`) matches too, which also
/// covers `--device` overrides. `add` is matched by VID:PID only so an unrelated device
/// that reuses a hidraw number never triggers a read.
pub fn classify(ev: &Uevent, active: Option<&str>) -> Option<Event> {
    if ev.subsystem != "hidraw" {
        return None;
    }
    let event = match ev.action.as_str() {
        "add" => Event::Added,
        "remove" => Event::Removed,
        _ => return None,
    };
    let devpath = ev.devpath.to_ascii_uppercase();
    let by_ids = TARGETS.iter().any(|(vid, pid, _)| devpath.contains(&format!("{vid:04X}:{pid:04X}")));
    let by_node = event == Event::Removed
        && active.is_some_and(|a| !a.is_empty() && (ev.devname == a || ev.devpath.rsplit('/').next() == Some(a)));
    (by_ids || by_node).then_some(event)
}

/// Handle of the running listener. Dropping it (or calling [`Hotplug::shutdown`]) wakes
/// the thread through the eventfd and joins it.
pub struct Hotplug {
    stop: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Hotplug {
    /// Start the listener. `handler` runs on the listener thread for each matching event
    /// and must only post work elsewhere. `active` holds the hidraw node name (e.g.
    /// `hidraw3`) the panel last read from.
    pub fn start(active: Arc<Mutex<Option<String>>>, handler: impl Fn(Event) + Send + 'static) -> io::Result<Self> {
        let sock = open_netlink()?;
        // SAFETY: plain eventfd(2) call; the returned fd is owned from here on.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a freshly created, valid fd that nothing else owns.
        let stop = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
        let stop_for_thread = stop.clone();
        let thread = std::thread::Builder::new().name("atk-hotplug".into()).spawn(move || {
            listen(&sock, &stop_for_thread, &active, &handler);
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    /// Wake the thread and wait for it to exit.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        if let Some(t) = self.thread.take() {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes from a valid u64 to our own eventfd.
            unsafe { libc::write(self.stop.as_raw_fd(), (&one as *const u64).cast(), 8) };
            let _ = t.join();
        }
    }
}

impl Drop for Hotplug {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn open_netlink() -> io::Result<OwnedFd> {
    // SAFETY: socket(2) with constant arguments.
    let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a freshly created, valid fd that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: an all-zero sockaddr_nl is a valid value; the fields we need are set below.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = KERNEL_GROUP;
    // SAFETY: `addr` outlives the call and the length matches its type.
    let rc = unsafe { libc::bind(fd.as_raw_fd(), (&addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn listen(sock: &OwnedFd, stop: &OwnedFd, active: &Mutex<Option<String>>, handler: &dyn Fn(Event)) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let mut fds = [
            libc::pollfd { fd: sock.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `fds` is a valid array of 2 pollfd; timeout -1 = block until an event.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[1].revents != 0 {
            return; // shutdown requested
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN == 0 {
            continue;
        }
        // SAFETY: zeroed sockaddr_nl is valid; `buf` and `from` are valid for the given lengths.
        let mut from: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut from_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        let n = unsafe {
            libc::recvfrom(sock.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0, (&mut from as *mut libc::sockaddr_nl).cast(), &mut from_len)
        };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            continue; // e.g. ENOBUFS after a burst: just wait for the next event
        }
        if from.nl_pid != 0 {
            continue; // only the kernel may report hotplug, ignore user-space senders
        }
        let Some(ev) = parse_uevent(&buf[..n as usize]) else { continue };
        let node = active.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(kind) = classify(&ev, node.as_deref()) {
            handler(kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(action: &str, devpath: &str, name: &str, sub: &str) -> Vec<u8> {
        format!("{action}@{devpath}\0ACTION={action}\0DEVPATH={devpath}\0SUBSYSTEM={sub}\0DEVNAME={name}\0MAJOR=244\0MINOR=3\0").into_bytes()
    }
    const PATH: &str = "/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.1/0003:373B:1085.0005/hidraw/hidraw3";

    #[test]
    fn parses_kernel_uevent() {
        let ev = parse_uevent(&msg("remove", PATH, "hidraw3", "hidraw")).unwrap();
        assert_eq!((ev.action.as_str(), ev.subsystem.as_str(), ev.devname.as_str()), ("remove", "hidraw", "hidraw3"));
        assert_eq!(ev.devpath, PATH);
        assert!(parse_uevent(b"libudev\0\xfe\xed\xca\xfe").is_none());
    }

    #[test]
    fn matches_our_dongle_only_and_only_for_hidraw() {
        let rm = parse_uevent(&msg("remove", PATH, "hidraw3", "hidraw")).unwrap();
        let add = parse_uevent(&msg("add", PATH, "hidraw3", "hidraw")).unwrap();
        assert_eq!(classify(&rm, None), Some(Event::Removed));
        assert_eq!(classify(&add, None), Some(Event::Added));
        let usb = parse_uevent(&msg("remove", PATH, "hidraw3", "usb")).unwrap();
        assert_eq!(classify(&usb, Some("hidraw3")), None);
        let change = parse_uevent(&msg("change", PATH, "hidraw3", "hidraw")).unwrap();
        assert_eq!(classify(&change, None), None);
    }

    #[test]
    fn matches_the_wired_mouse_but_not_other_products_of_that_vendor() {
        let path = "/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.1/0003:3554:F58F.000A/hidraw/hidraw1";
        for (action, want) in [("add", Event::Added), ("remove", Event::Removed)] {
            let ev = parse_uevent(&msg(action, path, "hidraw1", "hidraw")).unwrap();
            assert_eq!(classify(&ev, None), Some(want));
        }
        let other = parse_uevent(&msg("add", &path.replace("F58F", "F500"), "hidraw1", "hidraw")).unwrap();
        assert_eq!(classify(&other, None), None);
    }

    #[test]
    fn other_devices_are_ignored_but_the_active_node_counts_on_remove() {
        let other = "/devices/pci0000:00/usb1/1-3/1-3:1.0/0003:046D:C52B.0009/hidraw/hidraw7";
        let rm = parse_uevent(&msg("remove", other, "hidraw7", "hidraw")).unwrap();
        let add = parse_uevent(&msg("add", other, "hidraw7", "hidraw")).unwrap();
        assert_eq!(classify(&rm, None), None);
        assert_eq!(classify(&rm, Some("hidraw3")), None);
        assert_eq!(classify(&rm, Some("hidraw7")), Some(Event::Removed));
        assert_eq!(classify(&add, Some("hidraw7")), None, "add is matched by VID:PID only");
    }

    #[test]
    fn listener_starts_and_shuts_down_cleanly() {
        // Netlink may be unavailable in a sandbox; the shutdown path is what matters.
        if let Ok(h) = Hotplug::start(Arc::new(Mutex::new(None)), |_| {}) {
            h.shutdown();
        }
    }
}
