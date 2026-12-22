//! Clicks-per-second tester of the Testing page.
//!
//! Pure state machine like `testing.rs`: it is fed press edges with evdev timestamps
//! (`CLOCK_MONOTONIC`, µs) by [`crate::testing::Engine`] and does no I/O.

use std::collections::VecDeque;

/// Length of the rolling window, so its click count is the rate per second.
const WINDOW_US: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// No time limit: counts until reset.
    #[default]
    Free,
    /// Timed; the clock begins with the first click.
    Ready,
    Running,
    /// Time is up: clicks are ignored until reset.
    Done,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpsView {
    pub live: u32,
    pub peak: u32,
    pub clicks: u32,
    /// Clicks / duration, once a timed run is over.
    pub avg: Option<f32>,
    pub phase: Phase,
    pub left_ms: u32,
    pub progress: f32,
}

#[derive(Debug, Default)]
pub struct Cps {
    /// Button slot that counts (0 = Left, 1 = Right).
    target: usize,
    /// `None` = free mode.
    dur_us: Option<u64>,
    /// Presses inside the rolling window, oldest first.
    window: VecDeque<u64>,
    peak: u32,
    clicks: u32,
    /// First click of a timed run.
    start: Option<u64>,
    finished: bool,
}

impl Cps {
    /// Clear the numbers; the target button and the duration stay selected.
    pub fn reset(&mut self) {
        *self = Self { target: self.target, dur_us: self.dur_us, ..Self::default() };
    }

    pub fn set_target(&mut self, slot: usize) {
        self.target = slot;
        self.reset();
    }

    /// `None` = free mode.
    pub fn set_duration(&mut self, secs: Option<u32>) {
        self.dur_us = secs.map(|s| s as u64 * 1_000_000);
        self.reset();
    }

    /// Clicks may be missed from here on: an unfinished timed run starts over, other results stay.
    pub fn interrupt(&mut self) {
        if self.animating() {
            self.reset();
        }
        self.window.clear();
    }

    /// End of the timed run, once it has started.
    fn end(&self) -> Option<u64> {
        Some(self.start? + self.dur_us?)
    }

    /// One press. Returns whether it counted. Only the timestamp decides if it was in time, so a
    /// click read just after the timer expired is not lost.
    pub fn press(&mut self, slot: usize, ts: u64) -> bool {
        if slot != self.target || self.end().is_some_and(|end| ts >= end) {
            return false;
        }
        self.start.get_or_insert(ts);
        self.expire(ts);
        self.window.push_back(ts);
        self.clicks += 1;
        self.peak = self.peak.max(self.window.len() as u32);
        true
    }

    /// Drop the clicks that left the rolling window.
    fn expire(&mut self, now: u64) -> bool {
        let before = self.window.len();
        while self.window.front().is_some_and(|t| now >= t + WINDOW_US) {
            self.window.pop_front();
        }
        self.window.len() != before
    }

    /// Time-driven changes. Returns whether the view changed.
    pub fn tick(&mut self, now: u64) -> bool {
        let ended = !self.finished && self.end().is_some_and(|end| now >= end);
        self.finished |= ended;
        self.expire(now) || ended
    }

    /// True while the countdown runs.
    pub fn animating(&self) -> bool {
        self.end().is_some() && !self.finished
    }

    /// When the live rate changes next without a click. `None` = it is 0 already.
    pub fn next_wake(&self) -> Option<u64> {
        self.window.front().map(|t| t + WINDOW_US)
    }

