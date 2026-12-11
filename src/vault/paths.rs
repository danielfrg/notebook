//! Paths in a vault: slash-separated, relative, and never hidden.

const MAX_PATH_BYTES: usize = 512;
pub(super) const MAX_COMPONENT_BYTES: usize = 255;

/// Whether `path` is a valid path in a vault: at most 512 bytes, with no backslash or control
/// character, and with components that are not empty, at most 255 bytes, and do not start with
/// `.` (which makes them hidden, and covers `.` and `..`). Nothing is normalized: `a//b`, `./a`
/// and `a/` are invalid rather than rewritten, so what was checked is exactly what reaches the
/// filesystem.
pub fn is_clean(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.chars().any(|c| c == '\\' || c.is_control())
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && part.len() <= MAX_COMPONENT_BYTES)
}

/// Whether `path` names a Markdown note. It only looks at the name.
pub fn is_note(path: &str) -> bool {
    path.ends_with(".md")
}

/// A character in lower case, as Go's `unicode.ToLower` gives it: always one character.
pub fn lower(c: char) -> char {
    match c {
        // The one character whose lower case is two.
        '\u{130}' => 'i',
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

/// The extension of the last element of `path`, in lower case and with its dot.
pub fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);

    name.rfind('.')
        .map(|dot| name[dot..].chars().map(lower).collect())
        .unwrap_or_default()
}

/// The content type of an image the app serves, by the extension of its name.
pub fn image_type(path: &str) -> Option<&'static str> {
    match extension(path).as_str() {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        ".avif" => Some("image/avif"),
        _ => None,
    }
}

/// Whether `path` names an image the app serves. It only looks at the name.
pub fn is_asset(path: &str) -> bool {
    image_type(path).is_some()
}

/// The title of the note at `path`: its file name without `.md`.
pub fn title(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);

    name.strip_suffix(".md").unwrap_or(name)
}

/// The folder of `path`, or nothing for a path in the vault directory itself.
pub fn parent(path: &str) -> Option<&str> {
    path.rfind('/').map(|slash| &path[..slash])
}

/// `text` cut to at most `limit` bytes, without cutting a character in two.
pub fn clip(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }

    &text[..end]
}
