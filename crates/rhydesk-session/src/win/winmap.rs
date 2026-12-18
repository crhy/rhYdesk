//! The pure mapping a Windows host needs to serve X11-shaped input events and
//! screen coordinates (task rd29): keysym -> virtual-key/Unicode, button ->
//! mouse-event flags, and screen point -> the normalised absolute coordinates
//! `SendInput` wants. Nothing here touches Win32, so the tests run on every
//! platform's gate; [`super::input`] (Windows-only) turns the results into
//! `SendInput` calls.
//!
//! The keysym convention is the crate's own (see [`crate::input::keysym`]):
//! code points below U+0100 keep their code point, higher ones use
//! `0x01000000 + code point`. Characters the virtual-key table does not cover
//! go through `KEYEVENTF_UNICODE`; characters above the BMP become UTF-16
//! surrogate pairs. Shifted punctuation (US layout) is expressed as
//! [`KeyInput::VkWithShift`]: the backend presses Shift around the base key,
//! the same way the controller wraps uppercase letters.

/// What one keysym becomes in a `SendInput` keyboard event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyInput {
    /// A virtual-key code, pressed or released as-is. The backend fills the
    /// hardware scan code in (`MapVirtualKeyW`) and sets
    /// `KEYEVENTF_SCANCEXTENDED` when [`is_extended_key`] says so.
    Vk(u16),
    /// A virtual-key code that needs Shift held (shifted punctuation). The
    /// backend presses Shift around it and releases Shift after.
    VkWithShift(u16),
    /// A character typed through the Unicode path (`KEYEVENTF_UNICODE`).
    Unicode(u16),
    /// A character above the BMP, typed as a UTF-16 surrogate pair (high, low).
    SurrogatePair(u16, u16),
}

// Virtual-key codes (winuser.h), the subset this mapping needs.
const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_CAPITAL: u16 = 0x14;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_APPS: u16 = 0x5D;
const VK_NUMPAD0: u16 = 0x60;
const VK_MULTIPLY: u16 = 0x6A;
const VK_ADD: u16 = 0x6B;
const VK_SEPARATOR: u16 = 0x6C;
const VK_SUBTRACT: u16 = 0x6D;
const VK_DECIMAL: u16 = 0x6E;
const VK_DIVIDE: u16 = 0x6F;
const VK_F1: u16 = 0x70;
const VK_NUMLOCK: u16 = 0x90;
/// The left Shift key: the backend presses it around every [`KeyInput::VkWithShift`].
pub const VK_LSHIFT: u16 = 0xA0;
const VK_LCONTROL: u16 = 0xA2;
const VK_LMENU: u16 = 0xA4;
const VK_RCONTROL: u16 = 0xA3;
const VK_RMENU: u16 = 0xA5;
const VK_OEM_1: u16 = 0xBA;
const VK_OEM_PLUS: u16 = 0xBB;
const VK_OEM_COMMA: u16 = 0xBC;
const VK_OEM_MINUS: u16 = 0xBD;
const VK_OEM_PERIOD: u16 = 0xBE;
const VK_OEM_2: u16 = 0xBF;
const VK_OEM_3: u16 = 0xC0;
const VK_OEM_4: u16 = 0xDB;
const VK_OEM_5: u16 = 0xDC;
const VK_OEM_6: u16 = 0xDD;
const VK_OEM_7: u16 = 0xDE;
/// The non-US `<>` key between the left Shift and Z (winuser.h).
const VK_OEM_102: u16 = 0xE2;

/// The `SendInput` keyboard flags for typing a key by its hardware scan code
/// (winuser.h): with [`KEYEVENTF_SCANS`] the event carries the scan code in
/// `wScan` and Windows types it verbatim; [`KEYEVENTF_SCANCEXTENDED`] marks
/// a key sitting on the keyboard's extended (E0-prefixed) cluster.
pub const KEYEVENTF_SCANS: u32 = 0x0008;
pub const KEYEVENTF_SCANCEXTENDED: u32 = 0x0010;

