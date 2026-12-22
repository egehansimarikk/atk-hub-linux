//! System tray icon (StatusNotifierItem over D-Bus, pure Rust via `ksni`).
//!
//! Strictly passive: the menu is built from the last snapshot the worker
//! already read (battery, timestamp, active profile). Nothing here ever talks
//! to the device on its own; choosing a profile hands a normal write job to the
//! worker, which goes through the usual dry-run / live-write + read-back path.
//!
//! The tray is optional at runtime: if no StatusNotifierWatcher/host is
//! running, `start` reports failure and the panel behaves exactly as without it.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use crate::i18n::{self, t};
use atk_hub_config as config;
use atk_hub_core::Snapshot;
use std::sync::{Arc, Mutex};

pub const PROFILE_SLOTS: usize = 4;

/// Cached facts about the last read; the menu text is composed from these in the active
/// language every time the menu is built, so switching language relabels the tray live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySummary {
    /// "VXE R1SE+" or a fallback
    pub device: String,
    /// (percent, charging)
    pub battery: Option<(u8, bool)>,
    /// "HH:MM:SS" of that read
    pub stamp: String,
    pub online: bool,
    /// The dongle was unplugged (hotplug `remove`); everything else is stale or cleared.
    pub unplugged: bool,
    /// 0-based
    pub active_profile: Option<u8>,
}

impl TraySummary {
    /// Built from an already read snapshot only: nothing here can reach the device.
    pub fn from_snapshot(s: &Snapshot, stamp: &str) -> Self {
        Self {
            device: s.model.clone().unwrap_or_else(|| "R1 SE+".to_string()),
            battery: s.battery.map(|b| (b.level, b.charging != 0)),
            stamp: stamp.to_string(),
            online: s.online == Some(true),
            unplugged: false,
            active_profile: s.profile,
        }
    }

    /// Shown after a hotplug `remove`: no battery, no profile, never touches the device.
    pub fn unplugged(device: &str, stamp: &str) -> Self {
        Self { device: device.to_string(), battery: None, stamp: stamp.to_string(), online: false, unplugged: true, active_profile: None }
    }

    fn battery_text(&self) -> String {
        match self.battery {
            Some((pct, charging)) => t!(
                format!("Pil %{pct}{}", if charging { " (şarjda)" } else { "" }),
                format!("Battery {pct}%{}", if charging { " (charging)" } else { "" })
            ),
            None => t!("Pil bilinmiyor", "Battery unknown").to_string(),
        }
    }

    fn last_read_text(&self) -> String {
        t!(format!("Son okuma {}", self.stamp), format!("Last read {}", self.stamp))
    }
}

/// What the menu shows. Cached data only.
#[derive(Debug, Clone, Default)]
pub struct TrayState {
    pub summary: Option<TraySummary>,
    /// display names of profiles 0..3 (custom or "Profile N")
    pub names: Vec<String>,
    /// false = dry run: switching is only logged
    pub live: bool,
}

/// Callbacks into the panel. Each is called on the tray's own thread and must
/// only post work elsewhere (UI event loop / worker queue).
#[derive(Clone)]
pub struct TrayActions {
    pub switch_profile: Arc<dyn Fn(u8) + Send + Sync>,
    pub show_panel: Arc<dyn Fn() + Send + Sync>,
    pub quit: Arc<dyn Fn() + Send + Sync>,
}

/// Silhouette from `assets/atk-hub-linux-tray.svg` (16x16 viewBox, even-odd: body minus slot).
/// Kept in sync with the SVG files by `tray_svg_assets_match_rasterized_geometry`.
#[cfg(test)]
const TRAY_SVG_ONLINE: &str = include_str!("../assets/atk-hub-linux-tray.svg");
#[cfg(test)]
const TRAY_SVG_OFFLINE: &str = include_str!("../assets/atk-hub-linux-tray-offline.svg");
/// `currentColor` becomes white; offline uses the SVG's opacity 0.45 (= alpha 115 of 255).
const TRAY_ALPHA_ONLINE: u8 = 255;
const TRAY_ALPHA_OFFLINE: u8 = 115;

