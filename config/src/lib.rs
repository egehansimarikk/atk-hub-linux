//! Shared settings for atk-hub-linux and atk-hub-daemon, stored as TOML at
//! `$XDG_CONFIG_HOME/atk-hub-linux/config.toml` (default `~/.config/...`).
//!
//! ```toml
//! dark_mode = true
//!
//! [[bindings]]
//! exe = "cs2"
//! profile = 1          # 0-based onboard profile
//!
//! [daemon]
//! default_profile = 0  # desktop profile when no bound process runs
//! enable_writes = false
//! poll_interval_ms = 1500
//!
//! [profile_names]      # optional; `[profiles]` is accepted as an alias when reading
//! 0 = "Desktop"
//! 1 = "CS2"
//!
//! [ui]                 # optional
//! close_to_tray = false  # closing the panel window keeps the tray icon running
//! tray = true            # show a StatusNotifierItem tray icon when a tray host exists
//! update_check = false   # ask GitHub for a newer release once at startup (default: only on button click)
//! background = "builtin" # "builtin" (bundled default wallpaper) or "custom" image (background_path)
//! background_path = ""   # local image for background = "custom" (png/jpg/webp, shown sharp; a blurred copy frosts the cards)
//! mouse_color = "black"  # "black" or "white" mouse picture
//! window_width = 1180    # last window size in logical pixels (restored on start)
//! window_height = 780
//! window_maximized = false
//! language = "system"    # "system" (LC_ALL / LC_MESSAGES / LANG), "tr" or "en"
//! osd = true             # on-screen cards: low battery, DPI, profile (panel and daemon)
//! osd_low_battery = 20   # warn at or below this battery percentage (1..=50)
//! ```

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Onboard profiles: indexes 0 and 1 confirmed on hardware, 4 assumed.
pub const PROFILE_COUNT: u8 = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Binding {
    /// Linux process name, e.g. "cs2" or "eurotrucks2"
    pub exe: String,
    /// 0-based onboard profile index
    pub profile: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DaemonConfig {
    /// Profile restored when no bound process is running (0-based).
    pub default_profile: u8,
    /// Real SetCurrentConfig writes. false = dry run (log only).
    pub enable_writes: bool,
    /// /proc scan interval.
    pub poll_interval_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self { default_profile: 0, enable_writes: false, poll_interval_ms: 1500 }
    }
}

/// Longest custom profile name, in characters.
pub const NAME_MAX_CHARS: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UiConfig {
    /// Closing the panel window hides it to the tray instead of quitting
    /// (only honoured while a tray icon is actually showing).
    pub close_to_tray: bool,
    /// Try to show a tray icon at all.
    pub tray: bool,
    /// Check GitHub Releases once at startup. Off by default; the button always works.
    pub update_check: bool,
    /// Backdrop behind the glass surfaces (dark theme only).
    pub background: Background,
    /// Local image used when `background = "custom"`.
    pub background_path: String,
    /// Which mouse picture the panel shows ("black" or "white").
    pub mouse_color: MouseColor,
    /// Last window width in logical pixels (restore size, kept while maximized).
    pub window_width: u32,
    /// Last window height in logical pixels.
    pub window_height: u32,
    /// Window was maximized when last closed / hidden.
    pub window_maximized: bool,
    /// Interface language: "system" (follow the locale), "tr" or "en".
    pub language: Language,
    /// Device pinned from the "Add device" dialog, as "VID:PID" (empty = first supported device).
    pub pinned_device: String,
    /// Show on-screen cards (low battery, DPI, profile). Read by the panel and the daemon.
    pub osd: bool,
    /// Battery percentage at or below which the low-battery notification fires; use `low_battery()`.
    pub osd_low_battery: u8,
}

/// Language choice stored in `[ui] language`. Unknown / hand-edited values fall back to `System`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    System,
    Tr,
    En,
}