/// Whether a virtual key sits on the keyboard's extended cluster — the
/// 101-key layout's E0-prefixed keys (winuser.h "Extended Keys"): the
/// navigation block (the arrows, Home, End, PageUp, PageDown, Insert and
/// Delete), the Windows and menu keys, NumLock, the numpad divide and enter,
/// the right-hand Control and Alt, the second Print Screen, the non-US `<>`
/// key, and F13..F24. Injecting one of these without the scan code and the
/// extended flag makes the receiving side resolve it to its non-extended
/// twin: the navigation arrows become Home/End, the right-hand modifiers
/// become their left-hand ones.
///
/// Two honest caveats:
/// - `VK_SNAPSHOT` is a single VK for both physical Print Screen keys; the
///   one in the navigation cluster is extended and the one beside F12 is
///   not, so injection matches the navigation-cluster key.
/// - The numpad virtual keys double as navigation keys while NumLock is off,
///   but their scan codes stay fixed (numpad divide `E0 35`, numpad enter
///   `E0 1C`), so the flag never depends on the NumLock state — the
///   receiver's own NumLock decides what the cluster means.
pub fn is_extended_key(vk: u16) -> bool {
    matches!(
        vk,
        VK_PRIOR
            | VK_NEXT
            | VK_END
            | VK_HOME
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_SNAPSHOT
            | VK_INSERT
            | VK_DELETE
            | VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_NUMLOCK
            | VK_DIVIDE
            | VK_SEPARATOR
            | VK_RCONTROL
            | VK_RMENU
            | VK_OEM_102
            | 0x7C..=0x87
    )
}

/// The scan code and `SendInput` flags that type one virtual key as a real
/// hardware key: `KEYEVENTF_SCANS` so the key is typed by its scan code, plus
/// `KEYEVENTF_SCANCEXTENDED` when [`is_extended_key`] says the key sits on
/// the extended cluster. `scan_code` is the result of
/// `MapVirtualKeyW(vk, MAPVK_VK_TO_VSC)` in the current layout; a 0 (the
/// layout has no key for this VK) falls back to the plain VK path with no
/// scan code, which is what the pre-scan-code injection did.
pub fn vk_scan_flags(vk: u16, scan_code: u32) -> (u16, u32) {
    if scan_code == 0 {
        return (0, 0);
    }
    let mut flags = KEYEVENTF_SCANS;
    if is_extended_key(vk) {
        flags |= KEYEVENTF_SCANCEXTENDED;
    }
    (scan_code as u16, flags)
}

/// The X11 keysym values of the crate's key set (keysym.rs), mapped to their
/// virtual-key equivalents. Function keys run F1..F12 from 0x70; the numpad
/// keys run 0x60..0x69.
fn named_key_vk(keysym: u64) -> Option<u16> {
    Some(match keysym {
        0xffe9 => VK_LMENU,                                       // Alt
        0xff08 => VK_BACK,                                        // Backspace
        0xffe5 => VK_CAPITAL,                                     // CapsLock
        0xffe3 => VK_LCONTROL,                                    // Control
        0xffff => VK_DELETE,                                      // Delete
        0xff54 => VK_DOWN,                                        // DownArrow
        0xff57 => VK_END,                                         // End
        0xff1b => VK_ESCAPE,                                      // Escape
        0xffbe..=0xffc9 => VK_F1 + (keysym - 0xffbe) as u16,      // F1..F12
        0xff50 => VK_HOME,                                        // Home
        0xff63 => VK_INSERT,                                      // Insert
        0xff51 => VK_LEFT,                                        // LeftArrow
        0xffeb => VK_LWIN,                                        // Meta ("windows")
        0xff7f => VK_NUMLOCK,                                     // NumLock
        0xff56 => VK_NEXT,                                        // PageDown
        0xff55 => VK_PRIOR,                                       // PageUp
        0xff61 => VK_SNAPSHOT,                                    // Print
        0xff0d => VK_RETURN,                                      // Return
        0xff53 => VK_RIGHT,                                       // RightArrow
        0xffe1 => VK_LSHIFT,                                      // Shift
        0xff09 => VK_TAB,                                         // Tab
        0xff52 => VK_UP,                                          // UpArrow
        0xffb0..=0xffb9 => VK_NUMPAD0 + (keysym - 0xffb0) as u16, // Numpad0..9
        0xffab => VK_ADD,                                         // NumpadAdd
        0xffad => VK_SUBTRACT,                                    // NumpadSubtract
        0xffaa => VK_MULTIPLY,                                    // NumpadMultiply
        0xffaf => VK_DIVIDE,                                      // NumpadDivide
        0xffae => VK_DECIMAL,                                     // NumpadDecimal
        0xff8d => VK_SEPARATOR,                                   // NumpadEnter
        _ => return None,
    })
}