type Pt = (f32, f32);

fn cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, out: &mut Vec<Pt>) {
    const STEPS: usize = 24;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let u = 1.0 - t;
        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        out.push((a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1));
    }
}

/// The body outline of the SVG path (absolute coordinates of its relative commands).
fn tray_body_polygon() -> Vec<Pt> {
    let mut v = vec![(8.0, 1.5)];
    cubic((8.0, 1.5), (5.2, 1.5), (3.5, 3.6), (3.5, 6.4), &mut v);
    v.push((3.5, 9.6));
    cubic((3.5, 9.6), (3.5, 12.4), (5.2, 14.5), (8.0, 14.5), &mut v);
    cubic((8.0, 14.5), (10.8, 14.5), (12.5, 12.4), (12.5, 9.6), &mut v);
    v.push((12.5, 6.4));
    cubic((12.5, 6.4), (12.5, 3.6), (10.8, 1.5), (8.0, 1.5), &mut v);
    v
}

fn inside_polygon(poly: &[Pt], (x, y): Pt) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Slot cut-out: a stadium of radius 0.8 around the segment (8,4.3)-(8,6.8).
fn inside_slot((x, y): Pt) -> bool {
    let cy = y.clamp(4.3, 6.8);
    (x - 8.0) * (x - 8.0) + (y - cy) * (y - cy) <= 0.8 * 0.8
}

/// Monochrome tray glyph as an ARGB32 SNI pixmap (white, antialiased 4x4; `online` picks the alpha).
pub fn tray_icon(n: i32, online: bool) -> ksni::Icon {
    const SS: i32 = 4;
    let body = tray_body_polygon();
    let peak = if online { TRAY_ALPHA_ONLINE } else { TRAY_ALPHA_OFFLINE } as f32;
    let k = 16.0 / n as f32;
    let mut data = Vec::with_capacity((n * n * 4) as usize);
    for py in 0..n {
        for px in 0..n {
            let mut hit = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let p = ((px as f32 + (sx as f32 + 0.5) / SS as f32) * k, (py as f32 + (sy as f32 + 0.5) / SS as f32) * k);
                    if inside_polygon(&body, p) && !inside_slot(p) {
                        hit += 1;
                    }
                }
            }
            let a = (peak * hit as f32 / (SS * SS) as f32).round() as u8;
            data.extend_from_slice(&[a, 0xFF, 0xFF, 0xFF]); // A R G B
        }
    }
    ksni::Icon { width: n, height: n, data }
}

pub struct R1Tray {
    shared: Arc<Mutex<TrayState>>,
    actions: TrayActions,
}

/// The pure menu description, separated from ksni so it can be unit-tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Info(String),
    Separator,
    Profile { index: u8, label: String, checked: bool, enabled: bool },
    Open,
    Quit,
}

pub fn menu_entries(st: &TrayState) -> Vec<Entry> {
    let mut v = Vec::new();
    match &st.summary {
        Some(s) => {
            let suffix = if s.unplugged {
                t!(" (çevrimdışı)", " (offline)")
            } else if s.online {
                ""
            } else {
                t!(" (uykuda)", " (asleep)")
            };
            v.push(Entry::Info(format!("{}{}", s.device, suffix)));
            v.push(Entry::Info(s.battery_text()));
            v.push(Entry::Info(s.last_read_text()));
        }
        None => v.push(Entry::Info(t!("Henüz okunmadı", "Not read yet").into())),
    }
    v.push(Entry::Separator);
    let (active, online) = st.summary.as_ref().map_or((None, false), |s| (s.active_profile, s.online));
    for i in 0..PROFILE_SLOTS {
        let label = st.names.get(i).cloned().unwrap_or_else(|| config::default_profile_name_in(i as u8, i18n::get()));
        v.push(Entry::Profile { index: i as u8, label, checked: active == Some(i as u8), enabled: online });
    }
    if !st.live {
        v.push(Entry::Info(t!("Deneme modu: profil geçişleri yalnızca günlüğe yazılır", "Dry-run mode: profile switches are only logged").into()));
    }
    v.push(Entry::Separator);
    v.push(Entry::Open);
    v.push(Entry::Quit);
    v
}

