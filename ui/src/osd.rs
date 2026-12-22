//! Panel side of the OSD notifications: turns snapshots the worker already has into cards.
//! It never requests a read; `atk_hub_osd` delivers the cards.

use crate::i18n;
use atk_hub_config as config;
use atk_hub_core::Snapshot;
use atk_hub_osd::{Card, Dpi, Event, Notifier, Reading, Tracker};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Settings {
    on: bool,
    low_battery: u8,
    device: String,
    /// display names of the onboard profiles
    names: Vec<String>,
}

/// Settings shared between the UI thread (writes) and the HID worker (reads).
#[derive(Clone)]
pub struct OsdLink(Arc<Mutex<Settings>>);

impl OsdLink {
    pub fn new(cfg: &config::Config) -> Self {
        Self(Arc::new(Mutex::new(settings(cfg))))
    }

    /// Call after any change to the toggle, the profile names, the language or the pinned device.
    pub fn update(&self, cfg: &config::Config) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = settings(cfg);
    }

    fn get(&self) -> Settings {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn settings(cfg: &config::Config) -> Settings {
    Settings {
        on: cfg.ui.osd,
        low_battery: cfg.ui.low_battery(),
        device: crate::devices::pinned_or_default(&cfg.ui.pinned_device).name.to_string(),
        names: (0..config::PROFILE_COUNT).map(|i| cfg.display_name_in(i, i18n::get())).collect(),
    }
}

/// Sample cards for the preview button and `--test-osd`.
pub fn samples(cfg: &config::Config) -> [Card; 4] {
    Card::samples(i18n::get(), &settings(cfg).device)
}

fn reading(s: &Snapshot) -> Reading {
    let dpi = s.rate_dpi.as_ref().filter(|r| r.checks_ok).and_then(|r| {
        let stage = s.stages.get(r.active_stage as usize)?;
        Some(Dpi { stage: r.active_stage, stages: r.stage_count, x: stage.x_dpi?, y: stage.y_dpi? })
    });
    Reading { battery: s.battery.as_ref().map(|b| (b.level, b.charging != 0)), profile: s.profile, dpi }
}

/// Owned by the worker thread.
pub struct Osd {
    link: OsdLink,
    tracker: Tracker,
    notifier: Notifier,
}

impl Osd {
    pub fn new(link: OsdLink, notifier: Notifier) -> Self {
        Self { link, tracker: Tracker::default(), notifier }
    }

    /// A snapshot arrived. `own_switch`: it verifies a profile switch made in the panel or tray.
    pub fn snapshot(&mut self, s: &Snapshot, own_switch: bool) {
        for card in cards(&mut self.tracker, &self.link.get(), s, own_switch) {
            self.notifier.show(card);
        }
    }

    pub fn disconnected(&mut self) {
        self.tracker.disconnected();
    }
}

fn cards(tracker: &mut Tracker, set: &Settings, s: &Snapshot, own_switch: bool) -> Vec<Card> {
    if s.online != Some(true) || !set.on {
        // off: forget the baseline, so switching it on later does not announce old changes
        if !set.on {
            *tracker = Tracker::default();
        }
        return Vec::new();
    }
    let lang = i18n::get();
    tracker
        .observe(reading(s), own_switch, set.low_battery)
        .into_iter()
        .map(|e| match e {
            Event::LowBattery(p) => Card::low_battery(lang, &set.device, p),
            Event::Dpi(d) => Card::dpi(lang, &set.device, d),
            Event::Profile(i) => {
                let name = set.names.get(i as usize).cloned().unwrap_or_else(|| config::default_profile_name_in(i, lang));
                Card::profile(lang, &set.device, i, &name)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use atk_hub_core::{DemoBackend, DeviceBackend, WriteCommand};

    fn write(b: &mut DemoBackend, cmd: WriteCommand, cur: &Snapshot) -> Option<Snapshot> {
        b.write(&cmd, cur).unwrap().snapshot
    }

    #[test]
    fn verified_writes_raise_cards_and_dry_runs_have_nothing_to_raise() {
        i18n::set_test_lang(i18n::Lang::En);
        let mut cfg = config::Config::default();
        cfg.set_profile_name(1, "CS2").unwrap();
        let set = settings(&cfg);
        let mut t = Tracker::default();
        let mut b = DemoBackend::new(true);
        let s0 = b.read_snapshot().unwrap();
        assert!(cards(&mut t, &set, &s0, false).is_empty(), "the first read is only the baseline");

        let next = (s0.rate_dpi.as_ref().unwrap().active_stage + 1) % 2;
        let s1 = write(&mut b, WriteCommand::SetActiveStage(next), &s0).unwrap();
        let c = cards(&mut t, &set, &s1, false);
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(c[0].title.ends_with(" DPI") && c[0].body.contains(&format!("Stage {}/", next + 1)), "{c:?}");

        let s2 = write(&mut b, WriteCommand::SetProfile(1), &s1).unwrap();
        let c = cards(&mut t, &set, &s2, true);
        assert_eq!(c.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["CS2"]);

        let mut dry = DemoBackend::new(false);
        let d0 = dry.read_snapshot().unwrap();
        assert!(write(&mut dry, WriteCommand::SetProfile(1), &d0).is_none());
    }

    #[test]
    fn switched_off_is_silent_and_switching_on_does_not_replay() {
        let mut cfg = config::Config::default();
        cfg.ui.osd = false;
        let mut t = Tracker::default();
        let mut b = DemoBackend::new(true);
        let s0 = b.read_snapshot().unwrap();
        assert!(cards(&mut t, &settings(&cfg), &s0, false).is_empty());
        let s1 = write(&mut b, WriteCommand::SetProfile(1), &s0).unwrap();
        assert!(cards(&mut t, &settings(&cfg), &s1, true).is_empty());
        cfg.ui.osd = true;
        assert!(cards(&mut t, &settings(&cfg), &s1, false).is_empty());
    }
}
