//! Interface language (Turkish / English), switchable at run time.
//!
//! * Slint side: every visible literal goes through `I18n.t("türkçe", "english")`
//!   (see `state.slint`); flipping `I18n.is-tr` re-evaluates all of them at once.
//! * Rust side: [`t!`] picks one of two literals (or `format!` results) for the active
//!   [`Lang`], which lives in a process-wide atomic so the HID worker thread, the tray
//!   thread and the updater can all read it without plumbing.
//!
//! Nothing here touches the device, the config file or any timer.

pub use atk_hub_config::Lang;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

static TURKISH: AtomicBool = AtomicBool::new(true);

pub fn set(lang: Lang) {
    TURKISH.store(lang == Lang::Tr, Ordering::Relaxed);
}

pub fn get() -> Lang {
    if is_tr() {
        Lang::Tr
    } else {
        Lang::En
    }
}

pub fn is_tr() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_LANG.with(|o| o.get()) {
        return v;
    }
    TURKISH.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// Per-test-thread override, so language-dependent tests never race each other.
    static TEST_LANG: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn set_test_lang(lang: Lang) {
    TEST_LANG.with(|o| o.set(Some(lang == Lang::Tr)));
}

/// `t!(turkish, english)`: evaluates only the branch of the active language, so
/// both arms can be `format!(..)` calls.
macro_rules! t {
    ($tr:expr, $en:expr) => {
        if $crate::i18n::is_tr() {
            $tr
        } else {
            $en
        }
    };
}
pub(crate) use t;

/// Turkish -> English phrasebook for text that comes out of `atk-hub-core` (button names,
/// action labels, macro event descriptions). The core crate stays Turkish-only and
/// untouched; this is applied on display only. Longest phrases first.
const CORE_EN: &[(&str, &str)] = &[
    ("varsayılan: Sol tık", "default: Left click"),
    ("varsayılan: Sağ tık", "default: Right click"),
    ("varsayılan: Orta tık", "default: Middle click"),
    ("varsayılan: Geri", "default: Back"),
    ("varsayılan: İleri", "default: Forward"),
    ("varsayılan: DPI döngüsü", "default: DPI cycle"),
    ("Orta (tekerlek)", "Middle (wheel)"),
    ("Yan 1", "Side 1"),
    ("Yan 2", "Side 2"),
    ("DPI tuşu", "DPI button"),
    ("Devre dışı", "Disabled"),
    ("Sol tık", "Left click"),
    ("Sağ tık", "Right click"),
    ("Orta tık", "Middle click"),
    ("DPI döngüsü", "DPI cycle"),
    ("Bilinmeyen sınıf", "Unknown class"),
    ("Yatay kaydırma", "Horizontal scroll"),
    ("Firepower tuşu", "Firepower button"),
    ("Klavye kısayolu", "Keyboard shortcut"),
    ("Raporlama hızı", "Polling rate"),
    ("Profil geçişi", "Profile switch"),
    ("DPI kilidi", "DPI lock"),
    ("Fare tuşu", "Mouse button"),
    ("Sonraki basışa kadar tekrarla", "Repeat until next press"),
    ("Herhangi bir tuşa kadar tekrarla", "Repeat until any key"),
    ("Bırakınca dur", "Stop on release"),
    ("Güç tuşu (yazılamaz)", "Power button (cannot be written)"),
    ("Tekerlek yukarı", "Wheel up"),
    ("Tekerlek aşağı", "Wheel down"),
    ("Tekerlek dur", "Wheel stop"),
    ("Tekerlek", "Wheel"),
    ("Bilinmeyen olay (durum", "Unknown event (state"),
    ("salt okunur, DOĞRULANMADI", "read-only, UNCONFIRMED"),
    ("sağlama baytı hatalı", "bad checksum byte"),
    ("(sınıf ", "(class "),
    ("Medya: ", "Media: "),
    ("Fare sağ", "Mouse right"),
    ("Fare sol", "Mouse left"),
    ("Fare orta", "Mouse middle"),
    ("Fare geri", "Mouse back"),
    ("Fare ileri", "Mouse forward"),
    ("Makro ", "Macro "),
    ("Bırak", "Release"),
    ("Bas", "Press"),
    ("Geri", "Back"),
    ("İleri", "Forward"),
    ("Sol", "Left"),
    ("Sağ", "Right"),
];

/// Display text that originates in `atk-hub-core`: unchanged in Turkish, phrasebook-translated in
/// English. Unknown phrases pass through untouched.
pub fn core_text(s: &str) -> Cow<'_, str> {
    if is_tr() {
        return Cow::Borrowed(s);
    }
    translate_core_en(s)
}

fn translate_core_en(s: &str) -> Cow<'_, str> {
    // whole-string and " · "-part matches first; only then loose substrings
    let part = |p: &str| -> Option<&'static str> { CORE_EN.iter().find(|(tr, _)| *tr == p).map(|(_, en)| *en) };
    if let Some(en) = part(s) {
        return Cow::Borrowed(en);
    }
    let mut out = s.to_string();
    for (tr, en) in CORE_EN {
        if tr.len() > 3 && out.contains(tr) {
            out = out.replace(tr, en);
        }
    }
    // short tokens (Bas / Bırak / Sol ...) only as whole " · "-separated parts
    let parts: Vec<String> = out.split(" · ").map(|p| part(p).map_or_else(|| p.to_string(), str::to_string)).collect();
    let out = parts.join(" · ");
    if out == s {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_phrasebook_translates_known_text_and_passes_unknown_through() {
        assert_eq!(translate_core_en("Sol"), "Left");
        assert_eq!(translate_core_en("Orta (tekerlek)"), "Middle (wheel)");
        assert_eq!(translate_core_en("Bas · A"), "Press · A");
        assert_eq!(translate_core_en("Bırak · Fare sağ"), "Release · Mouse right");
        assert_eq!(translate_core_en("Makro 3 · Bırakınca dur"), "Macro 3 · Stop on release");
        assert_eq!(translate_core_en("Klavye kısayolu (sınıf 5, v1 1, v2 2) · salt okunur, DOĞRULANMADI"), "Keyboard shortcut (class 5, v1 1, v2 2) · read-only, UNCONFIRMED");
        assert_eq!(translate_core_en("DPI +"), "DPI +");
        assert_eq!(translate_core_en("Bambaşka bir şey"), "Bambaşka bir şey", "short tokens are not substring-replaced");
    }
}
