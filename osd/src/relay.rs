//! One OSD per user session: the panel, the daemon and `--test-osd` are separate processes, so
//! whoever has the overlay up takes the others' cards and updates it instead of a second one
//! opening on top. Exists only while an OSD is visible; nothing listens in between.

use crate::{runtime_dir, Card, Kind};
use std::fs::File;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Turn {
    /// Show the card; others hand theirs to this relay meanwhile.
    Ours(Relay),
    /// Another process has the OSD up and has taken the card.
    HandedOver,
}

/// Inactive (`None`) without a private runtime directory: each process then shows its own.
pub struct Relay(Option<Owner>);

struct Owner {
    socket: UnixDatagram,
    path: PathBuf,
    /// Held (flock) while the OSD is up; the kernel drops it if the process dies.
    _lock: File,
}

pub fn claim(card: &Card) -> Turn {
    match runtime_dir() {
        Some(dir) => claim_in(&dir, card),
        None => Turn::Ours(Relay(None)),
    }
}

fn claim_in(dir: &Path, card: &Card) -> Turn {
    let path = dir.join("osd.sock");
    // a few short retries cover the moment between the owner's lock and its socket
    for _ in 0..10 {
        let Ok(lock) = File::create(dir.join("osd.lock")) else { break };
        if lock.try_lock().is_ok() {
            let _ = std::fs::remove_file(&path); // left by a process that died
            let Ok(socket) = UnixDatagram::bind(&path) else { break };
            if socket.set_nonblocking(true).is_err() {
                break;
            }
            return Turn::Ours(Relay(Some(Owner { socket, path, _lock: lock })));
        }
        let sent = UnixDatagram::unbound().and_then(|s| {
            s.set_nonblocking(true)?;
            s.send_to(&encode(card), &path)
        });
        if sent.is_ok() {
            return Turn::HandedOver;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Turn::Ours(Relay(None))
}

impl Relay {
    /// A card another process handed over, if any.
    pub fn take(&self) -> Option<Card> {
        let owner = self.0.as_ref()?;
        let mut buf = [0u8; 4096];
        loop {
            let n = owner.socket.recv(&mut buf).ok()?;
            if let Some(card) = decode(&buf[..n]) {
                return Some(card);
            }
        }
    }

    /// Stop taking cards. Returns the last one that arrived too late to be shown.
    pub fn close(self) -> Option<Card> {
        // unlink first: whatever was sent before is in the queue, nothing can follow
        let _ = std::fs::remove_file(&self.0.as_ref()?.path);
        std::iter::from_fn(|| self.take()).last()
    }
}

fn encode(card: &Card) -> Vec<u8> {
    // bounded, so a card always fits the receiver's buffer
    let line = |s: &str| s.chars().filter(|c| !c.is_control()).take(400).collect::<String>();
    format!("{}\n{}\n{}", card.kind.index(), line(&card.title), line(&card.body)).into_bytes()
}

fn decode(data: &[u8]) -> Option<Card> {
    let mut parts = std::str::from_utf8(data).ok()?.splitn(3, '\n');
    let kind = Kind::from_index(parts.next()?.parse().ok()?)?;
    Some(Card { kind, title: parts.next()?.into(), body: parts.next()?.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(title: &str) -> Card {
        Card { kind: Kind::AutoProfile, title: title.into(), body: "VXE · cs2 algılandı".into() }
    }

    #[test]
    fn a_second_claim_hands_its_card_to_the_first() {
        let dir = std::env::temp_dir().join(format!("atk-osd-relay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("osd.sock"), "stale").unwrap();
        let Turn::Ours(relay) = claim_in(&dir, &card("a")) else { panic!("nobody else is showing") };
        assert_eq!(relay.take(), None);
        assert!(matches!(claim_in(&dir, &card("b")), Turn::HandedOver));
        assert_eq!(relay.take(), Some(card("b")));
        // sent just before closing: not lost
        assert!(matches!(claim_in(&dir, &card("c")), Turn::HandedOver));
        assert_eq!(relay.close(), Some(card("c")));
        assert!(matches!(claim_in(&dir, &card("d")), Turn::Ours(Relay(Some(_)))), "free again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nonsense_is_ignored() {
        assert_eq!(decode(b"9\na\nb"), None);
        assert_eq!(decode(b"\xff\xfe"), None);
        assert_eq!(decode(b"1\nonly a title"), None);
        let long = Card { title: "ğ".repeat(9000), body: "ğ".repeat(9000), ..card("") };
        assert!(encode(&long).len() < 4096);
    }
}
