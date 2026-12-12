use bip39::Language;
use sha2::{Digest, Sha256};

/// Number of BIP-39 words in the verification phrase.
pub const PHRASE_WORD_COUNT: usize = 5;

/// Domain separator for the verification phrase, distinct from every other
/// domain in the protocol so a phrase can never collide with another value.
const PHRASE_DOMAIN: &[u8] = b"rhYdesk phrase v1";

/// Derive the verification phrase from the handshake transcript.
///
/// Both ends compute this independently from the same handshake hash, so two
/// people who compare the five words over a separate channel detect a
/// man-in-the-middle. The phrase takes the first 55 bits of
/// `SHA-256(domain || handshake_hash)`: the first seven bytes read as a
/// big-endian integer, then five 11-bit indices into the English BIP-39 word
/// list. Bits 55 down to 1 are used; bit 0 of the seven-byte integer is left
/// unused so the selection spans exactly 55 bits.
pub fn verification_phrase(handshake_hash: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PHRASE_DOMAIN);
    hasher.update(handshake_hash);
    let digest = hasher.finalize();

    let mut value: u64 = 0;
    for &byte in &digest[..7] {
        value = (value << 8) | u64::from(byte);
    }

    let words = Language::English.word_list();
    let mut phrase = String::with_capacity(PHRASE_WORD_COUNT * 12);
    for index in 0..PHRASE_WORD_COUNT {
        if index > 0 {
            phrase.push(' ');
        }
        let shift = 45 - 11 * index;
        let word = words[((value >> shift) & 0x7FF) as usize];
        phrase.push_str(word);
    }
    phrase
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_phrase_is_deterministic() {
        let hash = [7u8; 32];
        assert_eq!(verification_phrase(&hash), verification_phrase(&hash));
    }

    #[test]
    fn verification_phrase_has_five_english_words() {
        let phrase = verification_phrase(&[3u8; 32]);
        let words: Vec<&str> = phrase.split(' ').collect();
        assert_eq!(words.len(), PHRASE_WORD_COUNT);
        let word_list = Language::English.word_list();
        for word in &words {
            assert!(
                word_list.contains(word),
                "word {word:?} must be in the English BIP-39 word list"
            );
        }
    }

    #[test]
    fn verification_phrase_tracks_the_handshake_hash() {
        let first = verification_phrase(&[0u8; 32]);
        let second = verification_phrase(&[1u8; 32]);
        assert_ne!(first, second);
    }
}
