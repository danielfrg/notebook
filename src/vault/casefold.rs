//! Names made comparable the way a filesystem may compare them.

use std::collections::HashMap;
use std::sync::LazyLock;

use unicode_normalization::UnicodeNormalization;

use super::paths::lower;

/// Unicode full case folding, for every character it changes: `ß` to `ss`, `ſ` to `s`, `ς` to
/// `σ`. It is the table of the library the patterns were first matched with, so that a pattern
/// hides exactly what it always hid.
static FOLDING: LazyLock<HashMap<char, String>> = LazyLock::new(|| {
    let code = |hex: &str| u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);

    include_str!("casefold.txt")
        .lines()
        .filter_map(|line| {
            let mut codes = line.split(' ');
            let from = code(codes.next()?)?;

            Some((from, codes.filter_map(code).collect()))
        })
        .collect()
});

/// `name` with its accents in one form, every character folded to its full case folding, what
/// that leaves in lower case (the letters of Cherokee fold to capitals), and the accents put in
/// one form again, because folding may leave them in another.
pub fn fold_name(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.nfc() {
        match FOLDING.get(&c) {
            Some(to) => folded.extend(to.chars().map(lower)),
            None => folded.push(lower(c)),
        }
    }

    folded.nfc().collect()
}
