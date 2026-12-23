//! The Windows side of the session clipboard (task rd46b): the Win32
//! clipboard, CF_UNICODETEXT, session-scoped and off unless granted.
//!
//! Text moves both ways through the same seam the X11 selection owner uses:
//! `SetClipboardData` puts a session's text on the clipboard,
//! `GetClipboardData` reads what the desktop holds, and the portable seam
//! ([`crate::clipboard`]) owns the grant and the size bound in front of both.
//! The payload is a GMEM_MOVEABLE global-heap block of NUL-terminated UTF-16
//! (see [`super::clipboardmap`]); the clipboard takes ownership of the block
//! on a successful set, so a failed set frees it here.
//!
//! Two limits are documented rather than papered over. Only CF_UNICODETEXT is
//! synced - the format Windows clipboard applications agree on - so a peer
//! holding only the legacy CF_TEXT/CF_OEMTEXT shapes is reported as no text
//! rather than guessed at. And the clipboard is pulled when the peer asks,
//! never pushed: a format listener (`AddClipboardFormatListener` and
//! `WM_CLIPBOARDUPDATE`) needs a message pump, and this crate has no window
//! and no pump - the X11 side pulls the same way, with `ConvertSelection` - so
//! neither platform pushes.
//!
//! These calls only exist behind the Windows gate; on a runner without an
//! interactive desktop the desktop tests skip (or fail, with
//! `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1`), exactly as the capturer's and the
//! injector's do.

use crate::win::{backend_error, clipboardmap, ffi};
use crate::{Result, SessionError};

/// The session's clipboard backend. It holds no state but what it last put on
/// the clipboard, which is what the release compares against.
#[derive(Default)]
pub(crate) struct Backend {
    /// The text this session last set, kept so a release can tell the
    /// clipboard's text apart from text someone else put there meanwhile.
    text: Option<String>,
}

impl Backend {
    /// A session clipboard that has put nothing on the desktop clipboard yet.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Put text on the clipboard. The portable seam has already checked the
    /// grant and the [`crate::CLIPBOARD_MAX_BYTES`] bound; the bound is
    /// checked again with the same rule so the invariant holds here too.
    pub(crate) fn set_text(&mut self, text: &str) -> Result<()> {
        if !crate::clipboard::within_bound(text) {
            return Err(SessionError::TooLarge);
        }
        let units = clipboardmap::to_cf_unicode_text(text);
        let size = units.len() * std::mem::size_of::<u16>();
        with_clipboard("OpenClipboard", || {
            // SAFETY: the clipboard is open for this task (with_clipboard
            // opened it and has not closed it), and EmptyClipboard takes no
            // arguments: it only drops the previous owner's data.
            if unsafe { ffi::EmptyClipboard() } == 0 {
                return Err(backend_error("EmptyClipboard"));
            }
            // SAFETY: `size` is the exact byte length of `units`, and the
            // seam's bound limits what the clipboard is asked for, so this is
            // a block the payload fits.
            let handle = unsafe { ffi::GlobalAlloc(ffi::GMEM_MOVEABLE, size) };
            if handle.is_null() {
                return Err(backend_error("GlobalAlloc"));
            }
            // SAFETY: `handle` is the live block GlobalAlloc just returned and
            // GlobalLock maps it for writing; the pointer it returns is valid
            // for `size` bytes, which is exactly what the copy below writes
            // (units.len() * size_of::<u16>() == size).
            let dest = unsafe { ffi::GlobalLock(handle) };
            if dest.is_null() {
                // SAFETY: `handle` came from GlobalAlloc above and has not
                // been handed to the clipboard, so this frees it exactly once.
                unsafe {
                    ffi::GlobalFree(handle);
                }
                return Err(backend_error("GlobalLock"));
            }
            // SAFETY: `dest` points at `size` writable bytes and `units` is
            // exactly `size` bytes of live u16 values, so the copy is in
            // bounds; GlobalUnlock then releases the block for the clipboard.
            unsafe {
                std::ptr::copy_nonoverlapping(units.as_ptr(), dest as *mut u16, units.len());
                ffi::GlobalUnlock(handle);
                // SAFETY: `handle` is a GMEM_MOVEABLE block holding a
                // NUL-terminated CF_UNICODETEXT payload of the right length,
                // and the clipboard is open. On success the clipboard owns the
                // block and this must not free it; on failure it took no
                // ownership, so the block is freed below.
                if ffi::SetClipboardData(ffi::CF_UNICODETEXT, handle).is_null() {
                    ffi::GlobalFree(handle);
                    return Err(backend_error("SetClipboardData"));
                }
            }
            Ok(())
        })?;
        self.text = Some(text.to_owned());
        Ok(())
    }

    /// Read the clipboard as text. `Ok(None)` means the desktop holds no
    /// CF_UNICODETEXT text for this session to serve, or the desktop marks the
    /// clipboard as a password manager's excluded payload (issue #20).
    pub(crate) fn get_text(&mut self) -> Result<Option<String>> {
        with_clipboard("OpenClipboard", || {
            if password_manager_excluded() {
                return Ok(None);
            }
            match handle_of_clipboard()? {
                Some(handle) => read_locked_text(handle),
                None => Ok(None),
            }
        })
    }

