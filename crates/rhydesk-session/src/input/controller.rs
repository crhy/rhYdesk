//! The input controller: pointer and keyboard injection with held-state
//! bookkeeping, modifier-aware uppercase wrap and release-all.

use super::keysym::{
    Key, MouseButton, MOD_ALT, MOD_CONTROL, MOD_LOCK, MOD_META, MOD_NUMLOCK, MOD_SHIFT,
    SCROLL_DOWN, SCROLL_LEFT, SCROLL_RIGHT, SCROLL_UP, SHIFT_KEYSYM,
};
use crate::{Result, SessionError};

/// The low-level injection surface. The X11 backend implements it with XTEST;
/// tests use a recording mock. Keysyms and button numbers are already resolved.
pub trait Backend {
    /// Move the pointer to an absolute screen position.
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<()>;
    /// Read the current pointer position (root coordinates).
    fn pointer_position(&mut self) -> Result<(i32, i32)>;
    /// Press or release a button by its X11 number.
    fn button_event(&mut self, button: u32, down: bool) -> Result<()>;
    /// Press or release a key by its X11 keysym value.
    fn key_event(&mut self, keysym: u64, down: bool) -> Result<()>;
}

#[derive(Clone, Copy)]
struct HeldKey {
    key: Key,
    /// The keysym actually pressed (lowercase for an uppercase letter).
    pressed_keysym: u64,
    /// True when an extra Shift press wraps this key.
    shift_wrapped: bool,
}

/// Injects pointer and keyboard events into the local X11 display.
///
/// Held keys and buttons are tracked so [`InputController::release_all`] can
/// release everything immediately on transport loss. A single controller is
/// meant to be used from one thread (the session thread); Xlib connections are
/// not thread-safe.
pub struct InputController<B: Backend> {
    backend: B,
    held_keys: Vec<HeldKey>,
    /// Raw keysyms pressed by the wire's Key events, which carry keysyms
    /// rather than [`Key`]s (task rd22).
    held_keysyms: Vec<u64>,
    held_buttons: Vec<MouseButton>,
}

