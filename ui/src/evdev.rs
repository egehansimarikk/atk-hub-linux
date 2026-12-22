//! evdev reader for the Testing page.
//!
//! One thread, alive only while the page is open. It opens the mouse's `/dev/input/event*`
//! nodes read-only, never grabs them, and never touches `/dev/hidraw*`. Between events it
//! sleeps in `poll(2)`; dropping the [`Reader`] wakes it through an eventfd, joins it and
//! closes every node.

use crate::devices;
use crate::testing::{Decoder, Engine, View};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// `EVIOCSCLOCKID` = `_IOW('E', 0xa0, int)`: selects the timestamp clock of this file handle only.
const EVIOCSCLOCKID: u32 = 0x4004_45A0;
const BTN_LEFT: usize = 0x110;
const REL_X: usize = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Reading; the names of the opened devices.
    Reading(String),
    /// A mouse is there, but its event node may not be opened.
    Permission,
    /// No mouse, or it was unplugged.
    NotFound,
    Failed(String),
}

pub enum Update {
    Status(Status),
    View(Box<View>),
}

pub fn lock(e: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    e.lock().unwrap_or_else(|p| p.into_inner())
}

/// The clock used for event timestamps, in µs.
pub fn now_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid timespec to write to; CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// Test a bit in a sysfs capability bitmap (hex machine words, most significant first).
fn has_bit(caps: &str, bit: usize) -> bool {
    let bits = usize::BITS as usize;
    caps.split_whitespace().rev().nth(bit / bits).and_then(|w| u64::from_str_radix(w, 16).ok()).is_some_and(|w| w >> (bit % bits) & 1 == 1)
}

#[derive(Debug)]
struct Candidate {
    dev: PathBuf,
    name: String,
    supported: bool,
}

/// Event nodes that report pointer movement and a left button and belong to an ATK / VXE
/// device. Supported models win; other models of the same vendors are used only without one.
fn candidates(class_dir: &Path) -> io::Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(class_dir)?.flatten() {
        let node = e.file_name();
        if !node.to_string_lossy().starts_with("event") {
            continue;
        }
        let read = |p: &str| std::fs::read_to_string(e.path().join("device").join(p)).unwrap_or_default().trim().to_string();
        let id = |p: &str| u32::from_str_radix(&read(p), 16).unwrap_or(0);
        let (vid, pid) = (id("id/vendor"), id("id/product"));
        if !devices::is_known_vendor(vid) || !has_bit(&read("capabilities/key"), BTN_LEFT) || !has_bit(&read("capabilities/rel"), REL_X) {
            continue;
        }
        out.push(Candidate { dev: Path::new("/dev/input").join(&node), name: read("name"), supported: devices::find(vid, pid).is_some() });
    }
    if out.iter().any(|c| c.supported) {
        out.retain(|c| c.supported);
    }
    out.sort_by(|a, b| a.dev.cmp(&b.dev));
    Ok(out)
}

struct Node {
    file: File,
    decoder: Decoder,
}

fn open(dev: &Path) -> io::Result<Node> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(dev)?;
    let clock: libc::c_int = libc::CLOCK_MONOTONIC;
    // SAFETY: valid fd; EVIOCSCLOCKID reads one int from the pointer.
    if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSCLOCKID as _, &clock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Node { file, decoder: Decoder::default() })
}

fn open_all() -> Result<(Vec<Node>, String), Status> {
    let found = candidates(Path::new("/sys/class/input")).map_err(|e| Status::Failed(e.to_string()))?;
    let (mut nodes, mut names, mut denied, mut error) = (Vec::new(), Vec::new(), false, None);
    for c in found {
        match open(&c.dev) {
            Ok(n) => {
                nodes.push(n);
                names.push(format!("{} ({})", c.name, c.dev.display()));
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied = true,
            Err(e) => error = Some(format!("{}: {e}", c.dev.display())),
        }
    }
    match (nodes.is_empty(), denied, error) {
        (false, ..) => Ok((nodes, names.join(" · "))),
        (_, true, _) => Err(Status::Permission),
        (_, _, Some(e)) => Err(Status::Failed(e)),
        _ => Err(Status::NotFound),
    }
}

/// Read everything queued on one node. `false` = the device is gone.
fn drain(node: &mut Node, engine: &Mutex<Engine>) -> bool {
    const N: usize = 64;
    // SAFETY: input_event is plain old data; all zeroes is a valid value.
    let mut buf: [libc::input_event; N] = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::input_event>();
    loop {
        // SAFETY: `buf` is valid for the given number of bytes; the kernel writes whole events.
        let n = unsafe { libc::read(node.file.as_raw_fd(), buf.as_mut_ptr().cast(), size * N) };
        if n < 0 {
            match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return true,
                _ => return false, // ENODEV after an unplug
            }
        }
        let count = n as usize / size;
        if count == 0 {
            return false;
        }
        let mut e = lock(engine);
        for ev in &buf[..count] {
            let ts = ev.time.tv_sec as u64 * 1_000_000 + ev.time.tv_usec as u64;
            node.decoder.feed(ev.type_, ev.code, ev.value, ts, &mut e);
        }
        if count < N {
            return true;
        }
    }
}

struct Wake {
    fd: OwnedFd,
    stop: AtomicBool,
}

