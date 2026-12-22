//! Button slots (PROTOCOL.md §6). Six slots at 0x60 + 4*n, each stored as
//! `[keyClass, value1, value2, crc]`.
//!
//! Macro bindings (`[6, slot, mode]`) are written through
//! `WriteCommand::BindMacro`, not through [`ButtonAction`].
//!
//! Only encodings that §6.2 confirms are *writable* through [`ButtonAction`]: disabled (class 0), the
//! five standard mouse buttons (class 1) and DPI cycle / plus / minus (class 2).
//! Every other class (horizontal scroll, firepower, **keyboard shortcuts**,
//! macros, profile switch, …) is decoded read-only and shown as such: the slot
//! bytes for class 5 do not say which shortcut area they point at, and §6.3
//! leaves the two-write layout and key-code table unspecified, so keyboard
//! shortcuts stay **UNCONFIRMED** and are never written.

use crate::decode::KeySlot;

pub const BUTTON_COUNT: usize = 6;

/// Wire order of the slots (PROTOCOL.md §6.1). "Side 1/2" keep the bundle's
/// own names; the factory defaults are Back (v1 = 8) and Forward (v1 = 16).
pub const SLOT_NAMES: [&str; BUTTON_COUNT] = ["Sol", "Sağ", "Orta (tekerlek)", "Yan 1", "Yan 2", "DPI tuşu"];
pub const SLOT_DEFAULTS: [&str; BUTTON_COUNT] = [
    "varsayılan: Sol tık",
    "varsayılan: Sağ tık",
    "varsayılan: Orta tık",
    "varsayılan: Geri (v1 = 8)",
    "varsayılan: İleri (v1 = 16)",
    "varsayılan: DPI döngüsü",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    pub fn code(self) -> u8 {
        match self {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
            MouseButton::Back => 8,
            MouseButton::Forward => 16,
        }
    }
    pub fn from_code(v: u8) -> Option<Self> {
        Some(match v {
            1 => MouseButton::Left,
            2 => MouseButton::Right,
            4 => MouseButton::Middle,
            8 => MouseButton::Back,
            16 => MouseButton::Forward,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiButton {
    Cycle,
    Plus,
    Minus,
}

impl DpiButton {
    pub fn code(self) -> u8 {
        match self {
            DpiButton::Cycle => 1,
            DpiButton::Plus => 2,
            DpiButton::Minus => 3,
        }
    }
}

/// An action this crate can both decode and write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonAction {
    Disabled,
    Mouse(MouseButton),
    Dpi(DpiButton),
}

impl ButtonAction {
    /// Every assignable action, in the order the UI lists them.
    pub const ASSIGNABLE: [ButtonAction; 9] = [
        ButtonAction::Mouse(MouseButton::Left),
        ButtonAction::Mouse(MouseButton::Right),
        ButtonAction::Mouse(MouseButton::Middle),
        ButtonAction::Mouse(MouseButton::Back),
        ButtonAction::Mouse(MouseButton::Forward),
        ButtonAction::Dpi(DpiButton::Cycle),
        ButtonAction::Dpi(DpiButton::Plus),
        ButtonAction::Dpi(DpiButton::Minus),
        ButtonAction::Disabled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ButtonAction::Disabled => "Devre dışı",
            ButtonAction::Mouse(MouseButton::Left) => "Sol tık",
            ButtonAction::Mouse(MouseButton::Right) => "Sağ tık",
            ButtonAction::Mouse(MouseButton::Middle) => "Orta tık",
            ButtonAction::Mouse(MouseButton::Back) => "Geri",
            ButtonAction::Mouse(MouseButton::Forward) => "İleri",
            ButtonAction::Dpi(DpiButton::Cycle) => "DPI döngüsü",
            ButtonAction::Dpi(DpiButton::Plus) => "DPI +",
            ButtonAction::Dpi(DpiButton::Minus) => "DPI −",
        }
    }

    /// `[class, v1, v2]` as stored. Disabled is class 0 with zero values (§6.2
    /// also lists "Mouse v1 = 0" as disable; both decode as Disabled, and
    /// which one the firmware prefers is UNCONFIRMED, so we write class 0).
    pub fn to_raw(self) -> [u8; 3] {
        match self {
            ButtonAction::Disabled => [0, 0, 0],
            ButtonAction::Mouse(b) => [1, b.code(), 0],
            ButtonAction::Dpi(d) => [2, d.code(), 0],
        }
    }

    /// The slot as four bytes with its check byte.
    pub fn to_bytes(self) -> [u8; 4] {
        let [c, a, b] = self.to_raw();
        [c, a, b, crate::proto::triple_crc(c, a, b)]
    }

    /// Decode `[class, v1, v2]`; `None` for anything this crate does not write.
    pub fn from_raw(class: u8, v1: u8, v2: u8) -> Option<Self> {
        Some(match (class, v1, v2) {
            (0, 0, 0) | (1, 0, 0) => ButtonAction::Disabled,
            (1, v, 0) => ButtonAction::Mouse(MouseButton::from_code(v)?),
            (2, 1, 0) => ButtonAction::Dpi(DpiButton::Cycle),
            (2, 2, 0) => ButtonAction::Dpi(DpiButton::Plus),
            (2, 3, 0) => ButtonAction::Dpi(DpiButton::Minus),
            _ => return None,
        })
    }

    /// Stable identifier used in profile files.
    pub fn id(self) -> &'static str {
        match self {
            ButtonAction::Disabled => "disabled",
            ButtonAction::Mouse(MouseButton::Left) => "left",
            ButtonAction::Mouse(MouseButton::Right) => "right",
            ButtonAction::Mouse(MouseButton::Middle) => "middle",
            ButtonAction::Mouse(MouseButton::Back) => "back",
            ButtonAction::Mouse(MouseButton::Forward) => "forward",
            ButtonAction::Dpi(DpiButton::Cycle) => "dpi_cycle",
            ButtonAction::Dpi(DpiButton::Plus) => "dpi_plus",
            ButtonAction::Dpi(DpiButton::Minus) => "dpi_minus",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ASSIGNABLE.into_iter().find(|a| a.id() == id)
    }

    /// Position in [`Self::ASSIGNABLE`].
    pub fn assignable_index(self) -> usize {
        Self::ASSIGNABLE.iter().position(|a| *a == self).expect("every action is assignable")
    }
}

/// `keyClass` names (§6.2).
pub fn class_name(class: u8) -> &'static str {
    match class {
        0 => "Devre dışı",
        1 => "Fare tuşu",
        2 => "DPI",
        3 => "Yatay kaydırma",
        4 => "Firepower tuşu",
        5 => "Klavye kısayolu",
        6 => "Makro",
        7 => "Raporlama hızı",
        8 => "Chandeliers",
        9 => "Profil geçişi",
        10 => "DPI kilidi",
        11 => "Tekerlek",
        12 => "Turn around",
        _ => "Bilinmeyen sınıf",
    }
}

/// Human description of a slot, including slots this crate will not write.
pub fn describe(slot: &KeySlot) -> String {
    match ButtonAction::from_raw(slot.class, slot.v1, slot.v2) {
        Some(a) => a.label().to_string(),
        // macro binding (§6.4): written by BindMacro, shown here
        None if slot.class == 6 => {
            format!("Makro {} · {}", slot.v1 as u32 + 1, crate::macros::MacroMode::label_of_code(slot.v2))
        }
        None => format!("{} (sınıf {}, v1 {}, v2 {}) · salt okunur, DOĞRULANMADI", class_name(slot.class), slot.class, slot.v1, slot.v2),
    }
}

/// Refuse a change that would leave no button able to left-click.
///
/// `slots` is the current state of all six slots. Only slots whose check byte
/// is valid count as "mapped to Left Click": an unreadable slot is not evidence.
/// The rule: if, today, some slot is Left, then after replacing slot `idx`
/// with `new` some slot must still be Left.
pub fn left_click_guard(slots: &[Option<KeySlot>; BUTTON_COUNT], idx: usize, new: ButtonAction) -> Result<(), String> {
    let is_left = |s: &Option<KeySlot>| {
        s.is_some_and(|s| s.crc_ok && ButtonAction::from_raw(s.class, s.v1, s.v2) == Some(ButtonAction::Mouse(MouseButton::Left)))
    };
    let had_left = slots.iter().any(is_left);
    let has_left_after = slots.iter().enumerate().any(|(i, s)| if i == idx { new == ButtonAction::Mouse(MouseButton::Left) } else { is_left(s) });
    if had_left && !has_left_after {
        return Err(format!(
            "Sol Tık kaldırılamaz: {} yuvası ona atanmış tek tuş. Önce Sol Tık'ı başka bir tuşa atayın.",
            SLOT_NAMES[idx]
        ));
    }
    Ok(())
}
