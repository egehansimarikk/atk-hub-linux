//! atk-hub-linux: Slint desktop UI for the VXE R1 SE+ (373B:1085 dongle; 3554:F58F wired).
//!
//! Hardware access lives in `atk-hub-core`. All device I/O runs on one worker
//! thread; the UI thread only receives finished snapshots/messages through
//! `slint::invoke_from_event_loop`, so a slow or missing device never blocks
//! rendering.
//!
//! The panel reads the device only on demand: once at startup, when you press
//! Refresh, and as the read-back that verifies a write. There is no periodic
//! polling: every read sends ~21 commands to the dongle, 19 of which it
//! forwards over RF to the mouse, and the dongle shares one hidraw node with
//! the mouse's movement reports. The Dashboard shows when the data was read.
//!
//! Write safety layers (in order):
//! 1. UI thread: a request equal to the last known device state is dropped
//!    (`WriteCommand::is_noop`), and requests are debounced per setting so a
//!    slider drag or repeated clicks collapse into one command.
//! 2. Worker: in dry-run mode an identical command already planned since the
//!    last read is dropped (dry runs never change the device, so re-planning
//!    it is pure noise).
//! 3. Core backend: the no-op guard again, on freshly re-read device data in
//!    live mode, then validated frames and byte-exact read-back verification.
//!
//! UI state is never updated optimistically: after every write attempt the
//! controls are reset from the backend's snapshot (verified read-back in live
//! mode, unchanged device state in dry-run mode).

mod autostart;
mod backdrop;
mod cps;
mod devices;
mod evdev;
mod hotplug;
mod i18n;
mod osd;
mod picker;
mod report;
mod testing;
mod tray;
mod updater;

use atk_hub_config as config;
use i18n::{core_text, t};
use tray::{TrayActions, TrayLink, TraySummary};

use atk_hub_core::backend::MAX_STAGES;
use atk_hub_core::buttons::{self, ButtonAction, BUTTON_COUNT};
use atk_hub_core::decode::DpiLightMode;
use atk_hub_core::discover::{self, ConnectionKind};
use atk_hub_core::profile::{self, ProfileFile, ProfileSettings};
use atk_hub_core::macros::{self, Edge, EventKind, MacroEvent, MacroMode};
use atk_hub_core::{
    BackendError, CommandKey, DemoBackend, DeviceBackend, MacroSlotRead, MacroState, ReadOnlyBackend, ReadWriteBackend, Sensor,
    Snapshot, WriteCommand, WriteOutcome, WriteReport,
};
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

slint::include_modules!();

const PROFILE_COUNT: usize = 4; // UNCONFIRMED on hardware; see PROTOCOL.md §4.6
const RATES_HZ: [u16; 4] = [125, 250, 500, 1000];
const LOD_CODES: [u8; 2] = [1, 2]; // 1 mm, 2 mm (0.7 mm is never offered for the PAW3395SE, AUDIT_2_31.md)
const DEBOUNCE_MS: [u8; 7] = [0, 1, 2, 4, 8, 15, 20];
const SLEEP_S: [u16; 8] = [30, 60, 120, 180, 300, 1200, 1500, 1800];
const ACTIVITY_MAX: usize = 400;
const WRITE_DEBOUNCE: Duration = Duration::from_millis(350);

enum Job {
    Refresh,
    /// Read-only survey of the 12 macro slots (13 queries), on demand only.
    ReadMacros,
    /// Full read of ONE macro slot (header, count, events, checksum), on demand only.
    ReadMacroSlot(u8),
    Write(WriteCommand),
    /// One manual sysfs scan for the "Add device" dialog (no hidraw I/O).
    ScanDevices,
}

fn post(ui: &Weak<AppWindow>, f: impl FnOnce(&AppWindow) + Send + 'static) {
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui.upgrade() {
            f(&ui);
        }
    });
}

thread_local! {
    /// `[ui] pinned_device` as last loaded / saved (UI thread only), so scan results can mark the pinned row.
    static CFG_PINNED: RefCell<String> = const { RefCell::new(String::new()) };
}
thread_local! {
    /// Release found by the last update check (UI thread only); "Download and install" acts on it.
    static UPDATE_PLAN: RefCell<Option<updater::CheckResult>> = const { RefCell::new(None) };
}
thread_local! {
    /// (clock stamp, read-back after a write) of the data on screen; UI thread only.
    /// Kept as data so a language switch can re-render the "last read" note.
    static LAST_READ: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
}

fn last_read_text() -> String {
    match LAST_READ.with(|l| l.borrow().clone()) {
        None => t!("henüz okunmadı", "not read yet").to_string(),
        Some((stamp, false)) => t!(format!("{stamp} · tam okuma"), format!("{stamp} · full read")),
        Some((stamp, true)) => t!(format!("{stamp} · yazma sonrası geri okuma"), format!("{stamp} · read-back after write")),
    }
}

fn set_last_read(ui: &AppWindow, read: Option<(String, bool)>) {
    if let Some(r) = read {
        LAST_READ.with(|l| *l.borrow_mut() = Some(r));
    }
    ui.global::<AppState>().set_last_read(last_read_text().into());
}

/// `atk_hub_osd` draws its own overlay, or uses the desktop's notification service. Only when both
/// are missing is a card drawn at the bottom right of the panel window (visible while the window is).
fn osd_notifier(ui: Weak<AppWindow>) -> atk_hub_osd::Notifier {
    let mut reported = false;
    atk_hub_osd::Notifier::new(move |card, why| {
        if !std::mem::replace(&mut reported, true) {
            eprintln!("atk-hub-linux: no OSD overlay and no notification service ({why}); showing cards inside the panel");
        }
        let card = card.clone();
        post(&ui, move |ui| {
            let st = ui.global::<AppState>();
            st.set_osd_kind(card.kind.index());
            st.set_osd_title(card.title.into());
            st.set_osd_body(card.body.into());
            st.set_osd_serial(st.get_osd_serial().wrapping_add(1));
        });
    })
}

/// Set by the "Yeniden başlat" button: relaunch the (updated) executable after the event loop ends.
static RESTART_AFTER_EXIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn apply_update_check(ui: &AppWindow, res: Result<updater::CheckResult, updater::UpdateError>, quiet: bool) {
    let st = ui.global::<AppState>();
    st.set_update_busy(false);
    st.set_update_progress(-1.0);
    match res {
        Ok(r) => {
            st.set_update_latest(r.latest.to_string().into());
            st.set_update_kind(r.kind.label().into());
            st.set_update_notes(if r.newer { r.notes.clone() } else { String::new() }.into());
            st.set_update_hint(if r.newer { r.manual_hint.clone().unwrap_or_default() } else { String::new() }.into());
            st.set_update_can_install(r.can_install());
            let msg = if r.newer {
                t!(format!("Yeni sürüm var: {} → {}", r.current, r.latest), format!("New version available: {} → {}", r.current, r.latest))
            } else {
                t!(format!("Güncelsiniz (sürüm {})", r.current), format!("You are up to date (version {})", r.current))
            };
            if r.newer || !quiet {
                st.set_status_line(msg.clone().into());
            }
            st.set_update_status(msg.into());
            UPDATE_PLAN.with(|p| *p.borrow_mut() = Some(r));
        }
        Err(e) => {
            st.set_update_can_install(false);
            st.set_update_status(e.to_string().into());
            if !quiet {
                st.set_status_line(t!(format!("Güncelleme: {e}"), format!("Update: {e}")).into());
            }
        }
    }
}

/// One GitHub request on a short-lived thread (never the UI thread, never the HID worker).
fn start_update_check(ui: &AppWindow, exe: Option<PathBuf>, quiet: bool) {
    let st = ui.global::<AppState>();
    if st.get_update_busy() {
        return;
    }
    let Some(exe) = exe else {
        st.set_update_status(t!("Çalışan dosyanın yolu bulunamadı", "Could not find the running executable").into());
        return;
    };
    st.set_update_busy(true);
    st.set_update_restart_ready(false);
    st.set_update_status(t!("GitHub'da denetleniyor…", "Checking GitHub…").into());
    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let res = updater::check(env!("CARGO_PKG_VERSION"), &exe);
            post(&weak, move |ui| apply_update_check(ui, res, quiet));
        })
        .ok();
}

fn start_update_install(ui: &AppWindow, exe: Option<PathBuf>) {
    let st = ui.global::<AppState>();
    let plan = UPDATE_PLAN.with(|p| p.borrow().clone());
    let (Some(plan), Some(exe)) = (plan, exe) else { return };
    if st.get_update_busy() || !plan.can_install() {
        return;
    }
    st.set_update_busy(true);
    st.set_update_progress(0.0);
    st.set_update_status(t!("İndiriliyor…", "Downloading…").into());
    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("update-install".into())
        .spawn(move || {
            let w = weak.clone();
            let res = updater::apply(&plan, &exe, &mut |stage, p| {
                let text = match stage {
                    updater::Stage::Downloading => t!(format!("İndiriliyor… %{}", (p * 100.0) as u32), format!("Downloading… {}%", (p * 100.0) as u32)),
                    updater::Stage::Verifying => t!("Doğrulanıyor…", "Verifying…").to_string(),
                    updater::Stage::Installing => t!("Kuruluyor (yetki penceresi açılabilir)…", "Installing (an authorization dialog may appear)…").to_string(),
                };
                post(&w, move |ui| {
                    let st = ui.global::<AppState>();
                    st.set_update_progress(p);
                    st.set_update_status(text.into());
                });
            });
            post(&weak, move |ui| {
                let st = ui.global::<AppState>();
                st.set_update_busy(false);
                st.set_update_progress(-1.0);
                match res {
                    Ok(done) => {
                        st.set_update_can_install(false);
                        st.set_update_restart_ready(true);
                        st.set_update_status(t!(format!("{}. Yeni sürüm için yeniden başlatın.", done.summary), format!("{}. Restart to use the new version.", done.summary)).into());
                        st.set_status_line(t!("Güncelleme kuruldu; yeniden başlatın", "Update installed; restart to apply").into());
                    }
                    Err(e) => {
                        st.set_update_status(e.to_string().into());
                        st.set_status_line(t!(format!("Güncelleme: {e}"), format!("Update: {e}")).into());
                    }
                }
            });
        })
        .ok();
}

struct Activity {
    t0: Instant,
    lines: Vec<String>,
}

impl Activity {
    fn push(&mut self, s: impl Into<String>) {
        self.lines.push(format!("[{:>7.1}s] {}", self.t0.elapsed().as_secs_f32(), s.into()));
        let extra = self.lines.len().saturating_sub(ACTIVITY_MAX);
        self.lines.drain(..extra);
    }
    fn publish(&self, ui: &Weak<AppWindow>, status: String) {
        let lines: Vec<SharedString> = self.lines.iter().rev().map(SharedString::from).collect();
        post(ui, move |ui| {
            let st = ui.global::<AppState>();
            st.set_activity(ModelRc::new(VecModel::from(lines)));
            st.set_status_line(status.into());
        });
    }
}

struct Args {
    device: Option<PathBuf>,
    demo: bool,
    no_tray: bool,
    /// `--tray` / `--minimized`: start hidden in the tray (autostart); shows the window if no tray icon appears.
    minimized: bool,
    page: i32,
    enable_writes: bool,
    /// Show sample OSD cards and exit: no window, no device access.
    test_osd: bool,
}

/// `--test-osd`: every kind of card, each replacing the one before while it is still up.
fn test_osd() {
    let cfg = config::load().unwrap_or_default();
    i18n::set(cfg.ui.language.resolve_system());
    println!("[atk-hub-linux] {}", t!("OSD önizlemesi: örnek kartlar, fareye erişilmez", "OSD preview: sample cards, the mouse is not accessed"));
    let notifier = atk_hub_osd::Notifier::new(|card, why| {
        eprintln!("{}", t!(format!("OSD gösterilemedi ({why}): {}", card.title), format!("OSD could not be shown ({why}): {}", card.title)));
    });
    for (i, card) in osd::samples(&cfg).into_iter().enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(1600));
        }
        notifier.show(card);
    }
    notifier.finish();
}

// Last device state the UI thread has seen (for the UI-level no-op guard).
thread_local! {
    /// A validated profile file waiting for "Apply to active profile".
    static LOADED_PROFILE: RefCell<Option<ProfileSettings>> = const { RefCell::new(None) };
    static DEVICE_STATE: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
    /// The macro slot open in the editor (UI thread only; nothing here is sent until Kaydet).
    static MACRO_DRAFT: RefCell<MacroDraft> =
        const { RefCell::new(MacroDraft { slot: None, events: Vec::new(), saved: Vec::new(), selected: None }) };
}

/// Editor state for one macro slot. `saved` is what the mouse held at the last read / verified write.
struct MacroDraft {
    slot: Option<u8>,
    events: Vec<MacroEvent>,
    saved: Vec<MacroEvent>,
    selected: Option<usize>,
}

/// Per-setting debounce on the UI thread: each new request for the same
/// setting restarts its timer, so only the last value is sent.
struct Debouncer {
    tx: Sender<Job>,
    timers: RefCell<HashMap<CommandKey, Timer>>,
    ui: Weak<AppWindow>,
}

impl Debouncer {
    fn request(&self, cmd: WriteCommand) {
        // Refusals that need no device traffic (Left Click protection): say so
        // right away and put the controls back to the device state.
        let refusal = DEVICE_STATE.with(|d| d.borrow().as_ref().and_then(|s| cmd.static_guard(s).err()));
        if let Some(why) = refusal {
            self.timers.borrow_mut().remove(&cmd.key());
            if let Some(ui) = self.ui.upgrade() {
                let snap = DEVICE_STATE.with(|d| d.borrow().clone());
                if let Some(snap) = snap {
                    let busy = ui.global::<AppState>().get_busy();
                    apply_snapshot(&ui, &snap);
                    ui.global::<AppState>().set_busy(busy);
                }
                ui.global::<AppState>().set_status_line(t!(format!("Reddedildi: {why}"), format!("Rejected: {why}")).into());
            }
            return;
        }
        let noop = DEVICE_STATE.with(|d| d.borrow().as_ref().is_some_and(|s| cmd.is_noop(s)));
        if noop {
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<AppState>().set_status_line(t!(format!("{}: cihazda zaten ayarlı, bir şey gönderilmedi", cmd_label(&cmd)), format!("{}: already set on the device, nothing sent", cmd_label(&cmd))).into());
            }
            self.timers.borrow_mut().remove(&cmd.key()); // cancel a pending different value
            return;
        }
        let tx = self.tx.clone();
        let mut timers = self.timers.borrow_mut();
        let t = timers.entry(cmd.key()).or_default();
        t.start(TimerMode::SingleShot, WRITE_DEBOUNCE, move || {
            let _ = tx.send(Job::Write(cmd.clone()));
        });
    }
}