impl Wake {
    fn new() -> io::Result<Self> {
        // SAFETY: plain eventfd(2) call; the returned fd is owned from here on.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a freshly created, valid fd that nothing else owns.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) }, stop: AtomicBool::new(false) })
    }
    fn signal(&self) {
        let one: u64 = 1;
        // SAFETY: writing 8 bytes from a valid u64 to our own eventfd.
        unsafe { libc::write(self.fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }
    fn clear(&self) {
        let mut v: u64 = 0;
        // SAFETY: reading 8 bytes into a valid u64 from our own non-blocking eventfd.
        unsafe { libc::read(self.fd.as_raw_fd(), (&mut v as *mut u64).cast(), 8) };
    }
}

/// Handle of the running reader. Dropping it stops the thread and closes the event nodes.
pub struct Reader {
    wake: Arc<Wake>,
    thread: Option<JoinHandle<()>>,
}

impl Reader {
    /// `on_update` runs on the reader thread and must only post work elsewhere.
    pub fn start(engine: Arc<Mutex<Engine>>, on_update: impl Fn(Update) + Send + 'static) -> io::Result<Self> {
        let wake = Arc::new(Wake::new()?);
        let w = wake.clone();
        let thread = std::thread::Builder::new().name("atk-evdev".into()).spawn(move || {
            let status = match open_all() {
                Ok((nodes, names)) => {
                    on_update(Update::Status(Status::Reading(names)));
                    let end = read_loop(nodes, &w, &engine, &on_update);
                    let view = {
                        let mut e = lock(&engine);
                        e.stopped();
                        e.view(now_us())
                    };
                    if end.is_some() {
                        on_update(Update::View(Box::new(view))); // unplugged: nothing may look live or held
                    }
                    end
                }
                Err(s) => Some(s),
            };
            if let Some(s) = status {
                on_update(Update::Status(s));
            }
        })?;
        Ok(Self { wake, thread: Some(thread) })
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Let the thread publish a change made to the engine from outside.
    pub fn nudge(&self) {
        self.wake.signal();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.wake.stop.store(true, Ordering::SeqCst);
        self.wake.signal();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Returns `None` when stopped on request, otherwise why reading ended.
fn read_loop(mut nodes: Vec<Node>, wake: &Wake, engine: &Mutex<Engine>, on_update: &dyn Fn(Update)) -> Option<Status> {
    loop {
        let (timeout, view) = {
            let mut e = lock(engine);
            let now = now_us();
            e.tick(now);
            let view = e.take_view(now);
            // rounded up, so an early wake-up can not turn into a busy loop
            let timeout = e.next_wake().map_or(-1, |t| (t.saturating_sub(now) / 1000 + 1).min(1000) as libc::c_int);
            (timeout, view)
        };
        if let Some(v) = view {
            on_update(Update::View(Box::new(v)));
        }
        let mut fds: Vec<libc::pollfd> = std::iter::once(wake.fd.as_raw_fd())
            .chain(nodes.iter().map(|n| n.file.as_raw_fd()))
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: `fds` is a valid array of `fds.len()` pollfd.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if wake.stop.load(Ordering::SeqCst) {
            return None;
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Some(Status::Failed(err.to_string()));
        }
        if fds[0].revents != 0 {
            wake.clear();
        }
        let mut ready = fds[1..].iter().map(|f| f.revents != 0);
        let before = nodes.len();
        nodes.retain_mut(|n| !ready.next().unwrap_or(false) || drain(n, engine));
        if nodes.is_empty() {
            return Some(Status::NotFound);
        }
        if nodes.len() < before {
            lock(engine).release_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_bitmaps() {
        // R1 SE+ dongle: mouse interface vs. keyboard interface
        assert!(has_bit("1f0000 0 0 0 0", BTN_LEFT) || usize::BITS != 64);
        assert!(!has_bit("1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe", BTN_LEFT));
        assert!(has_bit("1943", REL_X) && !has_bit("1040", REL_X) && !has_bit("", REL_X));
    }

    fn fake(root: &Path, node: &str, vid: &str, pid: &str, key: &str, rel: &str) {
        let d = root.join(node).join("device");
        std::fs::create_dir_all(d.join("id")).unwrap();
        std::fs::create_dir_all(d.join("capabilities")).unwrap();
        for (f, v) in [("id/vendor", vid), ("id/product", pid), ("capabilities/key", key), ("capabilities/rel", rel), ("name", node)] {
            std::fs::write(d.join(f), format!("{v}\n")).unwrap();
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn picks_only_our_mouse_and_prefers_supported_models() {
        let root = std::env::temp_dir().join(format!("atk-evdev-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        const KEY: &str = "1f0000 0 0 0 0";
        fake(&root, "event1", "046d", "c52b", KEY, "1943"); // another brand
        fake(&root, "event2", "373b", "1085", "ff", "0"); // our keyboard interface
        fake(&root, "event3", "373b", "2222", KEY, "1943"); // unknown model
        fake(&root, "mouse0", "373b", "1085", KEY, "1943"); // legacy node
        let devs = |r: &Path| candidates(r).unwrap().into_iter().map(|c| c.dev.display().to_string()).collect::<Vec<_>>();
        assert_eq!(devs(&root), ["/dev/input/event3"]);
        fake(&root, "event4", "373b", "1085", KEY, "1943");
        assert_eq!(devs(&root), ["/dev/input/event4"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reader_stops_promptly_whatever_the_machine_has() {
        let r = Reader::start(Arc::new(Mutex::new(Engine::default())), |_| {}).unwrap();
        let t = std::time::Instant::now();
        drop(r);
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
    }
}
