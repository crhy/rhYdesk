use std::fmt;

use hkdf::Hkdf;
use sha2::Sha256;

use crate::clock::Clock;

/// Tokens rotate every five minutes (design section 04: rotating opaque
/// tokens; the task fixes the rotation at five minutes).
pub const ROTATION_SECS: u64 = 300;

/// Length of a derived token, in bytes.
pub const TOKEN_LEN: usize = 16;

/// Length of the shared secret a token is derived from: the invitation's
/// pairing secret (design section 03), which both paired machines know.
pub const SECRET_LEN: usize = 16;

/// Length of a public key used to bind a pair token to one pair.
pub const KEY_LEN: usize = 32;

/// HKDF salt and info dedicated to invitation advertisement identifiers.
const INVITE_SALT: &[u8] = b"rhYdesk discovery v1 invitation";
const INVITE_INFO: &[u8] = b"invitation identifier";

/// HKDF salt and info dedicated to pair tokens.
const PAIR_SALT: &[u8] = b"rhYdesk discovery v1 pair";
const PAIR_INFO: &[u8] = b"pair token";

/// One rotating opaque token: a pseudorandom 16 bytes.
///
/// A token is never a name, a key or a device ID, and it reveals nothing
/// about the machine or the secret behind it. Tokens are advertised in the
/// clear, so they are not secret; the secret is what makes them unforgeable
/// and uncorrelatable across rotations.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct Token([u8; TOKEN_LEN]);