impl<B: Backend> InputController<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            held_keys: Vec::new(),
            held_keysyms: Vec::new(),
            held_buttons: Vec::new(),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    // Pointer ---------------------------------------------------------------

    pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        self.backend.move_pointer(x, y)
    }

    /// Move by a relative offset from the current pointer position.
    pub fn move_relative(&mut self, dx: i32, dy: i32) -> Result<()> {
        let (x, y) = self.backend.pointer_position()?;
        self.backend
            .move_pointer(x.wrapping_add(dx), y.wrapping_add(dy))
    }

    pub fn pointer_position(&mut self) -> Result<(i32, i32)> {
        self.backend.pointer_position()
    }

    pub fn button_down(&mut self, button: MouseButton) -> Result<()> {
        if self.held_buttons.contains(&button) {
            return Ok(());
        }
        self.backend.button_event(button.number(), true)?;
        self.held_buttons.push(button);
        Ok(())
    }

    /// Release a held button. Releasing a button that is not held does nothing.
    pub fn button_up(&mut self, button: MouseButton) -> Result<()> {
        let Some(pos) = self.held_buttons.iter().position(|b| *b == button) else {
            return Ok(());
        };
        self.held_buttons.remove(pos);
        self.backend.button_event(button.number(), false)
    }

    /// Press and release a button once.
    pub fn click(&mut self, button: MouseButton) -> Result<()> {
        self.button_down(button)?;
        self.button_up(button)
    }

    /// Scroll vertically (RustDesk enigo semantics): a positive amount clicks
    /// the down-wheel button that many times, a negative amount clicks the
    /// up-wheel button.
    pub fn scroll_y(&mut self, amount: i32) -> Result<()> {
        let (button, count) = if amount < 0 {
            (SCROLL_UP, amount.unsigned_abs())
        } else {
            (SCROLL_DOWN, amount.unsigned_abs())
        };
        self.click_wheel(button, count)
    }

    /// Scroll horizontally: a positive amount clicks the right-wheel button,
    /// a negative amount clicks the left-wheel button.
    pub fn scroll_x(&mut self, amount: i32) -> Result<()> {
        let (button, count) = if amount < 0 {
            (SCROLL_LEFT, amount.unsigned_abs())
        } else {
            (SCROLL_RIGHT, amount.unsigned_abs())
        };
        self.click_wheel(button, count)
    }

    fn click_wheel(&mut self, button: u32, count: u32) -> Result<()> {
        for _ in 0..count {
            self.backend.button_event(button, true)?;
            self.backend.button_event(button, false)?;
        }
        Ok(())
    }

    // Keyboard --------------------------------------------------------------

    /// Press a key and remember it as held. Pressing an already-held key does
    /// nothing (no double press, so no stuck key). An uppercase letter is held
    /// as Shift + the lowercase keysym.
    pub fn key_down(&mut self, key: Key) -> Result<()> {
        if self.is_held(key) {
            return Ok(());
        }
        let pressed = key.sent_keysym();
        let wrap = key.needs_shift_wrap();
        if wrap {
            self.backend.key_event(SHIFT_KEYSYM, true)?;
        }
        if let Err(err) = self.backend.key_event(pressed, true) {
            if wrap {
                // Undo the Shift so a failed key never leaves it stuck.
                let _ = self.backend.key_event(SHIFT_KEYSYM, false);
            }
            return Err(err);
        }
        self.held_keys.push(HeldKey {
            key,
            pressed_keysym: pressed,
            shift_wrapped: wrap,
        });
        Ok(())
    }

    /// Release a held key (and its Shift wrap, if any). Releasing a key that is
    /// not held does nothing. When the wire's own Shift is still held (its
    /// keysym is in [`held_keysyms`]), the wrap's Shift release is skipped so
    /// the held state is not killed by the wrap.
    pub fn key_up(&mut self, key: Key) -> Result<()> {
        let Some(pos) = self.held_keys.iter().position(|h| h.key == key) else {
            return Ok(());
        };
        let held = self.held_keys.remove(pos);
        self.backend.key_event(held.pressed_keysym, false)?;
        if held.shift_wrapped && !self.held_keysyms.contains(&SHIFT_KEYSYM) {
            self.backend.key_event(SHIFT_KEYSYM, false)?;
        }
        Ok(())
    }

    /// Press and release a key once.
    pub fn tap(&mut self, key: Key) -> Result<()> {
        self.key_down(key)?;
        self.key_up(key)
    }

    /// Press a raw keysym and remember it as held. The wire's Key events carry
    /// keysyms the host layout resolved, not [`Key`]s (task rd22). Pressing an
    /// already-held keysym does nothing, so no key gets stuck.
    pub fn keysym_down(&mut self, keysym: u64) -> Result<()> {
        if self.held_keysyms.contains(&keysym) {
            return Ok(());
        }
        self.backend.key_event(keysym, true)?;
        self.held_keysyms.push(keysym);
        Ok(())
    }

    /// Release a held raw keysym. Releasing a keysym that is not held does
    /// nothing.
    pub fn keysym_up(&mut self, keysym: u64) -> Result<()> {
        let Some(pos) = self.held_keysyms.iter().position(|k| *k == keysym) else {
            return Ok(());
        };
        self.held_keysyms.remove(pos);
        self.backend.key_event(keysym, false)
    }

    /// Type text: each character is tapped. `'\n'`/`'\r'` type Return,
    /// `'\t'` Tab, BS (0x08) Backspace, ESC (0x1b) Escape and DEL (0x7f)
    /// Delete; any other control character is skipped (it has no keysym, and
    /// a viewer that forwards a key's control character must not end the
    /// typing). Other characters go through the keymap and fail with
    /// [`SessionError::KeysymNotInKeymap`] when the layout has no keycode for
    /// them (XTEST cannot inject keys the keymap does not know).
    ///
    /// When the wire holds Shift (its keysym is in [`held_keysyms`]), a
    /// character whose unshifted keysym would be shifted by the held Shift
    /// (lowercase letters, digits, space and the unshifted punctuation) must
    /// arrive without it: Shift is released around the character and restored
    /// after, so the held state survives the next character. An uppercase
    /// letter uses its normal Shift wrap (the wire's Shift is already down, so
    /// the wrap's press is a no-op and its release is skipped by [`key_up`]).
    /// Shifted punctuation (! @ # $ % ^ & * ( ) _ + < > ? : { | } " ~) keeps
    /// Shift held: their keysym produces the right character with Shift down.
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        let shift_held = self.held_keysyms.contains(&SHIFT_KEYSYM);
        for ch in text.chars() {
            let key = match ch {
                '\n' | '\r' => Key::Return,
                '\t' => Key::Tab,
                '\u{8}' => Key::Backspace,
                '\u{1b}' => Key::Escape,
                '\u{7f}' => Key::Delete,
                other if other.is_control() => continue,
                other => Key::Char(other),
            };
            if shift_held && needs_shift_release(ch) {
                // Shift is held from the wire; this character's unshifted
                // keysym would be shifted by it. Release Shift, type the
                // character, restore Shift.
                self.backend.key_event(SHIFT_KEYSYM, false)?;
                let pressed = key.sent_keysym();
                self.backend.key_event(pressed, true)?;
                self.backend.key_event(pressed, false)?;
                self.backend.key_event(SHIFT_KEYSYM, true)?;
            } else {
                self.tap(key)?;
            }
        }
        Ok(())
    }

    /// Release every held key and button, newest first. This is what the
    /// session calls immediately on transport loss. Best effort: every held
    /// item is released even if one release fails; the first error is returned.
    pub fn release_all(&mut self) -> Result<()> {
        let mut first_error: Option<SessionError> = None;
        for held in self.held_keys.iter().rev() {
            if let Err(err) = self.backend.key_event(held.pressed_keysym, false) {
                first_error.get_or_insert(err);
            }
            if held.shift_wrapped {
                if let Err(err) = self.backend.key_event(SHIFT_KEYSYM, false) {
                    first_error.get_or_insert(err);
                }
            }
        }
        for keysym in self.held_keysyms.iter().rev() {
            if let Err(err) = self.backend.key_event(*keysym, false) {
                first_error.get_or_insert(err);
            }
        }
        for button in self.held_buttons.iter().rev() {
            if let Err(err) = self.backend.button_event(button.number(), false) {
                first_error.get_or_insert(err);
            }
        }
        self.held_keys.clear();
        self.held_keysyms.clear();
        self.held_buttons.clear();
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    // Inspection ------------------------------------------------------------

    /// The keys currently held, in press order.
    pub fn held_keys(&self) -> Vec<Key> {
        self.held_keys.iter().map(|h| h.key).collect()
    }

    /// The buttons currently held, in press order.
    pub fn held_buttons(&self) -> Vec<MouseButton> {
        self.held_buttons.clone()
    }

    /// The raw keysyms currently held, in press order.
    pub fn held_keysyms(&self) -> Vec<u64> {
        self.held_keysyms.clone()
    }

    /// The X event-state modifier mask implied by the held keys (including the
    /// virtual Shift of an uppercase wrap).
    pub fn modifier_mask(&self) -> u32 {
        let mut mask = 0;
        for held in &self.held_keys {
            if held.shift_wrapped {
                mask |= MOD_SHIFT;
            }
            match held.key {
                Key::Shift => mask |= MOD_SHIFT,
                Key::Control => mask |= MOD_CONTROL,
                Key::Alt => mask |= MOD_ALT,
                Key::Meta => mask |= MOD_META,
                Key::CapsLock => mask |= MOD_LOCK,
                Key::NumLock => mask |= MOD_NUMLOCK,
                _ => {}
            }
        }
        mask
    }

    fn is_held(&self, key: Key) -> bool {
        self.held_keys.iter().any(|h| h.key == key)
    }
}

