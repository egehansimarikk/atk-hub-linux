//! Turns consecutive device readings into events. Pure state, no I/O and no clock.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dpi {
    /// 0-based active stage
    pub stage: u8,
    pub stages: u8,
    pub x: u32,
    pub y: u32,
}

/// The parts of a device reading that can raise a notification. `None` = not read this time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    /// (percent, charging)
    pub battery: Option<(u8, bool)>,
    pub profile: Option<u8>,
    pub dpi: Option<Dpi>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    LowBattery(u8),
    Dpi(Dpi),
    Profile(u8),
}

/// The battery warning re-arms this far above the threshold, so a level that flickers around it
/// (voltage sag, cell recovery) warns once per real drop.
const REARM_MARGIN: u8 = 5;

#[derive(Debug, Default)]
pub struct Tracker {
    battery_warned: bool,
    profile: Option<u8>,
    dpi: Option<Dpi>,
}

impl Tracker {
    /// Compare `now` with the previous reading. `own_switch`: this reading verifies a profile
    /// switch requested in the panel. Any other profile change was made elsewhere (the daemon
    /// announces its own), so it only moves the baseline.
    ///
    /// The first reading sets the DPI / profile baseline silently; a low battery does warn.
    pub fn observe(&mut self, now: Reading, own_switch: bool, low_battery: u8) -> Vec<Event> {
        let mut out = Vec::new();
        let other_profile = now.profile.is_some() && self.profile.is_some() && now.profile != self.profile;
        if let (true, true, Some(p)) = (own_switch, other_profile, now.profile) {
            out.push(Event::Profile(p));
        }
        if let Some(d) = now.dpi {
            // every profile has its own DPI: a switch is one event, not two
            if !other_profile && self.dpi.is_some_and(|old| (old.stage, old.x, old.y) != (d.stage, d.x, d.y)) {
                out.push(Event::Dpi(d));
            }
        }
        self.profile = now.profile.or(self.profile);
        self.dpi = now.dpi.or(if other_profile { None } else { self.dpi });

        if let Some((level, charging)) = now.battery.filter(|(l, _)| *l <= 100) {
            if charging || level >= low_battery.saturating_add(REARM_MARGIN) {
                self.battery_warned = false;
            } else if level <= low_battery && !self.battery_warned {
                self.battery_warned = true;
                out.push(Event::LowBattery(level));
            }
        }
        out
    }

    /// The device went away: whatever is read next is a new baseline. The battery warning stays
    /// spent, so re-plugging the receiver does not repeat it.
    pub fn disconnected(&mut self) {
        self.profile = None;
        self.dpi = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dpi(stage: u8, x: u32) -> Dpi {
        Dpi { stage, stages: 4, x, y: x }
    }
    fn read(level: u8, profile: u8, d: Dpi) -> Reading {
        Reading { battery: Some((level, false)), profile: Some(profile), dpi: Some(d) }
    }
    fn batt(t: &mut Tracker, level: u8, charging: bool) -> Vec<Event> {
        t.observe(Reading { battery: Some((level, charging)), ..Default::default() }, false, 20)
    }

    #[test]
    fn first_reading_and_repeats_are_silent() {
        let mut t = Tracker::default();
        for _ in 0..3 {
            assert!(t.observe(read(65, 0, dpi(0, 800)), false, 20).is_empty());
        }
    }

    #[test]
    fn dpi_stage_or_value_change_is_reported_once() {
        let mut t = Tracker::default();
        t.observe(read(65, 0, dpi(0, 800)), false, 20);
        assert_eq!(t.observe(read(65, 0, dpi(1, 1600)), false, 20), [Event::Dpi(dpi(1, 1600))]);
        assert!(t.observe(read(65, 0, dpi(1, 1600)), false, 20).is_empty());
        assert_eq!(t.observe(read(65, 0, dpi(1, 1650)), false, 20), [Event::Dpi(dpi(1, 1650))]);
        // only the number of stages changed: the active DPI did not
        assert!(t.observe(read(65, 0, Dpi { stages: 5, ..dpi(1, 1650) }), false, 20).is_empty());
    }

    #[test]
    fn own_profile_switch_is_one_event_even_when_dpi_differs() {
        let mut t = Tracker::default();
        t.observe(read(65, 0, dpi(0, 800)), false, 20);
        assert_eq!(t.observe(read(65, 1, dpi(2, 3200)), true, 20), [Event::Profile(1)]);
        assert!(t.observe(read(65, 1, dpi(2, 3200)), false, 20).is_empty());
    }

    #[test]
    fn a_switch_made_elsewhere_only_moves_the_baseline() {
        let mut t = Tracker::default();
        t.observe(read(65, 0, dpi(0, 800)), false, 20);
        assert!(t.observe(read(65, 1, dpi(2, 3200)), false, 20).is_empty());
        assert_eq!(t.observe(read(65, 1, dpi(3, 6400)), false, 20), [Event::Dpi(dpi(3, 6400))]);
        // profile changed but its DPI was unreadable: the old profile's DPI is not a baseline
        assert!(t.observe(Reading { profile: Some(0), ..Default::default() }, false, 20).is_empty());
        assert!(t.observe(read(65, 0, dpi(0, 800)), false, 20).is_empty());
    }

    #[test]
    fn low_battery_warns_once_per_drop() {
        let mut t = Tracker::default();
        assert!(batt(&mut t, 21, false).is_empty());
        assert_eq!(batt(&mut t, 20, false), [Event::LowBattery(20)]);
        for level in [19, 21, 20, 24, 15] {
            assert!(batt(&mut t, level, false).is_empty(), "{level}");
        }
        assert!(batt(&mut t, 25, false).is_empty()); // re-armed
        assert_eq!(batt(&mut t, 18, false), [Event::LowBattery(18)]);
        assert!(batt(&mut t, 18, true).is_empty()); // charging: re-armed, silent
        assert_eq!(batt(&mut t, 17, false), [Event::LowBattery(17)]);
        assert!(batt(&mut t, 255, false).is_empty(), "nonsense level ignored");
    }

    #[test]
    fn low_battery_on_the_very_first_reading_warns() {
        assert_eq!(batt(&mut Tracker::default(), 12, false), [Event::LowBattery(12)]);
    }

    #[test]
    fn unplugging_resets_the_baseline_but_not_the_warning() {
        let mut t = Tracker::default();
        assert_eq!(t.observe(read(10, 0, dpi(0, 800)), false, 20), [Event::LowBattery(10)]);
        t.disconnected();
        assert!(t.observe(read(10, 0, dpi(1, 1600)), false, 20).is_empty());
    }
}
