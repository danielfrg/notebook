//! The properties at the top of a note, and its tags.

use std::collections::BTreeMap;

pub use super::yaml::Value;

/// The byte order mark that Obsidian and Windows editors may put at the start of a note.
pub const BYTE_ORDER_MARK: char = '\u{feff}';

/// The first line of `text` without its line break, and what follows the break; nothing when
/// the text has no line feed.
fn cut_line(text: &str) -> Option<(&str, &str)> {
    let (line, rest) = text.split_once('\n')?;

    Some((line.strip_suffix('\r').unwrap_or(line), rest))
}

/// Splits the YAML frontmatter off a note. A note has frontmatter when its first line, after an
/// optional byte order mark, is `---` and a later line is `---` or `...`; the line breaks may
/// be LF or CRLF. The frontmatter is the text between the two fences without the line break
/// before the closing one, and the body is everything after the closing fence's line. Anything
/// else is no frontmatter.
pub fn split(content: &str) -> Option<(&str, &str)> {
    let (opener, rest) = cut_line(content.strip_prefix(BYTE_ORDER_MARK).unwrap_or(content))?;
    if opener != "---" {
        return None;
    }
    let mut position = 0;
    while position < rest.len() {
        let (line, after) = cut_line(&rest[position..]).unwrap_or((&rest[position..], ""));
        // The last line has no break to strip a carriage return before.
        let line = if rest[position..].contains('\n') {
            line
        } else {
            &rest[position..]
        };
        if line == "---" || line == "..." {
            let front = &rest[..position];
            let front = front.strip_suffix('\n').unwrap_or(front);

            return Some((front.strip_suffix('\r').unwrap_or(front), after));
        }
        position = rest.len() - after.len();
    }

    None
}

/// The YAML frontmatter of a note as a mapping, with the body. It does not fail: a note without
/// frontmatter has no values and its whole text is the body, and a block whose YAML cannot be
/// read (or is not a mapping) is still frontmatter, with no values and the text after it as the
/// body.
pub fn parse(content: &str) -> (BTreeMap<String, Value>, &str) {
    match split(content) {
        None => (BTreeMap::new(), content),
        Some((front, body)) => (super::yaml::mapping(front).unwrap_or_default(), body),
    }
}

/// The tags of a note, without the `#`, deduplicated and sorted. They are the ones the
/// frontmatter lists in `tags` or `tag`, as a list or as text separated by commas, and the
/// inline `#tags` of the body, which are read as Obsidian reads them: a `#` that starts a line
/// or follows white space, then letters, digits, `_`, `-` and `/`, at least one of which is not
/// a digit. Code is not read: neither fenced blocks nor inline code.
pub fn tags(content: &str) -> Vec<String> {
    let (values, body) = parse(content);
    let mut tags = Vec::new();
    property_tags(&mut tags, values.get("tags"));
    property_tags(&mut tags, values.get("tag"));
    inline_tags(&mut tags, body.strip_prefix(BYTE_ORDER_MARK).unwrap_or(body));
    tags.sort();
    tags.dedup();

    tags
}

/// The tags that a frontmatter value holds: a list of them, or one text of them separated by
/// commas. A number or a boolean is taken as its text, and anything else is no tag.
fn property_tags(tags: &mut Vec<String>, value: Option<&Value>) {
    match value {
        Some(Value::Text(text)) => {
            for tag in text.split(',') {
                push_tag(tags, tag);
            }
        }
        Some(Value::List(items)) => {
            for item in items {
                if let Some(text) = item.print() {
                    push_tag(tags, &text);
                }
            }
        }
        Some(value) => {
            if let Some(text) = value.print() {
                push_tag(tags, &text);
            }
        }
        None => {}
    }
}

/// A tag as a frontmatter wrote it, without white space around it or a `#` in front of it,
/// unless that leaves nothing.
fn push_tag(tags: &mut Vec<String>, tag: &str) {
    let tag = tag.trim();
    let tag = tag.strip_prefix('#').unwrap_or(tag).trim();
    if !tag.is_empty() {
        tags.push(tag.to_owned());
    }
}

