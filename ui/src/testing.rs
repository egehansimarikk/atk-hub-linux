//! Testing page logic: button / wheel counters and the host-observed report rate.
//! Clicks per second live in `cps.rs` and are fed from here.
//!
//! Pure state machine fed with evdev events and `CLOCK_MONOTONIC` timestamps in
//! microseconds. It does no I/O, so all of it is unit tested; `evdev.rs` does the reading.

use crate::cps::{Cps, CpsView};

/// Rows in MouseStage slot order: Left, Right, Middle, Back, Forward.
pub const BUTTONS: usize = 5;
/// Bars in the rate graph.
pub const HISTORY: usize = 60;
pub const DEFAULT_THRESHOLD_MS: u32 = 80;

/// Length of one rate sample.
const SAMPLE_US: u64 = 100_000;
/// A longer pause between two reports means the mouse rested: the sample is dropped, not counted as a low rate.
const GAP_US: u64 = 50_000;
/// Live Hz falls to 0 this long after the last movement.
const IDLE_US: u64 = 200_000;
/// UI refresh interval while something changes.
const PUBLISH_US: u64 = 50_000;
/// A re-press this soon after the release is switch bounce, however long the button was held before.
const BOUNCE_US: u64 = 20_000;

// linux/input-event-codes.h
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_WHEEL: u16 = 8;