/// A concrete interface language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lang {
    Tr,
    #[default]
    En,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::System => "system",
            Language::Tr => "tr",
            Language::En => "en",
        }
    }

    /// "system" / "tr" / "en" (case-insensitive, trimmed); anything else is `System`.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "tr" => Language::Tr,
            "en" => Language::En,
            _ => Language::System,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Language::System => 0,
            Language::Tr => 1,
            Language::En => 2,
        }
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Language::Tr,
            2 => Language::En,
            _ => Language::System,
        }
    }

    /// Concrete language; `System` consults `env` (LC_ALL, then LC_MESSAGES, then LANG).
    pub fn resolve(self, env: impl Fn(&str) -> Option<String>) -> Lang {
        match self {
            Language::Tr => Lang::Tr,
            Language::En => Lang::En,
            Language::System => Lang::from_env(env),
        }
    }

    /// `resolve` against the real process environment.
    pub fn resolve_system(self) -> Lang {
        self.resolve(|k| std::env::var(k).ok())
    }
}

impl Serialize for Language {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Language::parse(&String::deserialize(d)?))
    }
}

impl Lang {
    /// Locale string such as "tr_TR.UTF-8", "tr", "tr-TR@x" -> Turkish; everything else English.
    pub fn from_locale(v: &str) -> Lang {
        let v = v.trim().to_ascii_lowercase();
        match v.strip_prefix("tr") {
            Some(rest) if rest.is_empty() || rest.starts_with(['_', '-', '.', '@']) => Lang::Tr,
            _ => Lang::En,
        }
    }

    /// POSIX precedence: the first non-empty of LC_ALL, LC_MESSAGES, LANG decides.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Lang {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|k| env(k))
            .find(|v| !v.trim().is_empty())
            .map_or(Lang::En, |v| Lang::from_locale(&v))
    }
}

/// Default and minimum restored window size (logical pixels).
pub const WINDOW_DEFAULT: (u32, u32) = (1180, 780);
pub const WINDOW_MIN: (u32, u32) = (900, 560);
pub const WINDOW_MAX: (u32, u32) = (8192, 8192);

impl UiConfig {
    /// Low-battery threshold clamped to 1..=50 %.
    pub fn low_battery(&self) -> u8 {
        self.osd_low_battery.clamp(1, 50)
    }

    /// Saved window size clamped to a safe range (hand-edited / stale values never produce a tiny or absurd window).
    pub fn window_size(&self) -> (u32, u32) {
        (self.window_width.clamp(WINDOW_MIN.0, WINDOW_MAX.0), self.window_height.clamp(WINDOW_MIN.1, WINDOW_MAX.1))
    }
}

/// Colourway of the mouse picture (cosmetic only).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MouseColor {
    #[default]
    Black,
    White,
}

/// Which wallpaper the panel draws behind its translucent surfaces. Any other value in an
/// existing file (e.g. the retired "solid" mode) loads as the default instead of failing the parse.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase", from = "String")]
pub enum Background {
    /// The bundled default wallpaper.
    #[default]
    Builtin,
    /// User image from `background_path`.
    Custom,
}

impl From<String> for Background {
    fn from(s: String) -> Self {
        match s.as_str() {
            "custom" => Background::Custom,
            _ => Background::Builtin,
        }
    }
}

impl Background {
    pub fn index(self) -> i32 {
        match self {
            Background::Builtin => 0,
            Background::Custom => 1,
        }
    }
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Background::Custom,
            _ => Background::Builtin,
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { close_to_tray: false, tray: true, update_check: false, background: Background::Builtin, background_path: String::new(),
            mouse_color: MouseColor::Black,
            window_width: WINDOW_DEFAULT.0,
            window_height: WINDOW_DEFAULT.1,
            window_maximized: false,
            language: Language::System,
            pinned_device: String::new(),
            osd: true,
            osd_low_battery: 20,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default)]
    pub dark_mode: Option<bool>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub daemon: DaemonConfig,
    /// Custom onboard profile names, keyed by the 0-based profile index as a
    /// string (TOML keys are strings). Use the accessors below.
    #[serde(default, alias = "profiles", skip_serializing_if = "BTreeMap::is_empty")]
    pub profile_names: BTreeMap<String, String>,
    #[serde(default)]
    pub ui: UiConfig,
}

