//! /proc scanning and binding matching (std only).

use atk_hub_config::Binding;
use std::fs;
use std::os::unix::fs::MetadataExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    /// /proc/<pid>/comm (kernel truncates to 15 bytes)
    pub comm: String,
    /// first element of /proc/<pid>/cmdline ("" for kernel threads / zombies)
    pub argv0: String,
    /// process start time in clock ticks since boot (/proc/<pid>/stat field 22)
    pub start: u64,
}

/// Owner uid of this process (from /proc/self), so only the user's own
/// processes are considered.
pub fn own_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn start_time(stat: &str) -> Option<u64> {
    // "pid (comm with spaces) S ppid ..." -> fields after the last ')'; starttime is field 22 overall,
    // i.e. index 19 counting from the state field.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Snapshot of running processes owned by `uid` (all when None). Processes
/// that vanish mid-scan are skipped silently.
pub fn scan(uid: Option<u32>) -> Vec<Proc> {
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let dir = e.path();
        if let Some(u) = uid {
            match fs::metadata(&dir) {
                Ok(m) if m.uid() == u => {}
                _ => continue,
            }
        }
        let Ok(comm) = fs::read_to_string(dir.join("comm")) else { continue };
        let argv0 = fs::read(dir.join("cmdline"))
            .ok()
            .and_then(|b| b.split(|&c| c == 0).next().map(|a| String::from_utf8_lossy(a).into_owned()))
            .unwrap_or_default();
        let start = fs::read_to_string(dir.join("stat")).ok().and_then(|s| start_time(&s)).unwrap_or(0);
        out.push(Proc { pid, comm: comm.trim_end_matches('\n').to_string(), argv0, start });
    }
    out
}

/// Basename (Unix or Windows path), without a trailing ".exe", lowercased.
fn norm(s: &str) -> String {
    let base = s.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let base = if base.len() > 4 && base[base.len() - 4..].eq_ignore_ascii_case(".exe") { &base[..base.len() - 4] } else { base };
    base.to_ascii_lowercase()
}

/// Does process `p` run the bound program `exe`?
///
/// * argv[0] basename equals the name (covers long names, native games and
///   Wine/Proton "Z:\...\eurotrucks2.exe")
/// * comm equals the name, or is its 15-byte kernel-truncated prefix
pub fn matches(exe: &str, p: &Proc) -> bool {
    let want = norm(exe);
    if want.is_empty() {
        return false;
    }
    if !p.argv0.is_empty() && norm(&p.argv0) == want {
        return true;
    }
    let comm = norm(&p.comm);
    if comm == want {
        return true;
    }
    // comm is truncated to 15 bytes ("TASK_COMM_LEN - 1")
    p.comm.len() == 15 && {
        let raw_want = exe.trim().rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
        raw_want.len() > 15 && raw_want.starts_with(&p.comm.to_ascii_lowercase())
    }
}

/// The running bound process that decides the profile: the most recently
/// started one (ties: config order). Returns (binding, process).
pub fn pick<'a>(bindings: &'a [Binding], procs: &'a [Proc]) -> Option<(&'a Binding, &'a Proc)> {
    let mut best: Option<(&Binding, &Proc)> = None;
    for p in procs {
        if let Some(b) = bindings.iter().find(|b| matches(&b.exe, p)) {
            let newer = match best {
                None => true,
                Some((_, bp)) => (p.start, p.pid) > (bp.start, bp.pid),
            };
            if newer {
                best = Some((b, p));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, comm: &str, argv0: &str, start: u64) -> Proc {
        Proc { pid, comm: comm.into(), argv0: argv0.into(), start }
    }
    fn b(exe: &str, profile: u8) -> Binding {
        Binding { exe: exe.into(), profile }
    }

    #[test]
    fn matching_rules() {
        assert!(matches("cs2", &p(1, "cs2", "/home/u/.steam/steamapps/common/cs2/game/bin/linuxsteamrt64/cs2", 0)));
        assert!(matches("eurotrucks2", &p(1, "eurotrucks2.exe", r"Z:\steam\ets2\bin\win_x64\eurotrucks2.exe", 0)));
        assert!(matches("eurotrucks2", &p(1, "eurotrucks2", "./eurotrucks2", 0)));
        assert!(matches("EuroTrucks2.exe", &p(1, "eurotrucks2.exe", "", 0)));
        // 15-byte kernel truncation of comm, no usable argv0
        assert!(matches("verylongprogramname", &p(1, "verylongprogram", "", 0)));
        assert!(!matches("verylongprogramname", &p(1, "verylong", "", 0)));
        // no substring false positives
        assert!(!matches("cs2", &p(1, "cs2-launcher", "/usr/bin/cs2-launcher", 0)));
        assert!(!matches("cs2", &p(1, "bash", "/bin/bash", 0)));
        assert!(!matches("", &p(1, "", "", 0)));
    }

    #[test]
    fn newest_bound_process_wins() {
        let binds = [b("cs2", 1), b("eurotrucks2", 2)];
        let procs = [p(10, "bash", "/bin/bash", 5), p(20, "cs2", "cs2", 100), p(30, "eurotrucks2", "eurotrucks2", 200)];
        assert_eq!(pick(&binds, &procs).map(|(b, p)| (b.profile, p.pid)), Some((2, 30)));
        assert_eq!(pick(&binds, &procs[..2]).map(|(b, _)| b.profile), Some(1));
        assert!(pick(&binds, &procs[..1]).is_none());
        assert!(pick(&[], &procs).is_none());
    }

    #[test]
    fn stat_start_time_handles_spaces_in_comm() {
        let stat = "1234 (my (weird) app) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
        assert_eq!(start_time(stat), Some(987654));
    }

    #[test]
    fn scan_sees_this_process() {
        let me = std::process::id();
        let procs = scan(own_uid());
        let mine = procs.iter().find(|p| p.pid == me).expect("own pid in /proc scan");
        assert!(!mine.comm.is_empty());
        assert!(mine.start > 0);
        assert!(matches(&mine.comm, mine));
    }
}