/// One printable ASCII character (0x20..=0x7E), US layout: the virtual-key
/// code and whether Shift must be held to produce it. Letters and digits need
/// no Shift; the shifted punctuation pairs sit on the same OEM keys.
fn ascii_char_input(c: u32) -> Option<KeyInput> {
    let vk = match c {
        0x20 => VK_SPACE,
        0x30..=0x39 => c as u16, // digits: the VK is the code itself
        0x41..=0x5A => c as u16, // uppercase letters
        0x61..=0x7A => (c - 0x20) as u16, // lowercase: the VK is the uppercase
        0x21 => 0x31,            // '!' Shift+1
        0x40 => 0x32,            // '@' Shift+2
        0x23 => 0x33,            // '#' Shift+3
        0x24 => 0x34,            // '$' Shift+4
        0x25 => 0x35,            // '%' Shift+5
        0x5E => 0x36,            // '^' Shift+6
        0x26 => 0x37,            // '&' Shift+7
        0x2A => 0x38,            // '*' Shift+8
        0x28 => 0x39,            // '(' Shift+9
        0x29 => 0x30,            // ')' Shift+0
        0x2D => VK_OEM_MINUS,    // '-' and '_'
        0x5F => VK_OEM_MINUS,
        0x3D => VK_OEM_PLUS, // '=' and '+'
        0x2B => VK_OEM_PLUS,
        0x5B => VK_OEM_4, // '[' and '{'
        0x7B => VK_OEM_4,
        0x5D => VK_OEM_6, // ']' and '}'
        0x7D => VK_OEM_6,
        0x5C => VK_OEM_5, // '\' and '|'
        0x7C => VK_OEM_5,
        0x3B => VK_OEM_1, // ';' and ':'
        0x3A => VK_OEM_1,
        0x27 => VK_OEM_7, // '\'' and '"'
        0x22 => VK_OEM_7,
        0x2C => VK_OEM_COMMA, // ',' and '<'
        0x3C => VK_OEM_COMMA,
        0x2E => VK_OEM_PERIOD, // '.' and '>'
        0x3E => VK_OEM_PERIOD,
        0x2F => VK_OEM_2, // '/' and '?'
        0x3F => VK_OEM_2,
        0x60 => VK_OEM_3, // '`' and '~'
        0x7E => VK_OEM_3,
        _ => return None,
    };
    // Unshifted: space, the self-key punctuation (',' '-' '.' '/' '''), the
    // digits, the letters, and '; = [ \ ] `'. Everything else in 0x20..=0x7E
    // needs Shift ('!' .. '%' '(' ')' '*' '+' ':' '<' '>' '?' '@' '^' '_'
    // '{' '|' '}' '~').
    let shifted = !matches!(
        c,
        0x20 | 0x27 | 0x2C..=0x2F | 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A
            | 0x3B | 0x3D | 0x5B | 0x5C | 0x5D | 0x60
    );
    if shifted {
        Some(KeyInput::VkWithShift(vk))
    } else {
        Some(KeyInput::Vk(vk))
    }
}