fn button_slot(code: u16) -> Option<usize> {
    Some(match code {
        0x110 => 0,         // BTN_LEFT
        0x111 => 1,         // BTN_RIGHT
        0x112 => 2,         // BTN_MIDDLE
        0x113 | 0x116 => 3, // BTN_SIDE / BTN_BACK
        0x114 | 0x115 => 4, // BTN_EXTRA / BTN_FORWARD
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct Button {
    pressed_at: Option<u64>,
    last_press: Option<u64>,
    released_at: Option<u64>,
    count: u32,
    hold_us: Option<u64>,
    gap_us: Option<u64>,
    doubles: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Run {
    /// Free-running: statistics cover everything since the last reset.
    #[default]
    Live,
    /// Started; the clock begins with the first movement.
    Armed { dur_us: u64 },
    Running { start: u64, dur_us: u64 },
    /// Statistics are frozen; only the live value keeps moving.
    Done,
}

#[derive(Debug, Clone, Default)]
struct Rate {
    last: Option<u64>,
    sample_start: u64,
    sample_n: u32,
    live: u32,
    sum_n: u64,
    sum_us: u64,
    min: u32,
    max: u32,
    history: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ButtonView {
    pub count: u32,
    pub pressed: bool,
    pub hold_ms: Option<u32>,
    pub gap_ms: Option<u32>,
    pub doubles: u32,
}

/// Everything the page shows, copied out for the UI thread.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub buttons: [ButtonView; BUTTONS],
    pub wheel_up: u32,
    pub wheel_down: u32,
    pub wheel_dir: i32,
    pub hz: u32,
    pub avg: u32,
    pub min: u32,
    pub max: u32,
    pub history: Vec<u32>,
    pub run: Run,
    pub progress: f32,
    pub cps: CpsView,
}

#[derive(Debug)]
pub struct Engine {
    buttons: [Button; BUTTONS],
    wheel_up: u32,
    wheel_down: u32,
    wheel_dir: i32,
    threshold_us: u64,
    rate: Rate,
    run: Run,
    cps: Cps,
    dirty: bool,
    urgent: bool,
    published: u64,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            buttons: Default::default(),
            wheel_up: 0,
            wheel_down: 0,
            wheel_dir: 0,
            threshold_us: DEFAULT_THRESHOLD_MS as u64 * 1000,
            rate: Rate::default(),
            run: Run::Live,
            cps: Cps::default(),
            dirty: true,
            urgent: true,
            published: 0,
        }
    }
}

impl Engine {
    pub fn set_threshold_ms(&mut self, ms: u32) {
        self.threshold_us = ms as u64 * 1000;
    }

    pub fn reset_buttons(&mut self) {
        self.buttons = Default::default();
        (self.wheel_up, self.wheel_down, self.wheel_dir) = (0, 0, 0);
        self.dirty = true;
    }

    pub fn reset_rate(&mut self) {
        self.rate = Rate::default();
        self.run = Run::Live;
        self.dirty = true;
    }

    pub fn start_run(&mut self, secs: u32) {
        self.rate = Rate::default();
        self.run = Run::Armed { dur_us: secs as u64 * 1_000_000 };
        self.dirty = true;
    }

    /// Change or reset the CPS tester.
    pub fn edit_cps(&mut self, f: impl FnOnce(&mut Cps)) {
        f(&mut self.cps);
        self.dirty = true;
    }

    /// The reader ended: a running CPS test can not be completed.
    pub fn stopped(&mut self) {
        self.release_all();
        self.cps.interrupt();
    }

    /// Reading stopped or events were lost: nothing may stay "pressed" or "moving".
    pub fn release_all(&mut self) {
        for b in &mut self.buttons {
            b.pressed_at = None;
            b.last_press = None;
            b.released_at = None;
        }
        self.rate.last = None;
        self.rate.live = 0;
        self.dirty = true;
    }

    fn press(&mut self, slot: usize, ts: u64) {
        let thr = self.threshold_us;
        let b = &mut self.buttons[slot];
        if b.pressed_at.is_some() {
            return;
        }
        let gap = b.last_press.map(|t| ts.saturating_sub(t));
        let rest = b.released_at.map(|t| ts.saturating_sub(t));
        if gap.is_some_and(|g| g < thr) || rest.is_some_and(|r| r < BOUNCE_US.min(thr)) {
            b.doubles += 1;
        }
        b.gap_us = gap;
        b.count += 1;
        b.pressed_at = Some(ts);
        b.last_press = Some(ts);
        self.cps.press(slot, ts);
        (self.dirty, self.urgent) = (true, true);
    }

    fn release(&mut self, slot: usize, ts: u64) {
        let b = &mut self.buttons[slot];
        // a release without a press belongs to the click that opened the page or pressed Reset
        let Some(p) = b.pressed_at.take() else { return };
        b.hold_us = Some(ts.saturating_sub(p));
        b.released_at = Some(ts);
        (self.dirty, self.urgent) = (true, true);
    }

    fn wheel(&mut self, steps: i32) {
        if steps == 0 {
            return;
        }
        self.wheel_dir = steps.signum();
        let total = if steps > 0 { &mut self.wheel_up } else { &mut self.wheel_down };
        *total += steps.unsigned_abs();
        self.dirty = true;
    }

    /// One report that moved the pointer.
    fn motion(&mut self, ts: u64) {
        self.tick(ts); // close a run that ended before this report
        if let Run::Armed { dur_us } = self.run {
            self.run = Run::Running { start: ts, dur_us };
        }
        let counting = self.run != Run::Done;
        let r = &mut self.rate;
        match r.last.replace(ts) {
            Some(prev) if ts >= prev && ts - prev <= GAP_US => {
                r.sample_n += 1;
                let span = ts - r.sample_start;
                if span >= SAMPLE_US {
                    let hz = ((r.sample_n as u64 * 1_000_000 + span / 2) / span) as u32;
                    r.live = hz;
                    if counting {
                        r.min = if r.history.is_empty() { hz } else { r.min.min(hz) };
                        r.max = r.max.max(hz);
                        r.sum_n += r.sample_n as u64;
                        r.sum_us += span;
                        if r.history.len() == HISTORY {
                            r.history.remove(0);
                        }
                        r.history.push(hz);
                    }
                    (r.sample_start, r.sample_n) = (ts, 0);
                    self.dirty = true;
                }
            }
            _ => (r.sample_start, r.sample_n) = (ts, 0),
        }
    }

    /// Time-driven changes: end of a run, and live Hz back to 0 when the mouse rests.
    pub fn tick(&mut self, now: u64) {
        if self.cps.tick(now) {
            (self.dirty, self.urgent) = (true, true);
        }
        if let Run::Running { start, dur_us } = self.run {
            if now >= start + dur_us {
                self.run = Run::Done;
                (self.dirty, self.urgent) = (true, true);
            }
        }
        if self.rate.live > 0 && self.rate.last.is_none_or(|l| now >= l + IDLE_US) {
            self.rate.live = 0;
            self.dirty = true;
        }
    }

    /// True while the screen changes with time alone (hold duration, progress bar, countdown).
    fn animating(&self) -> bool {
        matches!(self.run, Run::Running { .. }) || self.cps.animating() || self.buttons.iter().any(|b| b.pressed_at.is_some())
    }

    /// When the reader has to wake up without an event. `None` = sleep until the next event.
    pub fn next_wake(&self) -> Option<u64> {
        if self.dirty || self.animating() {
            return Some(self.published + PUBLISH_US);
        }
        let idle = (self.rate.live > 0).then(|| self.rate.last.unwrap_or(0) + IDLE_US);
        idle.into_iter().chain(self.cps.next_wake()).min()
    }

    /// A view to show, at most every 50 ms except for button edges.
    pub fn take_view(&mut self, now: u64) -> Option<View> {
        let due = now >= self.published + PUBLISH_US;
        if !(self.urgent || due && (self.dirty || self.animating())) {
            return None;
        }
        (self.dirty, self.urgent, self.published) = (false, false, now);
        Some(self.view(now))
    }

    pub fn view(&self, now: u64) -> View {
        let ms = |us: u64| ((us + 500) / 1000) as u32;
        let r = &self.rate;
        View {
            buttons: std::array::from_fn(|i| {
                let b = &self.buttons[i];
                ButtonView {
                    count: b.count,
                    pressed: b.pressed_at.is_some(),
                    hold_ms: b.pressed_at.map(|p| now.saturating_sub(p)).or(b.hold_us).map(ms),
                    gap_ms: b.gap_us.map(ms),
                    doubles: b.doubles,
                }
            }),
            wheel_up: self.wheel_up,
            wheel_down: self.wheel_down,
            wheel_dir: self.wheel_dir,
            hz: r.live,
            avg: (r.sum_n * 1_000_000 + r.sum_us / 2).checked_div(r.sum_us).unwrap_or(0) as u32,
            min: r.min,
            max: r.max,
            history: r.history.clone(),
            run: self.run,
            progress: match self.run {
                Run::Running { start, dur_us } => (now.saturating_sub(start) as f32 / dur_us as f32).min(1.0),
                Run::Done => 1.0,
                _ => 0.0,
            },
            cps: self.cps.view(now),
        }
    }
}

/// Full height of the graph: the smallest standard rate that holds `max`.
pub fn graph_scale(max: u32) -> u32 {
    // 5 % headroom: a 1000 Hz mouse regularly samples at 1001-1010
    [125, 250, 500, 1000, 2000, 4000, 8000].into_iter().find(|s| max <= s + s / 20).unwrap_or(max)
}

/// Per-node evdev framing: groups events into reports (`SYN_REPORT`).
#[derive(Debug, Default)]
pub struct Decoder {
    moved: bool,
    dropped: bool,
}

impl Decoder {
    pub fn feed(&mut self, kind: u16, code: u16, value: i32, ts: u64, engine: &mut Engine) {
        if kind == EV_SYN {
            match code {
                SYN_DROPPED => {
                    // the kernel buffer overflowed: discard up to the next report boundary
                    self.dropped = true;
                    engine.release_all();
                }
                SYN_REPORT => {
                    if self.moved && !self.dropped {
                        engine.motion(ts);
                    }
                    (self.moved, self.dropped) = (false, false);
                }
                _ => {}
            }
            return;
        }
        if self.dropped {
            return;
        }
        match (kind, code) {
            (EV_KEY, c) => match (button_slot(c), value) {
                (Some(s), 1) => engine.press(s, ts),
                (Some(s), 0) => engine.release(s, ts),
                _ => {}
            },
            (EV_REL, REL_X | REL_Y) => self.moved |= value != 0,
            (EV_REL, REL_WHEEL) => engine.wheel(value),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cps::Phase;

    const MS: u64 = 1000;
    const LEFT: u16 = 0x110;

    fn click(e: &mut Engine, d: &mut Decoder, code: u16, down: u64, up: u64) {
        d.feed(EV_KEY, code, 1, down * MS, e);
        d.feed(EV_KEY, code, 0, up * MS, e);
    }

    /// `n` movement reports every `step` µs.
    fn moves(e: &mut Engine, d: &mut Decoder, from: u64, step: u64, n: u64) -> u64 {
        for i in 0..n {
            d.feed(EV_REL, REL_X, 1, from + i * step, e);
            d.feed(EV_SYN, SYN_REPORT, 0, from + i * step, e);
        }
        from + n * step
    }

    #[test]
    fn counts_holds_and_maps_all_buttons() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        for (i, code) in (0x110..=0x114).enumerate() {
            click(&mut e, &mut d, code, 1000 + 500 * i as u64, 1120 + 500 * i as u64);
        }
        let v = e.view(0);
        assert!(v.buttons.iter().all(|b| b.count == 1 && b.hold_ms == Some(120) && !b.pressed && b.doubles == 0), "{v:?}");
        d.feed(EV_KEY, LEFT, 1, 9_000 * MS, &mut e);
        let b = &e.view(9_250 * MS).buttons[0];
        assert!(b.pressed && b.hold_ms == Some(250) && b.count == 2, "live hold while pressed");
    }

    #[test]
    fn double_click_threshold_is_configurable() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        click(&mut e, &mut d, LEFT, 1000, 1030);
        click(&mut e, &mut d, LEFT, 1079, 1100); // 79 ms after the previous press
        assert_eq!((e.view(0).buttons[0].doubles, e.view(0).buttons[0].gap_ms), (1, Some(79)));
        click(&mut e, &mut d, LEFT, 1159, 1190); // exactly 80 ms: not under the threshold
        assert_eq!(e.view(0).buttons[0].doubles, 1);
        e.set_threshold_ms(150);
        click(&mut e, &mut d, LEFT, 1299, 1330);
        assert_eq!(e.view(0).buttons[0].doubles, 2);
        click(&mut e, &mut d, 0x111, 1335, 1400); // another button is independent
        assert_eq!(e.view(0).buttons[1].doubles, 0);
    }

    #[test]
    fn bounce_after_a_long_hold_is_flagged() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        click(&mut e, &mut d, LEFT, 1000, 2000);
        click(&mut e, &mut d, LEFT, 2005, 2100);
        assert_eq!(e.view(0).buttons[0].doubles, 1);
    }

    #[test]
    fn stray_release_after_reset_is_ignored() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        d.feed(EV_KEY, LEFT, 1, 1000 * MS, &mut e);
        e.reset_buttons();
        d.feed(EV_KEY, LEFT, 0, 1050 * MS, &mut e);
        assert_eq!(e.view(0).buttons[0], ButtonView::default());
    }

    #[test]
    fn wheel_direction_and_steps() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        for v in [1, 1, 2, -1] {
            d.feed(EV_REL, REL_WHEEL, v, 0, &mut e);
        }
        d.feed(EV_REL, 11, 120, 0, &mut e); // REL_WHEEL_HI_RES duplicates the same step
        let v = e.view(0);
        assert_eq!((v.wheel_up, v.wheel_down, v.wheel_dir), (4, 1, -1));
    }

    #[test]
    fn measures_common_rates() {
        for (step, hz) in [(8000, 125), (4000, 250), (2000, 500), (1000, 1000), (125, 8000)] {
            let (mut e, mut d) = (Engine::default(), Decoder::default());
            moves(&mut e, &mut d, 5_000_000, step, 1_000_000 / step);
            let v = e.view(0);
            assert_eq!((v.hz, v.avg, v.min, v.max), (hz, hz, hz, hz));
        }
    }

    #[test]
    fn a_pause_is_not_a_low_rate_and_live_falls_to_zero() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        let end = moves(&mut e, &mut d, 1_000_000, 1000, 350);
        e.tick(end + IDLE_US);
        assert_eq!((e.view(0).hz, e.view(0).avg), (0, 1000));
        moves(&mut e, &mut d, end + 3_000_000, 1000, 350);
        let v = e.view(0);
        assert_eq!((v.min, v.avg, v.history.len()), (1000, 1000, 6));
    }

    #[test]
    fn only_reports_with_movement_count() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        for i in 0..1000u64 {
            d.feed(EV_KEY, LEFT, (i % 2) as i32, i * 1000, &mut e);
            d.feed(EV_SYN, SYN_REPORT, 0, i * 1000, &mut e);
        }
        assert!(e.view(0).history.is_empty());
    }

    #[test]
    fn timed_run_starts_on_movement_and_freezes() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        moves(&mut e, &mut d, 0, 8000, 100); // old data must not leak into the run
        e.start_run(5);
        e.tick(60_000_000);
        assert_eq!(e.view(0).run, Run::Armed { dur_us: 5_000_000 });
        let end = moves(&mut e, &mut d, 100_000_000, 1000, 2500);
        assert!((e.view(end).progress - 0.5).abs() < 0.01);
        let end = moves(&mut e, &mut d, end, 1000, 3000);
        let done = e.view(end);
        assert_eq!((done.run, done.avg, done.min), (Run::Done, 1000, 1000));
        moves(&mut e, &mut d, end, 8000, 200);
        let later = e.view(0);
        assert_eq!((later.avg, later.min, later.hz), (1000, 1000, 125), "frozen statistics, live value goes on");
        e.reset_rate();
        assert_eq!((e.view(0).run, e.view(0).avg), (Run::Live, 0));
    }

    #[test]
    fn a_run_ends_without_further_events() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        e.start_run(5);
        moves(&mut e, &mut d, 1_000_000, 1000, 10);
        assert!(e.next_wake().is_some());
        e.tick(6_000_000);
        assert_eq!(e.take_view(6_000_000).unwrap().run, Run::Done);
    }

    #[test]
    fn dropped_events_are_discarded_until_the_next_report() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        d.feed(EV_KEY, LEFT, 1, 0, &mut e);
        d.feed(EV_SYN, SYN_DROPPED, 0, 1, &mut e);
        d.feed(EV_KEY, 0x111, 1, 2, &mut e);
        d.feed(EV_SYN, SYN_REPORT, 0, 3, &mut e);
        let v = e.view(0);
        assert!(!v.buttons[0].pressed && v.buttons[1].count == 0);
        d.feed(EV_KEY, 0x111, 1, 4, &mut e);
        assert_eq!(e.view(0).buttons[1].count, 1);
    }

    #[test]
    fn idle_engine_needs_no_wakeups_and_views_are_throttled() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        assert!(e.take_view(1_000_000).is_some(), "first view");
        assert_eq!(e.next_wake(), None, "nothing happens: sleep until an event");
        d.feed(EV_REL, REL_WHEEL, 1, 0, &mut e);
        assert!(e.take_view(1_010_000).is_none());
        assert_eq!(e.next_wake(), Some(1_050_000));
        assert!(e.take_view(1_050_000).is_some());
        d.feed(EV_KEY, LEFT, 1, 1_051_000, &mut e);
        assert!(e.take_view(1_051_000).is_some(), "button edges show at once");
        d.feed(EV_KEY, LEFT, 0, 1_060_000, &mut e);
        e.take_view(1_060_000);
        let end = moves(&mut e, &mut d, 2_000_000, 1000, 300);
        e.take_view(end + PUBLISH_US);
        let wake = e.next_wake().expect("live Hz still has to fall to 0");
        e.tick(wake);
        assert_eq!(e.take_view(wake).unwrap().hz, 0);
        assert_eq!(e.next_wake(), None);
    }

    #[test]
    fn cps_counts_press_edges_and_shares_the_wakeups() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        e.edit_cps(|c| c.set_duration(Some(1)));
        e.take_view(0);
        click(&mut e, &mut d, LEFT, 1000, 1040);
        d.feed(EV_KEY, LEFT, 2, 1050 * MS, &mut e); // auto-repeat is not a click
        click(&mut e, &mut d, 0x111, 1100, 1140);
        click(&mut e, &mut d, LEFT, 1200, 1240);
        e.reset_buttons();
        let v = e.take_view(1240 * MS).unwrap().cps;
        assert_eq!((v.live, v.clicks, v.phase), (2, 2, Phase::Running), "independent of the counters");
        assert_eq!(e.next_wake(), Some(1290 * MS), "countdown");
        e.tick(2000 * MS);
        assert_eq!(e.take_view(2000 * MS).unwrap().cps.avg, Some(2.0));
        assert_eq!(e.next_wake(), Some(2200 * MS), "the second click still has to leave the window");
        e.tick(2200 * MS);
        assert_eq!(e.take_view(2200 * MS).unwrap().cps.live, 0);
        assert_eq!(e.next_wake(), None, "then sleep until the next event");
    }

    #[test]
    fn stopping_the_reader_clears_live_cps() {
        let (mut e, mut d) = (Engine::default(), Decoder::default());
        click(&mut e, &mut d, LEFT, 1000, 1040);
        e.stopped();
        let v = e.view(1050 * MS);
        assert_eq!((v.cps.live, v.cps.clicks, v.buttons[0].pressed), (0, 1, false));
    }

    #[test]
    fn graph_scale_picks_the_next_standard_rate() {
        assert_eq!([0, 125, 131, 1000, 1010, 1100, 7990, 20000].map(graph_scale), [125, 125, 125, 1000, 1000, 2000, 8000, 20000]);
    }
}
