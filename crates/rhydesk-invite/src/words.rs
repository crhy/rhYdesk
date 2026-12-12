use std::fmt;

use bip39::{Error as Bip39Error, Language, Mnemonic};
use rand_core::{OsRng, RngCore};
use thiserror::Error;
use zeroize::Zeroize;

/// How many words an invitation key has: 128 bits of entropy plus 4 checksum
/// bits, rendered as twelve BIP-39 English words (design section 03).
pub const WORD_COUNT: usize = 12;

/// Length of the secret behind the words, in bytes (128 bits).
pub const SECRET_LEN: usize = 16;

/// The 128-bit secret behind a twelve-word invitation key (design section 03).
///
/// These words are an invitation key, never a wallet seed: they unlock a
/// protected invitation envelope and are unrelated to any wallet or device
/// recovery phrase. The secret comes from the OS random source, is zeroized on
/// drop and is never printed by `Debug`. The protocol never compares words to
/// authenticate (the envelope is verified by its AEAD tag), so equality exists
/// only for tests and convenience, just as the invitation type's does.
#[derive(PartialEq, Eq)]
pub struct InvitationWords {
    secret: [u8; SECRET_LEN],
}

impl InvitationWords {
    /// A fresh key: 128 random bits from the OS random source.
    pub fn generate() -> Self {
        let mut secret = [0u8; SECRET_LEN];
        OsRng.fill_bytes(&mut secret);
        Self { secret }
    }

    /// Wrap an existing 128-bit secret.
    pub fn from_entropy(secret: [u8; SECRET_LEN]) -> Self {
        Self { secret }
    }

    /// The raw 128-bit secret. Read-only access; never log it.
    pub fn as_bytes(&self) -> &[u8; SECRET_LEN] {
        &self.secret
    }

    /// The twelve BIP-39 English words, space-separated, for display.
    ///
    /// Sixteen bytes of entropy always form a valid mnemonic, so this cannot
    /// fail.
    pub fn to_words(&self) -> String {
        let mnemonic = Mnemonic::from_entropy_in(Language::English, &self.secret)
            .expect("16 bytes of entropy is always valid BIP-39");
        mnemonic.words().collect::<Vec<_>>().join(" ")
    }
}

impl Drop for InvitationWords {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl fmt::Debug for InvitationWords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitationWords")
            .field("words", &"[redacted]")
            .finish()
    }
}

/// Errors while parsing typed invitation words.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum WordsError {
    /// The input is not exactly [`WORD_COUNT`] words.
    #[error("invitation key has {0} words, expected {WORD_COUNT}")]
    NotTwelveWords(usize),
    /// The word at `0` (zero-based) is not in the BIP-39 English word list.
    #[error("word {0} is not in the BIP-39 English word list: {1:?}")]
    UnknownWord(usize, String),
    /// The words parse to valid English words but their checksum does not
    /// match, so at least one word is mistyped.
    #[error("invitation key checksum does not match")]
    ChecksumFailed,
}