    pub fn view(&self, now: u64) -> CpsView {
        let dur = self.dur_us.unwrap_or(0);
        let elapsed = self.start.map_or(0, |s| now.saturating_sub(s)).min(dur);
        let phase = match (self.dur_us, self.start) {
            (None, _) => Phase::Free,
            (_, None) => Phase::Ready,
            _ if self.finished || elapsed == dur => Phase::Done,
            _ => Phase::Running,
        };
        CpsView {
            live: self.window.iter().filter(|&&t| now < t + WINDOW_US).count() as u32,
            peak: self.peak,
            clicks: self.clicks,
            avg: (phase == Phase::Done).then(|| self.clicks as f32 * 1e6 / dur as f32),
            phase,
            left_ms: if phase == Phase::Done { 0 } else { (dur - elapsed).div_ceil(1000) as u32 },
            progress: if phase == Phase::Done { 1.0 } else { elapsed as f32 / dur.max(1) as f32 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;
    const S: u64 = 1_000_000;
    const T0: u64 = 50 * S;

    /// `n` left clicks every `step` µs, starting at `from`.
    fn clicks(c: &mut Cps, from: u64, step: u64, n: u64) {
        for i in 0..n {
            c.press(0, from + i * step);
        }
    }

    fn timed(secs: u32) -> Cps {
        let mut c = Cps::default();
        c.set_duration(Some(secs));
        c
    }

    #[test]
    fn live_counts_only_the_last_second() {
        let mut c = Cps::default();
        clicks(&mut c, T0, 100 * MS, 30);
        assert_eq!(c.view(T0 + 2900 * MS).live, 10);
        assert_eq!(c.view(T0 + 2900 * MS).clicks, 30);
    }

    #[test]
    fn live_decays_to_zero_step_by_step_then_sleeps() {
        let mut c = Cps::default();
        clicks(&mut c, T0, 100 * MS, 3);
        let mut seen = vec![];
        while let Some(wake) = c.next_wake() {
            assert!(!c.tick(wake - 1), "nothing changes before the wake-up");
            assert!(c.tick(wake), "each wake-up changes the number");
            seen.push((wake - T0, c.view(wake).live));
        }
        assert_eq!(seen, [(1000 * MS, 2), (1100 * MS, 1), (1200 * MS, 0)]);
    }

    #[test]
    fn peak_keeps_the_best_second_until_reset() {
        let mut c = Cps::default();
        clicks(&mut c, T0, 50 * MS, 12);
        clicks(&mut c, T0 + 10 * S, 200 * MS, 10);
        let v = c.view(T0 + 11_800 * MS);
        assert_eq!((v.live, v.peak), (5, 12));
        c.reset();
        assert_eq!(c.view(T0 + 12 * S), CpsView::default());
    }

    #[test]
    fn only_the_target_button_counts() {
        let mut c = Cps::default();
        assert!(c.press(0, T0));
        assert!(!c.press(1, T0 + MS));
        assert_eq!(c.view(T0 + MS).clicks, 1);
        c.set_target(1);
        assert_eq!(c.view(T0 + MS).clicks, 0, "a new target starts from zero");
        assert!(!c.press(0, T0 + 2 * MS));
        assert!(c.press(1, T0 + 3 * MS));
        assert_eq!(c.view(T0 + 3 * MS).clicks, 1);
    }

    #[test]
    fn timer_starts_on_the_first_click_of_the_target_button() {
        let mut c = timed(5);
        c.tick(T0);
        c.press(1, T0);
        assert_eq!((c.view(T0).phase, c.view(T0).left_ms), (Phase::Ready, 5000));
        assert!(!c.animating());
        c.press(0, T0 + 20 * S);
        assert!(c.animating());
        let v = c.view(T0 + 22 * S);
        assert_eq!((v.phase, v.left_ms, v.clicks, v.avg), (Phase::Running, 3000, 1, None));
        assert!((v.progress - 0.4).abs() < 0.001);
    }

    #[test]
    fn average_is_total_clicks_over_the_duration() {
        for (secs, avg) in [(1, 8.0), (5, 7.2), (10, 7.1)] {
            let mut c = timed(secs);
            // 7 clicks each second, one extra in the first
            c.press(0, T0);
            for s in 0..secs as u64 {
                clicks(&mut c, T0 + s * S + 100 * MS, 100 * MS, 7);
            }
            let end = T0 + secs as u64 * S;
            assert_eq!(c.view(end - 1).avg, None);
            assert!(c.tick(end), "the end is worth showing");
            let v = c.view(end);
            assert_eq!((v.phase, v.avg, v.left_ms, v.progress), (Phase::Done, Some(avg), 0, 1.0));
        }
    }

    #[test]
    fn clicks_after_the_end_are_ignored_until_reset() {
        let mut c = timed(1);
        clicks(&mut c, T0, 100 * MS, 10);
        assert!(!c.press(0, T0 + S), "the end itself is outside, even before a tick");
        c.tick(T0 + S);
        clicks(&mut c, T0 + 1010 * MS, 10 * MS, 50);
        let v = c.view(T0 + 3 * S);
        assert_eq!((v.clicks, v.peak, v.live, v.avg), (10, 10, 0, Some(10.0)));
        c.reset();
        assert_eq!(c.view(T0 + 3 * S).phase, Phase::Ready, "reset keeps the duration");
        assert!(c.press(0, T0 + 4 * S));
        assert_eq!(c.view(T0 + 4 * S).phase, Phase::Running);
    }

    #[test]
    fn a_click_made_in_time_but_read_late_still_counts() {
        let mut c = timed(1);
        c.press(0, T0);
        c.tick(T0 + S);
        assert!(c.press(0, T0 + S - 1));
        assert_eq!(c.view(T0 + S).avg, Some(2.0));
    }

    #[test]
    fn interruption_rearms_an_unfinished_run_and_keeps_a_finished_one() {
        let mut c = timed(1);
        c.press(0, T0);
        c.interrupt();
        assert_eq!((c.view(T0).phase, c.view(T0).clicks), (Phase::Ready, 0));
        c.press(0, T0);
        c.tick(T0 + S);
        c.interrupt();
        assert_eq!(c.view(T0 + S).avg, Some(1.0));
        c.set_duration(None);
        clicks(&mut c, T0, MS, 4);
        c.interrupt();
        let v = c.view(T0 + 4 * MS);
        assert_eq!((v.live, v.peak, v.clicks), (0, 4, 4));
    }
}