/// True when a character typed with Shift held would come out shifted, so its
/// keysym must be pressed without Shift. On a US layout that is lowercase
/// letters, digits, space and the unshifted punctuation; uppercase letters and
/// shifted punctuation (! @ # $ % ^ & * ( ) _ + < > ? : { | } " ~) are typed
/// with Shift held.
fn needs_shift_release(ch: char) -> bool {
    ch.is_lowercase()
        || ch.is_ascii_digit()
        || matches!(
            ch,
            ' ' | '-' | '=' | '[' | '\\' | ']' | ';' | '\'' | '`' | ',' | '.' | '/'
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        Move(i32, i32),
        Query,
        Button(u32, bool),
        Key(u64, bool),
    }

    /// A recording backend: records every call, answers pointer queries from
    /// a settable position, and can fail one chosen keysym. Cloning shares the
    /// recorded state, so the controller and the test see one log.
    #[derive(Default)]
    struct RecordingBackend {
        calls: Rc<RefCell<Vec<Call>>>,
        position: Rc<RefCell<(i32, i32)>>,
        fail_keysym: Rc<RefCell<Option<u64>>>,
    }

    impl Clone for RecordingBackend {
        fn clone(&self) -> Self {
            Self {
                calls: Rc::clone(&self.calls),
                position: Rc::clone(&self.position),
                fail_keysym: Rc::clone(&self.fail_keysym),
            }
        }
    }

    impl RecordingBackend {
        fn new() -> Self {
            Self::default()
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
        fn set_position(&self, x: i32, y: i32) {
            *self.position.borrow_mut() = (x, y);
        }
        fn fail_keysym(&self, keysym: u64) {
            *self.fail_keysym.borrow_mut() = Some(keysym);
        }
    }

    impl Backend for RecordingBackend {
        fn move_pointer(&mut self, x: i32, y: i32) -> Result<()> {
            self.calls.borrow_mut().push(Call::Move(x, y));
            Ok(())
        }
        fn pointer_position(&mut self) -> Result<(i32, i32)> {
            self.calls.borrow_mut().push(Call::Query);
            Ok(*self.position.borrow())
        }
        fn button_event(&mut self, button: u32, down: bool) -> Result<()> {
            self.calls.borrow_mut().push(Call::Button(button, down));
            Ok(())
        }
        fn key_event(&mut self, keysym: u64, down: bool) -> Result<()> {
            if self.fail_keysym.borrow().as_ref() == Some(&keysym) {
                return Err(SessionError::KeysymNotInKeymap(keysym));
            }
            self.calls.borrow_mut().push(Call::Key(keysym, down));
            Ok(())
        }
    }

    fn controller() -> (InputController<RecordingBackend>, RecordingBackend) {
        let backend = RecordingBackend::new();
        (InputController::new(backend.clone()), backend)
    }

    #[test]
    fn move_to_sends_an_absolute_move() {
        let (mut input, backend) = controller();
        input.move_to(120, 340).unwrap();
        assert_eq!(backend.calls(), vec![Call::Move(120, 340)]);
    }

    #[test]
    fn move_relative_queries_then_moves_absolutely() {
        let (mut input, backend) = controller();
        backend.set_position(100, 80);
        input.move_relative(50, -30).unwrap();
        assert_eq!(backend.calls(), vec![Call::Query, Call::Move(150, 50)],);
    }

    #[test]
    fn pointer_position_reads_the_backend() {
        let (mut input, backend) = controller();
        backend.set_position(7, 9);
        assert_eq!(input.pointer_position().unwrap(), (7, 9));
    }

    #[test]
    fn button_down_up_track_and_release() {
        let (mut input, backend) = controller();
        input.button_down(MouseButton::Left).unwrap();
        assert_eq!(backend.calls(), vec![Call::Button(1, true)]);
        assert_eq!(input.held_buttons(), vec![MouseButton::Left]);
        input.button_up(MouseButton::Left).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Button(1, true), Call::Button(1, false)],
        );
        assert!(input.held_buttons().is_empty());
    }

    #[test]
    fn button_down_twice_presses_once() {
        let (mut input, backend) = controller();
        input.button_down(MouseButton::Right).unwrap();
        input.button_down(MouseButton::Right).unwrap();
        assert_eq!(backend.calls(), vec![Call::Button(3, true)]);
        assert_eq!(input.held_buttons(), vec![MouseButton::Right]);
    }

    #[test]
    fn button_up_without_a_hold_does_nothing() {
        let (mut input, backend) = controller();
        input.button_up(MouseButton::Middle).unwrap();
        assert!(backend.calls().is_empty());
    }

    #[test]
    fn click_is_press_then_release() {
        let (mut input, backend) = controller();
        input.click(MouseButton::Left).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Button(1, true), Call::Button(1, false)],
        );
        assert!(input.held_buttons().is_empty());
    }

    #[test]
    fn scroll_y_positive_clicks_the_down_wheel_button() {
        let (mut input, backend) = controller();
        input.scroll_y(3).unwrap();
        let expected = vec![
            Call::Button(5, true),
            Call::Button(5, false),
            Call::Button(5, true),
            Call::Button(5, false),
            Call::Button(5, true),
            Call::Button(5, false),
        ];
        assert_eq!(backend.calls(), expected);
    }

    #[test]
    fn scroll_y_negative_clicks_the_up_wheel_button() {
        let (mut input, backend) = controller();
        input.scroll_y(-2).unwrap();
        let expected = vec![
            Call::Button(4, true),
            Call::Button(4, false),
            Call::Button(4, true),
            Call::Button(4, false),
        ];
        assert_eq!(backend.calls(), expected);
    }

    #[test]
    fn scroll_x_uses_the_horizontal_wheel_buttons() {
        let (mut input, backend) = controller();
        input.scroll_x(1).unwrap();
        input.scroll_x(-1).unwrap();
        let expected = vec![
            Call::Button(7, true),
            Call::Button(7, false),
            Call::Button(6, true),
            Call::Button(6, false),
        ];
        assert_eq!(backend.calls(), expected);
    }

    #[test]
    fn scroll_zero_does_nothing() {
        let (mut input, backend) = controller();
        input.scroll_y(0).unwrap();
        input.scroll_x(0).unwrap();
        assert!(backend.calls().is_empty());
    }

    #[test]
    fn key_down_tracks_the_key_and_sends_its_keysym() {
        let (mut input, backend) = controller();
        input.key_down(Key::Char('a')).unwrap();
        assert_eq!(backend.calls(), vec![Call::Key(0x61, true)]);
        assert_eq!(input.held_keys(), vec![Key::Char('a')]);
    }

    #[test]
    fn key_up_releases_and_untracks() {
        let (mut input, backend) = controller();
        input.key_down(Key::Return).unwrap();
        input.key_up(Key::Return).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0xff0d, true), Call::Key(0xff0d, false)],
        );
        assert!(input.held_keys().is_empty());
    }

    #[test]
    fn key_down_twice_presses_once() {
        let (mut input, backend) = controller();
        input.key_down(Key::Shift).unwrap();
        input.key_down(Key::Shift).unwrap();
        assert_eq!(backend.calls(), vec![Call::Key(0xffe1, true)]);
    }

    #[test]
    fn key_up_without_a_hold_does_nothing() {
        let (mut input, backend) = controller();
        input.key_up(Key::Char('z')).unwrap();
        assert!(backend.calls().is_empty());
    }

    #[test]
    fn uppercase_letter_is_held_as_shift_plus_lowercase() {
        let (mut input, backend) = controller();
        input.key_down(Key::Char('A')).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0xffe1, true), Call::Key(0x61, true)],
        );
        input.key_up(Key::Char('A')).unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true),
                Call::Key(0x61, true),
                Call::Key(0x61, false),
                Call::Key(0xffe1, false),
            ],
        );
    }

    #[test]
    fn a_failed_uppercase_key_undoes_its_shift() {
        let (mut input, backend) = controller();
        backend.fail_keysym(0x62); // 'b' has no keycode
        let err = input.key_down(Key::Char('B')).unwrap_err();
        assert_eq!(err, SessionError::KeysymNotInKeymap(0x62));
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0xffe1, true), Call::Key(0xffe1, false)],
            "the wrap Shift must be released after the failure",
        );
        assert!(input.held_keys().is_empty());
    }

    #[test]
    fn tap_is_down_then_up() {
        let (mut input, backend) = controller();
        input.tap(Key::Tab).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0xff09, true), Call::Key(0xff09, false)],
        );
    }

    #[test]
    fn keysym_down_presses_once_and_keysym_up_releases() {
        let (mut input, backend) = controller();
        input.keysym_down(0x61).unwrap();
        input.keysym_down(0x61).unwrap(); // already held: no double press
        assert_eq!(backend.calls(), vec![Call::Key(0x61, true)]);
        input.keysym_up(0x61).unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0x61, true), Call::Key(0x61, false)],
        );
    }

    #[test]
    fn keysym_up_without_a_hold_does_nothing() {
        let (mut input, backend) = controller();
        input.keysym_up(0x62).unwrap();
        assert!(backend.calls().is_empty());
    }

    #[test]
    fn a_held_raw_keysym_is_released_by_release_all() {
        let (mut input, backend) = controller();
        input.keysym_down(0x61).unwrap();
        input.release_all().unwrap();
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0x61, true), Call::Key(0x61, false)],
        );
    }

    #[test]
    fn release_all_releases_raw_keysyms_newest_first() {
        let (mut input, backend) = controller();
        input.keysym_down(0x61).unwrap();
        input.keysym_down(0xffe1).unwrap();
        input.release_all().unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0x61, true),
                Call::Key(0xffe1, true),
                Call::Key(0xffe1, false),
                Call::Key(0x61, false),
            ],
        );
    }

    #[test]
    fn type_text_taps_each_character_in_order() {
        let (mut input, backend) = controller();
        input.type_text("ab").unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0x61, true),
                Call::Key(0x61, false),
                Call::Key(0x62, true),
                Call::Key(0x62, false),
            ],
        );
    }

    #[test]
    fn type_text_wraps_uppercase_with_shift() {
        let (mut input, backend) = controller();
        input.type_text("Hi").unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true),
                Call::Key(0x68, true),
                Call::Key(0x68, false),
                Call::Key(0xffe1, false),
                Call::Key(0x69, true),
                Call::Key(0x69, false),
            ],
        );
    }

    #[test]
    fn type_text_maps_newline_to_return_and_tab_to_tab() {
        let (mut input, backend) = controller();
        input.type_text("\n\t").unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xff0d, true),
                Call::Key(0xff0d, false),
                Call::Key(0xff09, true),
                Call::Key(0xff09, false),
            ],
        );
    }

    #[test]
    fn type_text_maps_control_characters_to_their_keys() {
        // The desktop viewer once sent Backspace's character (0x08) as text,
        // and the host failed with "no keycode for keysym 0x8".
        let (mut input, backend) = controller();
        input.type_text("\u{8}\u{1b}\u{7f}\u{3}").unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xff08, true),
                Call::Key(0xff08, false),
                Call::Key(0xff1b, true),
                Call::Key(0xff1b, false),
                Call::Key(0xffff, true),
                Call::Key(0xffff, false),
            ],
            "Backspace, Escape and Delete are typed; ETX (Ctrl+C's character) is skipped"
        );
    }

    #[test]
    fn type_text_stops_at_an_uninjectable_character() {
        let (mut input, backend) = controller();
        backend.fail_keysym(0x0100_4e2d); // a CJK code point the keymap lacks
        let err = input.type_text("a\u{4e2d}").unwrap_err();
        assert_eq!(err, SessionError::KeysymNotInKeymap(0x0100_4e2d));
        // 'a' was typed and released before the failure.
        assert_eq!(
            backend.calls(),
            vec![Call::Key(0x61, true), Call::Key(0x61, false)],
        );
    }

    #[test]
    fn release_all_releases_held_keys_newest_first() {
        let (mut input, backend) = controller();
        input.key_down(Key::Char('a')).unwrap();
        input.key_down(Key::Shift).unwrap();
        input.release_all().unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0x61, true),
                Call::Key(0xffe1, true),
                Call::Key(0xffe1, false),
                Call::Key(0x61, false),
            ],
        );
        assert!(input.held_keys().is_empty());
    }

    #[test]
    fn release_all_releases_held_buttons_and_keys_together() {
        let (mut input, backend) = controller();
        input.button_down(MouseButton::Left).unwrap();
        input.key_down(Key::Control).unwrap();
        input.release_all().unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Button(1, true),
                Call::Key(0xffe3, true),
                Call::Key(0xffe3, false),
                Call::Button(1, false),
            ],
        );
        assert!(input.held_buttons().is_empty());
        assert!(input.held_keys().is_empty());
    }

    #[test]
    fn release_all_releases_the_uppercase_wrap_shift() {
        let (mut input, backend) = controller();
        input.key_down(Key::Char('A')).unwrap();
        input.release_all().unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true),
                Call::Key(0x61, true),
                Call::Key(0x61, false),
                Call::Key(0xffe1, false),
            ],
        );
    }

    #[test]
    fn release_all_with_nothing_held_is_a_no_op() {
        let (mut input, backend) = controller();
        input.release_all().unwrap();
        assert!(backend.calls().is_empty());
    }

    #[test]
    fn release_all_reports_the_first_error_but_clears_state() {
        let (mut input, backend) = controller();
        input.key_down(Key::Char('a')).unwrap();
        input.button_down(MouseButton::Right).unwrap();
        input.key_down(Key::Control).unwrap();
        // Arm the failure after the presses: Control's release (0xffe3) fails.
        backend.fail_keysym(0xffe3);
        let err = input.release_all().unwrap_err();
        assert_eq!(err, SessionError::KeysymNotInKeymap(0xffe3));
        // State is cleared even though a release failed (nothing stays stuck).
        assert!(input.held_keys().is_empty());
        assert!(input.held_buttons().is_empty());
    }

    #[test]
    fn modifier_mask_is_zero_when_nothing_is_held() {
        let (input, _backend) = controller();
        assert_eq!(input.modifier_mask(), 0);
    }

    #[test]
    fn modifier_mask_reports_held_modifiers() {
        let (mut input, _backend) = controller();
        input.key_down(Key::Control).unwrap();
        input.key_down(Key::Alt).unwrap();
        assert_eq!(input.modifier_mask(), MOD_CONTROL | MOD_ALT);
        input.key_up(Key::Control).unwrap();
        assert_eq!(input.modifier_mask(), MOD_ALT);
    }

    #[test]
    fn modifier_mask_counts_the_virtual_shift_of_an_uppercase_wrap() {
        let (mut input, _backend) = controller();
        input.key_down(Key::Char('A')).unwrap();
        assert_eq!(input.modifier_mask(), MOD_SHIFT);
        input.release_all().unwrap();
        assert_eq!(input.modifier_mask(), 0);
    }

    #[test]
    fn caps_lock_and_num_lock_map_to_their_mask_bits() {
        let (mut input, _backend) = controller();
        input.key_down(Key::CapsLock).unwrap();
        input.key_down(Key::NumLock).unwrap();
        assert_eq!(input.modifier_mask(), MOD_LOCK | MOD_NUMLOCK);
    }

    #[test]
    fn meta_maps_to_the_mod4_bit() {
        let (mut input, _backend) = controller();
        input.key_down(Key::Meta).unwrap();
        assert_eq!(input.modifier_mask(), MOD_META);
    }

    #[test]
    fn held_keys_are_reported_in_press_order() {
        let (mut input, _backend) = controller();
        input.key_down(Key::Char('a')).unwrap();
        input.key_down(Key::Shift).unwrap();
        input.key_down(Key::Tab).unwrap();
        assert_eq!(
            input.held_keys(),
            vec![Key::Char('a'), Key::Shift, Key::Tab],
        );
    }

    #[test]
    fn type_text_with_held_shift_keeps_lowercase_lowercase_and_uppercase_correct() {
        // The wire holds Shift (keysym 0xffe1), then text "Aa" arrives.
        // 'A' (uppercase): the wrap presses Shift (already held, no-op on the
        // X server), presses 'a' (with Shift -> 'A'), releases 'a'; the wrap's
        // Shift release is skipped because the wire's Shift is still held.
        // 'a' (lowercase): Shift is released temporarily, 'a' is typed (without
        // Shift -> 'a'), Shift is restored.
        let (mut input, backend) = controller();
        input.keysym_down(0xffe1).unwrap(); // Shift held from the wire
        input.type_text("Aa").unwrap();
        input.keysym_up(0xffe1).unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true), // keysym_down: Shift
                Call::Key(0xffe1, true), // wrap Shift press for 'A'
                Call::Key(0x61, true),   // 'a' press (with Shift -> 'A')
                Call::Key(0x61, false),  // 'a' release
                // wrap Shift release SKIPPED (wire's Shift still held)
                Call::Key(0xffe1, false), // Shift release for lowercase 'a'
                Call::Key(0x61, true),    // 'a' press (without Shift -> 'a')
                Call::Key(0x61, false),   // 'a' release
                Call::Key(0xffe1, true),  // Shift restore
                Call::Key(0xffe1, false), // keysym_up: Shift
            ],
        );
    }

    #[test]
    fn type_text_without_held_shift_is_unchanged() {
        // No Shift held: the normal path, uppercase wraps Shift.
        let (mut input, backend) = controller();
        input.type_text("Aa").unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true),  // wrap Shift for 'A'
                Call::Key(0x61, true),    // 'a' press
                Call::Key(0x61, false),   // 'a' release
                Call::Key(0xffe1, false), // wrap Shift release
                Call::Key(0x61, true),    // 'a' press (lowercase)
                Call::Key(0x61, false),   // 'a' release
            ],
        );
    }

    #[test]
    fn key_up_with_held_shift_skips_the_wrap_release() {
        // Shift held from the wire, then an uppercase letter is held and
        // released: the wrap's Shift release is skipped.
        let (mut input, backend) = controller();
        input.keysym_down(0xffe1).unwrap();
        input.key_down(Key::Char('A')).unwrap();
        input.key_up(Key::Char('A')).unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true), // keysym_down
                Call::Key(0xffe1, true), // wrap Shift press
                Call::Key(0x61, true),   // 'a' press
                Call::Key(0x61, false),  // 'a' release
                                         // wrap Shift release skipped
            ],
        );
        // The wire's Shift is still held.
        assert!(input.held_keysyms().contains(&SHIFT_KEYSYM));
    }

    #[test]
    fn key_up_without_held_shift_releases_the_wrap() {
        // No Shift held: the normal path, the wrap's Shift is released.
        let (mut input, backend) = controller();
        input.key_down(Key::Char('A')).unwrap();
        input.key_up(Key::Char('A')).unwrap();
        assert_eq!(
            backend.calls(),
            vec![
                Call::Key(0xffe1, true),
                Call::Key(0x61, true),
                Call::Key(0x61, false),
                Call::Key(0xffe1, false),
            ],
        );
    }
}