/// Parse typed invitation words.
///
/// Case-insensitive, leading and trailing space is trimmed, and any whitespace
/// (spaces, tabs, newlines, runs of them) is accepted between words. Reports
/// which word is unknown, or that the checksum failed (design section 03).
pub fn parse_words(text: &str) -> Result<InvitationWords, WordsError> {
    // The English word list is lowercase ASCII, so lowercasing makes the
    // lookup case-insensitive; split_whitespace trims and accepts any
    // whitespace between words.
    let lowered = text.to_lowercase();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    if words.len() != WORD_COUNT {
        return Err(WordsError::NotTwelveWords(words.len()));
    }
    let joined = words.join(" ");
    let mnemonic = match Mnemonic::parse_in_normalized(Language::English, &joined) {
        Ok(mnemonic) => mnemonic,
        Err(Bip39Error::UnknownWord(index)) => {
            return Err(WordsError::UnknownWord(index, words[index].to_string()));
        }
        Err(Bip39Error::InvalidChecksum) => return Err(WordsError::ChecksumFailed),
        // Twelve English words always pass BIP-39's word-count check and
        // English is pinned, so the remaining errors cannot occur here.
        Err(Bip39Error::BadWordCount(count)) => return Err(WordsError::NotTwelveWords(count)),
        Err(Bip39Error::BadEntropyBitCount(_)) | Err(Bip39Error::AmbiguousLanguages(_)) => {
            return Err(WordsError::ChecksumFailed);
        }
    };
    let entropy = mnemonic.to_entropy();
    let mut secret = [0u8; SECRET_LEN];
    // Twelve words always carry exactly 16 bytes of entropy.
    secret.copy_from_slice(&entropy);
    Ok(InvitationWords::from_entropy(secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The BIP-39 test vector for 128-bit all-zero entropy: twelve words whose
    /// last word carries the four checksum bits.
    const ALL_ZERO_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                                 abandon abandon abandon about";

    #[test]
    fn words_round_trip_through_the_secret() {
        let words = InvitationWords::generate();
        let rendered = words.to_words();
        let parsed = parse_words(&rendered).unwrap();
        assert_eq!(parsed.as_bytes(), words.as_bytes());
        assert_eq!(rendered.split_whitespace().count(), WORD_COUNT);
    }

    #[test]
    fn all_zero_entropy_is_the_abandon_test_vector() {
        let words = InvitationWords::from_entropy([0u8; SECRET_LEN]);
        assert_eq!(words.to_words(), ALL_ZERO_WORDS);
        // The rendered words parse back to the same secret.
        let parsed = parse_words(ALL_ZERO_WORDS).unwrap();
        assert_eq!(parsed.as_bytes(), &[0u8; SECRET_LEN]);
    }

    #[test]
    fn generated_words_are_unique_and_use_the_os_rng() {
        let first = InvitationWords::generate();
        let second = InvitationWords::generate();
        assert_ne!(first.as_bytes(), second.as_bytes());
    }

    #[test]
    fn parse_is_case_insensitive_and_accepts_any_whitespace() {
        let words = InvitationWords::from_entropy([0u8; SECRET_LEN]);
        let rendered = words.to_words();
        let messy = format!("  {}  \n\t ", rendered.to_uppercase());
        let parsed = parse_words(&messy).unwrap();
        assert_eq!(parsed.as_bytes(), words.as_bytes());
    }

    #[test]
    fn a_bad_checksum_is_detected() {
        // Swap the last word so the checksum bits no longer match.
        let bad =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
                   abandon abandon";
        assert_eq!(parse_words(bad), Err(WordsError::ChecksumFailed));
    }

    #[test]
    fn an_unknown_word_is_named() {
        let typed = "abandon abandon abandon abandon abandon abandon zzzzz abandon abandon \
                     abandon abandon about";
        assert_eq!(
            parse_words(typed),
            Err(WordsError::UnknownWord(6, "zzzzz".to_string()))
        );
    }

    #[test]
    fn the_wrong_word_count_is_rejected() {
        assert_eq!(parse_words(""), Err(WordsError::NotTwelveWords(0)));
        assert_eq!(
            parse_words("abandon abandon abandon"),
            Err(WordsError::NotTwelveWords(3))
        );
        // Thirteen words is too many even though every word is valid.
        let thirteen = format!("{ALL_ZERO_WORDS} about");
        assert_eq!(parse_words(&thirteen), Err(WordsError::NotTwelveWords(13)));
    }

    #[test]
    fn debug_never_shows_the_words() {
        let words = InvitationWords::from_entropy([0u8; SECRET_LEN]);
        let shown = format!("{:?}", words);
        assert!(shown.contains("[redacted]"), "{shown}");
        assert!(!shown.contains("abandon"), "{shown}");
    }
}