/// Map one X11-shaped keysym to what `SendInput` needs. `None` means the
/// backend reports [`crate::SessionError::KeysymNotInKeymap`], the same
/// honest failure XTEST gives for a keysym the keymap lacks.
pub fn keysym_to_input(keysym: u64) -> Option<KeyInput> {
    if let Some(vk) = named_key_vk(keysym) {
        return Some(KeyInput::Vk(vk));
    }
    if keysym < 0x0100 {
        // Control characters the wire can carry: tab, backspace and return
        // share their VK with the ASCII code; everything else is untypeable.
        return match keysym {
            0x08 => Some(KeyInput::Vk(VK_BACK)),
            0x09 => Some(KeyInput::Vk(VK_TAB)),
            0x0D => Some(KeyInput::Vk(VK_RETURN)),
            0x1B => Some(KeyInput::Vk(VK_ESCAPE)),
            c if (0x20..=0x7E).contains(&c) => ascii_char_input(c as u32),
            // Latin-1 letters and symbols keep their code point (the crate's
            // convention); the Unicode path types them layout-independently.
            c if (0xA0..=0xFF).contains(&c) => Some(KeyInput::Unicode(c as u16)),
            _ => None,
        };
    }
    if keysym >= 0x0100_0000 {
        let code = keysym - 0x0100_0000;
        if code <= 0xFFFF {
            return Some(KeyInput::Unicode(code as u16));
        }
        if code <= 0x10_FFFF {
            let pair = code - 0x1_0000;
            return Some(KeyInput::SurrogatePair(
                0xD800 + (pair >> 10) as u16,
                0xDC00 + (pair & 0x3FF) as u16,
            ));
        }
    }
    None
}

/// What one button event becomes in a `SendInput` mouse event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonInput {
    /// A mouse-event flag (button press or release).
    Mouse(u32),
    /// A vertical wheel notch with this delta; scroll has no press/release
    /// state, so the backend sends it on the press only.
    Wheel(i32),
    /// A horizontal wheel notch with this delta; press only, like [`Wheel`].
    HWheel(i32),
    /// An XBUTTON press or release: the XBUTTON1/XBUTTON2 flag value and the
    /// direction, sent as MOUSEEVENTF_XDOWN/XUP.
    XButton(u32, bool),
}

// Mouse-event flags (winuser.h).
pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
pub const MOUSEEVENTF_XDOWN: u32 = 0x0080;
pub const MOUSEEVENTF_XUP: u32 = 0x0100;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_HWHEEL: u32 = 0x01000;
pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
/// One wheel notch (winuser.h).
pub const WHEEL_DELTA: i32 = 120;
/// The XBUTTON identifiers (winuser.h).
pub const XBUTTON1: u32 = 0x0001;
pub const XBUTTON2: u32 = 0x0002;

/// Map one X11 button number and direction to the mouse event to send. The
/// scroll buttons (4..7) become wheel notches on the press only; Back (8) and
/// Forward (9) become XBUTTON1/XBUTTON2 events. An unknown number is `None`.
pub fn button_to_input(button: u32, down: bool) -> Option<ButtonInput> {
    Some(match (button, down) {
        (1, true) => ButtonInput::Mouse(MOUSEEVENTF_LEFTDOWN),
        (1, false) => ButtonInput::Mouse(MOUSEEVENTF_LEFTUP),
        (2, true) => ButtonInput::Mouse(MOUSEEVENTF_MIDDLEDOWN),
        (2, false) => ButtonInput::Mouse(MOUSEEVENTF_MIDDLEUP),
        (3, true) => ButtonInput::Mouse(MOUSEEVENTF_RIGHTDOWN),
        (3, false) => ButtonInput::Mouse(MOUSEEVENTF_RIGHTUP),
        (4, true) => ButtonInput::Wheel(WHEEL_DELTA), // scroll up
        (5, true) => ButtonInput::Wheel(-WHEEL_DELTA), // scroll down
        (6, true) => ButtonInput::HWheel(-WHEEL_DELTA), // scroll left
        (7, true) => ButtonInput::HWheel(WHEEL_DELTA), // scroll right
        (8, true) => ButtonInput::XButton(XBUTTON1, true),
        (8, false) => ButtonInput::XButton(XBUTTON1, false),
        (9, true) => ButtonInput::XButton(XBUTTON2, true),
        (9, false) => ButtonInput::XButton(XBUTTON2, false),
        _ => return None,
    })
}