/// The `#tags` in the body of a note.
fn inline_tags(tags: &mut Vec<String>, text: &str) {
    // The opening fence while inside a fenced block.
    let mut fence: Option<&str> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line).trim_start_matches([' ', '\t']);
        if let Some(open) = fence {
            if closes_fence(line, open) {
                fence = None;
            }
            continue;
        }
        fence = opens_fence(line);
        if fence.is_none() && line.contains('#') {
            line_tags(tags, line);
        }
    }
}

/// How many times `c` is repeated at the start of `text`.
fn run_length(text: &str, c: u8) -> usize {
    text.bytes().take_while(|byte| *byte == c).count()
}

/// The fence that a line opens, a run of at least three backticks or tildes. The text after
/// backticks may not hold another, because then it is code on one line.
fn opens_fence(line: &str) -> Option<&str> {
    let first = *line.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let length = run_length(line, first);
    if length < 3 || (first == b'`' && line[length..].contains('`')) {
        return None;
    }

    Some(&line[..length])
}

/// Whether a line closes a block opened by `fence`: a run of the same character that is at
/// least as long, and nothing else.
fn closes_fence(line: &str, fence: &str) -> bool {
    let length = run_length(line, fence.as_bytes()[0]);

    length >= fence.len() && line[length..].trim_end_matches([' ', '\t']).is_empty()
}

/// Where the first run of exactly `length` backticks starts in `text`.
fn closing_run(text: &str, length: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'`' {
            index += 1;
            continue;
        }
        let run = run_length(&text[index..], b'`');
        if run == length {
            return Some(index);
        }
        index += run;
    }

    None
}

/// The tags in one line of text that is not in a fenced block.
fn line_tags(tags: &mut Vec<String>, line: &str) {
    // At the start of the line, or just after white space.
    let mut boundary = true;
    let mut index = 0;
    while index < line.len() {
        let rest = &line[index..];
        let c = rest.chars().next().unwrap_or_default();
        if c == '`' {
            // A code span runs from a run of backticks to the next run as long. A run that is
            // not matched is just backticks.
            let length = run_length(rest, b'`');
            index += length;
            if let Some(end) = closing_run(&line[index..], length) {
                index += end + length;
            }
            boundary = false;
        } else if c == '#' && boundary {
            let (tag, size) = scan_tag(&rest[1..]);
            if let Some(tag) = tag {
                tags.push(tag.to_owned());
            }
            index += 1 + size;
            boundary = false;
        } else {
            boundary = c.is_whitespace();
            index += c.len_utf8();
        }
    }
}

/// A letter, as Unicode classes characters.
pub fn is_letter(c: char) -> bool {
    use unicode_general_category::GeneralCategory::{
        LowercaseLetter, ModifierLetter, OtherLetter, TitlecaseLetter, UppercaseLetter,
    };

    matches!(
        unicode_general_category::get_general_category(c),
        LowercaseLetter | UppercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter
    )
}

/// A mark: an accent or another sign that goes with the character before it.
pub fn is_mark(c: char) -> bool {
    use unicode_general_category::GeneralCategory::{EnclosingMark, NonspacingMark, SpacingMark};

    matches!(
        unicode_general_category::get_general_category(c),
        NonspacingMark | SpacingMark | EnclosingMark
    )
}

/// A decimal digit of any script.
pub fn is_digit(c: char) -> bool {
    unicode_general_category::get_general_category(c) == unicode_general_category::GeneralCategory::DecimalNumber
}

fn is_tag_char(c: char) -> bool {
    matches!(c, '_' | '-' | '/') || is_letter(c) || is_digit(c) || is_mark(c)
}

/// The tag that `text` starts with, `text` being what follows a `#`, and how many bytes it took
/// up. There is no tag when what follows the `#` is not one.
fn scan_tag(text: &str) -> (Option<&str>, usize) {
    let size = text.find(|c| !is_tag_char(c)).unwrap_or(text.len());
    let tag = text[..size].trim_end_matches('/');
    if tag.starts_with('/') || tag.chars().all(is_digit) {
        return (None, size);
    }

    (Some(tag), size)
}
