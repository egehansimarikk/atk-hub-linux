//! Delivers cards from one sleeping thread: the glass overlay first, then
//! `org.freedesktop.Notifications`, then the caller's fallback.

use crate::overlay::Overlay;
use crate::relay::{self, Turn};
use crate::{render, runtime_dir, Card, Kind};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use zbus::blocking::{connection, Connection};
use zbus::zvariant::Value;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// Name of the desktop entry and themed icon.
const APP_ID: &str = "atk-hub-linux";
/// A stuck notification service must not hold back the fallback for long.
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

fn shown_for(kind: Kind) -> Duration {
    match kind {
        Kind::Battery => Duration::from_secs(7),
        _ => Duration::from_millis(2500),
    }
}

/// Handle to the sender thread. Showing a card never blocks the caller.
pub struct Notifier {
    tx: Sender<Card>,
    thread: Option<JoinHandle<()>>,
}

impl Notifier {
    /// `fallback(card, reason)` runs on the sender thread when neither the overlay nor the
    /// desktop's notification service can show the card.
    pub fn new(fallback: impl FnMut(&Card, &str) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("atk-osd".into()).spawn(move || run(rx, fallback)).ok();
        Self { tx, thread }
    }

    pub fn show(&self, card: Card) {
        let _ = self.tx.send(card);
    }

    /// For showing cards from another thread.
    pub fn handle(&self) -> Handle {
        Handle(self.tx.clone())
    }

    /// Deliver what is queued, wait until it has been shown, then stop (for processes about to
    /// exit). Every [`Handle`] must be gone by then.
    pub fn finish(self) {
        let Self { tx, thread } = self;
        drop(tx);
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}

/// Shows cards through the [`Notifier`] it came from.
#[derive(Clone)]
pub struct Handle(Sender<Card>);

impl Handle {
    pub fn show(&self, card: Card) {
        let _ = self.0.send(card);
    }
}

fn run(rx: Receiver<Card>, mut fallback: impl FnMut(&Card, &str)) {
    let mut overlay = Overlay::default();
    let mut service = Client::default();
    let mut reported = false;
    while let Ok(card) = rx.recv() {
        let mut pending = Some(card);
        while let Some(card) = pending.take() {
            let relay = match relay::claim(&card) {
                Turn::Ours(relay) => relay,
                Turn::HandedOver => break,
            };
            if let Err(no_overlay) = overlay.show(&card, || rx.try_recv().ok().or_else(|| relay.take())) {
                if !std::mem::replace(&mut reported, true) {
                    eprintln!("atk-hub-osd: glass overlay unavailable ({no_overlay}); using desktop notifications");
                }
                if let Err(e) = service.send(&card) {
                    fallback(&card, &e.to_string());
                }
            }
            pending = relay.close();
        }
    }
}

#[derive(Default)]
struct Client {
    /// Kept open between cards: GNOME Shell removes an app's notifications when its sender
    /// leaves the bus. An idle connection sleeps on its socket.
    conn: Option<Connection>,
    /// Last DPI / profile card, replaced in place while it is still up so quick changes update
    /// one card instead of stacking. The battery card stands on its own.
    last: Option<(u32, Instant)>,
}

impl Client {
    fn send(&mut self, card: &Card) -> zbus::Result<()> {
        let reused = self.conn.is_some();
        match self.try_send(card) {
            // the session bus may have been restarted since the last card
            Err(zbus::Error::InputOutput(e)) if reused && e.kind() != std::io::ErrorKind::TimedOut => {
                self.conn = None;
                self.try_send(card)
            }
            r => r,
        }
    }

    fn try_send(&mut self, card: &Card) -> zbus::Result<()> {
        let conn = match &self.conn {
            Some(c) => c.clone(),
            None => self.conn.insert(connection::Builder::session()?.method_timeout(CALL_TIMEOUT).build()?).clone(),
        };
        let stacks = card.kind == Kind::Battery;
        let shown = shown_for(card.kind);
        let replaces = self.last.filter(|(_, at)| !stacks && at.elapsed() < shown).map_or(0, |(id, _)| id);
        let icon = icon_uri(card.kind);
        let id: u32 = conn
            .call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &notify_args(card, replaces, icon.as_deref(), shown))?
            .body()
            .deserialize()?;
        if !stacks {
            self.last = Some((id, Instant::now()));
        }
        Ok(())
    }
}

type NotifyArgs<'a> = (&'a str, u32, &'a str, &'a str, String, &'a [&'a str], HashMap<&'a str, Value<'a>>, i32);

/// app name, replaces id, icon, summary, body, actions, hints, timeout: D-Bus `susssasa{sv}i`.
fn notify_args<'a>(card: &'a Card, replaces: u32, icon: Option<&'a str>, shown: Duration) -> NotifyArgs<'a> {
    let mut hints: HashMap<&str, Value<'_>> = HashMap::from([
        ("desktop-entry", APP_ID.into()),
        ("category", "device".into()),
        ("urgency", 1u8.into()),
        ("transient", true.into()), // an OSD, not something to keep in the history
    ]);
    if let Some(uri) = icon {
        hints.insert("image-path", uri.into());
    }
    ("ATK Hub", replaces, APP_ID, &card.title, escape(&card.body), &[], hints, shown.as_millis() as i32)
}

/// Bodies may be parsed as markup, and profile / process names are free text. Titles are plain text.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Badge for `kind` as a file URI, written to the per-user runtime directory (tmpfs). `None`
/// (no runtime directory) leaves the installed application icon.
fn icon_uri(kind: Kind) -> Option<String> {
    let name = match kind {
        Kind::Battery => "osd-battery.svg",
        Kind::Dpi => "osd-dpi.svg",
        Kind::Profile => "osd-profile.svg",
        Kind::AutoProfile => "osd-auto.svg",
    };
    let svg = render::icon_svg(kind);
    let dir = runtime_dir()?;
    let file = dir.join(name);
    if std::fs::read_to_string(&file).ok().as_deref() != Some(svg) {
        // write-then-rename: the panel and the daemon share these files
        let tmp = dir.join(format!("{name}.{}", std::process::id()));
        std::fs::write(&tmp, svg).ok()?;
        std::fs::rename(&tmp, &file).ok()?;
    }
    Some(format!("file://{}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::DynamicType;

    #[test]
    fn arguments_match_the_notify_signature() {
        let card = Card { kind: Kind::Dpi, title: "1600 DPI".into(), body: "VXE".into() };
        let args = notify_args(&card, 7, Some("file:///x.svg"), shown_for(card.kind));
        assert_eq!(args.signature().to_string(), "(susssasa{sv}i)");
        assert_eq!((args.1, args.3, args.7), (7, "1600 DPI", 2500));
        assert!(args.6.contains_key("image-path"));
    }

    #[test]
    fn free_text_cannot_inject_markup() {
        assert_eq!(escape("a<b>&c"), "a&lt;b&gt;&amp;c");
    }
}
