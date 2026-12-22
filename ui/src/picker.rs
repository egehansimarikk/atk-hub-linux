//! Native file picker for the wallpaper (no extra crates): `kdialog` on KDE,
//! `zenity` elsewhere, with the other as fallback. The dialog runs on its own
//! thread so the UI never blocks; no device I/O is involved.

use std::path::Path;
use std::process::Command;

const GLOBS: [&str; 4] = ["*.png", "*.jpg", "*.jpeg", "*.webp"];

/// Outcome of the dialog.
#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    Path(String),
    Cancelled,
}

/// Dialog tools in the order they should be tried.
pub fn tool_order(desktop: &str) -> [&'static str; 2] {
    if desktop.to_ascii_uppercase().contains("KDE") {
        ["kdialog", "zenity"]
    } else {
        ["zenity", "kdialog"]
    }
}

/// Command-line arguments for `tool` (image filter, start directory).
pub fn args(tool: &str, start: &str) -> Vec<String> {
    let both: Vec<String> = GLOBS.iter().flat_map(|g| [g.to_string(), g.to_uppercase()]).collect();
    let filter = both.join(" ");
    let title = crate::i18n::t!("Arka plan görseli seç", "Choose a background image");
    let images = crate::i18n::t!("Görseller", "Images");
    match tool {
        "kdialog" => vec!["--title".into(), title.into(), "--getopenfilename".into(), start.into(), format!("{filter}|{images}")],
        _ => vec![
            "--file-selection".into(),
            format!("--title={title}"),
            format!("--filename={start}"),
            format!("--file-filter={images} | {filter}"),
        ],
    }
}

fn start_dir(current: &str) -> String {
    let p = Path::new(current.trim());
    if let Some(parent) = p.parent().filter(|d| !current.trim().is_empty() && d.is_dir()) {
        return format!("{}/", parent.display());
    }
    match std::env::var("HOME") {
        Ok(h) if Path::new(&h).join("Pictures").is_dir() => format!("{h}/Pictures/"),
        Ok(h) => format!("{h}/"),
        Err(_) => "/".into(),
    }
}

/// Blocking: run the dialog. `Err` = no dialog tool could be started.
pub fn pick_blocking(current: &str) -> Result<Picked, String> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let start = start_dir(current);
    for tool in tool_order(&desktop) {
        match Command::new(tool).args(args(tool, &start)).output() {
            Ok(out) if out.status.success() => {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok(if path.is_empty() { Picked::Cancelled } else { Picked::Path(path) });
            }
            Ok(_) => return Ok(Picked::Cancelled), // user closed the dialog
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(crate::i18n::t!(format!("{tool} başlatılamadı: {e}"), format!("could not start {tool}: {e}"))),
        }
    }
    Err(crate::i18n::t!("Dosya seçici bulunamadı (kdialog veya zenity kurun); yolu elle yazabilirsiniz", "No file picker found (install kdialog or zenity); you can type the path by hand").into())
}

/// Run the dialog on a thread and hand the result to `done`.
pub fn pick(current: String, done: impl FnOnce(Result<Picked, String>) + Send + 'static) {
    std::thread::spawn(move || done(pick_blocking(&current)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kde_prefers_kdialog() {
        assert_eq!(tool_order("KDE"), ["kdialog", "zenity"]);
        assert_eq!(tool_order("GNOME"), ["zenity", "kdialog"]);
        assert_eq!(tool_order(""), ["zenity", "kdialog"]);
    }

    #[test]
    fn both_tools_get_the_image_filters() {
        for tool in ["kdialog", "zenity"] {
            let a = args(tool, "/home/u/Pictures/").join(" ");
            for ext in ["*.png", "*.jpg", "*.jpeg", "*.webp"] {
                assert!(a.contains(ext), "{tool}: {ext} missing in {a}");
            }
            assert!(a.contains("/home/u/Pictures/"));
        }
    }
}
