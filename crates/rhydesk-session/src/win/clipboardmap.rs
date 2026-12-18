//! The CF_UNICODETEXT mapping the Windows clipboard uses: the pure encoding
//! and decoding of clipboard text, kept outside the `#[cfg(target_os =
//! "windows")]` gate for the same reason [`super::winmap`] is - the rule and
//! its tests run on every platform's gate, while the unsafe Win32 calls that
//! move those bytes live behind the gate in [`super::clipboard`].
//!
//! The Windows clipboard carries text as UTF-16 with a NUL terminator
//! (CF_UNICODETEXT), so a session's text is encoded here before
//! `SetClipboardData` and decoded here after `GetClipboardData`. The size
//! bound is the seam's, on the UTF-8 length, so both platforms bound the same
//! untrusted payload the same way.

/// Encode text as the CF_UNICODETEXT units the clipboard carries: UTF-16 with
/// the NUL terminator `SetClipboardData` expects.
pub fn to_cf_unicode_text(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decode CF_UNICODETEXT units back to text: everything before the first NUL.
/// A payload with no terminator - a producer that forgot one - is decoded
/// whole rather than refused; the caller has already applied the size bound.
pub fn from_cf_unicode_text(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_text_round_trips_through_cf_unicode_text() {
        for text in ["", "plain", "rhYdesk ✓ café", "emoji \u{1f600}"] {
            let units = to_cf_unicode_text(text);
            assert_eq!(from_cf_unicode_text(&units), text, "{text:?}");
        }
    }

    #[test]
    fn the_clipboard_payload_is_nul_terminated() {
        let units = to_cf_unicode_text("text");
        assert_eq!(units.last(), Some(&0), "CF_UNICODETEXT ends with a NUL");
        assert_eq!(
            &units[..units.len() - 1],
            "text".encode_utf16().collect::<Vec<_>>().as_slice()
        );
    }

    #[test]
    fn decoding_stops_at_the_first_nul() {
        let mut units = to_cf_unicode_text("session");
        units.extend("trailing".encode_utf16());
        assert_eq!(from_cf_unicode_text(&units), "session");
    }

    #[test]
    fn an_unterminated_payload_decodes_whole() {
        let units: Vec<u16> = "no terminator".encode_utf16().collect();
        assert_eq!(from_cf_unicode_text(&units), "no terminator");
    }

    #[test]
    fn a_lone_surrogate_becomes_replacement_text_not_a_panic() {
        // Untrusted clipboard bytes can hold a lone surrogate; decoding must
        // not panic on it.
        let units = [0x41u16, 0xD800, 0x0000];
        assert_eq!(from_cf_unicode_text(&units), "A\u{FFFD}");
    }
}