impl Token {
    /// Wrap 16 raw bytes.
    pub const fn from_bytes(bytes: [u8; TOKEN_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    pub const fn as_bytes(&self) -> &[u8; TOKEN_LEN] {
        &self.0
    }

    /// Lowercase hex display, 32 characters.
    pub fn to_hex(&self) -> String {
        hex_encode(&self.0)
    }

    /// Parse lowercase or uppercase hex of exactly [`TOKEN_LEN`] bytes.
    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = hex_decode(text)?;
        if bytes.len() != TOKEN_LEN {
            return None;
        }
        let mut array = [0u8; TOKEN_LEN];
        array.copy_from_slice(&bytes);
        Some(Self(array))
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The rotating opaque invitation identifier advertised while a share window
/// is open (design section 04). Derived from the invitation's pairing secret
/// and the current five-minute window; only someone holding the secret can
/// compute it, so a passer-by sees an opaque value that changes every five
/// minutes and cannot be correlated across rotations.
pub fn invitation_identifier(secret: &[u8; SECRET_LEN], clock: &dyn Clock) -> Token {
    let window = clock.epoch_secs() / ROTATION_SECS;
    derive(secret, INVITE_SALT, &windowed_info(INVITE_INFO, window))
}

/// The rotating pair-specific token for one pair of machines (design section
/// 04). Derived from the shared secret, the two public keys in a canonical
/// order and the current five-minute window, so the token belongs to exactly
/// this pair: the same secret with a different peer yields a different token,
/// and both machines derive the same value.
pub fn pair_token(
    secret: &[u8; SECRET_LEN],
    key_a: &[u8; KEY_LEN],
    key_b: &[u8; KEY_LEN],
    clock: &dyn Clock,
) -> Token {
    let window = clock.epoch_secs() / ROTATION_SECS;
    let (first, second) = ordered_keys(key_a, key_b);
    let mut info = Vec::with_capacity(PAIR_INFO.len() + 8 + 2 * KEY_LEN);
    info.extend_from_slice(PAIR_INFO);
    info.extend_from_slice(&window.to_be_bytes());
    info.extend_from_slice(first);
    info.extend_from_slice(second);
    derive(secret, PAIR_SALT, &info)
}

/// Whether `observed` is a valid invitation identifier for this secret,
/// allowing one window of clock skew in either direction.
pub fn invitation_matches(secret: &[u8; SECRET_LEN], observed: &Token, clock: &dyn Clock) -> bool {
    nearby_windows(clock.epoch_secs())
        .iter()
        .any(|window| derive_windowed(secret, INVITE_SALT, INVITE_INFO, *window) == *observed)
}

/// Whether `observed` is a valid pair token for this secret and this pair of
/// keys, allowing one window of clock skew in either direction.
pub fn pair_matches(
    secret: &[u8; SECRET_LEN],
    key_a: &[u8; KEY_LEN],
    key_b: &[u8; KEY_LEN],
    observed: &Token,
    clock: &dyn Clock,
) -> bool {
    let (first, second) = ordered_keys(key_a, key_b);
    nearby_windows(clock.epoch_secs()).iter().any(|window| {
        let mut info = Vec::with_capacity(PAIR_INFO.len() + 8 + 2 * KEY_LEN);
        info.extend_from_slice(PAIR_INFO);
        info.extend_from_slice(&window.to_be_bytes());
        info.extend_from_slice(first);
        info.extend_from_slice(second);
        derive(secret, PAIR_SALT, &info) == *observed
    })
}

fn derive(secret: &[u8; SECRET_LEN], salt: &[u8], info: &[u8]) -> Token {
    let hkdf = Hkdf::<Sha256>::new(Some(salt), secret);
    let mut out = [0u8; TOKEN_LEN];
    hkdf.expand(info, &mut out)
        .expect("16 bytes is a valid HKDF-SHA-256 output length");
    Token(out)
}

fn derive_windowed(secret: &[u8; SECRET_LEN], salt: &[u8], info: &[u8], window: u64) -> Token {
    derive(secret, salt, &windowed_info(info, window))
}

fn windowed_info(base: &[u8], window: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(base.len() + 8);
    out.extend_from_slice(base);
    out.extend_from_slice(&window.to_be_bytes());
    out
}

/// The rotation windows that may match: the current one plus one on each side,
/// so a peer whose clock is slightly off still discovers.
fn nearby_windows(epoch_secs: u64) -> Vec<u64> {
    let window = epoch_secs / ROTATION_SECS;
    let mut windows = vec![window];
    if window > 0 {
        windows.push(window - 1);
    }
    windows.push(window + 1);
    windows
}

/// Canonical order of two public keys: byte-lexicographic, smaller first, so
/// both machines of a pair derive the same token.
fn ordered_keys<'a>(
    a: &'a [u8; KEY_LEN],
    b: &'a [u8; KEY_LEN],
) -> (&'a [u8; KEY_LEN], &'a [u8; KEY_LEN]) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = (bytes[index] as char).to_digit(16)?;
        let low = (bytes[index + 1] as char).to_digit(16)?;
        out.push((high * 16 + low) as u8);
        index += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    #[test]
    fn invitation_identifier_rotates_every_five_minutes() {
        let secret = [0x21; SECRET_LEN];
        let clock = FakeClock::new(0);
        let first = invitation_identifier(&secret, &clock);
        clock.advance(ROTATION_SECS - 1);
        assert_eq!(invitation_identifier(&secret, &clock), first);
        clock.advance(1);
        assert_ne!(invitation_identifier(&secret, &clock), first);
    }

    #[test]
    fn pair_token_is_pair_specific_and_symmetric() {
        let secret = [0x21; SECRET_LEN];
        let clock = FakeClock::new(1000);
        let key_a = [0x11; KEY_LEN];
        let key_b = [0x22; KEY_LEN];
        let key_c = [0x33; KEY_LEN];
        let ab = pair_token(&secret, &key_a, &key_b, &clock);
        assert_eq!(ab, pair_token(&secret, &key_b, &key_a, &clock));
        assert_ne!(ab, pair_token(&secret, &key_a, &key_c, &clock));
        assert_ne!(ab, invitation_identifier(&secret, &clock));
    }

    #[test]
    fn pair_token_rotates_every_five_minutes() {
        let secret = [0x21; SECRET_LEN];
        let clock = FakeClock::new(0);
        let key_a = [0x11; KEY_LEN];
        let key_b = [0x22; KEY_LEN];
        let first = pair_token(&secret, &key_a, &key_b, &clock);
        clock.set(ROTATION_SECS);
        assert_ne!(pair_token(&secret, &key_a, &key_b, &clock), first);
    }

    #[test]
    fn matches_allow_one_window_of_clock_skew() {
        let secret = [0x21; SECRET_LEN];
        let key_a = [0x11; KEY_LEN];
        let key_b = [0x22; KEY_LEN];
        let clock = FakeClock::new(ROTATION_SECS + 10);
        let token = pair_token(&secret, &key_a, &key_b, &clock);
        // The peer's clock is 10 s behind, inside the previous window.
        assert!(pair_matches(
            &secret,
            &key_a,
            &key_b,
            &token,
            &FakeClock::new(ROTATION_SECS - 5)
        ));
        // Two windows off does not match.
        assert!(!pair_matches(
            &secret,
            &key_a,
            &key_b,
            &token,
            &FakeClock::new(3 * ROTATION_SECS + 10)
        ));
        // A wrong secret never matches.
        assert!(!pair_matches(
            &[0x99; SECRET_LEN],
            &key_a,
            &key_b,
            &token,
            &clock
        ));
    }

    #[test]
    fn invitation_matches_accept_only_the_derived_identifier() {
        let secret = [0x21; SECRET_LEN];
        let clock = FakeClock::new(42);
        let token = invitation_identifier(&secret, &clock);
        assert!(invitation_matches(&secret, &token, &clock));
        assert!(!invitation_matches(&[0x22; SECRET_LEN], &token, &clock));
        assert!(!invitation_matches(
            &secret,
            &Token::from_bytes([0; TOKEN_LEN]),
            &clock
        ));
    }

    #[test]
    fn tokens_round_trip_through_hex() {
        let token = Token::from_bytes([0xab; TOKEN_LEN]);
        let hex = token.to_hex();
        assert_eq!(hex.len(), 2 * TOKEN_LEN);
        assert_eq!(Token::from_hex(&hex), Some(token));
        assert_eq!(Token::from_hex(&hex.to_uppercase()), Some(token));
        assert_eq!(Token::from_hex("abc"), None);
        assert_eq!(Token::from_hex(&"00".repeat(TOKEN_LEN + 1)), None);
    }
}
