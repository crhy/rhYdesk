//! Key and mouse-button mapping to X11 keysyms and button numbers.
//!
//! Adapted from RustDesk `libs/enigo/src/linux/xdo.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf (AGPL-3.0): the button numbers
//! (Left=1 .. Forward=9), the scroll click semantics and the key set. The
//! keysym values are the X11 constants from keysymdef.h, verified against the
//! pinned commit's API.
//!
//! `Char` keys follow the X11 Unicode keysym convention: code points below
//! U+0100 keep their code point as keysym; higher ones map to
//! `0x01000000 + code_point`. Uppercase letters are typed by holding Shift
//! and sending the lowercase keysym (the keysym-correct XTEST way, what
//! xdotool/RustDesk do); [`needs_shift_wrap`] says when.

/// A keyboard key, keysym-correct on X11.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A single character (typed with the current layout; uppercase wraps Shift).
    Char(char),
    Alt,
    Backspace,
    CapsLock,
    Control,
    Delete,
    DownArrow,
    End,
    Escape,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Home,
    Insert,
    LeftArrow,
    /// The "super"/"windows"/"command" key.
    Meta,
    NumLock,
    PageDown,
    PageUp,
    Print,
    Return,
    RightArrow,
    Shift,
    Space,
    Tab,
    UpArrow,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadSubtract,
    NumpadMultiply,
    NumpadDivide,
    NumpadDecimal,
    NumpadEnter,
}

impl Key {
    /// The X11 keysym value for this key.
    pub fn keysym(self) -> u64 {
        match self {
            Key::Char(c) => {
                let cp = u32::from(c);
                if cp < 0x0100 {
                    u64::from(cp)
                } else {
                    0x0100_0000 + u64::from(cp)
                }
            }
            Key::Alt => 0xffe9,
            Key::Backspace => 0xff08,
            Key::CapsLock => 0xffe5,
            Key::Control => 0xffe3,
            Key::Delete => 0xffff,
            Key::DownArrow => 0xff54,
            Key::End => 0xff57,
            Key::Escape => 0xff1b,
            Key::F1 => 0xffbe,
            Key::F2 => 0xffbf,
            Key::F3 => 0xffc0,
            Key::F4 => 0xffc1,
            Key::F5 => 0xffc2,
            Key::F6 => 0xffc3,
            Key::F7 => 0xffc4,
            Key::F8 => 0xffc5,
            Key::F9 => 0xffc6,
            Key::F10 => 0xffc7,
            Key::F11 => 0xffc8,
            Key::F12 => 0xffc9,
            Key::Home => 0xff50,
            Key::Insert => 0xff63,
            Key::LeftArrow => 0xff51,
            Key::Meta => 0xffeb,
            Key::NumLock => 0xff7f,
            Key::PageDown => 0xff56,
            Key::PageUp => 0xff55,
            Key::Print => 0xff61,
            Key::Return => 0xff0d,
            Key::RightArrow => 0xff53,
            Key::Shift => 0xffe1,
            Key::Space => 0x0020,
            Key::Tab => 0xff09,
            Key::UpArrow => 0xff52,
            Key::Numpad0 => 0xffb0,
            Key::Numpad1 => 0xffb1,
            Key::Numpad2 => 0xffb2,
            Key::Numpad3 => 0xffb3,
            Key::Numpad4 => 0xffb4,
            Key::Numpad5 => 0xffb5,
            Key::Numpad6 => 0xffb6,
            Key::Numpad7 => 0xffb7,
            Key::Numpad8 => 0xffb8,
            Key::Numpad9 => 0xffb9,
            Key::NumpadAdd => 0xffab,
            Key::NumpadSubtract => 0xffad,
            Key::NumpadMultiply => 0xffaa,
            Key::NumpadDivide => 0xffaf,
            Key::NumpadDecimal => 0xffae,
            Key::NumpadEnter => 0xff8d,
        }
    }

    /// True when this key must be typed by holding Shift: an uppercase letter
    /// is sent as Shift + the lowercase keysym, never as the uppercase keysym
    /// alone (XTEST sends keycodes, and the server applies modifier state).
    pub fn needs_shift_wrap(self) -> bool {
        match self {
            Key::Char(c) => c.is_uppercase(),
            _ => false,
        }
    }

    /// The keysym actually sent for this key: the lowercase keysym for an
    /// uppercase letter (Shift is held around it), otherwise the key's keysym.
    pub fn sent_keysym(self) -> u64 {
        match self {
            Key::Char(c) if c.is_uppercase() => {
                let lower = c.to_lowercase().next().unwrap_or(c);
                u32::from(lower) as u64
            }
            other => other.keysym(),
        }
    }
}

/// The left-Shift keysym used for the uppercase wrap and modifier masks.
pub const SHIFT_KEYSYM: u64 = 0xffe1;

/// Modifier mask bits, as the X server reports them in event state
/// (from the RustDesk enigo xdo.rs comment block).
pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_LOCK: u32 = 1 << 1;
pub const MOD_CONTROL: u32 = 1 << 2;
pub const MOD_ALT: u32 = 1 << 3;
pub const MOD_NUMLOCK: u32 = 1 << 4;
pub const MOD_META: u32 = 1 << 6;

/// A mouse button the session can press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

impl MouseButton {
    /// The X11 button number (adapted from RustDesk enigo xdo.rs).
    pub fn number(self) -> u32 {
        match self {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 3,
            MouseButton::Back => 8,
            MouseButton::Forward => 9,
        }
    }
}