fn worker(rx: Receiver<Job>, ui: Weak<AppWindow>, args: Args, tray: TrayLink, mut osd: osd::Osd, active_node: Arc<std::sync::Mutex<Option<String>>>) {
    let mut backend: Box<dyn DeviceBackend> = match (args.demo, args.enable_writes) {
        (true, live) => Box::new(DemoBackend::new(live)),
        (false, false) => Box::new(ReadOnlyBackend::new(args.device)),
        (false, true) => Box::new(ReadWriteBackend::new(args.device)),
    };
    let live = backend.writes_enabled();
    let mode = || if live { t!("canlı yazma", "live write") } else { t!("deneme modu", "dry-run mode") };
    let mut snap: Option<Snapshot> = None;
    let mut dry_planned: HashMap<CommandKey, WriteCommand> = HashMap::new();
    let mut last_read: Option<(String, bool)> = None;
    let mut act = Activity { t0: Instant::now(), lines: Vec::new() };
    act.push(format!("backend: {}{}", if args.demo { "demo / " } else { "" }, if live { "live write" } else { "dry-run mode" }));

    while let Ok(job) = rx.recv() {
        match job {
            Job::Refresh => {
                post(&ui, |ui| {
                    let st = ui.global::<AppState>();
                    st.set_busy(true);
                    st.set_status_line(t!("Cihaz okunuyor…", "Reading the device…").into());
                });
                let t = Instant::now();
                let res = backend.read_snapshot();
                let ms = t.elapsed().as_millis();
                match res {
                    Ok(s) => {
                        act.push(format!("read {} ({} ms)", s.dongle_path.display(), ms));
                        *active_node.lock().unwrap_or_else(|e| e.into_inner()) = s.dongle_path.file_name().map(|n| n.to_string_lossy().into_owned());
                        for l in &s.log {
                            act.push(format!("  {l}"));
                        }
                        let status = match s.online {
                            Some(true) => t!(format!("{ms} ms içinde güncellendi · {}", mode()), format!("Updated in {ms} ms · {}", mode())),
                            _ if s.connection == Some(ConnectionKind::Wired) => t!("Kablolu fare bulundu ama yanıt vermiyor", "Wired mouse found but it is not responding").to_string(),
                            _ => t!("Alıcı bulundu, fare yanıt vermiyor", "Receiver found, mouse is not responding").to_string(),
                        };
                        act.publish(&ui, status);
                        dry_planned.clear();
                        let for_ui = s.clone();
                        snap = Some(s);
                        let stamp = clock_stamp();
                        last_read = Some((stamp.clone(), false));
                        tray.publish(TraySummary::from_snapshot(&for_ui, &stamp));
                        osd.snapshot(&for_ui, false);
                        let lr = last_read.clone();
                        post(&ui, move |ui| {
                            apply_snapshot(ui, &for_ui);
                            set_last_read(ui, lr);
                        });
                    }
                    Err(e) => {
                        osd.disconnected();
                        act.push(format!("read failed: {e}"));
                        act.publish(&ui, format!("{e}"));
                        snap = None;
                        post(&ui, move |ui| apply_error(ui, &e));
                    }
                }
            }
            Job::ScanDevices => {
                let res = devices::scan();
                if let Ok(list) = &res {
                    act.push(format!("device scan: {} candidate(s)", list.len()));
                }
                post(&ui, move |ui| apply_scan(ui, res));
            }
            Job::ReadMacros => {
                post(&ui, |ui| {
                    let st = ui.global::<AppState>();
                    st.set_busy(true);
                    st.set_status_line(t!("Makrolar okunuyor (salt okunur)…", "Reading macros (read-only)…").into());
                });
                let res = backend.read_macros();
                match res {
                    Ok(m) => {
                        for l in &m.log {
                            act.push(format!("  {l}"));
                        }
                        act.push("macro survey (read only)");
                        act.publish(&ui, t!("Makro yuvaları okundu", "Macro slots read").into());
                        post(&ui, move |ui| apply_macros(ui, &m));
                    }
                    Err(e) => {
                        act.push(format!("macro survey failed: {e}"));
                        act.publish(&ui, t!(format!("Makro okuma başarısız: {e}"), format!("Macro read failed: {e}")));
                        post(&ui, |ui| ui.global::<AppState>().set_busy(false));
                    }
                }
            }
            Job::ReadMacroSlot(slot) => {
                post(&ui, move |ui| {
                    let st = ui.global::<AppState>();
                    st.set_busy(true);
                    st.set_status_line(t!(format!("Makro {} okunuyor (salt okunur)…", slot as u32 + 1), format!("Reading macro {} (read-only)…", slot as u32 + 1)).into());
                });
                match backend.read_macro_slot(slot) {
                    Ok(m) => {
                        for l in &m.log {
                            act.push(format!("  {l}"));
                        }
                        act.push(format!("macro slot {} read (read only): {} event(s), {:?}", slot + 1, m.events.len(), m.state));
                        act.publish(&ui, t!(format!("Makro {} okundu", slot as u32 + 1), format!("Macro {} read", slot as u32 + 1)));
                        post(&ui, move |ui| apply_macro_slot(ui, &m));
                    }
                    Err(e) => {
                        act.push(format!("macro slot {} read failed: {e}", slot + 1));
                        act.publish(&ui, t!(format!("Makro {} okunamadı: {e}", slot as u32 + 1), format!("Could not read macro {}: {e}", slot as u32 + 1)));
                        post(&ui, |ui| ui.global::<AppState>().set_busy(false));
                    }
                }
            }
            Job::Write(cmd) => {
                let Some(cur) = snap.clone() else {
                    act.push(format!("{cmd:?}: skipped, device not read yet"));
                    act.publish(&ui, t!("Ayarları değiştirmeden önce cihazı Yenile ile okuyun", "Read the device with Refresh before changing settings").into());
                    continue;
                };
                if !live && !cmd.is_macro_write() && dry_planned.get(&cmd.key()) == Some(&cmd) {
                    act.push(format!("{cmd:?}: duplicate of the last dry run, ignored"));
                    act.publish(&ui, t!("Aynı deneme zaten kaydedildi (cihazda hiçbir şey değişmez)", "Same dry run already recorded (nothing changes on the device)").into());
                    post(&ui, move |ui| apply_snapshot(ui, &cur));
                    continue;
                }
                post(&ui, move |ui| {
                    let st = ui.global::<AppState>();
                    st.set_busy(true);
                    st.set_status_line(if live { t!("Yazılıyor ve doğrulanıyor…", "Writing and verifying…") } else { t!("Planlanıyor (deneme modu)…", "Planning (dry-run mode)…") }.into());
                });
                let status = match backend.write(&cmd, &cur) {
                    Ok(rep) => {
                        let status = match &rep.outcome {
                            WriteOutcome::NoOp => t!(
                                format!("{}: cihazda zaten ayarlı, bir şey gönderilmedi", cmd_label(&cmd)),
                                format!("{}: already set on the device, nothing sent", cmd_label(&cmd))
                            ),
                            WriteOutcome::DryRun => {
                                dry_planned.insert(cmd.key(), cmd.clone());
                                t!(
                                    format!("Deneme: {} kaydedildi, fareye hiçbir şey gönderilmedi", cmd_label(&cmd)),
                                    format!("Dry run: {} recorded, nothing was sent to the mouse", cmd_label(&cmd))
                                )
                            }
                            WriteOutcome::Verified => t!(
                                format!("Yazıldı ve geri okumayla DOĞRULANDI: {}", cmd_label(&cmd)),
                                format!("Written and VERIFIED by read-back: {}", cmd_label(&cmd))
                            ),
                            WriteOutcome::Mismatch(why) => t!(format!("YAZMA DOĞRULANAMADI: {why}"), format!("WRITE COULD NOT BE VERIFIED: {why}")),
                            WriteOutcome::Aborted(why) => t!(format!("Hiçbir şey yazılmadı: {why}"), format!("Nothing was written: {why}")),
                        };
                        let tag = match rep.outcome {
                            WriteOutcome::DryRun => "DRY-RUN",
                            WriteOutcome::NoOp => "NO-OP",
                            WriteOutcome::Verified => "LIVE OK",
                            WriteOutcome::Mismatch(_) => "LIVE MISMATCH",
                            WriteOutcome::Aborted(_) => "ABORTED",
                        };
                        act.push(format!("{tag} {cmd:?}"));
                        if rep.outcome == WriteOutcome::DryRun {
                            for f in &rep.frames {
                                act.push(format!("  would TX {}  {}", atk_hub_core::proto::hex(f.frame.bytes()), f.description));
                            }
                        }
                        for l in &rep.log {
                            act.push(format!("  {l}"));
                        }
                        if matches!(cmd, WriteCommand::ApplyProfile(_) | WriteCommand::CopyToProfile { .. }) {
                            let mut lines: Vec<SharedString> = Vec::new();
                            match rep.outcome {
                                WriteOutcome::NoOp => lines.push(t!("Değişecek bir şey yok: profil zaten bu ayarlara sahip", "Nothing to change: the profile already has these settings").into()),
                                WriteOutcome::DryRun => {
                                    lines.push(
                                        t!(
                                            "Deneme modu: şu kareler gönderilirdi (gerçek kopyalama yalnızca farklı blokları yazar)",
                                            "Dry-run mode: these frames would be sent (a real copy writes only the differing blocks)"
                                        )
                                        .into(),
                                    );
                                    lines.extend(rep.frames.iter().map(|f| SharedString::from(t!(format!("gönderilirdi: {}", f.description), format!("would send: {}", f.description)))));
                                }
                                _ => lines.extend(rep.block_lines().into_iter().map(SharedString::from)),
                            }
                            if let WriteOutcome::Mismatch(why) | WriteOutcome::Aborted(why) = &rep.outcome {
                                lines.push(t!(format!("Sonuç: {why}"), format!("Result: {why}")).into());
                            }
                            post(&ui, move |ui| ui.global::<AppState>().set_profile_report(ModelRc::new(VecModel::from(lines))));
                        }
                        if cmd.is_macro_write() {
                            let lines: Vec<SharedString> = macro_report_lines(&rep).into_iter().map(SharedString::from).collect();
                            let read = rep.macro_read.clone();
                            post(&ui, move |ui| {
                                ui.global::<AppState>().set_macro_report(ModelRc::new(VecModel::from(lines)));
                                if let Some(m) = read {
                                    apply_macro_slot(ui, &m);
                                }
                            });
                        }
                        if let Some(s) = rep.snapshot {
                            dry_planned.clear();
                            let stamp = clock_stamp();
                            tray.publish(TraySummary::from_snapshot(&s, &stamp));
                            osd.snapshot(&s, matches!(cmd, WriteCommand::SetProfile(_)) && rep.outcome == WriteOutcome::Verified);
                            snap = Some(s);
                            last_read = Some((stamp, true));
                        }
                        status
                    }
                    Err(e) => {
                        act.push(format!("{cmd:?} rejected: {e}"));
                        t!(format!("Uygulanmadı: {e}"), format!("Not applied: {e}"))
                    }
                };
                act.publish(&ui, status);
                // never optimistic: controls always show the (verified) device state
                if let Some(s) = snap.clone() {
                    let lr = last_read.clone();
                    post(&ui, move |ui| {
                        apply_snapshot(ui, &s);
                        set_last_read(ui, lr);
                    });
                }
            }
        }
    }
}