/// The virtual screen in physical pixels: its top-left origin and size. The
/// daemon captures and injects across the whole virtual screen, so both sides
/// agree on this rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    /// The x of the virtual screen's top-left (negative on multi-monitor
    /// setups where a monitor sits left of the primary).
    pub x: i32,
    /// The y of the virtual screen's top-left.
    pub y: i32,
    /// The width in pixels.
    pub width: i32,
    /// The height in pixels.
    pub height: i32,
}

/// Normalise one screen point to the absolute coordinates `SendInput` wants:
/// 0 maps to the virtual screen's top-left and 65535 to its bottom-right
/// (MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK). Points outside the screen
/// clamp to the edges; a one-pixel axis maps to 0 (no division by zero).
pub fn normalize_pointer(x: i32, y: i32, screen: &ScreenRect) -> (u32, u32) {
    (
        normalize_axis(i64::from(x) - i64::from(screen.x), screen.width),
        normalize_axis(i64::from(y) - i64::from(screen.y), screen.height),
    )
}

fn normalize_axis(offset: i64, size: i32) -> u32 {
    if size <= 1 {
        return 0;
    }
    let value = offset * 65535 / i64::from(size - 1);
    value.clamp(0, 65535) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_map_to_their_virtual_key_codes() {
        let cases: [(u64, u16); 20] = [
            (0xffe9, VK_LMENU),
            (0xff08, VK_BACK),
            (0xffe5, VK_CAPITAL),
            (0xffe3, VK_LCONTROL),
            (0xffff, VK_DELETE),
            (0xff54, VK_DOWN),
            (0xff57, VK_END),
            (0xff1b, VK_ESCAPE),
            (0xffbe, VK_F1),
            (0xffc9, VK_F1 + 11),
            (0xff50, VK_HOME),
            (0xff63, VK_INSERT),
            (0xff51, VK_LEFT),
            (0xffeb, VK_LWIN),
            (0xff7f, VK_NUMLOCK),
            (0xff56, VK_NEXT),
            (0xff55, VK_PRIOR),
            (0xff61, VK_SNAPSHOT),
            (0xff0d, VK_RETURN),
            (0xff53, VK_RIGHT),
        ];
        for (keysym, vk) in cases {
            assert_eq!(
                keysym_to_input(keysym),
                Some(KeyInput::Vk(vk)),
                "{keysym:#x}"
            );
        }
    }

    #[test]
    fn the_numpad_block_maps_contiguously() {
        for i in 0..10u64 {
            assert_eq!(
                keysym_to_input(0xffb0 + i),
                Some(KeyInput::Vk(VK_NUMPAD0 + i as u16)),
                "numpad {i}"
            );
        }
        assert_eq!(keysym_to_input(0xffab), Some(KeyInput::Vk(VK_ADD)));
        assert_eq!(keysym_to_input(0xffad), Some(KeyInput::Vk(VK_SUBTRACT)));
        assert_eq!(keysym_to_input(0xffaa), Some(KeyInput::Vk(VK_MULTIPLY)));
        assert_eq!(keysym_to_input(0xffaf), Some(KeyInput::Vk(VK_DIVIDE)));
        assert_eq!(keysym_to_input(0xffae), Some(KeyInput::Vk(VK_DECIMAL)));
        assert_eq!(keysym_to_input(0xff8d), Some(KeyInput::Vk(VK_SEPARATOR)));
    }

    #[test]
    fn letters_and_digits_need_no_shift() {
        assert_eq!(keysym_to_input(0x61), Some(KeyInput::Vk(0x41))); // 'a'
        assert_eq!(keysym_to_input(0x41), Some(KeyInput::Vk(0x41))); // 'A' raw keysym
        assert_eq!(keysym_to_input(0x7a), Some(KeyInput::Vk(0x5A))); // 'z'
        assert_eq!(keysym_to_input(0x37), Some(KeyInput::Vk(0x37))); // '7'
        assert_eq!(keysym_to_input(0x20), Some(KeyInput::Vk(VK_SPACE)));
    }

    #[test]
    fn shifted_punctuation_presses_shift_around_its_base_key() {
        // US layout: '?' is Shift+/, '+' is Shift+=, '"' is Shift+'.
        assert_eq!(keysym_to_input(0x3f), Some(KeyInput::VkWithShift(VK_OEM_2)));
        assert_eq!(
            keysym_to_input(0x2b),
            Some(KeyInput::VkWithShift(VK_OEM_PLUS))
        );
        assert_eq!(keysym_to_input(0x22), Some(KeyInput::VkWithShift(VK_OEM_7)));
        assert_eq!(keysym_to_input(0x40), Some(KeyInput::VkWithShift(0x32))); // '@'
        assert_eq!(keysym_to_input(0x29), Some(KeyInput::VkWithShift(0x30))); // ')'
                                                                              // The unshifted twins stay plain.
        assert_eq!(keysym_to_input(0x2f), Some(KeyInput::Vk(VK_OEM_2)));
        assert_eq!(keysym_to_input(0x3d), Some(KeyInput::Vk(VK_OEM_PLUS)));
    }

    #[test]
    fn every_printable_ascii_character_maps_somewhere() {
        for c in 0x20u32..=0x7E {
            assert!(
                keysym_to_input(u64::from(c)).is_some(),
                "character {c:#x} has no mapping"
            );
        }
    }

    #[test]
    fn latin1_letters_use_the_unicode_path() {
        assert_eq!(keysym_to_input(0xe9), Some(KeyInput::Unicode(0xe9))); // 'é'
        assert_eq!(keysym_to_input(0xa0), Some(KeyInput::Unicode(0xa0))); // NBSP
    }

    #[test]
    fn unicode_keysym_characters_below_the_bmp_use_the_unicode_path() {
        assert_eq!(
            keysym_to_input(0x0100_0000 + 0x4e2d),
            Some(KeyInput::Unicode(0x4e2d))
        );
        assert_eq!(
            keysym_to_input(0x0100_20ac),
            Some(KeyInput::Unicode(0x20ac)) // '€'
        );
    }

    #[test]
    fn astral_characters_become_utf16_surrogate_pairs() {
        // U+1F600: high 0xD83D, low 0xDE00.
        assert_eq!(
            keysym_to_input(0x0100_0000 + 0x1F600),
            Some(KeyInput::SurrogatePair(0xD83D, 0xDE00))
        );
        // U+10000, the first astral code point: high 0xD800, low 0xDC00.
        assert_eq!(
            keysym_to_input(0x0100_0000 + 0x10000),
            Some(KeyInput::SurrogatePair(0xD800, 0xDC00))
        );
        // U+10FFFF, the last: high 0xDBFF, low 0xDFFF.
        assert_eq!(
            keysym_to_input(0x0100_0000 + 0x10FFFF),
            Some(KeyInput::SurrogatePair(0xDBFF, 0xDFFF))
        );
    }

    #[test]
    fn untypeable_keysyms_have_no_mapping() {
        // C0/C1 controls beyond tab/backspace/return/escape, the gap between
        // the Latin-1 block and the Unicode form, and beyond U+10FFFF.
        assert_eq!(keysym_to_input(0x07), None);
        assert_eq!(keysym_to_input(0x9b), None);
        assert_eq!(keysym_to_input(0x100), None);
        assert_eq!(keysym_to_input(0x0100_0000 + 0x110000), None);
        assert_eq!(keysym_to_input(0x1234_5678), None);
    }

    #[test]
    fn the_carried_control_keys_map_to_their_virtual_keys() {
        assert_eq!(keysym_to_input(0x08), Some(KeyInput::Vk(VK_BACK)));
        assert_eq!(keysym_to_input(0x09), Some(KeyInput::Vk(VK_TAB)));
        assert_eq!(keysym_to_input(0x0d), Some(KeyInput::Vk(VK_RETURN)));
        assert_eq!(keysym_to_input(0x1b), Some(KeyInput::Vk(VK_ESCAPE)));
    }

    #[test]
    fn the_extended_cluster_keys_are_flagged_and_the_main_block_stays_plain() {
        // The navigation block, the Windows/menu keys, NumLock, the numpad
        // divide and enter, the right-hand modifiers, the second Print
        // Screen, the non-US <> key and F13..F24 sit on the extended cluster.
        for vk in [
            VK_PRIOR,
            VK_NEXT,
            VK_END,
            VK_HOME,
            VK_LEFT,
            VK_UP,
            VK_RIGHT,
            VK_DOWN,
            VK_SNAPSHOT,
            VK_INSERT,
            VK_DELETE,
            VK_LWIN,
            VK_RWIN,
            VK_APPS,
            VK_NUMLOCK,
            VK_DIVIDE,
            VK_SEPARATOR,
            VK_RCONTROL,
            VK_RMENU,
            VK_OEM_102,
            0x7C, // F13
            0x87, // F24
        ] {
            assert!(is_extended_key(vk), "{vk:#x} sits on the extended cluster");
        }
        // The main block — letters, digits, punctuation, F1..F12, the plain
        // numpad cluster and the left-hand modifiers — stays plain.
        for vk in [
            VK_BACK,
            VK_TAB,
            VK_RETURN,
            VK_CAPITAL,
            VK_ESCAPE,
            VK_SPACE,
            VK_LCONTROL,
            VK_LMENU,
            VK_LSHIFT,
            VK_F1,
            VK_F1 + 11, // F12
            VK_NUMPAD0,
            VK_MULTIPLY,
            VK_ADD,
            VK_SUBTRACT,
            VK_DECIMAL,
            VK_OEM_1,
            VK_OEM_PLUS,
            VK_OEM_COMMA,
            VK_OEM_MINUS,
            VK_OEM_PERIOD,
            VK_OEM_2,
            VK_OEM_3,
            VK_OEM_4,
            VK_OEM_5,
            VK_OEM_6,
            VK_OEM_7,
            0x41, // 'A'
            0x37, // '7'
        ] {
            assert!(!is_extended_key(vk), "{vk:#x} stays on the main block");
        }
    }

    #[test]
    fn a_key_with_a_scan_code_is_typed_by_it_and_an_extended_one_flagged() {
        // The left arrow's scan code is 0x4B and it sits on the extended
        // cluster; a plain OEM key types by its scan code without the flag.
        assert_eq!(
            vk_scan_flags(VK_LEFT, 0x4B),
            (0x4B, KEYEVENTF_SCANS | KEYEVENTF_SCANCEXTENDED)
        );
        assert_eq!(
            vk_scan_flags(VK_DIVIDE, 0x35),
            (0x35, KEYEVENTF_SCANS | KEYEVENTF_SCANCEXTENDED)
        );
        assert_eq!(vk_scan_flags(VK_OEM_MINUS, 0x0C), (0x0C, KEYEVENTF_SCANS));
        assert_eq!(vk_scan_flags(0x41, 0x1E), (0x1E, KEYEVENTF_SCANS)); // 'A'
    }

    #[test]
    fn a_virtual_key_without_a_scan_code_stays_on_the_plain_vk_path() {
        // The current layout has no key for this VK (MapVirtualKeyW returns
        // 0): the injection falls back to the plain VK path, no scan code.
        assert_eq!(vk_scan_flags(VK_OEM_1, 0), (0, 0));
    }

    #[test]
    fn mouse_buttons_map_to_press_and_release_flags() {
        assert_eq!(
            button_to_input(1, true),
            Some(ButtonInput::Mouse(MOUSEEVENTF_LEFTDOWN))
        );
        assert_eq!(
            button_to_input(1, false),
            Some(ButtonInput::Mouse(MOUSEEVENTF_LEFTUP))
        );
        assert_eq!(
            button_to_input(2, true),
            Some(ButtonInput::Mouse(MOUSEEVENTF_MIDDLEDOWN))
        );
        assert_eq!(
            button_to_input(3, false),
            Some(ButtonInput::Mouse(MOUSEEVENTF_RIGHTUP))
        );
        assert_eq!(
            button_to_input(8, true),
            Some(ButtonInput::XButton(XBUTTON1, true))
        );
        assert_eq!(
            button_to_input(9, false),
            Some(ButtonInput::XButton(XBUTTON2, false))
        );
    }

    #[test]
    fn scroll_buttons_become_wheel_notches_on_the_press_only() {
        assert_eq!(
            button_to_input(4, true),
            Some(ButtonInput::Wheel(WHEEL_DELTA))
        );
        assert_eq!(
            button_to_input(5, true),
            Some(ButtonInput::Wheel(-WHEEL_DELTA))
        );
        assert_eq!(
            button_to_input(6, true),
            Some(ButtonInput::HWheel(-WHEEL_DELTA))
        );
        assert_eq!(
            button_to_input(7, true),
            Some(ButtonInput::HWheel(WHEEL_DELTA))
        );
        // A release sends nothing: the wheel has no held state.
        assert_eq!(button_to_input(4, false), None);
        assert_eq!(button_to_input(7, false), None);
    }

    #[test]
    fn an_unknown_button_number_maps_to_nothing() {
        assert_eq!(button_to_input(0, true), None);
        assert_eq!(button_to_input(10, true), None);
    }

    #[test]
    fn the_screen_corners_map_to_the_extreme_absolute_coordinates() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(normalize_pointer(0, 0, &screen), (0, 0));
        assert_eq!(normalize_pointer(1919, 1079, &screen), (65535, 65535));
    }

    #[test]
    fn a_multi_monitor_origin_shifts_the_absolute_coordinates() {
        // A three-pixel-wide virtual screen starting at x = -1: the middle
        // pixel (x = 0) sits on the primary monitor's left edge.
        let screen = ScreenRect {
            x: -1,
            y: 0,
            width: 3,
            height: 2,
        };
        assert_eq!(normalize_pointer(-1, 0, &screen), (0, 0));
        assert_eq!(normalize_pointer(0, 0, &screen), (32767, 0));
        // (1, 1) is the far corner of this screen — rightmost column, bottom
        // row — so both axes hit their extreme (a two-pixel axis has no
        // middle pixel).
        assert_eq!(normalize_pointer(1, 1, &screen), (65535, 65535));
    }

    #[test]
    fn points_outside_the_screen_clamp_to_the_edges() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        assert_eq!(normalize_pointer(-50, -50, &screen), (0, 0));
        assert_eq!(normalize_pointer(5000, 5000, &screen), (65535, 65535));
    }

    #[test]
    fn a_one_pixel_axis_maps_to_zero_without_dividing_by_zero() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 1,
            height: 3,
        };
        assert_eq!(normalize_pointer(0, 1, &screen), (0, 32767));
    }
}