/// Scroll buttons (X11 wheel buttons), internal to the scroll semantics
/// adapted from RustDesk enigo xdo.rs.
pub(crate) const SCROLL_UP: u32 = 4;
pub(crate) const SCROLL_DOWN: u32 = 5;
pub(crate) const SCROLL_LEFT: u32 = 6;
pub(crate) const SCROLL_RIGHT: u32 = 7;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_chars_keep_their_code_point_as_keysym() {
        assert_eq!(Key::Char('a').keysym(), 0x61);
        assert_eq!(Key::Char('Z').keysym(), 0x5a);
        assert_eq!(Key::Char('1').keysym(), 0x31);
        assert_eq!(Key::Char('!').keysym(), 0x21);
        assert_eq!(Key::Char(' ').keysym(), 0x20);
    }

    #[test]
    fn latin1_chars_keep_their_code_point_as_keysym() {
        assert_eq!(Key::Char('é').keysym(), 0xe9);
        assert_eq!(Key::Char('ÿ').keysym(), 0xff);
    }

    #[test]
    fn chars_above_latin1_use_the_unicode_keysym_form() {
        assert_eq!(Key::Char('€').keysym(), 0x0100_0000 + 0x20ac);
        assert_eq!(Key::Char('\u{4e2d}').keysym(), 0x0100_0000 + 0x4e2d);
    }

    #[test]
    fn named_keys_have_their_x11_keysym_values() {
        let cases: [(Key, u64); 24] = [
            (Key::Backspace, 0xff08),
            (Key::Tab, 0xff09),
            (Key::Return, 0xff0d),
            (Key::Escape, 0xff1b),
            (Key::Delete, 0xffff),
            (Key::Home, 0xff50),
            (Key::LeftArrow, 0xff51),
            (Key::UpArrow, 0xff52),
            (Key::RightArrow, 0xff53),
            (Key::DownArrow, 0xff54),
            (Key::PageUp, 0xff55),
            (Key::PageDown, 0xff56),
            (Key::End, 0xff57),
            (Key::Print, 0xff61),
            (Key::Insert, 0xff63),
            (Key::NumLock, 0xff7f),
            (Key::NumpadEnter, 0xff8d),
            (Key::Shift, 0xffe1),
            (Key::Control, 0xffe3),
            (Key::CapsLock, 0xffe5),
            (Key::Alt, 0xffe9),
            (Key::Meta, 0xffeb),
            (Key::Space, 0x0020),
            (Key::Numpad0, 0xffb0),
        ];
        for (key, expected) in cases {
            assert_eq!(key.keysym(), expected, "{key:?}");
        }
    }

    #[test]
    fn function_keys_run_from_f1_to_f12() {
        let fkeys = [
            Key::F1,
            Key::F2,
            Key::F3,
            Key::F4,
            Key::F5,
            Key::F6,
            Key::F7,
            Key::F8,
            Key::F9,
            Key::F10,
            Key::F11,
            Key::F12,
        ];
        for (i, key) in fkeys.iter().enumerate() {
            assert_eq!(key.keysym(), 0xffbe + i as u64, "{key:?}");
        }
    }

    #[test]
    fn numpad_keys_have_their_keysym_values() {
        assert_eq!(Key::Numpad9.keysym(), 0xffb9);
        assert_eq!(Key::NumpadMultiply.keysym(), 0xffaa);
        assert_eq!(Key::NumpadAdd.keysym(), 0xffab);
        assert_eq!(Key::NumpadSubtract.keysym(), 0xffad);
        assert_eq!(Key::NumpadDecimal.keysym(), 0xffae);
        assert_eq!(Key::NumpadDivide.keysym(), 0xffaf);
    }

    #[test]
    fn only_uppercase_letters_need_the_shift_wrap() {
        assert!(Key::Char('A').needs_shift_wrap());
        assert!(!Key::Char('a').needs_shift_wrap());
        assert!(!Key::Char('1').needs_shift_wrap());
        assert!(!Key::Shift.needs_shift_wrap());
        assert!(!Key::Char('€').needs_shift_wrap());
    }

    #[test]
    fn sent_keysym_for_uppercase_is_the_lowercase_one() {
        assert_eq!(Key::Char('A').sent_keysym(), 0x61);
        assert_eq!(Key::Char('a').sent_keysym(), 0x61);
        assert_eq!(Key::Char('Q').sent_keysym(), 0x71);
        assert_eq!(Key::Return.sent_keysym(), 0xff0d);
    }

    #[test]
    fn button_numbers_match_the_x11_core_pointer() {
        assert_eq!(MouseButton::Left.number(), 1);
        assert_eq!(MouseButton::Middle.number(), 2);
        assert_eq!(MouseButton::Right.number(), 3);
        assert_eq!(MouseButton::Back.number(), 8);
        assert_eq!(MouseButton::Forward.number(), 9);
    }

    #[test]
    fn modifier_mask_bits_are_distinct() {
        let bits = [
            MOD_SHIFT,
            MOD_LOCK,
            MOD_CONTROL,
            MOD_ALT,
            MOD_NUMLOCK,
            MOD_META,
        ];
        let mut seen = 0u32;
        for b in bits {
            assert_eq!(b & seen, 0, "overlapping mask bit {b:#b}");
            seen |= b;
        }
    }
}