/// Local wall-clock time "HH:MM:SS" for the "last read" note. std has no
/// time-zone support, so ask `date` (coreutils); fall back to UTC if that fails.
fn clock_stamp() -> String {
    if let Ok(out) = std::process::Command::new("date").arg("+%H:%M:%S").output() {
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && t.len() == 8 {
            return t;
        }
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

const COLOR_PRESETS: [&str; 12] = [
    "#E53935", "#FB8C00", "#FDD835", "#7CB342", "#43A047", "#00ACC1", "#1E88E5", "#3949AB", "#8E24AA", "#D81B60", "#FFFFFF", "#000000",
];

fn hex_of(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// "#RRGGBB" or "RRGGBB" (exactly six hex digits).
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn rgb(c: Option<atk_hub_core::decode::Rgb>) -> Color {
    match c {
        Some(c) => Color::from_rgb_u8(c.r, c.g, c.b),
        None => Color::from_rgb_u8(0x88, 0x88, 0x88),
    }
}

fn link_kind(c: Option<ConnectionKind>) -> LinkKind {
    match c {
        Some(ConnectionKind::Wireless) => LinkKind::Wireless,
        Some(ConnectionKind::Wired) => LinkKind::Wired,
        None => LinkKind::Unknown,
    }
}

/// Badge for the connection of the last read (`None` = nothing connected).
fn set_connection(st: &AppState<'_>, c: Option<ConnectionKind>) {
    st.set_link_kind(link_kind(c));
}

fn apply_snapshot(ui: &AppWindow, s: &Snapshot) {
    DEVICE_STATE.with(|d| *d.borrow_mut() = Some(s.clone()));
    let st = ui.global::<AppState>();
    st.set_busy(false);
    set_connection(&st, s.connection);
    st.set_device_path(s.dongle_path.display().to_string().into());
    st.set_dongle_fw(s.dongle_fw.clone().unwrap_or_else(|| t!("yok", "none").into()).into());
    if s.online != Some(true) {
        st.set_conn_state(3);
        return;
    }
    st.set_conn_state(4);
    st.set_conn_detail("".into());

    let sensor = s.sensor();
    st.set_model_name(s.model.clone().unwrap_or_else(|| t!("Bilinmeyen fare", "Unknown mouse").into()).into());
    st.set_sensor_name(sensor.name().into());
    st.set_mouse_fw(s.mouse_fw.clone().unwrap_or_else(|| "—".into()).into());
    st.set_cid_mid(s.cid_mid.map(|c| format!("{},{}", c.cid, c.mid)).unwrap_or_else(|| "—".into()).into());
    st.set_battery_pct(s.battery.map(|b| b.level as i32).unwrap_or(-1));
    st.set_battery_mv(s.battery.map(|b| b.millivolts as i32).unwrap_or(-1));
    st.set_charging(s.battery.map(|b| b.charging != 0).unwrap_or(false));
    st.set_active_profile(s.profile.map(|p| p as i32).unwrap_or(-1));

    let (min, max, _) = sensor.dpi_range();
    st.set_dpi_min(min as i32);
    st.set_dpi_max(max as i32);

    let count = s.rate_dpi.map(|r| (r.stage_count as usize).clamp(1, MAX_STAGES)).unwrap_or(0);
    let active = s.rate_dpi.map(|r| r.active_stage as i32).unwrap_or(-1);
    st.set_rate_hz(s.rate_dpi.and_then(|r| r.report_rate_hz()).map(|h| h as i32).unwrap_or(-1));
    st.set_rate_index(
        s.rate_dpi
            .and_then(|r| r.report_rate_hz())
            .and_then(|hz| RATES_HZ.iter().position(|&r| r == hz))
            .map(|i| i as i32)
            .unwrap_or(-1),
    );
    st.set_stage_count(count as i32);
    st.set_edit_stage_count(count.max(1) as i32);
    st.set_active_stage(active);

    let vms: Vec<StageVM> = s
        .stages
        .iter()
        .enumerate()
        .take(count)
        .map(|(i, stg)| StageVM {
            index: i as i32,
            x: stg.x_dpi.unwrap_or(0) as i32,
            y: stg.y_dpi.unwrap_or(0) as i32,
            color: rgb(stg.color),
            known: stg.x_dpi.is_some() && sensor != Sensor::Unknown,
            cr: stg.color.map_or(0, |c| c.r as i32),
            cg: stg.color.map_or(0, |c| c.g as i32),
            cb: stg.color.map_or(0, |c| c.b as i32),
            hex: stg.color.map_or_else(|| "#000000".to_string(), |c| hex_of(c.r, c.g, c.b)).into(),
            has_color: stg.color.is_some_and(|c| c.crc_ok),
        })
        .collect();
    let active_dpi = vms.iter().find(|v| v.index == active).map(|v| v.x).unwrap_or(-1);
    st.set_active_dpi(active_dpi);

    // keep the selected stage if still valid, else select the active one
    let sel = st.get_selected_stage();
    let sel = if sel >= 0 && (sel as usize) < vms.len() { sel } else { active };
    st.set_selected_stage(sel);
    if let Some(v) = vms.iter().find(|v| v.index == sel) {
        st.set_edit_x(v.x);
        st.set_edit_y(v.y);
        st.set_edit_r(v.cr);
        st.set_edit_g(v.cg);
        st.set_edit_b(v.cb);
        st.set_edit_hex(v.hex.clone());
        st.set_edit_color_known(v.has_color);
    }
    let (top, bottom): (Vec<_>, Vec<_>) = vms.into_iter().partition(|v| v.index < 4);
    st.set_stages_top(ModelRc::new(VecModel::from(top)));
    st.set_stages_bottom(ModelRc::new(VecModel::from(bottom)));

    {
        // DPI Işık Efekti (0x004C): shown exactly as read; writable only from a verified baseline
        let (idx, note, ok) = match s.dpi_light {
            Some(l) => (
                match l.effect() {
                    Some(DpiLightMode::Off) => 0,
                    Some(DpiLightMode::Steady) => 1,
                    Some(DpiLightMode::Breathing) => 2,
                    None => -1,
                },
                match l.verify() {
                    Ok(()) => format!("{} ({})", l.label(), atk_hub_core::proto::hex(&l.raw)),
                    Err(e) => t!(format!("doğrulanamadı: {e}"), format!("could not verify: {e}")),
                },
                l.verify().is_ok(),
            ),
            None => (-1, t!("okunmadı (fare uykuda veya yanıt yok)", "not read (mouse asleep or no reply)").to_string(), false),
        };
        st.set_dpi_light_index(idx);
        st.set_dpi_light_note(note.into());
        st.set_dpi_light_writable(ok);
    }
    st.set_lod_index(s.lod.and_then(|l| LOD_CODES.iter().position(|&c| c == l.raw)).map(|i| i as i32).unwrap_or(-1));
    if let Some(f) = s.function {
        st.set_debounce(f.debounce_ms as i32);
        st.set_sleep_ui(f.sleep_raw as i32 * 10);
        st.set_debounce_index(DEBOUNCE_MS.iter().position(|&d| d == f.debounce_ms).map(|i| i as i32).unwrap_or(-1));
        st.set_sleep_index(SLEEP_S.iter().position(|&v| v == f.sleep_raw as u16 * 10).map(|i| i as i32).unwrap_or(-1));
        st.set_motion_sync(f.motion_sync != 0);
        st.set_angle_snap(f.linear_correction != 0);
        st.set_ripple(f.ripple_control != 0);
    }
    st.set_perf_known(s.function.is_some());
    apply_raw_perf(&st, s);
    apply_buttons(&st, s);
}

/// Raw, read-only sensor sleep / bhop fields with their exact units and flags.
fn apply_raw_perf(st: &AppState<'_>, s: &Snapshot) {
    let dash = || SharedString::from("—");
    let bad = |ok: bool| if ok { "" } else { t!(" · SAĞLAMA BAYTI HATALI", " · BAD CHECKSUM BYTE") };
    match s.sensor_perf {
        Some(p) => {
            let flag = match p.sleep_enabled {
                0 => t!("kapalı", "off"),
                1 => t!("açık", "on"),
                _ => t!("beklenmeyen değer", "unexpected value"),
            };
            st.set_perf_sleep_enabled(
                t!(
                    format!("ham {} = {flag} (0xB5 bayt 5, bayrak 0/1) · anlamı DOĞRULANMADI{}", p.sleep_enabled, bad(p.checks_ok)),
                    format!("raw {} = {flag} (0xB5 byte 5, flag 0/1) · meaning UNCONFIRMED{}", p.sleep_enabled, bad(p.checks_ok))
                )
                .into(),
            );
            st.set_perf_sleep_time(
                t!(
                    format!(
                        "ham {} (0xB5 bayt 7, saklanan = arayüz değeri ÷ 10) → arayüz değeri {} · birim DOĞRULANMADI, muhtemelen saniye{}",
                        p.sleep_raw,
                        p.sleep_raw as u32 * 10,
                        bad(p.checks_ok)
                    ),
                    format!(
                        "raw {} (0xB5 byte 7, stored = UI value ÷ 10) → UI value {} · unit UNCONFIRMED, probably seconds{}",
                        p.sleep_raw,
                        p.sleep_raw as u32 * 10,
                        bad(p.checks_ok)
                    )
                )
                .into(),
            );
            st.set_perf_sensor_model(t!(format!("ham {} = {} (0xB5 bayt 9)", p.sensor_model, p.model_name()), format!("raw {} = {} (0xB5 byte 9)", p.sensor_model, p.model_name())).into());
            st.set_sensor_model_note(
                t!(
                    format!("0xB5 bayt 9 ham {} ({}){}", p.sensor_model, p.model_name(), bad(p.checks_ok)),
                    format!("0xB5 byte 9 raw {} ({}){}", p.sensor_model, p.model_name(), bad(p.checks_ok))
                )
                .into(),
            );
            st.set_sensor_model_index(if p.checks_ok && p.sensor_model <= 1 { p.sensor_model as i32 } else { -1 });
        }
        None => {
            st.set_perf_sleep_enabled(dash());
            st.set_perf_sleep_time(dash());
            st.set_perf_sensor_model(dash());
            st.set_sensor_model_note(dash());
            st.set_sensor_model_index(-1);
        }
    }
    match s.rate_dpi {
        Some(r) => st.set_perf_bhop(
            t!(
                format!(
                    "ham {} (0x0000 bayt 11, saklanan = ms ÷ 10) → {} ms · R1 SE+ yazılımının bunu kullanıp kullanmadığı DOĞRULANMADI (ATK HUB mid 26 için yok sayar, aksi halde cid / yazılım sürümüne bakar); salt okunur{}",
                    r.bhop_raw,
                    r.bhop_raw as u32 * 10,
                    bad(r.checks_ok)
                ),
                format!(
                    "raw {} (0x0000 byte 11, stored = ms ÷ 10) → {} ms · whether R1 SE+ software uses this is UNCONFIRMED (ATK HUB ignores it for mid 26, otherwise looks at cid / software version); read-only{}",
                    r.bhop_raw,
                    r.bhop_raw as u32 * 10,
                    bad(r.checks_ok)
                )
            )
            .into(),
        ),
        None => st.set_perf_bhop(dash()),
    }
}

fn apply_buttons(st: &AppState<'_>, s: &Snapshot) {
    let vms: Vec<ButtonVM> = (0..BUTTON_COUNT)
        .map(|i| {
            let name: SharedString = core_text(buttons::SLOT_NAMES[i]).as_ref().into();
            let default_hint: SharedString = core_text(buttons::SLOT_DEFAULTS[i]).as_ref().into();
            match s.buttons[i] {
                None => ButtonVM {
                    index: i as i32,
                    name,
                    default_hint,
                    current: t!("okunmadı", "not read").into(),
                    choice: -1,
                    editable: false,
                    note: "".into(),
                    macro_ok: false,
                },
                Some(k) if !k.crc_ok => ButtonVM {
                    index: i as i32,
                    name,
                    default_hint,
                    current: t!(
                        format!("sağlama baytı hatalı (ham {:02X} {:02X} {:02X}); düzenlenemez", k.class, k.v1, k.v2),
                        format!("bad checksum byte (raw {:02X} {:02X} {:02X}); not editable", k.class, k.v1, k.v2)
                    )
                    .into(),
                    choice: -1,
                    editable: false,
                    note: "".into(),
                    macro_ok: false,
                },
                Some(k) => {
                    let action = ButtonAction::from_raw(k.class, k.v1, k.v2);
                    let only_left = buttons::left_click_guard(&s.buttons, i, ButtonAction::Disabled).is_err();
                    ButtonVM {
                        index: i as i32,
                        name,
                        default_hint,
                        current: core_text(&buttons::describe(&k)).as_ref().into(),
                        choice: action.map_or(-1, |a| a.assignable_index() as i32),
                        // a macro binding (class 6) can be replaced; other unsupported classes stay read-only
                        editable: action.is_some() || k.class == 6,
                        note: if only_left {
                            t!("Tek Sol Tık ataması: başka bir tuşa Sol Tık atanana kadar korunur", "Only Left Click binding: protected until Left Click is assigned to another button")
                        } else {
                            ""
                        }
                        .into(),
                        macro_ok: !only_left,
                    }
                }
            }
        })
        .collect();
    st.set_buttons(ModelRc::new(VecModel::from(vms)));
}

/// Language-neutral rows (spec names and VID:PID); every label around them is an `I18n.t` in Slint.
fn apply_scan(ui: &AppWindow, res: std::io::Result<Vec<devices::ScanEntry>>) {
    let st = ui.global::<AppState>();
    let pinned = devices::pinned_or_default(&CFG_PINNED.with(|p| p.borrow().clone()));
    match res {
        Ok(list) => {
            let vms: Vec<ScanVM> = list
                .iter()
                .map(|e| {
                    let (name, chip, idx, supported) = match e.found {
                        devices::Found::Supported(i) => (devices::SUPPORTED[i].name.to_string(), devices::SUPPORTED[i].chip, i as i32, true),
                        devices::Found::Unsupported if !e.hid_name.is_empty() => (e.hid_name.clone(), "", -1, false),
                        devices::Found::Unsupported => ("ATK / VXE".to_string(), "", -1, false),
                    };
                    let detail = if chip.is_empty() { format!("{} hidraw", e.nodes) } else { format!("{chip} · {} hidraw", e.nodes) };
                    ScanVM {
                        name: name.into(),
                        vidpid: devices::vid_pid(e.vid, e.pid).into(),
                        link: link_kind(ConnectionKind::from_ids(e.vid, e.pid)),
                        detail: detail.into(),
                        supported,
                        spec_index: idx,
                        pinned: supported && devices::spec_key(&devices::SUPPORTED[idx as usize]) == devices::spec_key(pinned),
                    }
                })
                .collect();
            st.set_scan_results(ModelRc::new(VecModel::from(vms)));
            st.set_scan_error("".into());
            st.set_scan_state(2);
        }
        Err(e) => {
            st.set_scan_results(ModelRc::new(VecModel::from(Vec::<ScanVM>::new())));
            st.set_scan_error(e.to_string().into());
            st.set_scan_state(3);
        }
    }
}

/// `AppWindow.page` of the Testing page.
const PAGE_TESTING: i32 = 8;

/// The Testing page's evdev reader (UI thread only). `reader` exists only while the page is
/// open and the window is up; the engine keeps the numbers across a restart of the reader.
struct Tester {
    engine: Arc<std::sync::Mutex<testing::Engine>>,
    reader: RefCell<Option<evdev::Reader>>,
}

impl Tester {
    fn new() -> Self {
        Self { engine: Arc::default(), reader: RefCell::new(None) }
    }

    /// Joins the reader thread and closes the event nodes.
    fn stop(&self) {
        self.reader.borrow_mut().take();
    }

    /// Start reading if the Testing page is open and nothing reads yet.
    fn ensure(&self, ui: &AppWindow) {
        if ui.get_page() != PAGE_TESTING || self.reader.borrow().as_ref().is_some_and(evdev::Reader::is_running) {
            return;
        }
        self.stop();
        let weak = ui.as_weak();
        let started = evdev::Reader::start(self.engine.clone(), move |u| {
            post(&weak, move |ui| match u {
                evdev::Update::Status(s) => apply_test_status(ui, s),
                evdev::Update::View(v) => apply_test_view(ui, &v),
            })
        });
        match started {
            Ok(r) => *self.reader.borrow_mut() = Some(r),
            Err(e) => apply_test_status(ui, evdev::Status::Failed(e.to_string())),
        }
    }

    /// Change the engine from the UI and show the result at once, reader or not.
    fn edit(&self, ui: &AppWindow, f: impl FnOnce(&mut testing::Engine)) {
        let view = {
            let mut e = evdev::lock(&self.engine);
            f(&mut e);
            e.view(evdev::now_us())
        };
        apply_test_view(ui, &view);
        if let Some(r) = self.reader.borrow().as_ref() {
            r.nudge();
        }
    }
}

fn apply_test_status(ui: &AppWindow, s: evdev::Status) {
    let (state, detail) = match s {
        evdev::Status::Reading(names) => (1, names),
        evdev::Status::Permission => (2, String::new()),
        evdev::Status::NotFound => (3, String::new()),
        evdev::Status::Failed(e) => (4, e),
    };
    let st = ui.global::<AppState>();
    st.set_test_state(state);
    st.set_test_detail(detail.into());
}

/// Update only the rows that changed, so nothing is rebuilt at the 20 Hz refresh.
fn sync_rows<T: PartialEq + 'static>(model: &ModelRc<T>, rows: impl Iterator<Item = T>) {
    for (i, row) in rows.enumerate() {
        if model.row_data(i).is_some_and(|old| old != row) {
            model.set_row_data(i, row);
        }
    }
}

fn apply_test_view(ui: &AppWindow, v: &testing::View) {
    let st = ui.global::<AppState>();
    let ms = |v: Option<u32>| v.map_or_else(|| "—".to_string(), |v| format!("{v} ms"));
    sync_rows(
        &st.get_test_buttons(),
        v.buttons.iter().map(|b| TestButtonVM {
            count: b.count as i32,
            pressed: b.pressed,
            hold: ms(b.hold_ms).into(),
            gap: ms(b.gap_ms).into(),
            doubles: b.doubles as i32,
        }),
    );
    st.set_test_wheel_up(v.wheel_up as i32);
    st.set_test_wheel_down(v.wheel_down as i32);
    st.set_test_wheel_dir(v.wheel_dir);
    st.set_test_hz(v.hz as i32);
    st.set_test_avg(v.avg as i32);
    st.set_test_min(v.min as i32);
    st.set_test_max(v.max as i32);
    st.set_test_scale(if v.max == 0 { 1000 } else { testing::graph_scale(v.max) } as i32);
    // newest sample at the right edge
    let pad = testing::HISTORY - v.history.len().min(testing::HISTORY);
    sync_rows(&st.get_test_history(), std::iter::repeat_n(0, pad).chain(v.history.iter().map(|&h| h as i32)));
    let run = match v.run {
        testing::Run::Live => 0,
        testing::Run::Armed { .. } => 1,
        testing::Run::Running { .. } => 2,
        testing::Run::Done => 3,
    };
    st.set_test_run(run);
    st.set_test_progress(v.progress);
    let c = &v.cps;
    st.set_test_cps_live(c.live as i32);
    st.set_test_cps_peak(c.peak as i32);
    st.set_test_cps_clicks(c.clicks as i32);
    st.set_test_cps_avg(c.avg.map_or_else(|| "—".to_string(), |a| format!("{a:.1}")).into());
    st.set_test_cps_run(match c.phase {
        cps::Phase::Free => 0,
        cps::Phase::Ready => 1,
        cps::Phase::Running => 2,
        cps::Phase::Done => 3,
    });
    st.set_test_cps_left(format!("{:.1}", c.left_ms.div_ceil(100) as f32 / 10.0).into());
    st.set_test_cps_progress(c.progress);
}

/// Markdown for the "Copy Report" button: cached state plus sysfs metadata, no device I/O.
fn device_report(st: &AppState<'_>) -> String {
    let last_read = LAST_READ.with(|l| match &*l.borrow() {
        None => "none in this session".to_string(),
        Some((stamp, false)) => format!("{stamp} (full read)"),
        Some((stamp, true)) => format!("{stamp} (read-back after a write)"),
    });
    let (state, error) = match st.get_conn_state() {
        0 => ("not read yet", ""),
        1 => ("no supported device found", ""),
        2 => ("no permission to open the device", "permission denied"),
        3 => ("receiver or cable found, mouse did not answer", ""),
        4 => ("online", ""),
        6 => ("unplugged", ""),
        _ => ("read failed", "I/O error"),
    };
    let detail = st.get_conn_detail();
    let error = match (error.is_empty(), detail.is_empty()) {
        (true, _) => String::new(),
        (false, true) => error.to_string(),
        (false, false) => detail.to_string(),
    };
    report::build(&report::collect(last_read, state.into(), error))
}

/// Hotplug `remove`: show the device as gone without opening anything.
fn apply_unplugged(ui: &AppWindow) {
    DEVICE_STATE.with(|d| *d.borrow_mut() = None);
    let st = ui.global::<AppState>();
    st.set_busy(false);
    set_connection(&st, None);
    st.set_conn_state(6);
    st.set_conn_detail("".into());
    st.set_battery_pct(-1);
    st.set_battery_mv(-1);
    st.set_charging(false);
    st.set_active_profile(-1);
    st.set_status_line(t!("Cihaz çıkarıldı: çevrimdışı", "Device unplugged: offline").into());
}

/// Time the dongle gets to finish enumerating before the single read after an `add`.
const HOTPLUG_SETTLE: Duration = Duration::from_millis(600);

fn apply_error(ui: &AppWindow, e: &BackendError) {
    DEVICE_STATE.with(|d| *d.borrow_mut() = None);
    let st = ui.global::<AppState>();
    st.set_busy(false);
    set_connection(&st, None);
    let (state, detail) = match e {
        BackendError::NotFound => (1, String::new()),
        BackendError::Permission { path, detail } => (2, format!("{}: {detail}", path.display())),
        other => (5, other.to_string()),
    };
    st.set_conn_state(state);
    st.set_conn_detail(detail.into());
}

/// Draw the configured backdrop into AppState: sharp wallpaper for the canvas plus the
/// blurred copy for glass surfaces. Falls back to the built-in wallpaper when a custom
/// image cannot be used, and says why in `bg-note`.
fn apply_backdrop(st: &AppState<'_>, ui: &config::UiConfig) {
    use config::Background;
    st.set_bg_mode(ui.background.index());
    st.set_bg_path(ui.background_path.clone().into());
    let set = |w: backdrop::Wallpaper| {
        st.set_bg_sharp(w.sharp);
        st.set_bg_frosted(w.frosted);
        st.set_bg_bright_top(w.bright_top);
    };
    let note: String = match ui.background {
        Background::Builtin => {
            set(backdrop::builtin_wallpaper());
            t!("Yerleşik duvar kağıdı.", "Built-in wallpaper.").into()
        }
        Background::Custom => match backdrop::custom_wallpaper(&ui.background_path) {
            Ok(w) => {
                set(w);
                t!(format!("Özel görsel: {}", ui.background_path.trim()), format!("Custom image: {}", ui.background_path.trim()))
            }
            Err(e) => {
                set(backdrop::builtin_wallpaper());
                t!(format!("Özel görsel kullanılamadı ({e}); yerleşik duvar kağıdı gösteriliyor."), format!("Custom image unavailable ({e}); showing the built-in wallpaper."))
            }
        },
    };
    st.set_bg_visible(true);
    st.set_bg_note(note.into());
}

/// Mouse picture: colour from config, optional user file next to config.toml.
fn apply_mouse(st: &AppState<'_>, ui: &config::UiConfig) {
    let white = ui.mouse_color == config::MouseColor::White;
    let dir = config::path().parent().map(|p| p.to_path_buf()).unwrap_or_default();
    st.set_mouse_white(white);
    st.set_mouse_folder(dir.display().to_string().into());
    match backdrop::user_mouse_image(&dir, white) {
        Some(img) => {
            st.set_mouse_user_thumb(backdrop::downscale_thumb(&img, 128).unwrap_or_else(|| img.clone()));
            st.set_mouse_user(img);
            st.set_mouse_user_ok(true);
        }
        None => st.set_mouse_user_ok(false),
    }
}

/// Show the result of a macro survey (counts only; events are not decoded here).
fn apply_macros(ui: &AppWindow, m: &atk_hub_core::MacroSurvey) {
    use atk_hub_core::MacroSlot;
    let st = ui.global::<AppState>();
    st.set_busy(false);
    let mut any = false;
    let vms: Vec<MacroVM> = m
        .slots
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let (detail, filled) = match slot {
                None => (t!("okunamadı", "unreadable").to_string(), false),
                Some(MacroSlot::Unread) => (t!("okunamadı", "unreadable").to_string(), false),
                Some(MacroSlot::Empty { raw: 0 }) => (t!("Boş", "Empty").to_string(), false),
                Some(MacroSlot::Empty { raw }) => (t!(format!("Boş (sayaç {raw:#04X})"), format!("Empty (counter {raw:#04X})")), false),
                Some(MacroSlot::Events(n)) => (t!(format!("{n} olay"), format!("{n} events")), true),
            };
            any |= filled;
            MacroVM { index: i as i32, title: t!(format!("Makro {}", i + 1), format!("Macro {}", i + 1)).into(), detail: detail.into(), filled }
        })
        .collect();
    let answered = m.slots.iter().filter(|s| s.is_some()).count();
    let note = match (answered, m.header_matches()) {
        (0, _) => t!("Fare yanıt vermedi (uykuda olabilir); makrolar okunamadı.", "The mouse did not respond (it may be asleep); macros could not be read.").to_string(),
        (_, Some(true)) => t!(
            "Yuva 0 başlığı beklenen 08 02×8 FF ile eşleşti (PROTOCOL.md §6.4). Yalnızca olay sayıları okunur.",
            "Slot 0 header matched the expected 08 02×8 FF (PROTOCOL.md §6.4). Only event counts are read."
        )
        .to_string(),
        (_, Some(false)) => t!(
            format!(
                "UYARI: yuva 0 başlığı beklenenden farklı ({}). Makro yazımı bu yüzden kapalı kalmalı.",
                atk_hub_core::proto::hex(&m.header0.unwrap_or_default())
            ),
            format!(
                "WARNING: slot 0 header differs from the expected one ({}). Macro writing should therefore stay off.",
                atk_hub_core::proto::hex(&m.header0.unwrap_or_default())
            )
        ),
        (_, None) => t!("Yuva 0 başlığı okunamadı; yalnızca olay sayıları gösteriliyor.", "Slot 0 header could not be read; only event counts are shown.").to_string(),
    };
    st.set_macro_slots(ModelRc::new(VecModel::from(vms)));
    st.set_macro_has_any(any);
    st.set_macro_read(answered > 0);
    st.set_macro_note(note.into());
}

