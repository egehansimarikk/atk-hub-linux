//! atk-hub-daemon: switches the VXE R1 SE+ onboard profile while a bound Linux
//! process runs, and back to the default (desktop) profile when none does.
//!
//! * Bindings come from the panel's config.toml (hot-reloaded on change).
//! * Process detection polls /proc/<pid>/{comm,cmdline} of the user's own
//!   processes; no device I/O happens unless the wanted profile changes.
//! * Writes are dry-run unless `--enable-writes` or `daemon.enable_writes`.
//!   Live writes use atk-hub-core's validated SetCurrentConfig + read-back.
//! * A verified switch is announced on the OSD unless `ui.osd = false`.

mod procs;
mod switcher;

use atk_hub_config::Config;
use atk_hub_osd::{Card, Notifier};
use atk_hub_core::{DeviceBackend, ReadOnlyBackend, ReadWriteBackend};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};
use switcher::Switcher;

const USAGE: &str = "\
atk-hub-daemon - auto profile switcher for the VXE R1 SE+ (dongle 373B:1085)

USAGE:
    atk-hub-daemon [--enable-writes | --dry-run] [--config PATH] [--device /dev/hidrawN]
                [--interval-ms N] [--once]

OPTIONS:
    --enable-writes   send real SetCurrentConfig (0x0F) writes (overrides config)
    --dry-run         never write, only log what would happen (overrides config)
                      (neither flag: daemon.enable_writes from config, default false)
    --config PATH     settings file (default ~/.config/atk-hub-linux/config.toml)
    --device PATH     force a hidraw node instead of auto-discovery
    --interval-ms N   /proc poll interval (default: daemon.poll_interval_ms or 1500)
    --once            evaluate once (scan, decide, at most one switch attempt) and exit
    -h, --help        show this help
";

#[derive(Default)]
struct Args {
    writes: Option<bool>,
    config: Option<PathBuf>,
    device: Option<PathBuf>,
    interval_ms: Option<u64>,
    once: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--enable-writes" => a.writes = Some(true),
            "--dry-run" => a.writes = Some(false),
            "--config" => a.config = Some(it.next().ok_or("--config needs a path")?.into()),
            "--device" => a.device = Some(it.next().ok_or("--device needs a path")?.into()),
            "--interval-ms" => {
                let v = it.next().ok_or("--interval-ms needs a number")?;
                a.interval_ms = Some(v.parse().map_err(|_| format!("bad interval: {v}"))?);
            }
            "--once" => a.once = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    Ok(a)
}

/// Detects config edits (including the panel's write-then-rename saves) by
/// polling mtime + size; cheap enough to do every cycle.
struct ConfigWatch {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
}

impl ConfigWatch {
    fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
        let m = std::fs::metadata(path).ok()?;
        Some((m.modified().ok()?, m.len()))
    }
    fn changed(&mut self) -> bool {
        let now = Self::stamp_of(&self.path);
        if now != self.stamp {
            self.stamp = now;
            true
        } else {
            false
        }
    }
}

fn make_backend(writes: bool, device: &Option<PathBuf>) -> Box<dyn DeviceBackend> {
    if writes {
        Box::new(ReadWriteBackend::new(device.clone()).lean())
    } else {
        Box::new(ReadOnlyBackend::new(device.clone()).lean())
    }
}

/// Mouse name on the OSD (both supported connections are the same mouse).
const DEVICE_NAME: &str = "VXE R1SE+";

/// "2" or `2 "CS2"` when the panel gave profile 2 a custom name (logs only).
fn profile_label(cfg: &Config, i: u8) -> String {
    match cfg.profile_name(i) {
        Some(n) => format!("{} {n:?}", i + 1),
        None => (i + 1).to_string(),
    }
}

fn describe_config(cfg: &Config) -> Vec<String> {
    let (binds, warns) = cfg.valid_bindings();
    let mut out = vec![format!(
        "{} binding(s){}; default profile {}",
        binds.len(),
        if binds.is_empty() {
            String::new()
        } else {
            format!(
                " [{}]",
                binds.iter().map(|b| format!("{} -> {}", b.exe, profile_label(cfg, b.profile))).collect::<Vec<_>>().join(", ")
            )
        },
        profile_label(cfg, cfg.default_profile())
    )];
    out.extend(warns.into_iter().map(|w| format!("warning: {w}")));
    out
}