    /// Release the session's claim on the clipboard: the Windows shape of the
    /// session-scoped rule. The clipboard has no selection ownership to give
    /// up, so the release empties it - but only while it still holds this
    /// session's text. Text someone else put there while the session ran is
    /// left alone, because it is not the session's to clear.
    ///
    /// Best effort: a clipboard that will not open leaves the session's text
    /// on it, and the next release clears it.
    pub(crate) fn release(&mut self) {
        let Some(text) = self.text.take() else {
            return;
        };
        let _ = with_clipboard("OpenClipboard", || {
            if let Some(handle) = handle_of_clipboard()? {
                if read_locked_text(handle)?.as_deref() == Some(text.as_str()) {
                    // SAFETY: the clipboard is open for this task and holds
                    // this session's text (compared above), so EmptyClipboard
                    // drops it.
                    if unsafe { ffi::EmptyClipboard() } == 0 {
                        return Err(backend_error("EmptyClipboard"));
                    }
                }
            }
            Ok(())
        });
    }
}

/// Whether the desktop marks the clipboard as a password manager's excluded
/// payload (issue #20): a password manager sets the
/// `ExcludeClipboardContentFromMonitorProcessing` format alongside its text,
/// and a session must not copy it. The caller holds the open clipboard.
fn password_manager_excluded() -> bool {
    let name: Vec<u16> = "ExcludeClipboardContentFromMonitorProcessing"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string that lives for the call;
    // RegisterClipboardFormatW copies the name and returns its format id.
    let format = unsafe { ffi::RegisterClipboardFormatW(name.as_ptr()) };
    // SAFETY: the clipboard is open for this task and the format check reads
    // its format list, which nothing else can change while it is open.
    unsafe { ffi::IsClipboardFormatAvailable(format) != 0 }
}

/// The clipboard's CF_UNICODETEXT handle, or `None` when the desktop holds no
/// text format this session would serve. The caller holds the open clipboard.
fn handle_of_clipboard() -> Result<Option<*mut std::os::raw::c_void>> {
    // SAFETY: the clipboard is open for this task, and the format check reads
    // its format list, which nothing else can change while it is open.
    if unsafe { ffi::IsClipboardFormatAvailable(ffi::CF_UNICODETEXT) } == 0 {
        return Ok(None);
    }
    // SAFETY: the clipboard is open and holds CF_UNICODETEXT (checked above),
    // so GetClipboardData returns a handle to it; the handle belongs to the
    // clipboard and is unlocked as soon as the read is done.
    let handle = unsafe { ffi::GetClipboardData(ffi::CF_UNICODETEXT) };
    Ok(if handle.is_null() { None } else { Some(handle) })
}

/// Read a clipboard text handle into text, bounded by
/// [`crate::CLIPBOARD_MAX_BYTES`]: the clipboard's own size report is checked
/// before anything is copied out of the block (untrusted input).
fn read_locked_text(handle: *mut std::os::raw::c_void) -> Result<Option<String>> {
    // SAFETY: `handle` is the live block the clipboard handed out and
    // GlobalLock maps it for reading; the pointer is valid for GlobalSize's
    // bytes, and GlobalUnlock below ends the mapping.
    let source = unsafe { ffi::GlobalLock(handle) };
    if source.is_null() {
        return Err(backend_error("GlobalLock"));
    }
    // SAFETY: `handle` is the block GlobalLock just mapped, so GlobalSize
    // reports its length.
    let size = unsafe { ffi::GlobalSize(handle) };
    if size > crate::CLIPBOARD_MAX_BYTES * std::mem::size_of::<u16>() {
        // SAFETY: `handle` is the block GlobalLock mapped above; unlocking it
        // ends the mapping and the clipboard keeps the block.
        unsafe {
            ffi::GlobalUnlock(handle);
        }
        return Err(SessionError::TooLarge);
    }
    // SAFETY: the block is at least `size / 2` u16 values long and `size`
    // passed the bound above, so the slice is in bounds; the mapping ends
    // immediately after and the clipboard keeps the block.
    let units = unsafe { std::slice::from_raw_parts(source as *const u16, size / 2) };
    let text = clipboardmap::from_cf_unicode_text(units);
    // SAFETY: `handle` is the block GlobalLock mapped; unlocking it ends the
    // mapping and the clipboard keeps the block.
    unsafe {
        ffi::GlobalUnlock(handle);
    }
    Ok(Some(text))
}