const MACRO_KIND_WHEEL: i32 = 4;

/// Events described by the editor form. Wheel adds ATK HUB's pair (direction, then stop);
/// "press + release" adds a down and an up event. Every event is validated by the core encoder.
fn build_macro_events(kind: i32, edge: i32, value: &str, delay: &str) -> Result<Vec<MacroEvent>, String> {
    let d = delay.trim();
    let delay_ms: u16 = if d.is_empty() {
        10
    } else {
        let n: u32 = d.parse().map_err(|_| t!("gecikme bir sayı olmalı (ms)", "delay must be a number (ms)").to_string())?;
        u16::try_from(n).map_err(|_| t!("gecikme en çok 65535 ms olabilir", "delay can be at most 65535 ms").to_string())?
    };
    let v = value.trim();
    if v.is_empty() {
        return Err(t!("değer boş", "value is empty").into());
    }
    if v.chars().any(|c| c.is_control()) || v.chars().count() > 32 {
        return Err(t!("değer geçersiz", "invalid value").into());
    }
    let events = if kind == MACRO_KIND_WHEEL {
        let val = macros::parse_scroll(v).ok_or_else(|| t!("tekerlek için 'yukarı' veya 'aşağı' yazın", "for the wheel type 'up' or 'down'").to_string())?;
        if val == 0 {
            vec![MacroEvent::scroll(0, delay_ms)]
        } else {
            vec![MacroEvent::scroll(val, delay_ms), MacroEvent::scroll(0, delay_ms)]
        }
    } else {
        let (ek, val) = match kind {
            0 => (EventKind::Key, macros::parse_key(v).ok_or_else(|| t!(format!("bilinmeyen tuş adı: {v}"), format!("unknown key name: {v}")))?),
            1 => (EventKind::Modifier, macros::parse_modifier(v).ok_or_else(|| t!(format!("bilinmeyen değiştirici: {v}"), format!("unknown modifier: {v}")))?),
            2 => (EventKind::Mouse, macros::parse_mouse(v).ok_or_else(|| t!(format!("bilinmeyen fare tuşu: {v}"), format!("unknown mouse button: {v}")))?),
            3 => (EventKind::Media, macros::parse_media(v).ok_or_else(|| t!(format!("bilinmeyen medya tuşu: {v}"), format!("unknown media key: {v}")))?),
            _ => return Err(t!("bilinmeyen olay türü", "unknown event kind").into()),
        };
        let edges: &[Edge] = match edge {
            0 => &[Edge::Down],
            1 => &[Edge::Up],
            _ => &[Edge::Down, Edge::Up],
        };
        edges.iter().map(|&e| MacroEvent::new(ek, e, val, delay_ms)).collect()
    };
    for e in &events {
        e.encode()?;
    }
    Ok(events)
}

/// Form fields (kind, edge, value text, delay text) that reproduce `e`, if it is editable in the form.
fn macro_form_of(e: &MacroEvent) -> Option<(i32, Option<i32>, String)> {
    let edge = match e.edge {
        Edge::Down => Some(0),
        Edge::Up => Some(1),
        Edge::Neutral => None,
    };
    Some(match e.kind {
        EventKind::Key => (0, edge, macros::key_name(e.value)),
        EventKind::Modifier => (1, edge, macros::modifier_name(e.value)),
        EventKind::Mouse => (2, edge, macros::mouse_name(e.value)),
        EventKind::Media => (3, edge, macros::media_name(e.value)),
        EventKind::Scroll => {
            (MACRO_KIND_WHEEL, None, match e.value { 0x01 => t!("yukarı", "up"), 0xFF => t!("aşağı", "down"), _ => t!("dur", "stop") }.to_string())
        }
        EventKind::Power | EventKind::Unknown(_) => return None,
    })
}

/// Rebuild the editor's list and flags from the draft.
fn refresh_macro_editor(ui: &AppWindow) {
    let st = ui.global::<AppState>();
    let (vms, sel, dirty, slot) = MACRO_DRAFT.with(|d| {
        let d = d.borrow();
        let vms: Vec<MacroEventVM> = d
            .events
            .iter()
            .enumerate()
            .map(|(i, e)| MacroEventVM {
                text: core_text(&e.describe()).as_ref().into(),
                delay: format!("{} ms", e.delay_ms).into(),
                selected: d.selected == Some(i),
                warn: !e.writable(),
            })
            .collect();
        (vms, d.selected.map_or(-1, |i| i as i32), d.events != d.saved, d.slot.map_or(-1, |s| s as i32))
    });
    st.set_macro_events(ModelRc::new(VecModel::from(vms)));
    st.set_macro_selected_event(sel);
    st.set_macro_dirty(dirty);
    st.set_macro_selected(slot);
}

/// Update one slot card (detail text + "filled" outline) after a single-slot read or write.
fn set_macro_card(st: &AppState<'_>, slot: u8, detail: String, filled: bool) {
    let model = st.get_macro_slots();
    let i = slot as usize;
    if let Some(mut row) = model.row_data(i) {
        row.detail = detail.into();
        row.filled = filled;
        model.set_row_data(i, row);
    }
}

/// A macro slot was read in full (or verified after a write): load it into the editor.
fn apply_macro_slot(ui: &AppWindow, m: &MacroSlotRead) {
    let st = ui.global::<AppState>();
    st.set_busy(false);
    st.set_macro_clear_pending(false);
    let unwritable = m.events.iter().filter(|e| !e.writable()).count();
    let mut note = match m.state {
        MacroState::Empty => t!(
            format!("Boş yuva (sayaç {:#04X}). Olay ekleyip Kaydet'e basın.", m.count),
            format!("Empty slot (counter {:#04X}). Add events and press Save.", m.count)
        ),
        MacroState::Valid => t!(format!("{} olay okundu · sağlama baytı doğru.", m.events.len()), format!("{} events read · checksum byte is valid.", m.events.len())),
        MacroState::BadChecksum { stored, expected } => t!(
            format!(
                "{} olay okundu ama sağlama baytı HATALI (kayıtlı {stored:#04X}, beklenen {expected:#04X}). Kaydet yuvayı baştan yazar.",
                m.events.len()
            ),
            format!(
                "{} events read but the checksum byte is BAD (stored {stored:#04X}, expected {expected:#04X}). Save rewrites the slot from scratch.",
                m.events.len()
            )
        ),
    };
    if !m.header_ok && !m.header.is_empty() {
        note.push_str(&t!(
            format!(" UYARI: yuva başlığı 08 02×8 FF×22 değil ({}); düzen beklenenden farklı olabilir.", atk_hub_core::proto::hex(&m.header)),
            format!(" WARNING: the slot header is not 08 02×8 FF×22 ({}); the layout may differ from what is expected.", atk_hub_core::proto::hex(&m.header))
        ));
    }
    if unwritable > 0 {
        note.push_str(&t!(
            format!(" {unwritable} olay yazılamaz (bilinmeyen / güç olayı): kaydetmeden önce silin."),
            format!(" {unwritable} event(s) cannot be written (unknown / power event): delete them before saving.")
        ));
    }
    st.set_macro_slot_note(note.into());
    let (detail, filled) = match m.state {
        MacroState::Empty if m.count == 0 => (t!("Boş", "Empty").to_string(), false),
        MacroState::Empty => (t!(format!("Boş (sayaç {:#04X})", m.count), format!("Empty (counter {:#04X})", m.count)), false),
        MacroState::Valid => (t!(format!("{} olay", m.events.len()), format!("{} events", m.events.len())), true),
        MacroState::BadChecksum { .. } => (t!(format!("{} olay · sağlama hatalı", m.events.len()), format!("{} events · bad checksum", m.events.len())), false),
    };
    set_macro_card(&st, m.slot, detail, filled);
    MACRO_DRAFT.with(|d| {
        *d.borrow_mut() = MacroDraft { slot: Some(m.slot), events: m.events.clone(), saved: m.events.clone(), selected: None };
    });
    refresh_macro_editor(ui);
}

/// Dry-run preview or per-chunk results of a macro write / clear.
fn macro_report_lines(rep: &WriteReport) -> Vec<String> {
    let mut lines = Vec::new();
    match &rep.outcome {
        WriteOutcome::NoOp => lines.push(t!("Değişecek bir şey yok: yuva zaten bu içeriğe sahip, hiçbir şey gönderilmedi", "Nothing to change: the slot already has this content, nothing was sent").into()),
        WriteOutcome::DryRun => {
            lines.push(t!(
                format!("Deneme modu: şu {} kare gönderilirdi (hiçbiri gönderilmedi; yazmak için --enable-writes)", rep.frames.len()),
                format!("Dry-run mode: these {} frames would be sent (none were sent; use --enable-writes to write)", rep.frames.len())
            ));
            lines.extend(rep.frames.iter().map(|f| t!(format!("gönderilirdi: {}", f.description), format!("would send: {}", f.description))));
        }
        _ => lines.extend(rep.block_lines()),
    }
    if let WriteOutcome::Mismatch(why) | WriteOutcome::Aborted(why) = &rep.outcome {
        lines.push(t!(format!("Sonuç: {why}"), format!("Result: {why}")));
    }
    lines
}

fn button_actions_model() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(ButtonAction::ASSIGNABLE.iter().map(|a| SharedString::from(core_text(a.label()).as_ref())).collect::<Vec<_>>()))
}

/// Turkish <-> English wording of the macro card states, so a language switch can relabel cards that were already read.
const MACRO_CARD_WORDS: [(&str, &str); 5] = [
    ("okunamadı", "unreadable"),
    ("Boş (sayaç ", "Empty (counter "),
    ("Boş", "Empty"),
    (" olay · sağlama hatalı", " events · bad checksum"),
    (" olay", " events"),
];

fn relabel_macro_detail(detail: &str, to_tr: bool) -> String {
    let mut d = detail.to_string();
    for (tr, en) in MACRO_CARD_WORDS {
        let (from, to) = if to_tr { (en, tr) } else { (tr, en) };
        if d == from || d.starts_with(from) || d.ends_with(from) {
            d = d.replacen(from, to, 1);
            break;
        }
    }
    d
}

fn bindings_model(cfg: &config::Config) -> ModelRc<BindingVM> {
    let v: Vec<BindingVM> =
        cfg.bindings.iter().map(|b| BindingVM { exe: b.exe.clone().into(), profile: b.profile as i32 }).collect();
    ModelRc::new(VecModel::from(v))
}

fn parse_args() -> Args {
    let mut a = Args { device: None, demo: false, no_tray: false, minimized: false, page: 7, enable_writes: false, test_osd: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--device" => a.device = it.next().map(PathBuf::from),
            "--demo" => a.demo = true,
            "--enable-writes" => a.enable_writes = true,
            "--no-tray" => a.no_tray = true,
            "--test-osd" => a.test_osd = true,
            "--tray" | "--minimized" => a.minimized = true,
            "--page" => a.page = it.next().and_then(|v| v.parse().ok()).unwrap_or(7).clamp(0, 8),
            "-h" | "--help" => {
                println!("atk-hub-linux [--device /dev/hidrawN] [--demo] [--no-tray] [--tray] [--enable-writes] [--page 0-8] [--test-osd]");
                println!("  --demo            simulated device (no hardware)");
                println!("  --no-tray         do not create a tray icon (also: [ui] tray = false in config.toml)");
                println!("  --tray            start hidden in the system tray (used by autostart); alias: --minimized");
                println!("  --page N          0 Dashboard, 1 DPI, 2 Parameters, 3 Profiles, 4 Buttons, 5 Appearance, 6 Macros, 7 Home (default), 8 Testing");
                println!("  --test-osd        show sample OSD cards and exit (no window, no device access)");
                println!("  --enable-writes   REAL SetEEPROM/SetCurrentConfig writes with read-back verification");
                println!("                    (default: dry run, nothing is written)");
                std::process::exit(0);
            }
            other => eprintln!("ignoring unknown argument: {other}"),
        }
    }
    a
}

