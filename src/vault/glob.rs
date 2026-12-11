//! The patterns that hide paths from agents.

use std::sync::Arc;

pub use super::casefold::fold_name;

/// Whether a note is visible, given its path in the vault.
pub type Filter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The names of a pattern, followed by a `**` that lets the match stop at any folder on the way
/// to a path.
struct Glob(Vec<String>);

impl Glob {
    fn compile(pattern: &str) -> Self {
        let mut names: Vec<String> = fold_name(pattern).split('/').map(str::to_owned).collect();
        names.push("**".to_owned());

        Self(names)
    }

    /// Whether the glob matches all the names of a path.
    fn matches(&self, names: &[&str]) -> bool {
        let glob = &self.0;
        // On a mismatch, go back to the last `**` and let it take one more name.
        let (mut p, mut n) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while n < names.len() {
            if p < glob.len() && glob[p] == "**" {
                star = Some((p, n));
                p += 1;
            } else if p < glob.len() && match_name(&glob[p], names[n]) {
                p += 1;
                n += 1;
            } else if let Some((star_p, star_n)) = star {
                star = Some((star_p, star_n + 1));
                p = star_p + 1;
                n = star_n + 1;
            } else {
                return false;
            }
        }
        while p < glob.len() && glob[p] == "**" {
            p += 1;
        }

        p == glob.len()
    }
}

/// Whether one name of a pattern, with its `*` and `?`, matches `name`.
fn match_name(pattern: &str, name: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern == name;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    // After the last `*` in the pattern, and where in the name it has got to.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() {
            match pattern[p] {
                '*' => {
                    while p < pattern.len() && pattern[p] == '*' {
                        p += 1;
                    }
                    if p == pattern.len() {
                        return true;
                    }
                    star = Some((p, n));
                    continue;
                }
                '?' => {
                    p += 1;
                    n += 1;
                    continue;
                }
                c if c == name[n] => {
                    p += 1;
                    n += 1;
                    continue;
                }
                _ => {}
            }
        }
        let Some((star_p, star_n)) = star else {
            return false;
        };
        star = Some((star_p, star_n + 1));
        p = star_p;
        n = star_n + 1;
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }

    p == pattern.len()
}

/// Whether `pattern` matches `path`, or a folder above it, so a pattern that names a folder
/// also matches everything in it. Both are split on `/` and matched from the top of the vault,
/// one name at a time: `*` is any run of characters inside a name, `?` is one character, and a
/// name that is `**` is any number of names, none included. Nothing else is special. Names are
/// compared by character, without regard to case, which is folded in full: a filesystem may
/// take `tranſcripts` for `transcripts`, and a pattern that did not hide it would show what it
/// was meant to hide.
pub fn matches(pattern: &str, path: &str) -> bool {
    let path = fold_name(path);
    let names: Vec<&str> = path.split('/').collect();

    Glob::compile(pattern).matches(&names)
}

/// An exclude pattern in the form that is matched: white space around it and one trailing `/`
/// are trimmed, and nothing else is rewritten. What is left must not be empty, start with `/`
/// or hold a backslash, and none of its names may be empty, `.` or `..`: such a pattern can
/// never match a path, and an exclude that silently hides nothing would show what it was meant
/// to hide.
pub fn normalize(pattern: &str) -> Result<String, String> {
    let trimmed = pattern.trim_matches(is_go_space);
    let canonical = trimmed.strip_suffix('/').unwrap_or(trimmed);
    let reason = if canonical.is_empty() {
        "is empty"
    } else if canonical.starts_with('/') {
        "must be relative to the vault"
    } else if canonical.contains('\\') {
        "must separate folders with \"/\", not a backslash"
    } else if canonical.split('/').any(|name| matches!(name, "" | "." | "..")) {
        "must not contain empty, \".\" or \"..\" path segments"
    } else {
        return Ok(canonical.to_owned());
    };

    Err(format!("exclude pattern {} {reason}", crate::go::quote(pattern)))
}

/// White space as Go's `strings.TrimSpace` sees it.
pub fn is_go_space(c: char) -> bool {
    c.is_whitespace()
}

/// The filter that shows a path unless a pattern matches it. A pattern that [`normalize`]
/// rejects is an error and no filter is made, so nothing starts up half excluded.
pub fn exclude(patterns: &[String]) -> Result<Filter, String> {
    let globs = patterns
        .iter()
        .map(|pattern| normalize(pattern).map(|canonical| Glob::compile(&canonical)))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Arc::new(move |path: &str| {
        let path = fold_name(path);
        let names: Vec<&str> = path.split('/').collect();

        !globs.iter().any(|glob| glob.matches(&names))
    }))
}
