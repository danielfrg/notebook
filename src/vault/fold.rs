//! How search compares text: without accents and without case.

use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use super::paths::lower;

/// A nonspacing mark, which is what a decomposed accent is.
pub fn is_combining_mark(c: char) -> bool {
    get_general_category(c) == GeneralCategory::NonspacingMark
}

/// `text` the way search compares it: decomposed, without its combining marks, and in lower
/// case. `Peña`, `PEÑA` and `pena` fold to the same text, and so do the composed and the
/// decomposed spelling of an accent. Folding twice changes nothing more.
pub fn fold(text: &str) -> String {
    // Most text is ASCII, and for that the work is a lower-casing.
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }

    text.nfd()
        .filter(|c| c.is_ascii() || !is_combining_mark(*c))
        .map(|c| if c.is_ascii() { c.to_ascii_lowercase() } else { lower(c) })
        .collect()
}
