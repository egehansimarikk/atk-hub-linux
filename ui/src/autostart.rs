//! XDG autostart entry (`~/.config/autostart/atk-hub-linux.desktop`).
//!
//! The toggle in the UI mirrors whether that file exists; nothing is cached.
//! The entry launches the panel with `--tray`, so a login starts it silently
//! in the system tray (it falls back to showing the window when no tray icon
//! can be created). No device access happens here.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub const ENTRY_NAME: &str = "atk-hub-linux.desktop";

/// `$XDG_CONFIG_HOME/autostart/<entry>`, else `$HOME/.config/autostart/<entry>`.
pub fn entry_path_in(xdg_config_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let base = match xdg_config_home {
        Some(x) if x.is_absolute() => x.to_path_buf(),
        _ => home?.join(".config"),
    };
    Some(base.join("autostart").join(ENTRY_NAME))
}

pub fn entry_path() -> Option<PathBuf> {
    let x = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let h = std::env::var_os("HOME").map(PathBuf::from);
    entry_path_in(x.as_deref(), h.as_deref())
}

pub fn is_enabled() -> bool {
    entry_path().is_some_and(|p| p.is_file())
}

/// Quote one Exec argument per the Desktop Entry spec.
fn exec_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                o.push('\\');
                o.push(c);
            }
            '%' => o.push_str("%%"),
            _ => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn desktop_contents(exe: &Path) -> String {
    let exe = exe.to_string_lossy();
    // The keyfile escape layer doubles backslashes inside Exec before the quoting layer applies.
    let exec = format!("{} --tray", exec_quote(&exe).replace('\\', "\\\\"));
    format!(
        "[Desktop Entry]\nType=Application\nName=ATK Hub Linux\nGenericName=Fare ayarları\n\
         Comment=VXE R1 SE+ için Linux kontrol paneli (sistem tepsisinde başlar)\n\
         Exec={exec}\nIcon=atk-hub-linux\nTerminal=false\nCategories=Settings;HardwareSettings;\n\
         StartupWMClass=atk-hub-linux\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Create the entry atomically (temp file + rename).
pub fn enable_at(path: &Path, exe: &Path) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| crate::i18n::t!("autostart dizini belirlenemedi", "could not determine the autostart directory").to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{ENTRY_NAME}.{}.tmp", std::process::id()));
    let res = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(desktop_contents(exe).as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

pub fn disable_at(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// What the entry should launch: the AppImage file itself (the mounted binary path is temporary),
/// else the running executable.
pub fn launch_target() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_file()).or_else(crate::updater::running_exe)
}

/// Set the autostart state; returns the state actually found on disk afterwards.
pub fn set(on: bool, exe: &Path) -> Result<bool, String> {
    let path = entry_path().ok_or_else(|| crate::i18n::t!("HOME / XDG_CONFIG_HOME tanımlı değil", "HOME / XDG_CONFIG_HOME is not set").to_string())?;
    if on {
        enable_at(&path, exe)?;
    } else {
        disable_at(&path)?;
    }
    Ok(path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("atk-autostart-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn path_follows_xdg_config_home() {
        let p = entry_path_in(Some(Path::new("/x/cfg")), Some(Path::new("/home/u"))).unwrap();
        assert_eq!(p, Path::new("/x/cfg/autostart/atk-hub-linux.desktop"));
        let p = entry_path_in(None, Some(Path::new("/home/u"))).unwrap();
        assert_eq!(p, Path::new("/home/u/.config/autostart/atk-hub-linux.desktop"));
        // a relative XDG_CONFIG_HOME is invalid per the spec and ignored
        let p = entry_path_in(Some(Path::new("rel")), Some(Path::new("/home/u"))).unwrap();
        assert_eq!(p, Path::new("/home/u/.config/autostart/atk-hub-linux.desktop"));
        assert!(entry_path_in(None, None).is_none());
    }

    #[test]
    fn exec_line_is_quoted_and_has_tray_flag() {
        let c = desktop_contents(Path::new("/home/u/my apps/atk-hub-linux"));
        assert!(c.contains("Exec=\"/home/u/my apps/atk-hub-linux\" --tray\n"), "{c}");
        let c = desktop_contents(Path::new("/o/a$b"));
        assert!(c.contains("Exec=\"/o/a\\\\$b\" --tray"), "{c}");
    }

    #[test]
    fn enable_disable_roundtrip_matches_file_existence() {
        let d = tmpdir("rt");
        let p = d.join("autostart").join(ENTRY_NAME);
        assert!(!p.exists());
        enable_at(&p, Path::new("/bin/true")).unwrap();
        assert!(p.is_file());
        enable_at(&p, Path::new("/bin/true")).unwrap(); // idempotent
        disable_at(&p).unwrap();
        assert!(!p.exists());
        disable_at(&p).unwrap(); // already gone is fine
        assert_eq!(fs::read_dir(p.parent().unwrap()).unwrap().count(), 0, "no temp files left");
        let _ = fs::remove_dir_all(d);
    }
}