/// Short description of a settings change, for the status line (active language).
fn cmd_label(cmd: &WriteCommand) -> String {
    let onoff = |b: bool| if b { t!("açık", "on") } else { t!("kapalı", "off") };
    let slot_name = |i: usize| core_text(buttons::SLOT_NAMES[i.min(BUTTON_COUNT - 1)]).into_owned();
    match cmd {
        WriteCommand::SetReportRate(hz) => t!(format!("raporlama hızı {hz} Hz"), format!("polling rate {hz} Hz")),
        WriteCommand::SetStageCount(n) => t!(format!("aşama sayısı {n}"), format!("stage count {n}")),
        WriteCommand::SetActiveStage(i) => t!(format!("aktif aşama {}", *i as u32 + 1), format!("active stage {}", *i as u32 + 1)),
        WriteCommand::SetStageDpi { index, x, y } => t!(format!("aşama {} DPI {x}×{y}", *index as u32 + 1), format!("stage {} DPI {x}×{y}", *index as u32 + 1)),
        WriteCommand::SetLod(raw) => format!("LOD {}", atk_hub_core::decode::lod_label(*raw)),
        WriteCommand::SetDebounce(ms) => format!("debounce {ms} ms"),
        WriteCommand::SetDpiLight(m) => {
            let mode = match m {
                DpiLightMode::Off => t!("kapalı", "off"),
                DpiLightMode::Steady => t!("sürekli açık", "steady on"),
                DpiLightMode::Breathing => t!("nefes alma", "breathing"),
            };
            t!(format!("DPI ışık efekti {mode}"), format!("DPI light effect {mode}"))
        }
        WriteCommand::SetSleep(ui) => t!(format!("uyku zamanlayıcısı {ui}"), format!("sleep timer {ui}")),
        WriteCommand::SetSensorModel(m) => {
            let mode = if *m == 1 { t!("Rekabetçi Firmware", "Competitive Firmware") } else { t!("Temel Mod", "Basic Mode") };
            t!(format!("sensör modu {mode}"), format!("sensor mode {mode}"))
        }
        WriteCommand::SetMotionSync(on) => format!("Motion Sync {}", onoff(*on)),
        WriteCommand::SetAngleSnap(on) => t!(format!("Açı Yakalama {}", onoff(*on)), format!("Angle Snapping {}", onoff(*on))),
        WriteCommand::SetRipple(on) => t!(format!("Ripple Kontrolü {}", onoff(*on)), format!("Ripple Control {}", onoff(*on))),
        WriteCommand::SetProfile(i) => t!(format!("profil {}", *i as u32 + 1), format!("profile {}", *i as u32 + 1)),
        WriteCommand::SetDpiColor { index, r, g, b } => t!(
            format!("aşama {} LED rengi #{r:02X}{g:02X}{b:02X}", *index as u32 + 1),
            format!("stage {} LED colour #{r:02X}{g:02X}{b:02X}", *index as u32 + 1)
        ),
        WriteCommand::SetButton { slot, action } => {
            let (name, act) = (slot_name(*slot as usize), core_text(action.label()));
            t!(format!("{name} tuşu = {act}"), format!("{name} button = {act}"))
        }
        WriteCommand::SetMacro { slot, events } => t!(
            format!("Makro {} ({} olay)", *slot as u32 + 1, events.len()),
            format!("Macro {} ({} events)", *slot as u32 + 1, events.len())
        ),
        WriteCommand::ClearMacro { slot } => t!(format!("Makro {} yuvasını temizle", *slot as u32 + 1), format!("clear macro slot {}", *slot as u32 + 1)),
        WriteCommand::BindMacro { button, macro_slot, mode } => {
            let (name, mode) = (slot_name(*button as usize), core_text(mode.label()).to_lowercase());
            t!(
                format!("{name} tuşu = Makro {} · {mode}", *macro_slot as u32 + 1),
                format!("{name} button = Macro {} · {mode}", *macro_slot as u32 + 1)
            )
        }
        WriteCommand::ApplyProfile(_) => t!("profil dosyasını uygula", "apply profile file").to_string(),
        WriteCommand::CopyToProfile { target, .. } => t!(format!("profil {} için kopyalama", *target as u32 + 1), format!("copy to profile {}", *target as u32 + 1)),
    }
}

fn default_export_path() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("r1se-profile.toml")
}

fn expand_path(input: &str) -> PathBuf {
    let t = input.trim();
    match (t.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(t),
    }
}

fn set_preview(st: &AppState<'_>, title: &str, lines: Vec<String>, ready: bool) {
    st.set_profile_preview_title(title.into());
    st.set_profile_preview(ModelRc::new(VecModel::from(lines.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    st.set_profile_import_ready(ready);
}

/// Serialise the active profile to `path`. Errors are human-readable lines.
fn export_profile(snap: &Snapshot, path: &str, overwrite: bool) -> Result<PathBuf, Vec<String>> {
    if path.trim().is_empty() {
        return Err(vec![t!("önce bir dosya yolu girin", "enter a file path first").into()]);
    }
    let p = ProfileSettings::from_snapshot(snap)?;
    let text = p.to_file(Some(profile::source_of(snap))).to_toml().map_err(|e| vec![e])?;
    let dest = expand_path(path);
    let err = |e: std::io::Error| vec![format!("{}: {e}", dest.display())];
    if overwrite {
        // write-then-rename: an interrupted export never leaves a half-written file
        let tmp = dest.with_extension("toml.tmp");
        std::fs::write(&tmp, &text).map_err(err)?;
        std::fs::rename(&tmp, &dest).map_err(err)?;
    } else {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&dest).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                vec![t!(format!("{} zaten var: başka bir ad seçin veya Üzerine yaz'ı açın", dest.display()), format!("{} already exists: choose another name or turn on Overwrite", dest.display()))]
            } else {
                err(e)
            }
        })?;
        f.write_all(text.as_bytes()).map_err(err)?;
    }
    Ok(dest)
}

type LoadedProfile = (ProfileSettings, String, Vec<String>, bool);

/// Read, parse and strictly validate a profile file against the connected
/// mouse, and describe what applying it would change.
fn load_profile(snap: &Snapshot, path: &str) -> Result<LoadedProfile, Vec<String>> {
    let src = expand_path(path);
    let meta = std::fs::metadata(&src).map_err(|e| vec![format!("{}: {e}", src.display())])?;
    if meta.len() as usize > profile::MAX_FILE_BYTES {
        return Err(vec![t!(format!("{}: dosya {} bayttan büyük", src.display(), profile::MAX_FILE_BYTES), format!("{}: file is larger than {} bytes", src.display(), profile::MAX_FILE_BYTES))]);
    }
    let text = std::fs::read_to_string(&src).map_err(|e| vec![format!("{}: {e}", src.display())])?;
    let file = ProfileFile::parse(&text).map_err(|e| vec![e])?;
    let p = ProfileSettings::from_file(&file, snap.sensor())?;
    let mut lines = p.change_lines(snap);
    let changed = lines.len();
    if let Some(note) = file.source_note(snap.sensor()) {
        lines.insert(0, t!(format!("not: {note}"), format!("note: {note}")));
    }
    let blocks = profile::plan_profile(&p, snap, true).map_err(|e| vec![e.to_string()])?.len();
    let title = if blocks == 0 {
        t!("Geçerli, ancak aktif profille aynı: uygulanacak bir şey yok", "Valid, but identical to the active profile: nothing to apply").to_string()
    } else {
        t!(
            format!("Geçerli. Uygulama {changed} ayarı {blocks} EEPROM blok yazımıyla değiştirir; her biri geri okumayla doğrulanır"),
            format!("Valid. Applying changes {changed} setting(s) with {blocks} EEPROM block write(s); each is verified by read-back")
        )
    };
    Ok((p, title, lines, blocks > 0))
}

/// Toast tone for a status line: 0 = plain progress/info (no toast), 1 = success, 2 = error / refusal, 3 = dry-run.
/// Recognises both languages, so a status written before a language switch still gets its toast colour.
fn classify_status(s: &str) -> i32 {
    const ERR: [&str; 20] = [
        "Reddedildi", "reddedildi", "YAZMA DOĞRULANAMADI", "Hiçbir şey yazılmadı", "Uygulanmadı", "NOT saved", "kaydedilmedi", "Kopyalanamadı", "eklenemedi", "güncellenemedi",
        "Rejected", "WRITE COULD NOT BE VERIFIED", "Nothing was written", "Not applied", "Could not copy", "could not be added", "could not be updated", "could not be loaded", "could not be set", "Import rejected",
    ];
    if ERR.iter().any(|m| s.contains(m)) || s.contains("yüklenemedi") {
        2
    } else if s.starts_with("Deneme:") || s.starts_with("Aynı deneme") || s.starts_with("Dry run:") || s.starts_with("Same dry run") {
        3
    } else if s.starts_with("Yazıldı") || s.starts_with("Written") || s.contains("saved to") || s.contains("doğrulandı") || s.contains("file verified") {
        1
    } else {
        0
    }
}

/// A saved/current size "covers" the monitor when it reaches 95 % of its width or height: panel-adjusted
/// full-screen sizes (e.g. 1920x1036 on 1920x1080) count, a normal window does not.
fn covers_monitor(size: (f64, f64), monitor: Option<(f64, f64)>) -> bool {
    monitor.is_some_and(|(mw, mh)| size.0 >= mw * 0.95 || size.1 >= mh * 0.95)
}

/// Monitor size in logical pixels (current monitor, else primary), if the compositor reports one.
fn monitor_logical(ui: &AppWindow) -> Option<(f64, f64)> {
    ui.window()
        .with_winit_window(|w| {
            let m = w.current_monitor().or_else(|| w.primary_monitor())?;
            let l = m.size().to_logical::<f64>(m.scale_factor());
            (l.width >= 1.0 && l.height >= 1.0).then_some((l.width, l.height))
        })
        .flatten()
}

/// Copy the window's logical size / maximized state into the config and write it only if it changed.
/// The size is only taken from a visible, normal (unmaximized, not fullscreen) window that is clearly
/// smaller than the monitor, so toggling maximize never overwrites the user's restore size.
/// UI-thread, local file only: never touches the dongle.
fn persist_window(ui: &AppWindow, cfg: &RefCell<config::Config>) {
    let w = ui.window();
    let (maximized, minimized) = w
        .with_winit_window(|ww| (ww.is_maximized(), ww.is_minimized().unwrap_or(false)))
        .unwrap_or_else(|| (w.is_maximized(), w.is_minimized()));
    let mut c = cfg.borrow_mut();
    let before = c.ui.clone();
    c.ui.window_maximized = maximized;
    if !maximized && !minimized && w.is_visible() && !w.is_fullscreen() {
        let l = w.size().to_logical(w.scale_factor());
        if l.width >= 1.0 && l.height >= 1.0 && !covers_monitor((l.width as f64, l.height as f64), monitor_logical(ui)) {
            c.ui.window_width = (l.width.round() as u32).clamp(config::WINDOW_MIN.0, config::WINDOW_MAX.0);
            c.ui.window_height = (l.height.round() as u32).clamp(config::WINDOW_MIN.1, config::WINDOW_MAX.1);
        }
    }
    if c.ui != before {
        if let Err(e) = config::save(&c) {
            eprintln!("atk-hub-linux: window size not saved: {e}");
        }
    }
}

/// In-memory page history for the titlebar Back / Forward buttons and the mouse side buttons.
/// UI-only: it never touches the dongle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NavHistory {
    current: i32,
    back: Vec<i32>,
    forward: Vec<i32>,
}

impl NavHistory {
    fn new(current: i32) -> Self {
        Self { current, back: Vec::new(), forward: Vec::new() }
    }

    /// Record a navigation to `page`; same page is ignored, a new page clears the forward stack.
    fn visit(&mut self, page: i32) {
        if page == self.current {
            return;
        }
        self.back.push(self.current);
        self.forward.clear();
        self.current = page;
    }

    fn go_back(&mut self) -> Option<i32> {
        let prev = self.back.pop()?;
        self.forward.push(self.current);
        self.current = prev;
        Some(prev)
    }

    fn go_forward(&mut self) -> Option<i32> {
        let next = self.forward.pop()?;
        self.back.push(self.current);
        self.current = next;
        Some(next)
    }

    fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let args = parse_args();
    if args.test_osd {
        test_osd();
        return Ok(());
    }
    if args.enable_writes {
        println!("[atk-hub-linux] --enable-writes: LIVE writes to the mouse EEPROM are ON");
    }
    // lets the compositor match the window to atk-hub-linux.desktop (icon in the task manager)
    let _ = slint::set_xdg_app_id("atk-hub-linux");
    let ui = AppWindow::new()?;
    ui.set_page(args.page);
    let st = ui.global::<AppState>();
    st.set_writes_enabled(args.enable_writes);

    // ---- local config ----
    let (cfg, cfg_err) = match config::load() {
        Ok(c) => (c, None),
        Err(e) => (config::Config::default(), Some(e)),
    };
    // interface language: config choice, or the locale for "system"; set before any text is produced
    let lang = cfg.ui.language.resolve_system();
    i18n::set(lang);
    ui.global::<I18n>().set_is_tr(lang == i18n::Lang::Tr);
    ui.invoke_apply_theme(match cfg.dark_mode {
        Some(false) => 1,
        _ => 2, // ATK-style dark is the default
    });
    st.set_config_path(config::path().display().to_string().into());
    st.on_classify_status(|s| classify_status(s.as_str()));
    // restore last window size / maximized state before the window is shown
    {
        let (mut w, mut h) = cfg.ui.window_size();
        // a stale full-screen-sized value (e.g. 1920x1036 on 1920x1080) would make un-maximize a no-op: use the default
        if covers_monitor((w as f64, h as f64), monitor_logical(&ui)) {
            (w, h) = config::WINDOW_DEFAULT;
        }
        ui.window().set_size(slint::LogicalSize::new(w as f32, h as f32));
        if cfg.ui.window_maximized {
            ui.window().set_maximized(true);
        }
    }
    st.set_default_profile(cfg.default_profile() as i32);
    st.set_bindings(bindings_model(&cfg));
    // Display names live in one persistent model that is updated row by row, so
    // renaming never rebuilds the rows (and never steals focus from a text field).
    let names_model: Rc<VecModel<SharedString>> =
        Rc::new(VecModel::from((0..PROFILE_COUNT as u8).map(|i| SharedString::from(cfg.display_name_in(i, i18n::get()))).collect::<Vec<_>>()));
    st.set_profile_names(ModelRc::from(names_model.clone()));
    st.set_profile_custom(ModelRc::new(VecModel::from(
        (0..PROFILE_COUNT as u8).map(|i| SharedString::from(cfg.profile_name(i).unwrap_or_default())).collect::<Vec<_>>(),
    )));
    st.set_close_to_tray(cfg.ui.close_to_tray);
    st.set_osd_enabled(cfg.ui.osd);
    st.set_language_index(cfg.ui.language.index());
    st.set_update_status(t!("Henüz denetlenmedi", "Not checked yet").into());
    st.set_last_read(last_read_text().into());
    apply_backdrop(&st, &cfg.ui);
    apply_mouse(&st, &cfg.ui);
    st.set_profile_file_path(default_export_path().display().to_string().into());
    st.set_profile_count(PROFILE_COUNT as i32);
    if let Some(e) = &cfg_err {
        st.set_status_line(t!(format!("Yapılandırma yüklenemedi ({e}); varsayılanlar kullanılıyor"), format!("Configuration could not be loaded ({e}); using defaults")).into());
    }
    let cfg = Rc::new(RefCell::new(cfg));

    // ---- worker ----
    let (tx, rx): (Sender<Job>, Receiver<Job>) = mpsc::channel();
    let tray_link = TrayLink::new((0..PROFILE_COUNT as u8).map(|i| cfg.borrow().display_name_in(i, i18n::get())).collect(), args.enable_writes);
    let osd_link = osd::OsdLink::new(&cfg.borrow());
    let notifier = osd_notifier(ui.as_weak());
    st.on_osd_preview({
        let cfg = cfg.clone();
        let osd = notifier.handle();
        let next = std::cell::Cell::new(0);
        // one kind per click; a click while a card is up replaces it
        move || {
            let i = next.get();
            let cards = osd::samples(&cfg.borrow());
            next.set((i + 1) % cards.len());
            osd.show(cards[i].clone());
        }
    });
    let want_tray = cfg.borrow().ui.tray && !args.no_tray;
    // autostart launch: stay hidden only while a tray icon can actually take over
    let start_hidden = args.minimized && want_tray;
    let active_node: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let demo = args.demo;
    let device_forced = args.device.is_some();
    {
        let weak = ui.as_weak();
        let tray_link = tray_link.clone();
        let active_node = active_node.clone();
        let osd = osd::Osd::new(osd_link.clone(), notifier);
        std::thread::Builder::new()
            .name("atk-io".into())
            .spawn(move || worker(rx, weak, args, tray_link, osd, active_node))
            .expect("spawn worker");
    }