/// Trim and validate a custom profile name. `Ok(None)` = empty (clears the name).
pub fn clean_profile_name(input: &str) -> Result<Option<String>, String> {
    let t = input.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.chars().any(|c| c.is_control()) {
        return Err("profile names cannot contain control characters".into());
    }
    if t.chars().count() > NAME_MAX_CHARS {
        return Err(format!("profile name is longer than {NAME_MAX_CHARS} characters"));
    }
    Ok(Some(t.to_string()))
}

impl Config {
    /// Custom name of profile `i`, if one is set and valid. Entries with an
    /// out-of-range index or an invalid name in a hand-edited file are ignored.
    pub fn profile_name(&self, i: u8) -> Option<String> {
        if i >= PROFILE_COUNT {
            return None;
        }
        self.profile_names.get(&i.to_string()).and_then(|n| clean_profile_name(n).ok().flatten())
    }

    /// What to show for profile `i`: the custom name, else "Profile N" (1-based).
    pub fn display_name(&self, i: u8) -> String {
        self.profile_name(i).unwrap_or_else(|| default_profile_name(i))
    }

    /// Like `display_name`, with the default "Profil N" / "Profile N" in `lang`.
    pub fn display_name_in(&self, i: u8, lang: Lang) -> String {
        self.profile_name(i).unwrap_or_else(|| default_profile_name_in(i, lang))
    }

    /// Set (or, with an empty string, clear) the custom name of profile `i`.
    pub fn set_profile_name(&mut self, i: u8, name: &str) -> Result<(), String> {
        if i >= PROFILE_COUNT {
            return Err(format!("profile {i} out of 0..{PROFILE_COUNT}"));
        }
        match clean_profile_name(name)? {
            Some(n) => self.profile_names.insert(i.to_string(), n),
            None => self.profile_names.remove(&i.to_string()),
        };
        Ok(())
    }

    /// Bindings with a valid profile index and a non-empty name, plus a
    /// warning for each one that was skipped.
    pub fn valid_bindings(&self) -> (Vec<Binding>, Vec<String>) {
        let mut ok = Vec::new();
        let mut warn = Vec::new();
        for b in &self.bindings {
            match normalize_exe(&b.exe) {
                Some(exe) if b.profile < PROFILE_COUNT => ok.push(Binding { exe, profile: b.profile }),
                Some(_) => warn.push(format!("binding {:?}: profile {} out of 0..{PROFILE_COUNT}, ignored", b.exe, b.profile)),
                None => warn.push(format!("binding with empty process name ({:?}) ignored", b.exe)),
            }
        }
        (ok, warn)
    }

    pub fn default_profile(&self) -> u8 {
        self.daemon.default_profile.min(PROFILE_COUNT - 1)
    }
}

pub fn default_profile_name(i: u8) -> String {
    default_profile_name_in(i, Lang::Tr)
}

/// "Profil N" / "Profile N" (1-based).
pub fn default_profile_name_in(i: u8, lang: Lang) -> String {
    match lang {
        Lang::Tr => format!("Profil {}", i as u32 + 1),
        Lang::En => format!("Profile {}", i as u32 + 1),
    }
}

const APP_DIR: &str = "atk-hub-linux";
/// Pre-rebrand directory name; only ever read, by the one-time migration below.
const LEGACY_APP_DIR: &str = "r1se-panel";

