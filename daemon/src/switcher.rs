//! Drives the mouse toward a target onboard profile with retry/backoff.
//!
//! Device I/O happens only while a target is pending: once the target is
//! reached (or already active, or planned in dry-run mode) the switcher is
//! idle until the target changes. Failures (dongle unplugged, mouse asleep,
//! permission problems) are retried with exponential backoff and each
//! distinct message is logged once.

use atk_hub_core::{BackendError, DeviceBackend, Snapshot, WriteCommand, WriteOutcome};
use std::time::{Duration, Instant};

pub const BACKOFF_MIN: Duration = Duration::from_secs(2);
pub const BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Give up on a target after this many read-back mismatches (until it changes).
pub const MAX_MISMATCHES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Idle,
    /// waiting to (re)try reaching the target
    Pending,
    /// target reached, already active, or (dry run) planned
    Done,
    /// stopped retrying this target after repeated mismatches
    GaveUp,
}

pub struct Switcher {
    backend: Box<dyn DeviceBackend>,
    target: Option<u8>,
    state: State,
    next_attempt: Instant,
    backoff: Duration,
    mismatches: u32,
    last_problem: Option<String>,
    /// profile of the last verified write, until `take_switched` collects it
    switched: Option<u8>,
}

impl Switcher {
    pub fn new(backend: Box<dyn DeviceBackend>) -> Self {
        Self {
            backend,
            target: None,
            state: State::Idle,
            next_attempt: Instant::now(),
            backoff: BACKOFF_MIN,
            mismatches: 0,
            last_problem: None,
            switched: None,
        }
    }

    /// The profile a real, read-back-verified switch just activated (once per switch). Dry runs
    /// and "already active" never report one.
    pub fn take_switched(&mut self) -> Option<u8> {
        self.switched.take()
    }

    pub fn writes_enabled(&self) -> bool {
        self.backend.writes_enabled()
    }

    /// Swap the backend (e.g. enable_writes toggled in config), keeping the target.
    pub fn replace_backend(&mut self, backend: Box<dyn DeviceBackend>) {
        self.backend = backend;
        if self.target.is_some() {
            self.state = State::Pending;
            self.next_attempt = Instant::now();
            self.backoff = BACKOFF_MIN;
        }
    }

    #[cfg(test)]
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Request a profile. A new target is attempted on the next tick.
    pub fn set_target(&mut self, profile: u8) {
        if self.target == Some(profile) {
            return;
        }
        self.target = Some(profile);
        self.state = State::Pending;
        self.next_attempt = Instant::now();
        self.backoff = BACKOFF_MIN;
        self.mismatches = 0;
        self.last_problem = None;
    }