    // ---- USB hotplug: kernel uevents only, no timer, no HID traffic while idle ----
    let hotplug = if demo {
        None
    } else {
        let weak = ui.as_weak();
        let tray_link = tray_link.clone();
        let tx = tx.clone();
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let handler = move |ev: hotplug::Event| {
            use std::sync::atomic::Ordering::SeqCst;
            // every event supersedes a pending delayed read (add burst, or remove right after add)
            let my_gen = generation.fetch_add(1, SeqCst) + 1;
            // One of two connections went away (cable pulled with the dongle still in, or the
            // reverse): read what is left instead of reporting "unplugged". sysfs only, no open.
            let other_left = ev == hotplug::Event::Removed
                && !device_forced
                && discover::enumerate().is_ok_and(|n| discover::select_node(n, None).is_some());
            match ev {
                hotplug::Event::Removed if !other_left => {
                    tray_link.publish(TraySummary::unplugged("R1 SE+", &clock_stamp()));
                    post(&weak, apply_unplugged);
                }
                hotplug::Event::Added | hotplug::Event::Removed => {
                    let (weak, tx, generation) = (weak.clone(), tx.clone(), generation.clone());
                    let _ = std::thread::Builder::new().name("atk-hotplug-settle".into()).spawn(move || {
                        std::thread::sleep(HOTPLUG_SETTLE); // one-shot, not a poll
                        if generation.load(SeqCst) == my_gen {
                            post(&weak, |ui| {
                                let st = ui.global::<AppState>();
                                st.set_busy(true);
                                st.set_status_line(t!("USB bağlantısı değişti: okunuyor…", "USB connection changed: reading…").into());
                            });
                            let _ = tx.send(Job::Refresh);
                            // the event nodes changed too (no-op unless the Testing page is open)
                            post(&weak, |ui| ui.global::<AppState>().invoke_test_restart());
                        }
                    });
                }
            }
        };
        match hotplug::Hotplug::start(active_node, handler) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("atk-hub-linux: USB hotplug detection unavailable ({e}); continuing without it");
                None
            }
        }
    };

    // ---- tray (optional: silently absent when no StatusNotifier host runs) ----
    if want_tray {
        let weak = ui.as_weak();
        let switch_tx = tx.clone();
        let actions = TrayActions {
            // goes through the worker: dry-run by default, verified live write with --enable-writes
            switch_profile: Arc::new(move |i| {
                let _ = switch_tx.send(Job::Write(WriteCommand::SetProfile(i)));
            }),
            show_panel: {
                let weak = weak.clone();
                Arc::new(move || {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            let _ = ui.show();
                            ui.global::<AppState>().invoke_test_ensure();
                        }
                    });
                })
            },
            quit: Arc::new(|| {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }),
        };
        tray_link.start(actions, move |res| {
            if let Err(e) = &res {
                eprintln!("atk-hub-linux: no tray icon ({e}); continuing without it");
            }
            post(&weak, move |ui| {
                ui.global::<AppState>().set_tray_available(res.is_ok());
                if res.is_err() && start_hidden {
                    let _ = ui.show(); // nothing to reach the app from: show the window instead of hiding it forever
                }
            });
        });
    }
    // ---- Testing page: evdev is read only while the page is open; never any HID traffic ----
    let tester = Rc::new(Tester::new());
    st.set_test_buttons(ModelRc::new(VecModel::from(vec![TestButtonVM::default(); testing::BUTTONS])));
    st.set_test_history(ModelRc::new(VecModel::from(vec![0; testing::HISTORY])));
    st.set_test_threshold(testing::DEFAULT_THRESHOLD_MS as f32);
    apply_test_view(&ui, &testing::View::default());
    macro_rules! wire_test {
        ($on:ident, |$t:ident, $ui:ident $(, $a:ident : $ty:ty)*| $body:expr) => {{
            let weak = ui.as_weak();
            let $t = tester.clone();
            st.$on(move |$($a: $ty),*| {
                if let Some($ui) = weak.upgrade() {
                    $body
                }
            });
        }};
    }
    wire_test!(on_test_ensure, |t, ui| t.ensure(&ui));
    wire_test!(on_test_restart, |t, ui| {
        t.stop();
        t.ensure(&ui)
    });
    wire_test!(on_test_reset_buttons, |t, ui| t.edit(&ui, |e| e.reset_buttons()));
    wire_test!(on_test_reset_rate, |t, ui| t.edit(&ui, |e| e.reset_rate()));
    wire_test!(on_test_start_rate, |t, ui, secs: i32| t.edit(&ui, |e| e.start_run(secs.clamp(1, 60) as u32)));
    wire_test!(on_test_cps_target, |t, ui, slot: i32| t.edit(&ui, |e| e.edit_cps(|c| c.set_target(slot.clamp(0, 1) as usize))));
    wire_test!(on_test_cps_duration, |t, ui, secs: i32| t.edit(&ui, |e| e.edit_cps(|c| c.set_duration((secs > 0).then_some(secs.min(60) as u32)))));
    wire_test!(on_test_cps_reset, |t, ui| t.edit(&ui, |e| e.edit_cps(cps::Cps::reset)));
    wire_test!(on_test_threshold_changed, |t, ui, ms: i32| t.edit(&ui, |e| e.set_threshold_ms(ms.clamp(1, 1000) as u32)));
    st.on_device_report({
        let weak = ui.as_weak();
        move || weak.upgrade().map(|ui| device_report(&ui.global::<AppState>())).unwrap_or_default().into()
    });

    // ---- page history: Back / Forward (titlebar buttons + mouse side buttons); UI-only, no device I/O ----
    let nav = Rc::new(RefCell::new(NavHistory::new(ui.get_page())));
    fn sync_nav(ui: &AppWindow, nav: &NavHistory) {
        let st = ui.global::<AppState>();
        st.set_can_go_back(nav.can_back());
        st.set_can_go_forward(nav.can_forward());
    }
    st.on_page_changed({
        let weak = ui.as_weak();
        let nav = nav.clone();
        let tester = tester.clone();
        move |page| {
            if let Some(ui) = weak.upgrade() {
                nav.borrow_mut().visit(page);
                sync_nav(&ui, &nav.borrow());
                if page == PAGE_TESTING {
                    tester.edit(&ui, |e| {
                        e.reset_buttons();
                        e.reset_rate();
                        e.edit_cps(cps::Cps::reset);
                    });
                    ui.global::<AppState>().set_test_state(0);
                    tester.ensure(&ui);
                } else {
                    tester.stop();
                }
            }
        }
    });
    st.on_nav_back({
        let weak = ui.as_weak();
        let nav = nav.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let target = nav.borrow_mut().go_back();
                if let Some(p) = target {
                    ui.set_page(p); // page-changed(p) then lands on current == p and is ignored
                }
                sync_nav(&ui, &nav.borrow());
            }
        }
    });
    st.on_nav_forward({
        let weak = ui.as_weak();
        let nav = nav.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let target = nav.borrow_mut().go_forward();
                if let Some(p) = target {
                    ui.set_page(p);
                }
                sync_nav(&ui, &nav.borrow());
            }
        }
    });
    // mouse side buttons (X1 / X2 = Linux 8 / 9): handled at the winit layer so they work anywhere in the window
    ui.window().on_winit_window_event({
        let weak = ui.as_weak();
        move |_, ev| {
            use winit::event::{ElementState, MouseButton, WindowEvent};
            use slint::winit_030::EventResult;
            if let WindowEvent::Focused(true) = ev {
                // back from minimized: resume the Testing page's reader (no-op on other pages)
                if let Some(ui) = weak.upgrade() {
                    ui.global::<AppState>().invoke_test_ensure();
                }
            }
            if let WindowEvent::MouseInput { state, button: b @ (MouseButton::Back | MouseButton::Forward), .. } = ev {
                if *state == ElementState::Pressed {
                    if let Some(ui) = weak.upgrade() {
                        let st = ui.global::<AppState>();
                        if ui.get_page() == PAGE_TESTING {
                            // the side buttons are being tested there: do not leave the page
                        } else if *b == MouseButton::Back {
                            st.invoke_nav_back();
                        } else {
                            st.invoke_nav_forward();
                        }
                    }
                }
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        }
    });
    // ---- frameless window controls (winit 0.30 behind Slint's winit backend; compositor does move/resize) ----
    // Wayland: once drag_window() starts, the compositor owns the pointer and the button-up / second click
    // never reaches Slint, so a press within the double-click window toggles maximize instead of dragging.
    let last_bar_press: Rc<std::cell::Cell<Option<Instant>>> = Rc::new(std::cell::Cell::new(None));
    st.on_win_drag({
        let weak = ui.as_weak();
        let last = last_bar_press.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let now = Instant::now();
            if last.replace(Some(now)).is_some_and(|t| now.duration_since(t) < Duration::from_millis(400)) {
                last.set(None);
                ui.global::<AppState>().invoke_win_toggle_maximize();
                return;
            }
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        }
    });
    st.on_win_resize({
        let weak = ui.as_weak();
        move |dir| {
            use winit::window::ResizeDirection as D;
            let d = match dir {
                0 => D::North,
                1 => D::South,
                2 => D::West,
                3 => D::East,
                4 => D::NorthWest,
                5 => D::NorthEast,
                6 => D::SouthWest,
                _ => D::SouthEast,
            };
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(d);
                });
            }
        }
    });
    st.on_win_minimize({
        let weak = ui.as_weak();
        let tester = tester.clone();
        move || {
            tester.stop();
            if let Some(ui) = weak.upgrade() {
                // winit -> xdg_toplevel.set_minimized; fall back to Slint's own flag if no winit window exists yet
                if ui.window().with_winit_window(|w| w.set_minimized(true)).is_none() {
                    ui.window().set_minimized(true);
                }
            }
        }
    });
    // the compositor may refuse / delay a maximize request: re-read the real state shortly after a toggle
    let max_resync = Rc::new(Timer::default());
    st.on_win_toggle_maximize({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            // Read the compositor-confirmed state from winit, but APPLY through Slint's own API: Slint keeps
            // its own `maximized` flag and re-applies it to the winit window on property updates, so a raw
            // winit set_maximized() gets silently reverted (minimize has no such stored flag, hence works).
            let cur = ui
                .window()
                .with_winit_window(|w| {
                    w.set_resizable(true);
                    w.is_maximized()
                })
                .unwrap_or_else(|| ui.window().is_maximized());
            let to = !cur;
            ui.window().set_maximized(to);
            ui.global::<AppState>().set_win_maximized(to); // optimistic: icon flips at once
            let weak = weak.clone();
            max_resync.start(TimerMode::SingleShot, Duration::from_millis(250), move || {
                if let Some(ui) = weak.upgrade() {
                    let real = ui.window().with_winit_window(|w| w.is_maximized()).unwrap_or_else(|| ui.window().is_maximized());
                    ui.global::<AppState>().set_win_maximized(real);
                }
            });
        }
    });
    st.on_win_close({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                // same path as the compositor's close request: persists size, honours "Tepsiye küçült"
                ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        }
    });
    st.set_win_maximized(ui.window().is_maximized());

    ui.window().on_close_requested({
        let weak = ui.as_weak();
        let cfg = cfg.clone();
        let tester = tester.clone();
        move || {
            tester.stop();
            if let Some(ui) = weak.upgrade() {
                persist_window(&ui, &cfg); // closing or hiding to tray: save now
            }
            let keep_running = weak.upgrade().is_some_and(|ui| {
                let st = ui.global::<AppState>();
                st.get_close_to_tray() && st.get_tray_available()
            });
            if !keep_running {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        }
    });

    let send = {
        let tx = tx.clone();
        move |job: Job| {
            let _ = tx.send(job);
        }
    };
    let debouncer = Rc::new(Debouncer { tx: tx.clone(), timers: RefCell::new(HashMap::new()), ui: ui.as_weak() });

    // window size: debounced (single-shot UI timer, local file only) so dragging an edge does not spam the disk
    let geom_timer = Rc::new(Timer::default());
    st.on_window_geometry_changed({
        let weak = ui.as_weak();
        let cfg = cfg.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_win_maximized(ui.window().is_maximized());
            }
            let weak = weak.clone();
            let cfg = cfg.clone();
            geom_timer.start(TimerMode::SingleShot, Duration::from_millis(600), move || {
                if let Some(ui) = weak.upgrade() {
                    persist_window(&ui, &cfg);
                }
            });
        }
    });

    st.on_refresh({
        let send = send.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            // `busy` also disables the button; set it right here (not when the
            // worker starts) so a fast double click cannot queue two full reads.
            if st.get_busy() {
                return;
            }
            st.set_busy(true);
            send(Job::Refresh);
        }
    });
    macro_rules! wire {
        ($on:ident, |$($a:ident : $t:ty),*| $cmd:expr) => {{
            let d = debouncer.clone();
            st.$on(move |$($a: $t),*| d.request($cmd));
        }};
    }
    wire!(on_set_rate, |hz: i32| WriteCommand::SetReportRate(hz as u16));
    wire!(on_set_dpi_light, |i: i32| WriteCommand::SetDpiLight(match i {
        0 => DpiLightMode::Off,
        1 => DpiLightMode::Steady,
        _ => DpiLightMode::Breathing,
    }));
    wire!(on_set_lod, |raw: i32| WriteCommand::SetLod(raw as u8));
    wire!(on_set_debounce, |ms: i32| WriteCommand::SetDebounce(ms.clamp(0, 255) as u8));
    wire!(on_set_sensor_model, |m: i32| WriteCommand::SetSensorModel(m.clamp(0, 255) as u8));
    wire!(on_set_sleep, |v: i32| WriteCommand::SetSleep(v.clamp(0, 2550) as u16));
    wire!(on_set_motion_sync, |on: bool| WriteCommand::SetMotionSync(on));
    wire!(on_set_angle_snap, |on: bool| WriteCommand::SetAngleSnap(on));
    wire!(on_set_ripple, |on: bool| WriteCommand::SetRipple(on));
    wire!(on_set_stage_dpi, |i: i32, x: i32, y: i32| WriteCommand::SetStageDpi {
        index: i.clamp(0, 7) as u8,
        x: x.max(0) as u32,
        y: y.max(0) as u32
    });
    wire!(on_set_stage_color, |i: i32, r: i32, g: i32, b: i32| WriteCommand::SetDpiColor {
        index: i.clamp(0, 7) as u8,
        r: r.clamp(0, 255) as u8,
        g: g.clamp(0, 255) as u8,
        b: b.clamp(0, 255) as u8
    });
    st.on_set_button({
        let d = debouncer.clone();
        move |slot, choice| {
            // an out-of-range choice (e.g. -1) must never turn into some default action
            let Some(&action) = usize::try_from(choice).ok().and_then(|c| ButtonAction::ASSIGNABLE.get(c)) else { return };
            d.request(WriteCommand::SetButton { slot: slot.clamp(0, BUTTON_COUNT as i32 - 1) as u8, action });
        }
    });
    wire!(on_set_active_stage, |i: i32| WriteCommand::SetActiveStage(i.clamp(0, 7) as u8));
    wire!(on_set_stage_count, |n: i32| WriteCommand::SetStageCount(n.clamp(1, 8) as u8));
    wire!(on_switch_profile, |i: i32| WriteCommand::SetProfile(i.clamp(0, 255) as u8));

    // ---- colour editor helpers (UI thread only, never touch the device) ----
    st.set_button_actions(button_actions_model());
    st.set_color_presets(ModelRc::new(VecModel::from(
        COLOR_PRESETS
            .iter()
            .map(|h| {
                let (r, g, b) = parse_hex(h).expect("preset is valid");
                PresetVM { hex: (*h).into(), color: Color::from_rgb_u8(r, g, b) }
            })
            .collect::<Vec<_>>(),
    )));
    st.on_color_hex_typed({
        let weak = ui.as_weak();
        move |t| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((r, g, b)) = parse_hex(&t) {
                let st = ui.global::<AppState>();
                st.set_edit_r(r as i32);
                st.set_edit_g(g as i32);
                st.set_edit_b(b as i32);
            }
        }
    });
    st.on_color_preset({
        let weak = ui.as_weak();
        move |t| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((r, g, b)) = parse_hex(&t) {
                let st = ui.global::<AppState>();
                st.set_edit_r(r as i32);
                st.set_edit_g(g as i32);
                st.set_edit_b(b as i32);
                st.set_edit_hex(hex_of(r, g, b).into());
            }
        }
    });
    st.on_color_rgb_edited({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let c = |v: i32| v.clamp(0, 255) as u8;
            st.set_edit_hex(hex_of(c(st.get_edit_r()), c(st.get_edit_g()), c(st.get_edit_b())).into());
        }
    });

    // ---- bindings / theme (UI thread, local file only) ----
    let save_and_report = {
        let weak = ui.as_weak();
        move |cfg: &config::Config, what: String| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            match config::save(cfg) {
                Ok(p) => st.set_status_line(format!("{what} · saved to {}", p.display()).into()),
                Err(e) => st.set_status_line(format!("{what} · NOT saved: {e}").into()),
            }
            st.set_bindings(bindings_model(cfg));
        }
    };
    // ---- device registry: pinned name + manual "Add device" scan ----
    CFG_PINNED.with(|p| *p.borrow_mut() = cfg.borrow().ui.pinned_device.clone());
    st.set_device_name(devices::pinned_or_default(&cfg.borrow().ui.pinned_device).name.into());
    st.on_scan_devices({
        let send = send.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            if st.get_scan_state() == 1 {
                return;
            }
            st.set_scan_state(1);
            send(Job::ScanDevices);
        }
    });
    st.on_add_device({
        let osd_link = osd_link.clone();
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let send = send.clone();
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(spec) = devices::SUPPORTED.get(i.max(0) as usize) else { return };
            let st = ui.global::<AppState>();
            let key = devices::spec_key(spec);
            CFG_PINNED.with(|p| *p.borrow_mut() = key.clone());
            let mut c = cfg.borrow_mut();
            c.ui.pinned_device = key;
            osd_link.update(&c);
            st.set_device_name(spec.name.into());
            save(&c, t!(format!("Cihaz sabitlendi: {}", spec.name), format!("Device pinned: {}", spec.name)));
            drop(c);
            // re-mark the pinned row, then do the normal single read of that device
            st.set_scan_state(1);
            send(Job::ScanDevices);
            if !st.get_busy() {
                st.set_busy(true);
                send(Job::Refresh);
            }
        }
    });
    st.on_add_binding({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let weak = ui.as_weak();
        move |exe, profile| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let Some(exe) = config::normalize_exe(&exe) else {
                st.set_status_line(t!("Önce bir işlem adı girin", "Enter a process name first").into());
                return;
            };
            let profile = profile.clamp(0, PROFILE_COUNT as i32 - 1) as u8;
            let mut c = cfg.borrow_mut();
            c.bindings.retain(|b| b.exe != exe);
            c.bindings.push(config::Binding { exe: exe.clone(), profile });
            st.set_new_exe("".into());
            let shown = c.display_name_in(profile, i18n::get());
            save(&c, t!(format!("{exe} → {shown} olarak bağlandı"), format!("{exe} bound to {shown}")));
        }
    });
    st.on_remove_binding({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        move |i| {
            let mut c = cfg.borrow_mut();
            if i >= 0 && (i as usize) < c.bindings.len() {
                let b = c.bindings.remove(i as usize);
                save(&c, t!(format!("{} kaldırıldı", b.exe), format!("{} removed", b.exe)));
            }
        }
    });
    st.on_default_profile_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        move |i| {
            let mut c = cfg.borrow_mut();
            let i = i.clamp(0, PROFILE_COUNT as i32 - 1) as u8;
            if c.daemon.default_profile != i {
                c.daemon.default_profile = i;
                let shown = c.display_name_in(i, i18n::get());
                save(&c, t!(format!("Varsayılan (masaüstü) profil → {shown}"), format!("Default (desktop) profile → {shown}")));
            }
        }
    });
    st.on_theme_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        move |dark| {
            let mut c = cfg.borrow_mut();
            c.dark_mode = Some(dark);
            save(&c, t!(format!("Tema: {}", if dark { "koyu" } else { "açık" }), format!("Theme: {}", if dark { "dark" } else { "light" })));
        }
    });

    // ---- inline profile rename (UI thread, local file only) ----
    let rename_apply: Rc<dyn Fn(i32, String)> = {
        let osd_link = osd_link.clone();
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let names_model = names_model.clone();
        let tray_link = tray_link.clone();
        let weak = ui.as_weak();
        Rc::new(move |i, text| {
            let Some(ui) = weak.upgrade() else { return };
            let idx = i.clamp(0, PROFILE_COUNT as i32 - 1) as u8;
            let mut c = cfg.borrow_mut();
            let wanted = match config::clean_profile_name(&text) {
                Ok(w) => w,
                Err(e) => {
                    ui.global::<AppState>().set_status_line(t!(format!("Ad kaydedilmedi: {e}"), format!("Name NOT saved: {e}")).into());
                    return;
                }
            };
            if c.profile_name(idx) == wanted {
                return; // unchanged: do not rewrite the file
            }
            if let Err(e) = c.set_profile_name(idx, &text) {
                ui.global::<AppState>().set_status_line(t!(format!("Ad kaydedilmedi: {e}"), format!("Name NOT saved: {e}")).into());
                return;
            }
            names_model.set_row_data(idx as usize, c.display_name_in(idx, i18n::get()).into());
            tray_link.set_names((0..PROFILE_COUNT as u8).map(|i| c.display_name_in(i, i18n::get())).collect());
            osd_link.update(&c);
            save(&c, t!(format!("Profil {} yeniden adlandırıldı: {}", idx + 1, c.display_name_in(idx, i18n::get())), format!("Profile {} renamed: {}", idx + 1, c.display_name_in(idx, i18n::get()))));
        })
    };
    let rename_timers: Rc<RefCell<HashMap<i32, Timer>>> = Rc::new(RefCell::new(HashMap::new()));
    st.on_rename_profile({
        let apply = rename_apply.clone();
        let timers = rename_timers.clone();
        move |i, text, commit| {
            let text = text.to_string();
            if commit {
                timers.borrow_mut().remove(&i);
                apply(i, text);
            } else {
                // save shortly after typing stops, so each keystroke is not a file write
                let apply = apply.clone();
                timers.borrow_mut().entry(i).or_default().start(TimerMode::SingleShot, Duration::from_millis(700), move || apply(i, text.clone()));
            }
        }
    });
    // ---- language: persisted at once, applied live (no restart, no device traffic) ----
    let relocalize: Rc<dyn Fn()> = {
        let weak = ui.as_weak();
        let cfg = cfg.clone();
        let names_model = names_model.clone();
        let tray_link = tray_link.clone();
        let osd_link = osd_link.clone();
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = cfg.borrow();
            let lang = c.ui.language.resolve_system();
            i18n::set(lang);
            ui.global::<I18n>().set_is_tr(lang == i18n::Lang::Tr);
            let st = ui.global::<AppState>();
            st.set_language_index(c.ui.language.index());
            for i in 0..PROFILE_COUNT {
                names_model.set_row_data(i, c.display_name_in(i as u8, lang).into());
            }
            tray_link.set_names((0..PROFILE_COUNT as u8).map(|i| c.display_name_in(i, lang)).collect());
            osd_link.update(&c);
            apply_backdrop(&st, &c.ui);
            st.set_button_actions(button_actions_model());
            let tr = lang == i18n::Lang::Tr;
            if ["Henüz denetlenmedi", "Not checked yet"].contains(&st.get_update_status().as_str()) {
                st.set_update_status(t!("Henüz denetlenmedi", "Not checked yet").into());
            }
            // macro cards: titles + the state words of cards that were already read
            let cards = st.get_macro_slots();
            for i in 0..cards.row_count() {
                if let Some(mut row) = cards.row_data(i) {
                    row.title = t!(format!("Makro {}", i + 1), format!("Macro {}", i + 1)).into();
                    row.detail = relabel_macro_detail(row.detail.as_str(), tr).into();
                    cards.set_row_data(i, row);
                }
            }
            // everything derived from the last device snapshot is re-rendered from cache (no I/O)
            if let Some(snap) = DEVICE_STATE.with(|d| d.borrow().clone()) {
                let busy = st.get_busy();
                apply_snapshot(&ui, &snap);
                st.set_busy(busy);
            }
            drop(c);
            set_last_read(&ui, None);
            refresh_macro_editor(&ui);
        })
    };
    relocalize(); // initial pass: fills the Rust-built texts in the starting language
    st.on_language_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let relocalize = relocalize.clone();
        move |i| {
            let language = config::Language::from_index(i);
            {
                let mut c = cfg.borrow_mut();
                if c.ui.language == language {
                    return;
                }
                c.ui.language = language;
            }
            relocalize();
            let name = match language {
                config::Language::System => t!("Sistem", "System"),
                config::Language::Tr => "Türkçe",
                config::Language::En => "English",
            };
            save(&cfg.borrow(), t!(format!("Dil: {name}"), format!("Language: {name}")));
        }
    });
    // ---- autostart (the switch mirrors the .desktop file) ----
    st.set_app_version(env!("CARGO_PKG_VERSION").into());
    st.set_autostart(autostart::is_enabled());
    st.set_update_check_on_start(cfg.borrow().ui.update_check);
    st.on_sync_autostart({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_autostart(autostart::is_enabled());
            }
        }
    });
    st.on_autostart_changed({
        let weak = ui.as_weak();
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let res = match autostart::launch_target() {
                Some(exe) => autostart::set(on, &exe),
                None => Err(t!("çalışan dosyanın yolu bulunamadı", "could not find the running executable").to_string()),
            };
            // report what is really on disk, not what was asked for
            st.set_autostart(autostart::is_enabled());
            match res {
                Ok(_) => st.set_status_line(t!(format!("Sistemle başlat: {}", if on { "açık" } else { "kapalı" }), format!("Start with system: {}", if on { "on" } else { "off" })).into()),
                Err(e) => st.set_status_line(t!(format!("Sistemle başlat ayarlanamadı: {e}"), format!("Start with system could not be set: {e}")).into()),
            }
        }
    });
    // ---- updater (network only on click, or once at startup when enabled) ----
    let exe_path = updater::running_exe();
    st.on_update_check({
        let weak = ui.as_weak();
        let exe = exe_path.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                start_update_check(&ui, exe.clone(), false);
            }
        }
    });
    st.on_update_install({
        let weak = ui.as_weak();
        let exe = exe_path.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                start_update_install(&ui, exe.clone());
            }
        }
    });
    st.on_update_restart(|| {
        RESTART_AFTER_EXIT.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = slint::quit_event_loop();
    });
    st.on_update_check_on_start_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        move |on| {
            let mut c = cfg.borrow_mut();
            c.ui.update_check = on;
            save(&c, t!(format!("Açılışta güncelleme denetimi: {}", if on { "açık" } else { "kapalı" }), format!("Update check at startup: {}", if on { "on" } else { "off" })));
        }
    });
    if cfg.borrow().ui.update_check {
        start_update_check(&ui, exe_path.clone(), true); // the single optional startup check
    }

    st.on_close_to_tray_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        move |on| {
            let mut c = cfg.borrow_mut();
            c.ui.close_to_tray = on;
            save(&c, t!(format!("Tepsiye küçült: {}", if on { "açık" } else { "kapalı" }), format!("Minimize to tray: {}", if on { "on" } else { "off" })));
        }
    });

    st.on_osd_changed({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let osd_link = osd_link.clone();
        move |on| {
            let mut c = cfg.borrow_mut();
            c.ui.osd = on;
            osd_link.update(&c);
            save(&c, t!(format!("OSD bildirimleri: {}", if on { "açık" } else { "kapalı" }), format!("OSD notifications: {}", if on { "on" } else { "off" })));
        }
    });

    st.on_set_bg_mode({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = cfg.borrow_mut();
            c.ui.background = config::Background::from_index(i);
            apply_backdrop(&ui.global::<AppState>(), &c.ui);
            save(&c, t!("Arka plan", "Background").into());
        }
    });
    st.on_apply_bg_path({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let weak = ui.as_weak();
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = cfg.borrow_mut();
            c.ui.background = config::Background::Custom;
            c.ui.background_path = path.trim().to_string();
            apply_backdrop(&ui.global::<AppState>(), &c.ui);
            save(&c, t!("Özel arka plan", "Custom background").into());
        }
    });

    st.on_pick_bg_file({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            st.set_status_line(t!("Dosya seçici açıldı…", "File picker opened…").into());
            let current = st.get_bg_path().to_string();
            let weak = ui.as_weak();
            picker::pick(current, move |res| {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let st = ui.global::<AppState>();
                    match res {
                        Ok(picker::Picked::Path(p)) => {
                            st.set_bg_path(p.clone().into());
                            st.invoke_apply_bg_path(p.into());
                        }
                        Ok(picker::Picked::Cancelled) => st.set_status_line(t!("Dosya seçimi iptal edildi", "File selection cancelled").into()),
                        Err(e) => st.set_bg_note(e.clone().into()),
                    }
                });
            });
        }
    });
    st.on_scan_wallpapers({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            if st.get_wallpapers_busy() {
                return;
            }
            let dir = config::path().parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let dirs = backdrop::gallery_dirs(&dir);
            st.set_wallpaper_folders(dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join("\n").into());
            st.set_wallpapers_busy(true);
            let weak = ui.as_weak();
            // decode off the UI thread; only plain pixel data crosses back
            std::thread::spawn(move || {
                let tiles: Vec<(String, String, backdrop::Rgba)> = backdrop::scan_gallery(&dirs)
                    .into_iter()
                    .filter_map(|(name, path)| Some((name, path.display().to_string(), backdrop::thumbnail(&path)?)))
                    .collect();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let st = ui.global::<AppState>();
                    let vms: Vec<WallpaperVM> = tiles
                        .iter()
                        .map(|(name, path, px)| WallpaperVM { name: name.as_str().into(), path: path.as_str().into(), thumb: backdrop::rgba_to_image(px) })
                        .collect();
                    st.set_wallpapers(ModelRc::new(VecModel::from(vms)));
                    st.set_wallpapers_busy(false);
                });
            });
        }
    });
    st.on_set_mouse_color({
        let cfg = cfg.clone();
        let save = save_and_report.clone();
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = cfg.borrow_mut();
            c.ui.mouse_color = if i == 1 { config::MouseColor::White } else { config::MouseColor::Black };
            apply_mouse(&ui.global::<AppState>(), &c.ui);
            save(&c, t!("Fare rengi", "Mouse colour").into());
        }
    });

    // ---- macros: on-demand reads, editor draft, validated write, bind to button ----
    st.set_macro_slots(ModelRc::new(VecModel::from(
        (0..atk_hub_core::proto::MACRO_SLOTS as i32)
            .map(|i| MacroVM { index: i, title: t!(format!("Makro {}", i + 1), format!("Macro {}", i + 1)).into(), detail: t!("okunmadı", "not read").into(), filled: false })
            .collect::<Vec<_>>(),
    )));
    st.on_read_macros({
        let send = send.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            if st.get_busy() {
                return;
            }
            st.set_busy(true);
            send(Job::ReadMacros);
        }
    });
    st.on_macro_open({
        let send = send.clone();
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            if st.get_busy() || !(0..atk_hub_core::proto::MACRO_SLOTS as i32).contains(&i) {
                return;
            }
            st.set_busy(true);
            st.set_macro_clear_pending(false);
            send(Job::ReadMacroSlot(i as u8));
        }
    });
    st.on_macro_close({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            MACRO_DRAFT.with(|d| *d.borrow_mut() = MacroDraft { slot: None, events: Vec::new(), saved: Vec::new(), selected: None });
            let st = ui.global::<AppState>();
            st.set_macro_clear_pending(false);
            st.set_macro_report(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
            refresh_macro_editor(&ui);
        }
    });
    st.on_macro_add_event({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let built = build_macro_events(st.get_macro_kind_pick(), st.get_macro_edge_pick(), &st.get_macro_value(), &st.get_macro_delay());
            match built {
                Ok(evs) => {
                    let ok = MACRO_DRAFT.with(|d| {
                        let mut d = d.borrow_mut();
                        if d.events.len() + evs.len() > macros::MAX_EVENTS {
                            return false;
                        }
                        d.events.extend(evs);
                        d.selected = None;
                        true
                    });
                    if ok {
                        st.set_macro_value("".into());
                    } else {
                        st.set_status_line(t!(format!("Bir makroda en çok {} olay olabilir", macros::MAX_EVENTS), format!("A macro can hold at most {} events", macros::MAX_EVENTS)).into());
                    }
                    refresh_macro_editor(&ui);
                }
                Err(e) => st.set_status_line(t!(format!("Olay eklenemedi: {e}"), format!("Event could not be added: {e}")).into()),
            }
        }
    });
    st.on_macro_update_event({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let Some(i) = MACRO_DRAFT.with(|d| d.borrow().selected) else {
                st.set_status_line(t!("Önce listeden bir olay seçin", "Select an event from the list first").into());
                return;
            };
            let kind = st.get_macro_kind_pick();
            if kind != MACRO_KIND_WHEEL && st.get_macro_edge_pick() > 1 {
                st.set_status_line(t!("Güncellemek için 'Bas' veya 'Bırak' seçin (tek olay)", "To update, choose 'Press' or 'Release' (single event)").into());
                return;
            }
            match build_macro_events(kind, st.get_macro_edge_pick(), &st.get_macro_value(), &st.get_macro_delay()) {
                Ok(evs) => {
                    MACRO_DRAFT.with(|d| {
                        if let Some(slot) = d.borrow_mut().events.get_mut(i) {
                            *slot = evs[0];
                        }
                    });
                    refresh_macro_editor(&ui);
                }
                Err(e) => st.set_status_line(t!(format!("Olay güncellenemedi: {e}"), format!("Event could not be updated: {e}")).into()),
            }
        }
    });
    st.on_macro_select_event({
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let ev = MACRO_DRAFT.with(|d| {
                let mut d = d.borrow_mut();
                let ev = usize::try_from(i).ok().and_then(|i| d.events.get(i).copied());
                d.selected = ev.map(|_| i as usize);
                ev
            });
            if let Some(ev) = ev {
                match macro_form_of(&ev) {
                    Some((kind, edge, value)) => {
                        st.set_macro_kind_pick(kind);
                        if let Some(e) = edge {
                            st.set_macro_edge_pick(e);
                        }
                        st.set_macro_value(value.into());
                        st.set_macro_delay(ev.delay_ms.to_string().into());
                    }
                    None => st.set_status_line(t!("Bu olay formda düzenlenemez (bilinmeyen / güç olayı); silin", "This event cannot be edited in the form (unknown / power event); delete it").into()),
                }
            }
            refresh_macro_editor(&ui);
        }
    });
    st.on_macro_move_event({
        let weak = ui.as_weak();
        move |i, delta| {
            let Some(ui) = weak.upgrade() else { return };
            MACRO_DRAFT.with(|d| {
                let mut d = d.borrow_mut();
                let (a, b) = (i as i64, i as i64 + delta as i64);
                if a >= 0 && b >= 0 && (a as usize) < d.events.len() && (b as usize) < d.events.len() {
                    d.events.swap(a as usize, b as usize);
                    d.selected = Some(b as usize);
                }
            });
            refresh_macro_editor(&ui);
        }
    });
    st.on_macro_remove_event({
        let weak = ui.as_weak();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            MACRO_DRAFT.with(|d| {
                let mut d = d.borrow_mut();
                if i >= 0 && (i as usize) < d.events.len() {
                    d.events.remove(i as usize);
                    d.selected = None;
                }
            });
            refresh_macro_editor(&ui);
        }
    });
    st.on_macro_clear_events({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            MACRO_DRAFT.with(|d| {
                let mut d = d.borrow_mut();
                d.events.clear();
                d.selected = None;
            });
            refresh_macro_editor(&ui);
        }
    });
    // Kaydet / Yuvayı temizle: the command is validated here, then goes through the worker,
    // which is a dry-run preview without --enable-writes and write + read-back with it.
    let macro_send = {
        let send = send.clone();
        let weak = ui.as_weak();
        Rc::new(move |cmd: WriteCommand| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            if st.get_busy() {
                return;
            }
            let Some(snap) = DEVICE_STATE.with(|d| d.borrow().clone()) else {
                st.set_status_line(t!("Önce cihazı okuyun", "Read the device first").into());
                return;
            };
            if let Err(why) = cmd.static_guard(&snap) {
                st.set_status_line(t!(format!("Reddedildi: {why}"), format!("Rejected: {why}")).into());
                return;
            }
            st.set_busy(true);
            send(Job::Write(cmd));
        })
    };
    st.on_macro_save({
        let go = macro_send.clone();
        move || {
            if let Some((slot, events)) = MACRO_DRAFT.with(|d| {
                let d = d.borrow();
                d.slot.map(|s| (s, d.events.clone()))
            }) {
                go(WriteCommand::SetMacro { slot, events });
            }
        }
    });
    st.on_macro_clear_slot({
        let go = macro_send.clone();
        move || {
            if let Some(slot) = MACRO_DRAFT.with(|d| d.borrow().slot) {
                go(WriteCommand::ClearMacro { slot });
            }
        }
    });
    st.on_bind_macro({
        let d = debouncer.clone();
        let weak = ui.as_weak();
        move |button, macro_slot, mode| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let filled = st.get_macro_slots().row_data(macro_slot.max(0) as usize).is_some_and(|m| m.filled);
            if !filled {
                st.set_status_line(
                    t!(
                        format!("Makro {} boş ya da henüz okunmadı: önce Makro sayfasında okuyun veya yazın", macro_slot + 1),
                        format!("Macro {} is empty or not read yet: read or write it on the Macros page first", macro_slot + 1)
                    )
                    .into(),
                );
                return;
            }
            let Some(&mode) = usize::try_from(mode).ok().and_then(|m| MacroMode::ALL.get(m)) else { return };
            d.request(WriteCommand::BindMacro {
                button: button.clamp(0, BUTTON_COUNT as i32 - 1) as u8,
                macro_slot: macro_slot.clamp(0, atk_hub_core::proto::MACRO_SLOTS as i32 - 1) as u8,
                mode,
            });
        }
    });

    // ---- profile files and copy ----
    st.on_export_profile({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let Some(snap) = DEVICE_STATE.with(|d| d.borrow().clone()) else {
                st.set_status_line(t!("Önce cihazı okuyun", "Read the device first").into());
                return;
            };
            let msg = match export_profile(&snap, &st.get_profile_file_path(), st.get_profile_overwrite()) {
                Ok(p) => {
                    set_preview(&st, "", vec![], false);
                    t!(format!("Aktif profil {} dosyasına aktarıldı", p.display()), format!("Active profile exported to {}", p.display()))
                }
                Err(lines) => {
                    let first = lines.first().cloned().unwrap_or_default();
                    set_preview(&st, t!("Dışa aktarma başarısız", "Export failed"), lines, false);
                    t!(format!("Dışa aktarma başarısız: {first}"), format!("Export failed: {first}"))
                }
            };
            st.set_status_line(msg.into());
        }
    });
    st.on_load_profile_file({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let Some(snap) = DEVICE_STATE.with(|d| d.borrow().clone()) else {
                st.set_status_line(t!("Önce cihazı okuyun", "Read the device first").into());
                return;
            };
            match load_profile(&snap, &st.get_profile_file_path()) {
                Ok((p, title, lines, changes)) => {
                    LOADED_PROFILE.with(|l| *l.borrow_mut() = Some(p));
                    set_preview(&st, &title, lines, changes);
                    st.set_status_line(t!("Profil dosyası doğrulandı: önizlemeyi inceleyip uygulayın", "Profile file verified: review the preview, then apply").into());
                }
                Err(lines) => {
                    LOADED_PROFILE.with(|l| *l.borrow_mut() = None);
                    let first = lines.first().cloned().unwrap_or_default();
                    set_preview(&st, t!("İçe aktarma reddedildi: hiçbir şey değişmedi", "Import rejected: nothing changed"), lines, false);
                    st.set_status_line(t!(format!("İçe aktarma reddedildi: {first}"), format!("Import rejected: {first}")).into());
                }
            }
        }
    });
    st.on_clear_profile_preview({
        let weak = ui.as_weak();
        move || {
            LOADED_PROFILE.with(|l| *l.borrow_mut() = None);
            if let Some(ui) = weak.upgrade() {
                set_preview(&ui.global::<AppState>(), "", vec![], false);
            }
        }
    });
    st.on_apply_loaded_profile({
        let d = debouncer.clone();
        let weak = ui.as_weak();
        move || {
            let Some(p) = LOADED_PROFILE.with(|l| l.borrow().clone()) else { return };
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_profile_import_ready(false); // one click, one apply
            }
            d.request(WriteCommand::ApplyProfile(Box::new(p)));
        }
    });
    st.on_copy_profile({
        let d = debouncer.clone();
        let weak = ui.as_weak();
        move |target| {
            let Some(ui) = weak.upgrade() else { return };
            let st = ui.global::<AppState>();
            let Some(snap) = DEVICE_STATE.with(|d| d.borrow().clone()) else {
                st.set_status_line(t!("Önce cihazı okuyun", "Read the device first").into());
                return;
            };
            match ProfileSettings::from_snapshot(&snap) {
                Ok(p) => d.request(WriteCommand::CopyToProfile { target: target.clamp(0, 255) as u8, settings: Box::new(p) }),
                Err(lines) => {
                    let first = lines.first().cloned().unwrap_or_default();
                    set_preview(&st, t!("Bu profil kopyalanamıyor", "This profile cannot be copied"), lines, false);
                    st.set_status_line(t!(format!("Kopyalanamadı: {first}"), format!("Could not copy: {first}")).into());
                }
            }
        }
    });

    // ---- one read at startup; after that, only on request (no timer) ----
    st.set_busy(true);
    send(Job::Refresh);

    // The tray keeps the event loop alive after the window is hidden, so run
    // until quit explicitly (the close handler / tray "Quit" call quit_event_loop).
    if !start_hidden {
        ui.show()?;
        tester.ensure(&ui); // only for --page 8
    }
    slint::run_event_loop_until_quit()?;
    tester.stop();
    persist_window(&ui, &cfg);
    if let Some(h) = hotplug {
        h.shutdown();
    }
    tray_link.shutdown();
    if RESTART_AFTER_EXIT.load(std::sync::atomic::Ordering::SeqCst) {
        if let Some(exe) = exe_path {
            // relaunch the updated binary with the same options, but with the window visible
            let keep: Vec<String> = std::env::args().skip(1).filter(|a| a != "--tray" && a != "--minimized").collect();
            if let Err(e) = std::process::Command::new(&exe).args(keep).spawn() {
                eprintln!("atk-hub-linux: restart failed ({}): {e}", exe.display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_tone() {
        assert_eq!(classify_status("Reddedildi: x"), 2);
        assert_eq!(classify_status("YAZMA DOĞRULANAMADI: x"), 2);
        assert_eq!(classify_status("Deneme: DPI kaydedildi, fareye hiçbir şey gönderilmedi"), 3);
        assert_eq!(classify_status("Yazıldı ve geri okumayla DOĞRULANDI: DPI"), 1);
        assert_eq!(classify_status("Cihaz okunuyor…"), 0);
    }

    #[test]
    fn status_tone_english() {
        assert_eq!(classify_status("Rejected: x"), 2);
        assert_eq!(classify_status("WRITE COULD NOT BE VERIFIED: x"), 2);
        assert_eq!(classify_status("Nothing was written: x"), 2);
        assert_eq!(classify_status("Not applied: x"), 2);
        assert_eq!(classify_status("Name NOT saved: x"), 2);
        assert_eq!(classify_status("Configuration could not be loaded (x); using defaults"), 2);
        assert_eq!(classify_status("Dry run: DPI recorded, nothing was sent to the mouse"), 3);
        assert_eq!(classify_status("Same dry run already recorded (nothing changes on the device)"), 3);
        assert_eq!(classify_status("Written and VERIFIED by read-back: DPI"), 1);
        assert_eq!(classify_status("Language: English · saved to /x"), 1);
        assert_eq!(classify_status("Reading the device…"), 0);
    }

    #[test]
    fn labels_and_macro_cards_follow_the_language() {
        i18n::set_test_lang(i18n::Lang::En);
        assert_eq!(cmd_label(&WriteCommand::SetReportRate(500)), "polling rate 500 Hz");
        assert_eq!(cmd_label(&WriteCommand::SetProfile(1)), "profile 2");
        assert_eq!(cmd_label(&WriteCommand::SetMotionSync(true)), "Motion Sync on");
        assert_eq!(cmd_label(&WriteCommand::ClearMacro { slot: 2 }), "clear macro slot 3");
        i18n::set_test_lang(i18n::Lang::Tr);
        assert_eq!(cmd_label(&WriteCommand::SetReportRate(500)), "raporlama hızı 500 Hz");
        assert_eq!(cmd_label(&WriteCommand::SetMotionSync(false)), "Motion Sync kapalı");
        // macro card words convert both ways
        assert_eq!(relabel_macro_detail("3 olay", false), "3 events");
        assert_eq!(relabel_macro_detail("3 events", true), "3 olay");
        assert_eq!(relabel_macro_detail("Boş (sayaç 0xFF)", false), "Empty (counter 0xFF)");
        assert_eq!(relabel_macro_detail("Empty", true), "Boş");
        assert_eq!(relabel_macro_detail("2 olay · sağlama hatalı", false), "2 events · bad checksum");
        assert_eq!(relabel_macro_detail("okunamadı", false), "unreadable");
    }

    #[test]
    fn hex_parse_and_format() {
        assert_eq!(parse_hex("#E53935"), Some((0xE5, 0x39, 0x35)));
        assert_eq!(parse_hex("e53935"), Some((0xE5, 0x39, 0x35)));
        assert_eq!(parse_hex(" #000000 "), Some((0, 0, 0)));
        assert_eq!(parse_hex("#E5393"), None);
        assert_eq!(parse_hex("#E539351"), None);
        assert_eq!(parse_hex("#GG0000"), None);
        assert_eq!(hex_of(1, 2, 255), "#0102FF");
        for p in COLOR_PRESETS {
            let (r, g, b) = parse_hex(p).unwrap();
            assert_eq!(hex_of(r, g, b), p);
        }
    }
}

#[cfg(test)]
mod profile_file_tests {
    use super::*;

    fn demo_snapshot() -> Snapshot {
        let mut b = DemoBackend::new(false);
        b.read_snapshot().unwrap()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("atk-hub-linux-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[test]
    fn export_then_load_roundtrip_and_overwrite_protection() {
        let snap = demo_snapshot();
        let path = tmp("a.toml");
        let _ = std::fs::remove_file(&path);
        let p = path.display().to_string();
        assert_eq!(export_profile(&snap, &p, false).unwrap(), path);
        let again = export_profile(&snap, &p, false).unwrap_err();
        assert!(again[0].contains("zaten var"), "{again:?}");
        assert!(export_profile(&snap, &p, true).is_ok());
        let (loaded, title, lines, changes) = load_profile(&snap, &p).unwrap();
        assert_eq!(loaded, ProfileSettings::from_snapshot(&snap).unwrap());
        assert!(lines.is_empty() && !changes, "same profile: nothing to apply ({title})");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn load_previews_changes_and_rejects_bad_files() {
        let snap = demo_snapshot();
        let path = tmp("b.toml");
        let text = ProfileSettings::from_snapshot(&snap).unwrap().to_file(None).to_toml().unwrap();
        std::fs::write(&path, text.replace("report_rate_hz = 1000", "report_rate_hz = 500")).unwrap();
        let (_, title, lines, changes) = load_profile(&snap, &path.display().to_string()).unwrap();
        assert!(changes && lines.len() == 1 && lines[0].contains("1000 Hz → 500 Hz"), "{lines:?}");
        assert!(title.contains("1 ayarı") && title.contains("1 EEPROM blok"), "{title}");
        std::fs::write(&path, text.replace("left = \"left\"", "left = \"right\"")).unwrap();
        let e = load_profile(&snap, &path.display().to_string()).unwrap_err();
        assert!(e.iter().any(|l| l.contains("Sol Tık")), "{e:?}");
        assert!(load_profile(&snap, "/nonexistent/none.toml").is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn tilde_expansion() {
        assert_eq!(expand_path("/a/b"), PathBuf::from("/a/b"));
        if let Some(h) = std::env::var_os("HOME") {
            assert_eq!(expand_path("~/x.toml"), PathBuf::from(h).join("x.toml"));
        }
    }
}

#[cfg(test)]
mod nav_history_tests {
    use super::NavHistory;

    #[test]
    fn push_and_back_forward() {
        let mut h = NavHistory::new(7);
        assert!(!h.can_back() && !h.can_forward());
        h.visit(0);
        h.visit(4);
        assert!(h.can_back() && !h.can_forward());
        assert_eq!(h.go_back(), Some(0));
        assert_eq!(h.go_back(), Some(7));
        assert_eq!(h.go_back(), None);
        assert!(h.can_forward());
        assert_eq!(h.go_forward(), Some(0));
        assert_eq!(h.go_forward(), Some(4));
        assert_eq!(h.go_forward(), None);
        assert_eq!(h.current, 4);
    }

    #[test]
    fn duplicate_is_ignored() {
        let mut h = NavHistory::new(7);
        h.visit(7);
        h.visit(0);
        h.visit(0);
        assert_eq!(h.back, vec![7]);
        // the page-changed echo after a Back must not push anything
        assert_eq!(h.go_back(), Some(7));
        h.visit(7);
        assert!(h.back.is_empty());
        assert_eq!(h.forward, vec![0]);
    }

    #[test]
    fn new_navigation_clears_forward() {
        let mut h = NavHistory::new(7);
        h.visit(0);
        h.visit(1);
        assert_eq!(h.go_back(), Some(0));
        assert!(h.can_forward());
        h.visit(2);
        assert!(!h.can_forward());
        assert_eq!(h.go_back(), Some(0));
        assert_eq!(h.go_forward(), Some(2));
    }
}
