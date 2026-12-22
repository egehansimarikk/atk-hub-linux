//! /dev/hidraw transport using only std. Non-blocking reads with a polling
//! deadline (no libc / poll(2) binding needed).

use crate::proto::{hex, Query, WriteFrame, FRAME_LEN};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

// O_NONBLOCK value for Linux on the common architectures.
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "riscv64",
    target_arch = "powerpc64",
    target_arch = "loongarch64",
    target_arch = "s390x"
))]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(not(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "riscv64",
    target_arch = "powerpc64",
    target_arch = "loongarch64",
    target_arch = "s390x"
)))]
compile_error!("O_NONBLOCK value not defined for this architecture");

/// Minimum time between the start of two commands sent by this process,
/// across all handles. A full read is 21 commands, 19 of which the dongle
/// forwards over RF to the mouse; the vendor app sends them back to back
/// (bounded only by reply latency, ~5 ms), so 25 ms is deliberately gentler.
pub const INTER_COMMAND_GAP: Duration = Duration::from_millis(25);
/// How long to keep listening after a matched *read* reply (normally nothing follows).
const READ_GRACE: Duration = Duration::from_millis(5);
/// After a *write* the mouse may emit an unsolicited 0x0A status report
/// (observed after SetCurrentConfig), so listen a little longer.
const WRITE_GRACE: Duration = Duration::from_millis(30);
/// Bound on how much queued input (mouse movement shares this node) is drained before a send.
const DRAIN_MAX_FRAMES: usize = 64;
const DRAIN_MAX_TIME: Duration = Duration::from_millis(10);

static LAST_TX: Mutex<Option<Instant>> = Mutex::new(None);

/// Sleep until [`INTER_COMMAND_GAP`] has passed since the previous command
/// started, then stamp this one. Process-wide, so it also spaces commands that
/// go through different (short-lived) handles.
fn pace() {
    let wait = {
        let mut last = LAST_TX.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let start = match *last {
            Some(t) if now < t + INTER_COMMAND_GAP => t + INTER_COMMAND_GAP,
            _ => now,
        };
        *last = Some(start);
        start.saturating_duration_since(now)
    };
    if !wait.is_zero() {
        sleep(wait);
    }
}

/// An open hidraw node. The backends open one per transaction and drop it
/// (closing the fd) as soon as the transaction ends; nothing keeps it open
/// while idle, so the kernel does not queue mouse-movement reports for us.
pub struct Hidraw {
    f: File,
}

/// One frame received from hidraw, exactly as read().
pub struct RxFrame {
    pub bytes: Vec<u8>,
    pub at_ms: u128,
}

pub struct Exchange {
    pub tx: [u8; FRAME_LEN],
    pub stale: Vec<RxFrame>,
    pub rx: Vec<RxFrame>,
    /// index into `rx` of the frame believed to answer the request, and the
    /// guessed offset of the 16-byte payload within it (0 or 1)
    pub matched: Option<(usize, usize)>,
}

impl Hidraw {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        // Write access is needed only to send the Get request (an output report).
        let f = OpenOptions::new().read(true).write(true).custom_flags(O_NONBLOCK).open(path)?;
        Ok(Self { f })
    }

    fn try_read(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 256];
        match self.f.read(&mut buf) {
            Ok(n) => Ok(Some(buf[..n].to_vec())),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Send a read-only Get query and collect the reply.
    pub fn exchange(&mut self, q: Query, timeout: Duration) -> std::io::Result<Exchange> {
        self.exchange_frame(q.frame(), q.opcode(), timeout, READ_GRACE)
    }

    /// Send a validated write frame (SetEEPROM / SetCurrentConfig) and collect
    /// the device's acknowledgement, if any. [`WriteFrame`] can only be built
    /// through its validating constructors, so arbitrary bytes cannot be sent.
    pub fn exchange_write(&mut self, f: &WriteFrame, timeout: Duration) -> std::io::Result<Exchange> {
        self.exchange_frame(*f.bytes(), f.opcode(), timeout, WRITE_GRACE)
    }

    fn exchange_frame(&mut self, tx: [u8; FRAME_LEN], op: u8, timeout: Duration, grace: Duration) -> std::io::Result<Exchange> {
        pace();
        let t0 = Instant::now();
        // Drain anything already queued so it is not mistaken for the reply
        // (bounded: continuous mouse movement must not keep us here).
        let mut stale = Vec::new();
        while stale.len() < DRAIN_MAX_FRAMES && t0.elapsed() < DRAIN_MAX_TIME {
            let Some(b) = self.try_read()? else { break };
            stale.push(RxFrame { bytes: b, at_ms: 0 });
        }

        let n = self.f.write(&tx)?;
        if n != tx.len() {
            eprintln!("  ! short write: {n} of {} bytes ({})", tx.len(), hex(&tx));
        }

        let mut rx = Vec::new();
        let mut matched = None;
        let deadline = t0 + timeout;
        while Instant::now() < deadline {
            match self.try_read()? {
                Some(b) => {
                    if matched.is_none() {
                        if let Some(off) = guess_payload_offset(&b, op) {
                            matched = Some((rx.len(), off));
                        }
                    }
                    rx.push(RxFrame { bytes: b, at_ms: t0.elapsed().as_millis() });
                    if matched.is_some() {
                        // brief grace period to also log any trailing frames
                        let grace_end = Instant::now() + grace;
                        while Instant::now() < grace_end {
                            if let Some(b) = self.try_read()? {
                                rx.push(RxFrame { bytes: b, at_ms: t0.elapsed().as_millis() });
                            } else {
                                sleep(Duration::from_millis(2));
                            }
                        }
                        break;
                    }
                }
                None => sleep(Duration::from_millis(2)),
            }
        }
        Ok(Exchange { tx, stale, rx, matched })
    }
}

/// We do not assume the reply carries a report ID. Heuristic:
/// - 17+ bytes starting with 0x08 and byte1 == opcode  -> offset 1 (report ID present)
/// - byte0 == opcode and length is 16                  -> offset 0 (no report ID)
/// - otherwise byte0 == opcode                         -> offset 0
/// - otherwise byte1 == opcode                         -> offset 1
pub fn guess_payload_offset(b: &[u8], op: u8) -> Option<usize> {
    if b.len() >= 17 && b[0] == 0x08 && b[1] == op {
        return Some(1);
    }
    if !b.is_empty() && b[0] == op && b.len() == 16 {
        return Some(0);
    }
    if !b.is_empty() && b[0] == op && b.len() >= 16 {
        return Some(0);
    }
    if b.len() >= 17 && b[1] == op {
        return Some(1);
    }
    None
}
