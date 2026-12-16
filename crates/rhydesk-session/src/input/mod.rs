//! Input injection for a rhYdesk session: pointer, keyboard, held state and
//! release-all on transport loss (design section 06: "Release held keys and
//! buttons immediately on transport loss").
//!
//! [`InputController`] is generic over a [`Backend`]: the X11 implementation
//! ([`X11Backend`]) injects through XTEST on desktop Unix, the Windows
//! implementation ([`crate::win::input::WinInputBackend`]) through SendInput,
//! and tests drive it with a recording mock. The controller owns the
//! held-key/held-button bookkeeping, the modifier-aware uppercase wrap and
//! `release_all`; the backend only moves keysyms and buttons.

mod controller;
mod keysym;
// The XTEST backend injects into the local X11 display; Android is a
// controller only and sends input events over the transport instead, and
// Windows injects through its own SendInput backend under `crate::win`.
#[cfg(all(unix, not(target_os = "android")))]
mod x11;

pub use controller::{Backend, InputController};
pub use keysym::{
    Key, MouseButton, MOD_ALT, MOD_CONTROL, MOD_LOCK, MOD_META, MOD_NUMLOCK, MOD_SHIFT,
};
#[cfg(all(unix, not(target_os = "android")))]
pub use x11::X11Backend;