    /// Make progress if due. Returns log lines (possibly none).
    pub fn tick(&mut self, now: Instant) -> Vec<String> {
        let mut log = Vec::new();
        let Some(target) = self.target else { return log };
        if self.state != State::Pending || now < self.next_attempt {
            return log;
        }

        let status = match self.backend.status() {
            Ok(s) => s,
            Err(e) => {
                self.fail(now, describe(&e), &mut log);
                return log;
            }
        };
        if !status.online {
            self.fail(now, "mouse is asleep or switched off; will switch when it wakes".into(), &mut log);
            return log;
        }
        if status.profile == Some(target) {
            log.push(format!("profile {} already active", target + 1));
            self.done();
            return log;
        }

        // SetProfile only needs the current profile; the live backend re-reads it anyway.
        let snap = Snapshot { online: Some(true), profile: status.profile, ..Default::default() };
        match self.backend.write(&WriteCommand::SetProfile(target), &snap) {
            Ok(rep) => match rep.outcome {
                WriteOutcome::Verified => {
                    self.switched = Some(target);
                    log.push(format!(
                        "switched to profile {} (index {target}), verified by read-back [{}]",
                        target + 1,
                        status.path.display()
                    ));
                    self.done();
                }
                WriteOutcome::NoOp => {
                    log.push(format!("profile {} already active", target + 1));
                    self.done();
                }
                WriteOutcome::DryRun => {
                    let from = status.profile.map(|p| format!("{}", p + 1)).unwrap_or_else(|| "?".into());
                    log.push(format!(
                        "DRY RUN: would switch profile {from} -> {} (enable writes to apply)",
                        target + 1
                    ));
                    self.done();
                }
                WriteOutcome::Aborted(why) => self.fail(now, format!("not switched: {why}"), &mut log),
                WriteOutcome::Mismatch(why) => {
                    self.mismatches += 1;
                    for l in rep.log.iter().rev().take(4).rev() {
                        log.push(format!("  {l}"));
                    }
                    if self.mismatches >= MAX_MISMATCHES {
                        log.push(format!(
                            "giving up on profile {} after {} unconfirmed writes: {why}",
                            target + 1,
                            self.mismatches
                        ));
                        self.state = State::GaveUp;
                    } else {
                        self.last_problem = None; // always log mismatches
                        self.fail(now, format!("write NOT confirmed ({}/{MAX_MISMATCHES}): {why}", self.mismatches), &mut log);
                    }
                }
            },
            Err(e) => self.fail(now, describe(&e), &mut log),
        }
        log
    }

    fn done(&mut self) {
        self.state = State::Done;
        self.backoff = BACKOFF_MIN;
        self.last_problem = None;
    }

    fn fail(&mut self, now: Instant, msg: String, log: &mut Vec<String>) {
        if self.last_problem.as_deref() != Some(msg.as_str()) {
            log.push(format!("{msg} (retrying with backoff up to {}s)", BACKOFF_MAX.as_secs()));
            self.last_problem = Some(msg);
        }
        self.state = State::Pending;
        self.next_attempt = now + self.backoff;
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }
}