impl ksni::Tray for R1Tray {
    fn id(&self) -> String {
        "atk-hub-linux".into()
    }
    fn title(&self) -> String {
        "R1 SE+".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // rasterized in code, so the icon exists even when no icon theme entry is installed;
        // follows the cached connection state, so every publish (startup, refresh, hotplug) swaps it
        let online = self.shared.lock().unwrap_or_else(|e| e.into_inner()).summary.as_ref().is_some_and(|s| s.online && !s.unplugged);
        vec![tray_icon(22, online), tray_icon(32, online), tray_icon(48, online)]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let body = st
            .summary
            .as_ref()
            .map(|s| if s.unplugged { format!("{} · {}", t!("Çevrimdışı", "Offline"), t!("alıcı çıkarıldı", "receiver unplugged")) } else { format!("{} · {}", s.battery_text(), s.last_read_text()) })
            .unwrap_or_default();
        ksni::ToolTip { title: "R1 SE+".into(), description: body, ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.actions.show_panel)();
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = self.shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
        menu_entries(&st)
            .into_iter()
            .map(|e| match e {
                Entry::Info(label) => StandardItem { label, enabled: false, ..Default::default() }.into(),
                Entry::Separator => MenuItem::Separator,
                Entry::Profile { index, label, checked, enabled } => CheckmarkItem {
                    label,
                    checked,
                    enabled,
                    activate: Box::new(move |t: &mut R1Tray| (t.actions.switch_profile)(index)),
                    ..Default::default()
                }
                .into(),
                Entry::Open => StandardItem {
                    label: t!("Paneli aç", "Open panel").into(),
                    icon_name: "window-new".into(),
                    activate: Box::new(|t: &mut R1Tray| (t.actions.show_panel)()),
                    ..Default::default()
                }
                .into(),
                Entry::Quit => StandardItem {
                    label: t!("Çık", "Quit").into(),
                    icon_name: "application-exit".into(),
                    activate: Box::new(|t: &mut R1Tray| (t.actions.quit)()),
                    ..Default::default()
                }
                .into(),
            })
            .collect()
    }
}

/// Shared handle used by the worker and the UI thread. Cheap to clone. When the
/// tray never started, every method just stores state.
#[derive(Clone)]
pub struct TrayLink {
    shared: Arc<Mutex<TrayState>>,
    handle: Arc<Mutex<Option<Handle<R1Tray>>>>,
}

impl TrayLink {
    pub fn new(names: Vec<String>, live: bool) -> Self {
        Self {
            shared: Arc::new(Mutex::new(TrayState { summary: None, names, live })),
            handle: Arc::new(Mutex::new(None)),
        }
    }

    /// Try to register the tray on D-Bus in a background thread (so a slow or
    /// missing session bus never delays the window). `done(Ok(()))` / `done(Err(reason))`
    /// is called once, from that thread.
    pub fn start(&self, actions: TrayActions, done: impl FnOnce(Result<(), String>) + Send + 'static) {
        let shared = self.shared.clone();
        let slot = self.handle.clone();
        let spawned = std::thread::Builder::new().name("atk-tray".into()).spawn(move || {
            match (R1Tray { shared, actions }).spawn() {
                Ok(h) => {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
                    done(Ok(()));
                }
                Err(e) => done(Err(e.to_string())),
            }
        });
        if let Err(e) = spawned {
            eprintln!("atk-hub-linux: could not start the tray thread: {e}");
        }
    }