fn log(msg: impl AsRef<str>) {
    // journald adds timestamps for the systemd unit
    println!("atk-hub-daemon: {}", msg.as_ref());
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(64);
        }
    };
    let cfg_path = args.config.clone().unwrap_or_else(atk_hub_config::path);
    let mut watch = ConfigWatch { path: cfg_path.clone(), stamp: ConfigWatch::stamp_of(&cfg_path) };
    let mut cfg = match atk_hub_config::load_from(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            log(format!("config error, using defaults until fixed: {e}"));
            Config::default()
        }
    };
    let writes_for = |cfg: &Config| args.writes.unwrap_or(cfg.daemon.enable_writes);
    let mut sw = Switcher::new(make_backend(writes_for(&cfg), &args.device));

    log(format!(
        "started; config {}; mode {}",
        cfg_path.display(),
        if sw.writes_enabled() { "LIVE writes" } else { "dry run (no writes)" }
    ));
    for l in describe_config(&cfg) {
        log(l);
    }

    // sleeps until a card is queued; the overlay (or D-Bus) connection is opened for the card
    let notifier = Notifier::new(|card, why| log(format!("OSD not shown ({why}): {}", card.title)));
    let uid = procs::own_uid();
    let mut last_pick: Option<(String, u32)> = None;
    let mut first = true;

    loop {
        // ---- hot reload ----
        if watch.changed() {
            match atk_hub_config::load_from(&cfg_path) {
                Ok(new) => {
                    if new != cfg {
                        log("config reloaded");
                        for l in describe_config(&new) {
                            log(l);
                        }
                        if writes_for(&new) != writes_for(&cfg) {
                            sw.replace_backend(make_backend(writes_for(&new), &args.device));
                            log(format!("mode now {}", if sw.writes_enabled() { "LIVE writes" } else { "dry run" }));
                        }
                        cfg = new;
                    }
                }
                Err(e) => log(format!("config reload failed, keeping previous settings: {e}")),
            }
        }

        // ---- decide ----
        let (binds, _) = cfg.valid_bindings();
        let running = if binds.is_empty() { Vec::new() } else { procs::scan(uid) };
        let picked = procs::pick(&binds, &running);
        let desired = picked.map(|(b, _)| b.profile).unwrap_or_else(|| cfg.default_profile());
        // log per binding change, not per pid (games often spawn same-named helpers)
        let ident = picked.map(|(b, _)| (b.exe.clone(), b.profile as u32));
        if ident != last_pick || first {
            match picked {
                Some((b, p)) => log(format!("{} running (pid {}, comm {:?}) -> profile {}", b.exe, p.pid, p.comm, profile_label(&cfg, b.profile))),
                None => log(format!("no bound process running -> default profile {}", profile_label(&cfg, desired))),
            }
            last_pick = ident;
            first = false;
        }
        sw.set_target(desired);
        for l in sw.tick(Instant::now()) {
            log(l);
        }
        if let Some(p) = sw.take_switched().filter(|_| cfg.ui.osd) {
            let lang = cfg.ui.language.resolve_system();
            let app = picked.map(|(b, _)| b.exe.as_str());
            notifier.show(Card::auto_profile(lang, DEVICE_NAME, &cfg.display_name_in(p, lang), app));
        }

        if args.once {
            notifier.finish(); // deliver before exiting
            return ExitCode::SUCCESS;
        }
        let interval = args.interval_ms.unwrap_or(cfg.daemon.poll_interval_ms).clamp(250, 10_000);
        std::thread::sleep(Duration::from_millis(interval));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_watch_detects_rewrite() {
        let dir = std::env::temp_dir().join(format!("atk-hub-daemon-test-{}", std::process::id()));
        let p = dir.join("config.toml");
        let mut w = ConfigWatch { path: p.clone(), stamp: ConfigWatch::stamp_of(&p) };
        assert!(!w.changed(), "missing file stays missing");
        let mut c = Config::default();
        atk_hub_config::save_to(&c, &p).unwrap();
        assert!(w.changed());
        assert!(!w.changed());
        c.bindings.push(atk_hub_config::Binding { exe: "cs2".into(), profile: 1 });
        atk_hub_config::save_to(&c, &p).unwrap(); // size changes even within one mtime tick
        assert!(w.changed());
        std::fs::remove_file(&p).unwrap();
        assert!(w.changed(), "deletion is a change");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn logs_show_custom_profile_names() {
        let mut c = Config::default();
        c.bindings.push(atk_hub_config::Binding { exe: "cs2".into(), profile: 1 });
        assert!(describe_config(&c)[0].contains("cs2 -> 2;") || describe_config(&c)[0].contains("cs2 -> 2]"));
        c.set_profile_name(1, "CS2").unwrap();
        c.set_profile_name(0, "Desktop").unwrap();
        let line = describe_config(&c).remove(0);
        assert!(line.contains("cs2 -> 2 \"CS2\"") && line.contains("default profile 1 \"Desktop\""), "{line}");
    }
}
