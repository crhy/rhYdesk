use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

/// The design limit: at most 64 visible characters, counted as grapheme
/// clusters (design section 01: "allow 64 visible characters").
pub const MAX_NAME_GRAPHEMES: usize = 64;

/// Why a candidate name was rejected (design section 01: "Trim whitespace,
/// reject empty names and control characters, allow 64 visible characters").
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum RenameError {
    #[error("name is empty")]
    Empty,
    #[error("name contains control character {0:?}")]
    Control(char),
    #[error("name is too long: {0} visible characters, at most {MAX_NAME_GRAPHEMES}")]
    TooLong(usize),
}

/// Apply the rename rules to a candidate name: trim surrounding whitespace,
/// reject empty names and control characters, and count visible characters as
/// extended grapheme clusters against [`MAX_NAME_GRAPHEMES`]. Returns the
/// trimmed name when it is valid.
///
/// Renaming never changes the key or any grant; this function only produces
/// the new alias string.
pub fn validate_name(candidate: &str) -> Result<String, RenameError> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(RenameError::Empty);
    }
    if let Some(control) = trimmed.chars().find(|c| c.is_control()) {
        return Err(RenameError::Control(control));
    }
    let clusters = trimmed.graphemes(true).count();
    if clusters > MAX_NAME_GRAPHEMES {
        return Err(RenameError::TooLong(clusters));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_trims_whitespace_and_keeps_inner_spaces() {
        assert_eq!(validate_name("  Studio PC  ").unwrap(), "Studio PC");
        assert_eq!(validate_name("\tRoad laptop\n").unwrap(), "Road laptop");
    }

    #[test]
    fn rename_rejects_empty_names() {
        assert_eq!(validate_name(""), Err(RenameError::Empty));
        assert_eq!(validate_name("   "), Err(RenameError::Empty));
        assert_eq!(validate_name("\t\n "), Err(RenameError::Empty));
    }

    #[test]
    fn rename_rejects_control_characters() {
        assert_eq!(
            validate_name("St\u{7f}udio"),
            Err(RenameError::Control('\u{7f}'))
        );
        assert_eq!(validate_name("a\u{0}b"), Err(RenameError::Control('\u{0}')));
        assert_eq!(
            validate_name("line\nbreak"),
            Err(RenameError::Control('\n'))
        );
    }

    #[test]
    fn rename_allows_up_to_64_visible_characters() {
        let exactly = "a".repeat(MAX_NAME_GRAPHEMES);
        assert_eq!(validate_name(&exactly).unwrap().len(), MAX_NAME_GRAPHEMES);
    }

    #[test]
    fn rename_counts_grapheme_clusters_not_bytes_or_chars() {
        // 64 combining sequences are 64 grapheme clusters (128 chars).
        let combining = "e\u{301}".repeat(MAX_NAME_GRAPHEMES);
        assert_eq!(validate_name(&combining).unwrap().chars().count(), 128);
        // 64 flag sequences are 64 grapheme clusters (128 chars).
        let flags = "\u{1F1F7}\u{1F1FA}".repeat(MAX_NAME_GRAPHEMES);
        assert!(validate_name(&flags).is_ok());
        // One cluster over the limit is rejected even though each is one char.
        let too_long = "a".repeat(MAX_NAME_GRAPHEMES + 1);
        assert_eq!(validate_name(&too_long), Err(RenameError::TooLong(65)));
        // 65 clusters of two chars each is also rejected.
        let clusters = "e\u{301}".repeat(MAX_NAME_GRAPHEMES + 1);
        assert_eq!(validate_name(&clusters), Err(RenameError::TooLong(65)));
    }
}