fn config_base() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// One-time copy of the legacy `r1se-panel` config directory (config.toml plus user wallpapers /
/// mouse photos) into `<base>/atk-hub-linux/`. Runs only when the new `config.toml` is missing and
/// the legacy one exists; the legacy files are left untouched and nothing existing is overwritten.
/// Returns whether a migration happened.
pub fn migrate_legacy_in(base: &Path) -> std::io::Result<bool> {
    let new_dir = base.join(APP_DIR);
    let old_dir = base.join(LEGACY_APP_DIR);
    if new_dir.join("config.toml").exists() || !old_dir.join("config.toml").is_file() {
        return Ok(false);
    }
    fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let (src, dst) = (e.path(), to.join(e.file_name()));
            let ft = e.file_type()?;
            if ft.is_dir() {
                copy_dir(&src, &dst)?;
            } else if ft.is_file() && !dst.exists() && e.file_name() != "config.toml" {
                std::fs::copy(&src, &dst)?;
            }
        }
        Ok(())
    }
    // everything else first, config.toml last: a half-finished run retries next start
    copy_dir(&old_dir, &new_dir)?;
    std::fs::copy(old_dir.join("config.toml"), new_dir.join("config.toml"))?;
    Ok(true)
}

pub fn path() -> PathBuf {
    static MIGRATE: std::sync::Once = std::sync::Once::new();
    let base = config_base();
    MIGRATE.call_once(|| match migrate_legacy_in(&base) {
        Ok(true) => eprintln!("[atk-hub-linux] migrated settings from ~/.config/{LEGACY_APP_DIR}/ to ~/.config/{APP_DIR}/"),
        Ok(false) => {}
        Err(e) => eprintln!("[atk-hub-linux] could not migrate legacy settings: {e}"),
    });
    base.join(APP_DIR).join("config.toml")
}

pub fn load() -> Result<Config, String> {
    load_from(&path())
}

/// Missing file = defaults. Parse errors are reported, never panicked on.
pub fn load_from(p: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(p) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

pub fn save(cfg: &Config) -> Result<PathBuf, String> {
    save_to(cfg, &path())
}

pub fn save_to(cfg: &Config, p: &Path) -> Result<PathBuf, String> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    // write-then-rename: readers (the daemon's hot reload) never see a half-written file
    let tmp = p.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(p.to_path_buf())
}