fn describe(e: &BackendError) -> String {
    match e {
        BackendError::NotFound => "mouse not connected (no dongle or cable)".into(),
        BackendError::Permission { path, .. } => {
            format!("no read/write access to {} (see README: udev rule)", path.display())
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atk_hub_core::link::FakeDevice;
    use atk_hub_core::DemoBackend;
    use std::sync::{Arc, Mutex};

    fn setup(live: bool) -> (Switcher, Arc<Mutex<FakeDevice>>) {
        let dev = Arc::new(Mutex::new(FakeDevice::demo()));
        // lean, exactly like the real daemon's backends
        (Switcher::new(Box::new(DemoBackend::with_device(live, dev.clone()).lean())), dev)
    }

    fn traffic(dev: &Arc<Mutex<FakeDevice>>) -> (u64, u64) {
        let d = dev.lock().unwrap();
        (d.connects, d.requests)
    }

    #[test]
    fn switches_once_then_idles() {
        let (mut s, dev) = setup(true);
        s.set_target(1);
        let log = s.tick(Instant::now());
        assert_eq!(s.state(), &State::Done, "{log:?}");
        assert_eq!(dev.lock().unwrap().profile, 1);
        assert_eq!(dev.lock().unwrap().writes.len(), 1);
        // idle: further ticks and re-setting the same target do no I/O
        s.set_target(1);
        for _ in 0..5 {
            assert!(s.tick(Instant::now()).is_empty());
        }
        assert_eq!(dev.lock().unwrap().writes.len(), 1);
        // back to default
        s.set_target(0);
        s.tick(Instant::now());
        assert_eq!(dev.lock().unwrap().profile, 0);
        assert_eq!(dev.lock().unwrap().writes.len(), 2);
    }

    #[test]
    fn only_a_verified_switch_is_announced_and_only_once() {
        let (mut s, _dev) = setup(true);
        s.set_target(0); // already active
        s.tick(Instant::now());
        assert_eq!(s.take_switched(), None);
        s.set_target(1);
        s.tick(Instant::now());
        assert_eq!(s.take_switched(), Some(1));
        s.tick(Instant::now());
        assert_eq!(s.take_switched(), None);

        let (mut dry, _dev) = setup(false);
        dry.set_target(1);
        dry.tick(Instant::now());
        assert_eq!(dry.take_switched(), None);

        let (mut bad, dev) = setup(true);
        dev.lock().unwrap().ignore_writes = true;
        bad.set_target(1);
        bad.tick(Instant::now());
        assert_eq!(bad.take_switched(), None, "unconfirmed write");
    }

    #[test]
    fn idle_means_zero_hid_traffic() {
        let (mut s, dev) = setup(true);
        s.set_target(1);
        s.tick(Instant::now());
        assert_eq!(s.state(), &State::Done);
        let settled = traffic(&dev);
        assert_eq!(dev.lock().unwrap().open_links, 0, "handle released after the switch");
        // an hour of 1.5 s main-loop cycles with an unchanged target
        let t0 = Instant::now();
        for i in 0..2400u64 {
            s.set_target(1);
            assert!(s.tick(t0 + Duration::from_millis(1500 * i)).is_empty());
        }
        assert_eq!(traffic(&dev), settled, "no connects and no commands while idle");
    }

    #[test]
    fn a_profile_switch_costs_six_commands() {
        // status (online + profile) + write path (online + profile + write + read-back)
        let (mut s, dev) = setup(true);
        s.set_target(1);
        s.tick(Instant::now());
        assert_eq!(traffic(&dev), (2, 6), "connects, commands");
        assert_eq!(dev.lock().unwrap().profile, 1);
        assert_eq!(dev.lock().unwrap().open_links, 0);
    }

    #[test]
    fn already_on_target_costs_two_commands_then_nothing() {
        let (mut s, dev) = setup(true);
        s.set_target(0);
        s.tick(Instant::now());
        assert_eq!(traffic(&dev), (1, 2));
        s.tick(Instant::now() + Duration::from_secs(60));
        assert_eq!(traffic(&dev), (1, 2));
    }

    #[test]
    fn sleeping_mouse_backoff_is_one_command_per_attempt() {
        let (mut s, dev) = setup(true);
        dev.lock().unwrap().online = false;
        s.set_target(1);
        let t0 = Instant::now();
        // one minute of 100 ms ticks (finer than the real 1.5 s loop)
        for i in 0..600u64 {
            s.tick(t0 + Duration::from_millis(100 * i));
        }
        let (connects, requests) = traffic(&dev);
        // attempts at 0, 2, 6, 14, 29, 44, 59 s
        assert!(connects <= 7, "{connects} attempts in 60 s");
        assert_eq!(requests, connects, "each attempt is a single (dongle-local) online query");
        assert_eq!(dev.lock().unwrap().open_links, 0);
        assert!(dev.lock().unwrap().writes.is_empty());
        // it wakes up: one attempt, switch applied, then silence
        dev.lock().unwrap().online = true;
        s.tick(t0 + Duration::from_secs(120));
        assert_eq!(dev.lock().unwrap().profile, 1);
        let settled = traffic(&dev);
        for i in 0..100u64 {
            s.tick(t0 + Duration::from_secs(121 + i));
        }
        assert_eq!(traffic(&dev), settled);
    }

    #[test]
    fn unplugged_dongle_backs_off_without_traffic() {
        use std::sync::atomic::{AtomicU32, Ordering};
        struct Gone(Arc<AtomicU32>);
        impl DeviceBackend for Gone {
            fn read_snapshot(&mut self) -> Result<Snapshot, BackendError> {
                Err(BackendError::NotFound)
            }
            fn status(&mut self) -> Result<atk_hub_core::LinkStatus, BackendError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(BackendError::NotFound)
            }
            fn write(&mut self, _: &WriteCommand, _: &Snapshot) -> Result<atk_hub_core::WriteReport, BackendError> {
                panic!("must not write to a missing dongle")
            }
            fn writes_enabled(&self) -> bool {
                true
            }
        }
        let attempts = Arc::new(AtomicU32::new(0));
        let mut s = Switcher::new(Box::new(Gone(attempts.clone())));
        s.set_target(1);
        let t0 = Instant::now();
        let mut logged = 0;
        for i in 0..600u64 {
            logged += s.tick(t0 + Duration::from_millis(100 * i)).len();
        }
        assert_eq!(logged, 1, "the same problem is logged once, not on every retry");
        assert!(attempts.load(Ordering::Relaxed) <= 7, "{} reconnect attempts in 60 s", attempts.load(Ordering::Relaxed));
        assert_eq!(s.state(), &State::Pending);
    }

    #[test]
    fn already_active_sends_no_write() {
        let (mut s, dev) = setup(true);
        s.set_target(0);
        let log = s.tick(Instant::now());
        assert!(log[0].contains("already active"));
        assert!(dev.lock().unwrap().writes.is_empty());
    }

    #[test]
    fn asleep_mouse_retries_with_backoff_and_applies_on_wake() {
        let (mut s, dev) = setup(true);
        dev.lock().unwrap().online = false;
        s.set_target(1);
        let t0 = Instant::now();
        let log = s.tick(t0);
        assert_eq!(log.len(), 1, "logged once: {log:?}");
        // not due yet -> no I/O, no log
        assert!(s.tick(t0 + Duration::from_millis(500)).is_empty());
        // due again, same problem -> silent retry
        assert!(s.tick(t0 + BACKOFF_MIN).is_empty());
        assert_eq!(s.state(), &State::Pending);
        assert!(dev.lock().unwrap().writes.is_empty());
        // mouse wakes up
        dev.lock().unwrap().online = true;
        s.tick(t0 + BACKOFF_MAX * 2);
        assert_eq!(s.state(), &State::Done);
        assert_eq!(dev.lock().unwrap().profile, 1);
    }

    #[test]
    fn mismatch_gives_up_after_limit() {
        let (mut s, dev) = setup(true);
        dev.lock().unwrap().ignore_writes = true;
        s.set_target(2);
        let mut t = Instant::now();
        for _ in 0..MAX_MISMATCHES {
            s.tick(t);
            t += BACKOFF_MAX;
        }
        assert_eq!(s.state(), &State::GaveUp);
        let n = dev.lock().unwrap().writes.len();
        assert_eq!(n, MAX_MISMATCHES as usize);
        assert!(s.tick(t + BACKOFF_MAX).is_empty());
        assert_eq!(dev.lock().unwrap().writes.len(), n, "no more writes after giving up");
        // a new target resets the give-up state
        dev.lock().unwrap().ignore_writes = false;
        s.set_target(1);
        s.tick(t + BACKOFF_MAX * 2);
        assert_eq!(s.state(), &State::Done);
    }

    #[test]
    fn dry_run_never_writes() {
        let (mut s, dev) = setup(false);
        s.set_target(1);
        let log = s.tick(Instant::now());
        assert!(log[0].starts_with("DRY RUN"), "{log:?}");
        assert_eq!(s.state(), &State::Done);
        assert!(dev.lock().unwrap().writes.is_empty());
        assert_eq!(dev.lock().unwrap().profile, 0);
    }

    #[test]
    fn enabling_writes_retries_pending_target() {
        let dev = Arc::new(Mutex::new(FakeDevice::demo()));
        let mut s = Switcher::new(Box::new(DemoBackend::with_device(false, dev.clone())));
        s.set_target(1);
        s.tick(Instant::now());
        assert_eq!(dev.lock().unwrap().profile, 0);
        s.replace_backend(Box::new(DemoBackend::with_device(true, dev.clone())));
        s.tick(Instant::now());
        assert_eq!(dev.lock().unwrap().profile, 1);
    }
}