/// Run `f` with the clipboard open and always close it again: an early return
/// must not leave the clipboard locked for the whole desktop.
fn with_clipboard<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // SAFETY: OpenClipboard claims the clipboard for the calling task - the
    // NULL owner is what a windowless session host has - and returns non-zero
    // on success; CloseClipboard below releases exactly this claim.
    if unsafe { ffi::OpenClipboard(std::ptr::null_mut()) } == 0 {
        return Err(backend_error(what));
    }
    let result = f();
    // SAFETY: the clipboard is open (this call opened it and `f` never closed
    // it), so CloseClipboard releases the claim OpenClipboard made.
    if unsafe { ffi::CloseClipboard() } == 0 && result.is_ok() {
        return Err(backend_error("CloseClipboard"));
    }
    result
}

#[cfg(all(target_os = "windows", test))]
mod tests {
    use super::*;
    use crate::clipboard::{ClipboardGrant, SessionClipboard};
    use crate::win::desktop_or_skip;

    /// The clipboard is one process-wide resource, so the desktop tests take
    /// it one at a time: two of them at once would empty or read each other's
    /// text and fail for reasons that are not the code's.
    static CLIPBOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn desktop<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Option<T> {
        let _guard = CLIPBOARD.lock().unwrap_or_else(|err| err.into_inner());
        desktop_or_skip(what, f())
    }

    fn session(grant: ClipboardGrant) -> SessionClipboard {
        SessionClipboard::new(grant)
    }

    #[test]
    fn clipboard_text_round_trips_on_the_windows_desktop() {
        desktop("clipboard round trip", || {
            let mut clip = session(ClipboardGrant::Granted);
            clip.set_text("rhYdesk clipboard ✓ café")?;
            assert_eq!(
                clip.get_text().unwrap().as_deref(),
                Some("rhYdesk clipboard ✓ café"),
            );
            Ok(())
        });
    }

    #[test]
    fn a_password_manager_excluded_clipboard_is_skipped() {
        // Issue #20: a password manager marks its clipboard with the
        // ExcludeClipboardContentFromMonitorProcessing format; the session must
        // not copy it, so a reader sees no text.
        desktop("clipboard exclude", || {
            let mut clip = session(ClipboardGrant::Granted);
            clip.set_text("hunter2")?;
            with_clipboard("OpenClipboard", || {
                // SAFETY: the clipboard is open for this task and EmptyClipboard
                // drops the previous owner's data.
                if unsafe { ffi::EmptyClipboard() } == 0 {
                    return Err(backend_error("EmptyClipboard"));
                }
                let name: Vec<u16> = "ExcludeClipboardContentFromMonitorProcessing"
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                // SAFETY: `name` is a NUL-terminated UTF-16 string that lives
                // for the call; RegisterClipboardFormatW returns its format id.
                let format = unsafe { ffi::RegisterClipboardFormatW(name.as_ptr()) };
                // SAFETY: a GMEM_MOVEABLE block of the clipboard's own size,
                // handed to SetClipboardData which takes ownership on success.
                let handle = unsafe { ffi::GlobalAlloc(ffi::GMEM_MOVEABLE, 2) };
                if handle.is_null() {
                    return Err(backend_error("GlobalAlloc"));
                }
                // SAFETY: the clipboard is open and handle is the block just
                // allocated; on success the clipboard owns it.
                if unsafe { ffi::SetClipboardData(format, handle).is_null() } {
                    // SAFETY: the call failed, so handle is still ours to free.
                    unsafe {
                        ffi::GlobalFree(handle);
                    }
                    return Err(backend_error("SetClipboardData"));
                }
                Ok(())
            })?;
            assert_eq!(
                clip.get_text().unwrap(),
                None,
                "a password manager's excluded clipboard is skipped"
            );
            Ok(())
        });
    }

    #[test]
    fn a_denied_session_cannot_touch_the_windows_clipboard() {
        desktop("clipboard grant", || {
            let mut denied = session(ClipboardGrant::Denied);
            assert_eq!(
                denied.set_text("should not stick").unwrap_err(),
                SessionError::NotGranted
            );
            let mut granted = session(ClipboardGrant::Granted);
            granted.set_text("allowed")?;
            assert_eq!(granted.get_text().unwrap().as_deref(), Some("allowed"));
            Ok(())
        });
    }

    #[test]
    fn releasing_a_session_clears_the_clipboard_it_filled() {
        desktop("clipboard release", || {
            {
                let mut clip = session(ClipboardGrant::Granted);
                clip.set_text("session secret")?;
            }
            // The session is gone: its text must not linger on the desktop.
            let mut fresh = session(ClipboardGrant::Granted);
            assert_eq!(fresh.get_text().unwrap(), None);
            Ok(())
        });
    }

    #[test]
    fn revoking_clears_the_clipboard_and_stops_the_session_using_it() {
        desktop("clipboard revoke", || {
            let mut clip = session(ClipboardGrant::Granted);
            clip.set_text("secret")?;
            clip.revoke();
            assert!(!clip.is_granted());
            let mut fresh = session(ClipboardGrant::Granted);
            assert_eq!(fresh.get_text().unwrap(), None);
            assert_eq!(clip.set_text("more").unwrap_err(), SessionError::NotGranted);
            Ok(())
        });
    }
}