/// Accepts a bare process name ("cs2") or a path ("/usr/bin/cs2"); stores the
/// basename, which is what /proc/<pid>/comm and argv[0] matching use.
pub fn normalize_exe(input: &str) -> Option<String> {
    let t = input.trim();
    let base = t.rsplit(['/', '\\']).next().unwrap_or(t).trim();
    if base.is_empty() || base.chars().any(|c| c.is_control()) {
        None
    } else {
        Some(base.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_fields_default_and_clamp() {
        let c: Config = toml::from_str("[ui]\nclose_to_tray = true\n").unwrap();
        assert_eq!(c.ui.window_size(), WINDOW_DEFAULT);
        assert!(!c.ui.window_maximized && c.ui.close_to_tray);
        let c: Config = toml::from_str("[ui]\nwindow_width = 10\nwindow_height = 99999\nwindow_maximized = true\n").unwrap();
        assert_eq!(c.ui.window_size(), (WINDOW_MIN.0, WINDOW_MAX.1));
        assert!(c.ui.window_maximized);
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn roundtrip_toml() {
        let c = Config {
            dark_mode: Some(true),
            bindings: vec![Binding { exe: "cs2".into(), profile: 1 }, Binding { exe: "eurotrucks2".into(), profile: 0 }],
            daemon: DaemonConfig { default_profile: 2, enable_writes: true, poll_interval_ms: 1000 },
            profile_names: BTreeMap::from([("0".into(), "Desktop".into()), ("1".into(), "CS2".into())]),
            ui: UiConfig { close_to_tray: true, tray: false, update_check: true, background: Background::Custom, background_path: "/home/u/wall.png".into(), mouse_color: MouseColor::White, window_width: 1000, window_height: 700, window_maximized: true, language: Language::Tr, pinned_device: "373B:1085".into(), osd: false, osd_low_battery: 15 },
        };
        let s = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&s).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn ui_background_defaults_and_parses() {
        let c: Config = toml::from_str("[ui]\ntray = false\n").unwrap();
        assert_eq!(c.ui.background, Background::Builtin);
        assert!(c.ui.background_path.is_empty());
        let c: Config = toml::from_str("[ui]\nbackground = \"custom\"\n").unwrap();
        assert_eq!(c.ui.background, Background::Custom);
        assert_eq!(c.ui.mouse_color, MouseColor::Black);
        let c: Config = toml::from_str("[ui]\nmouse_color = \"white\"\n").unwrap();
        assert_eq!(c.ui.mouse_color, MouseColor::White);
        for b in [Background::Builtin, Background::Custom] {
            assert_eq!(Background::from_index(b.index()), b);
        }
        assert_eq!(Background::from_index(99), Background::Builtin);
    }

    #[test]
    fn retired_background_modes_load_as_the_default_wallpaper() {
        for old in ["solid", "dynamic", "dynamic_color", ""] {
            let text = format!("[[bindings]]\nexe = \"cs2\"\nprofile = 1\n\n[ui]\nbackground = \"{old}\"\ntray = false\n");
            let c: Config = toml::from_str(&text).unwrap_or_else(|e| panic!("{old:?} must still load: {e}"));
            assert_eq!(c.ui.background.index(), 0, "{old:?}");
            // the rest of the file survives, and the next save writes a current value
            assert!(!c.ui.tray && c.bindings.len() == 1);
            assert!(toml::to_string_pretty(&c).unwrap().contains("background = \"builtin\""));
        }
    }

    #[test]
    fn osd_is_on_by_default_and_the_threshold_is_clamped() {
        let c: Config = toml::from_str("[ui]\ntray = false\n").unwrap();
        assert!(c.ui.osd);
        assert_eq!(c.ui.low_battery(), 20);
        let c: Config = toml::from_str("[ui]\nosd = false\nosd_low_battery = 90\n").unwrap();
        assert!(!c.ui.osd);
        assert_eq!(c.ui.low_battery(), 50);
    }

    #[test]
    fn old_files_without_daemon_section_still_load() {
        let c: Config = toml::from_str("dark_mode = false\n[[bindings]]\nexe = \"cs2\"\nprofile = 1\n").unwrap();
        assert_eq!(c.daemon, DaemonConfig::default());
        let c: Config = toml::from_str("[daemon]\ndefault_profile = 1\n").unwrap();
        assert_eq!((c.daemon.default_profile, c.daemon.enable_writes, c.daemon.poll_interval_ms), (1, false, 1500));
        assert!(toml::from_str::<Config>("").unwrap().bindings.is_empty());
    }

    #[test]
    fn validation() {
        let c = Config {
            bindings: vec![
                Binding { exe: " /opt/x/cs2 ".into(), profile: 1 },
                Binding { exe: "a".into(), profile: 7 },
                Binding { exe: "  ".into(), profile: 0 },
            ],
            daemon: DaemonConfig { default_profile: 9, ..Default::default() },
            ..Default::default()
        };
        let (ok, warn) = c.valid_bindings();
        assert_eq!(ok, vec![Binding { exe: "cs2".into(), profile: 1 }]);
        assert_eq!(warn.len(), 2);
        assert_eq!(c.default_profile(), 3);
    }

    #[test]
    fn exe_normalization() {
        assert_eq!(normalize_exe("  cs2 "), Some("cs2".into()));
        assert_eq!(normalize_exe("/home/u/.steam/bin/eurotrucks2"), Some("eurotrucks2".into()));
        assert_eq!(normalize_exe(r"Z:\games\ets2\eurotrucks2.exe"), Some("eurotrucks2.exe".into()));
        assert_eq!(normalize_exe("   "), None);
    }

    #[test]
    fn save_and_load_file() {
        let dir = std::env::temp_dir().join(format!("atk-hub-config-test-{}", std::process::id()));
        let p = dir.join("config.toml");
        let c = Config { bindings: vec![Binding { exe: "cs2".into(), profile: 1 }], ..Default::default() };
        save_to(&c, &p).unwrap();
        assert_eq!(load_from(&p).unwrap(), c);
        assert_eq!(load_from(&dir.join("missing.toml")).unwrap(), Config::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_config_is_migrated_once() {
        let base = std::env::temp_dir().join(format!("atk-hub-config-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("r1se-panel");
        std::fs::create_dir_all(old.join("wallpapers")).unwrap();
        std::fs::write(old.join("config.toml"), "dark_mode = true\n").unwrap();
        std::fs::write(old.join("wallpapers/a.png"), b"x").unwrap();
        assert!(migrate_legacy_in(&base).unwrap());
        let new = base.join("atk-hub-linux");
        assert_eq!(std::fs::read_to_string(new.join("config.toml")).unwrap(), "dark_mode = true\n");
        assert!(new.join("wallpapers/a.png").is_file());
        assert!(old.join("config.toml").is_file(), "legacy file is kept");
        // already migrated: new edits are never clobbered
        std::fs::write(new.join("config.toml"), "dark_mode = false\n").unwrap();
        assert!(!migrate_legacy_in(&base).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("config.toml")).unwrap(), "dark_mode = false\n");
        // nothing to migrate
        let empty = base.join("none");
        assert!(!migrate_legacy_in(&empty).unwrap());
        let _ = std::fs::remove_dir_all(base);
    }

    const OLD_FILE: &str = "dark_mode = true\n\n[[bindings]]\nexe = \"cs2\"\nprofile = 1\n\n[daemon]\ndefault_profile = 1\nenable_writes = true\npoll_interval_ms = 900\n";

    #[test]
    fn files_without_names_or_ui_still_load_with_defaults() {
        let c: Config = toml::from_str(OLD_FILE).unwrap();
        assert!(c.profile_names.is_empty());
        assert_eq!(c.ui, UiConfig::default());
        assert_eq!(c.display_name(0), "Profil 1");
        assert_eq!(c.display_name(3), "Profil 4");
        assert_eq!(c.daemon.poll_interval_ms, 900);
    }

    #[test]
    fn names_roundtrip_and_use_a_plain_toml_table() {
        let mut c = Config::default();
        c.set_profile_name(0, "  Desktop ").unwrap();
        c.set_profile_name(1, "CS2").unwrap();
        let text = toml::to_string_pretty(&c).unwrap();
        assert!(text.contains("[profile_names]") && text.contains("0 = \"Desktop\""), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.display_name(0), "Desktop");
        assert_eq!(back.display_name(1), "CS2");
        assert_eq!(back.display_name(2), "Profil 3");
        // no names -> no empty table in the file
        assert!(!toml::to_string_pretty(&Config::default()).unwrap().contains("profile_names"));
    }

    #[test]
    fn profiles_alias_and_hand_edited_garbage() {
        let c: Config = toml::from_str("[profiles]\n0 = \"Desk\"\n7 = \"nope\"\n2 = \"   \"\n3 = \"x\\u0007y\"\n").unwrap();
        assert_eq!(c.display_name(0), "Desk");
        assert_eq!(c.profile_name(7), None, "out of range");
        assert_eq!(c.display_name(2), "Profil 3", "blank name falls back");
        assert_eq!(c.display_name(3), "Profil 4", "control characters fall back");
    }

    #[test]
    fn name_validation() {
        let mut c = Config::default();
        assert!(c.set_profile_name(4, "x").is_err());
        assert!(c.set_profile_name(0, &"a".repeat(NAME_MAX_CHARS + 1)).is_err());
        assert!(c.set_profile_name(0, &"é".repeat(NAME_MAX_CHARS)).is_ok(), "limit counts characters, not bytes");
        assert!(c.set_profile_name(0, "a\nb").is_err());
        c.set_profile_name(0, "ok").unwrap();
        c.set_profile_name(0, "  ").unwrap();
        assert_eq!(c.profile_name(0), None, "empty clears");
        assert!(c.profile_names.is_empty());
    }

    #[test]
    fn saving_a_rename_preserves_daemon_bindings_and_theme() {
        let dir = std::env::temp_dir().join(format!("atk-hub-config-names-{}", std::process::id()));
        let p = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&p, OLD_FILE).unwrap();
        let mut c = load_from(&p).unwrap();
        c.set_profile_name(1, "CS2").unwrap();
        c.ui.close_to_tray = true;
        save_to(&c, &p).unwrap();
        let back = load_from(&p).unwrap();
        assert_eq!(back.daemon, DaemonConfig { default_profile: 1, enable_writes: true, poll_interval_ms: 900 });
        assert_eq!(back.dark_mode, Some(true));
        assert_eq!(back.bindings, vec![Binding { exe: "cs2".into(), profile: 1 }]);
        assert_eq!(back.display_name(1), "CS2");
        assert!(back.ui.close_to_tray);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn locale_strings_map_to_tr_or_en() {
        for v in ["tr", "tr_TR", "tr_TR.UTF-8", "TR_tr.utf8", "tr-TR", "tr_CY@euro", " tr_TR "] {
            assert_eq!(Lang::from_locale(v), Lang::Tr, "{v}");
        }
        for v in ["en_US.UTF-8", "C", "POSIX", "", "de_DE", "trk", "tru_X", "ta_IN"] {
            assert_eq!(Lang::from_locale(v), Lang::En, "{v}");
        }
    }

    #[test]
    fn system_language_follows_env_precedence() {
        assert_eq!(Lang::from_env(env_of(&[("LANG", "tr_TR.UTF-8")])), Lang::Tr);
        assert_eq!(Lang::from_env(env_of(&[("LANG", "tr_TR.UTF-8"), ("LC_ALL", "en_US.UTF-8")])), Lang::En, "LC_ALL wins");
        assert_eq!(Lang::from_env(env_of(&[("LANG", "en_US"), ("LC_MESSAGES", "tr_TR")])), Lang::Tr, "LC_MESSAGES beats LANG");
        assert_eq!(Lang::from_env(env_of(&[("LC_ALL", ""), ("LANG", "tr_TR")])), Lang::Tr, "empty values are skipped");
        assert_eq!(Lang::from_env(env_of(&[])), Lang::En, "nothing set -> English");
        assert_eq!(Language::System.resolve(env_of(&[("LANG", "tr_TR")])), Lang::Tr);
        assert_eq!(Language::Tr.resolve(env_of(&[("LANG", "en_US")])), Lang::Tr, "explicit choice ignores the locale");
        assert_eq!(Language::En.resolve(env_of(&[("LC_ALL", "tr_TR")])), Lang::En);
    }

    #[test]
    fn language_config_parses_roundtrips_and_falls_back() {
        assert_eq!(Config::default().ui.language, Language::System);
        for (txt, want) in [("system", Language::System), ("tr", Language::Tr), ("en", Language::En), ("TR", Language::Tr), ("klingon", Language::System), ("", Language::System)] {
            let c: Config = toml::from_str(&format!("[ui]\nlanguage = \"{txt}\"\n")).unwrap();
            assert_eq!(c.ui.language, want, "{txt:?}");
        }
        let mut c = Config::default();
        c.ui.language = Language::En;
        let text = toml::to_string_pretty(&c).unwrap();
        assert!(text.contains("language = \"en\""), "{text}");
        assert_eq!(toml::from_str::<Config>(&text).unwrap().ui.language, Language::En);
        for l in [Language::System, Language::Tr, Language::En] {
            assert_eq!(Language::from_index(l.index()), l);
            assert_eq!(Language::parse(l.as_str()), l);
        }
        assert_eq!(Language::from_index(9), Language::System);
    }

    #[test]
    fn default_profile_names_follow_the_language() {
        let c = Config::default();
        assert_eq!(c.display_name_in(0, Lang::Tr), "Profil 1");
        assert_eq!(c.display_name_in(1, Lang::En), "Profile 2");
        let mut c = c;
        c.set_profile_name(0, "CS2").unwrap();
        assert_eq!(c.display_name_in(0, Lang::En), "CS2");
    }
}
