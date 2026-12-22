//! ATK HUB-style on-screen notifications for the panel and the daemon.
//!
//! Cards are drawn by the app itself as a translucent overlay in the bottom right corner
//! (`zwlr_layer_shell_v1`, see [`overlay`]). It needs no window, never takes keyboard or pointer
//! focus and lets clicks through. Without layer-shell (GNOME, X11) a card goes to the desktop's
//! notification service (`org.freedesktop.Notifications`), and if that is missing too, to the
//! caller's fallback.
//!
//! Nothing here talks to the mouse and nothing polls: [`Tracker`] compares readings the caller
//! already has, and the [`Notifier`] thread sleeps in `recv` until a card arrives. Frames are
//! drawn only while a card is visible.

mod notifier;
mod overlay;
mod relay;
mod render;
mod tracker;

pub use notifier::{Handle, Notifier};
pub use tracker::{Dpi, Event, Reading, Tracker};

use atk_hub_config::Lang;

/// `t!(lang, turkish, english)`: same convention as the panel's `t!`, but with an explicit
/// language because the daemon has no process-wide one.
macro_rules! t {
    ($lang:expr, $tr:expr, $en:expr) => {
        match $lang {
            Lang::Tr => $tr,
            Lang::En => $en,
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Battery,
    Dpi,
    Profile,
    AutoProfile,
}

impl Kind {
    /// 0 battery, 1 DPI, 2 profile, 3 automatic profile (used by the panel's fallback card).
    pub fn index(self) -> i32 {
        self as i32
    }

    fn from_index(i: i32) -> Option<Self> {
        [Kind::Battery, Kind::Dpi, Kind::Profile, Kind::AutoProfile].into_iter().find(|k| k.index() == i)
    }
}

/// Private per-user directory for the notification icons and the OSD hand-over, created on demand.
fn runtime_dir() -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?).join("atk-hub-linux");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// One notification: the new value as the title, device and context below it. Plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub kind: Kind,
    pub title: String,
    pub body: String,
}

impl Card {
    pub fn low_battery(lang: Lang, device: &str, percent: u8) -> Self {
        Self {
            kind: Kind::Battery,
            title: t!(lang, format!("Pil %{percent}"), format!("Battery {percent}%")),
            body: format!("{device} · {}", t!(lang, "Pil düşük, şarj edin", "Low battery, charge it")),
        }
    }

    pub fn dpi(lang: Lang, device: &str, dpi: Dpi) -> Self {
        let value = if dpi.x == dpi.y { dpi.x.to_string() } else { format!("{} × {}", dpi.x, dpi.y) };
        let (n, of) = (dpi.stage as u32 + 1, dpi.stages);
        Self {
            kind: Kind::Dpi,
            title: format!("{value} DPI"),
            body: format!("{device} · {}", t!(lang, format!("Aşama {n}/{of}"), format!("Stage {n}/{of}"))),
        }
    }

    /// `name` is the display name (custom, or "Profile N").
    pub fn profile(lang: Lang, device: &str, index: u8, name: &str) -> Self {
        let n = index as u32 + 1;
        Self {
            kind: Kind::Profile,
            title: name.to_string(),
            body: format!("{device} · {}", t!(lang, format!("Profil {n} etkin"), format!("Profile {n} active"))),
        }
    }

    /// `app` is the matched process, or `None` when the default profile was restored.
    pub fn auto_profile(lang: Lang, device: &str, name: &str, app: Option<&str>) -> Self {
        let why = match app {
            Some(app) => t!(lang, format!("Otomatik: {app}"), format!("Auto: {app}")),
            None => t!(lang, "Varsayılan profil", "Default profile").to_string(),
        };
        Self {
            kind: Kind::AutoProfile,
            title: name.to_string(),
            body: format!("{device} · {why}"),
        }
    }

    /// Made-up cards, one of each kind, for previewing the OSD without touching the mouse.
    pub fn samples(lang: Lang, device: &str) -> [Self; 4] {
        [
            Self::dpi(lang, device, Dpi { stage: 1, stages: 4, x: 1400, y: 1400 }),
            Self::profile(lang, device, 1, t!(lang, "Profil 2", "Profile 2")),
            Self::auto_profile(lang, device, "CS2", Some("cs2")),
            Self::low_battery(lang, device, 18),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_show_the_new_value_in_both_languages() {
        let d = Dpi { stage: 1, stages: 4, x: 1600, y: 1600 };
        let c = Card::dpi(Lang::Tr, "VXE", d);
        assert_eq!((c.title.as_str(), c.body.as_str()), ("1600 DPI", "VXE · Aşama 2/4"));
        assert_eq!(Card::dpi(Lang::En, "VXE", Dpi { y: 800, ..d }).title, "1600 × 800 DPI");
        assert_eq!(Card::low_battery(Lang::Tr, "VXE", 18).title, "Pil %18");
        assert_eq!(Card::low_battery(Lang::En, "VXE", 18).title, "Battery 18%");
        let p = Card::profile(Lang::En, "VXE", 1, "CS2");
        assert_eq!((p.title.as_str(), p.body.as_str()), ("CS2", "VXE · Profile 2 active"));
        let a = Card::auto_profile(Lang::En, "VXE", "CS2", Some("cs2"));
        assert_eq!((a.title.as_str(), a.body.as_str()), ("CS2", "VXE · Auto: cs2"));
        assert_eq!(Card::auto_profile(Lang::Tr, "VXE", "Masaüstü", None).body, "VXE · Varsayılan profil");
    }
}