    fn refresh(&self) {
        if let Some(h) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            h.update(|_| {});
        }
    }

    /// Store the newest cached summary (no device access).
    pub fn publish(&self, summary: TraySummary) {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).summary = Some(summary);
        self.refresh();
    }

    pub fn set_names(&self, names: Vec<String>) {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).names = names;
        self.refresh();
    }

    pub fn shutdown(&self) {
        if let Some(h) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(online: bool, profile: Option<u8>) -> TraySummary {
        TraySummary { device: "VXE R1SE+".into(), battery: Some((65, false)), stamp: "12:00:00".into(), online, unplugged: false, active_profile: profile }
    }

    #[test]
    fn menu_shows_cached_status_and_custom_names() {
        let st = TrayState {
            summary: Some(summary(true, Some(1))),
            names: vec!["Masaüstü".into(), "CS2".into(), "Profil 3".into(), "Profil 4".into()],
            live: true,
        };
        let m = menu_entries(&st);
        assert_eq!(m[0], Entry::Info("VXE R1SE+".into()));
        assert_eq!(m[1], Entry::Info("Pil %65".into()));
        assert_eq!(m[2], Entry::Info("Son okuma 12:00:00".into()));
        let profiles: Vec<_> = m.iter().filter_map(|e| if let Entry::Profile { label, checked, enabled, .. } = e { Some((label.as_str(), *checked, *enabled)) } else { None }).collect();
        assert_eq!(profiles, vec![("Masaüstü", false, true), ("CS2", true, true), ("Profil 3", false, true), ("Profil 4", false, true)]);
        assert!(!m.iter().any(|e| matches!(e, Entry::Info(t) if t.contains("Deneme modu"))));
        assert_eq!(m[m.len() - 2..], [Entry::Open, Entry::Quit]);
    }

    #[test]
    fn asleep_or_unread_mouse_disables_switching_and_dry_run_is_labelled() {
        let st = TrayState { summary: Some(summary(false, None)), names: vec![], live: false };
        let m = menu_entries(&st);
        assert!(m.iter().any(|e| matches!(e, Entry::Info(t) if t.contains("(uykuda)"))));
        assert!(m.iter().any(|e| matches!(e, Entry::Info(t) if t.contains("Deneme modu"))));
        assert!(m.iter().filter(|e| matches!(e, Entry::Profile { .. })).all(|e| matches!(e, Entry::Profile { enabled: false, checked: false, .. })));
        // fallback names when none were supplied
        assert!(m.iter().any(|e| matches!(e, Entry::Profile { label, .. } if label == "Profil 4")));
        let unread = menu_entries(&TrayState::default());
        assert_eq!(unread[0], Entry::Info("Henüz okunmadı".into()));
    }

    #[test]
    fn unplugged_summary_reads_offline_in_both_languages() {
        let st = TrayState { summary: Some(TraySummary::unplugged("VXE R1SE+", "12:00:01")), names: vec![], live: true };
        let m = menu_entries(&st);
        assert_eq!(m[0], Entry::Info("VXE R1SE+ (çevrimdışı)".into()));
        assert_eq!(m[1], Entry::Info("Pil bilinmiyor".into()));
        assert!(m.iter().filter(|e| matches!(e, Entry::Profile { .. })).all(|e| matches!(e, Entry::Profile { enabled: false, .. })));
        i18n::set_test_lang(i18n::Lang::En);
        assert_eq!(menu_entries(&st)[0], Entry::Info("VXE R1SE+ (offline)".into()));
    }

    #[test]
    fn tray_icon_is_well_formed_and_online_is_brighter_than_offline() {
        for n in [22, 32, 48] {
            let (on, off) = (tray_icon(n, true), tray_icon(n, false));
            assert_eq!((on.width, on.height, on.data.len()), (n, n, (n * n * 4) as usize));
            let alphas = |i: &ksni::Icon| i.data.chunks(4).map(|p| p[0]).collect::<Vec<_>>();
            assert_eq!(alphas(&on).iter().max(), Some(&255));
            assert_eq!(alphas(&off).iter().max(), Some(&115));
            let lit = alphas(&on).iter().filter(|&&a| a == 255).count();
            assert!(lit > (n * n) as usize / 5 && lit < (n * n) as usize * 3 / 4, "{lit} solid pixels at {n}px");
            // the slot is hollow: centre of the slot is transparent, body beside it is solid
            let at = |x: f32, y: f32| on.data[(((y / 16.0 * n as f32) as i32 * n + (x / 16.0 * n as f32) as i32) * 4) as usize];
            assert_eq!(at(8.0, 5.5), 0);
            assert_eq!(at(5.5, 8.0), 255);
            assert_eq!(at(0.5, 0.5), 0);
        }
    }

    #[test]
    fn tray_svg_assets_match_rasterized_geometry() {
        let d = "M8 1.5C5.2 1.5 3.5 3.6 3.5 6.4v3.2c0 2.8 1.7 4.9 4.5 4.9s4.5-2.1 4.5-4.9V6.4c0-2.8-1.7-4.9-4.5-4.9zM7.2 4.3a.8.8 0 0 1 1.6 0v2.5a.8.8 0 0 1-1.6 0V4.3z";
        assert!(TRAY_SVG_ONLINE.contains(d) && TRAY_SVG_OFFLINE.contains(d));
        assert!(TRAY_SVG_OFFLINE.contains("opacity=\"0.45\"") && !TRAY_SVG_ONLINE.contains("opacity"));
        assert_eq!(TRAY_ALPHA_OFFLINE, (0.45f32 * 255.0).round() as u8);
    }

    #[test]
    fn tray_icon_follows_connection_state() {
        let shared = Arc::new(Mutex::new(TrayState { summary: Some(summary(true, None)), names: vec![], live: true }));
        let actions = TrayActions { switch_profile: Arc::new(|_| {}), show_panel: Arc::new(|| {}), quit: Arc::new(|| {}) };
        let tray = R1Tray { shared: shared.clone(), actions };
        let max = |t: &R1Tray| ksni::Tray::icon_pixmap(t)[0].data.chunks(4).map(|p| p[0]).max();
        assert_eq!(max(&tray), Some(255));
        shared.lock().unwrap().summary = Some(TraySummary::unplugged("R1 SE+", "12:00:00"));
        assert_eq!(max(&tray), Some(115));
        shared.lock().unwrap().summary = Some(summary(false, None)); // asleep
        assert_eq!(max(&tray), Some(115));
        shared.lock().unwrap().summary = None;
        assert_eq!(max(&tray), Some(115));
    }

    #[test]
    fn publishing_without_a_running_tray_just_stores_state() {
        let t = TrayLink::new(vec!["A".into()], true);
        t.publish(summary(true, Some(0)));
        t.set_names(vec!["B".into()]);
        let st = t.shared.lock().unwrap().clone();
        assert_eq!(st.names, vec!["B".to_string()]);
        assert!(st.summary.is_some());
        t.shutdown(); // no-op without a handle
    }

    #[test]
    fn menu_follows_the_active_language() {
        i18n::set_test_lang(i18n::Lang::En);
        let st = TrayState { summary: Some(summary(false, Some(0))), names: vec![], live: false };
        let m = menu_entries(&st);
        assert_eq!(m[0], Entry::Info("VXE R1SE+ (asleep)".into()));
        assert_eq!(m[1], Entry::Info("Battery 65%".into()));
        assert_eq!(m[2], Entry::Info("Last read 12:00:00".into()));
        assert!(m.iter().any(|e| matches!(e, Entry::Profile { label, .. } if label == "Profile 4")));
        assert!(m.iter().any(|e| matches!(e, Entry::Info(t) if t.contains("Dry-run mode"))));
        assert_eq!(menu_entries(&TrayState::default())[0], Entry::Info("Not read yet".into()));
    }
}
