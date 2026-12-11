//! Finding notes by their words.

use std::sync::Arc;

use super::cache::NoteEntry;
pub use super::cache::split_lines;
use super::fold::{fold, is_combining_mark};
use super::time::Moment;
use super::{Error, Filter, Result, Vault};

const DEFAULT_LIMIT: usize = 50;
const MAX_SNIPPETS: usize = 3;
const SNIPPET_CHARS: usize = 200;
/// How a note is scored, for each term of the query: the term is in the file name, or in the
/// path and not in the file name.
const SCORE_NAME: usize = 50;
const SCORE_PATH: usize = 20;
/// One for each time the term is in the text, and no more than this. It is below the score of
/// a path so that a hit by path always ranks above one by text alone.
const MAX_SCORE_TEXT: usize = SCORE_PATH - 1;

/// A line of a note that a search matched, as written in the note and cut to about 200
/// characters around the match.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Snippet {
    /// Numbered from 1, as the editor numbers the lines of the note.
    pub line: usize,
    pub text: String,
}

/// A note that a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub title: String,
    /// Each term of the query adds 50 if it is in the file name, else 20 if it is in the path,
    /// and 1 for each time it is in the text of the note, up to 19.
    pub score: usize,
    pub modified: Moment,
    /// The first three lines that hold a term, in the order of the note.
    pub snippets: Vec<Snippet>,
}

#[derive(Default)]
pub struct SearchOptions {
    /// The most hits to return; nothing means 50.
    pub limit: Option<usize>,
    /// Which notes may be found: the others are not matched at all.
    pub visible: Option<Filter>,
}

/// White space as Go's `unicode.IsSpace` and `strings.Fields` see it.
fn is_space(c: char) -> bool {
    c.is_whitespace()
}

/// The terms of a query, folded: the words, and the phrases in double quotes, which have their
/// white space made single spaces. A term that is empty or already there is dropped.
pub fn parse_query(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut flush = |current: &mut String| {
        let term = fold(current)
            .split(is_space)
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        current.clear();
        if !term.is_empty() && !terms.contains(&term) {
            terms.push(term);
        }
    };
    let mut quoted = false;
    for c in query.chars() {
        if c == '"' {
            flush(&mut current);
            quoted = !quoted;
        } else if is_space(c) && !quoted {
            flush(&mut current);
        } else {
            current.push(c);
        }
    }
    flush(&mut current);

    terms
}

/// The first match in a line: where it starts in the folded line, and how long it is, in bytes.
#[derive(Clone, Copy)]
struct LineMatch {
    line: usize,
    at: usize,
    length: usize,
}

/// A note that matched, with what a hit needs of it.
struct Match {
    path: String,
    entry: Arc<NoteEntry>,
    score: usize,
    lines: Vec<LineMatch>,
}

/// Matches the terms, which are folded, against a note.
fn find(path: &str, entry: &Arc<NoteEntry>, terms: &[String]) -> Option<Match> {
    let mut counts = vec![0_usize; terms.len()];
    let mut lines = Vec::new();
    for (index, line) in entry.folded.iter().enumerate() {
        let mut first: Option<LineMatch> = None;
        for (term, count) in terms.iter().zip(&mut counts) {
            let Some(at) = line.find(term.as_str()) else {
                continue;
            };
            *count += 1 + line[at + term.len()..].matches(term.as_str()).count();
            if first.is_none_or(|first| at < first.at) {
                first = Some(LineMatch {
                    line: index,
                    at,
                    length: term.len(),
                });
            }
        }
        if let Some(first) = first
            && lines.len() < MAX_SNIPPETS
        {
            lines.push(first);
        }
    }
    let mut score = 0;
    for (term, count) in terms.iter().zip(&counts) {
        if entry.folded_title.contains(term.as_str()) {
            score += SCORE_NAME;
        } else if entry.folded_path.contains(term.as_str()) {
            score += SCORE_PATH;
        } else if *count == 0 {
            // Every term has to be somewhere.
            return None;
        }
        score += (*count).min(MAX_SCORE_TEXT);
    }

    Some(Match {
        path: path.to_owned(),
        entry: entry.clone(),
        score,
        lines,
    })
}

/// A line as written, or if it is longer than 200 characters the 200 around the match, which is
/// `at` and `length` bytes into its folded text.
pub fn snippet_text(line: &str, folded: &str, at: usize, length: usize) -> String {
    let total = line.chars().count();
    if total <= SNIPPET_CHARS {
        return line.trim_matches(is_space).to_owned();
    }
    // Where the match is in the line as written. Folding turns some characters into more than
    // one and drops others, so in a line that is not ASCII a character of the folded line is
    // not the character of the line at the same place.
    let mut start = folded[..at].chars().count();
    if !line.is_ascii() {
        start = original_char(line, start);
    }
    let margin = SNIPPET_CHARS.saturating_sub(folded[at..at + length].chars().count()) / 2;
    let first = start.saturating_sub(margin).min(total - SNIPPET_CHARS);
    let from = char_offset(line, first);
    let rest = &line[from..];

    rest[..char_offset(rest, SNIPPET_CHARS)]
        .trim_matches(is_space)
        .to_owned()
}

/// The number of the character of `line` that folding turns into the character number `folded`
/// of its result.
fn original_char(line: &str, folded: usize) -> usize {
    let mut seen = 0;
    let mut index = 0;
    let mut buffer = [0_u8; 4];
    for c in line.chars() {
        if seen >= folded && !is_combining_mark(c) {
            return index;
        }
        seen += fold(c.encode_utf8(&mut buffer)).chars().count();
        index += 1;
    }

    index
}

/// The byte offset in `text` of its character number `n`, or its length.
fn char_offset(text: &str, n: usize) -> usize {
    text.char_indices().nth(n).map_or(text.len(), |(offset, _)| offset)
}

impl Vault {
    /// Finds the notes that match a query. The query is words separated by white space, in
    /// which a part inside double quotes is one phrase, and a quote that is not closed runs to
    /// the end. Case and accents do not matter, every term has to be in the note (in its path,
    /// which does not have `.md`, or anywhere in its text; they need not be in the same line),
    /// and a phrase has to be in one line, in order. The hits are ordered by score, highest
    /// first, and among equals the newest note first. A query without a term is an error.
    ///
    /// Nothing is indexed on disk: the notes are searched in a snapshot in memory, which is at
    /// most two seconds older than the end of the refresh before it. A note over 2 MiB or that
    /// is not UTF-8 is left out.
    pub fn search(&self, query: &str, options: &SearchOptions) -> Result<Vec<Hit>> {
        let terms = parse_query(query);
        if terms.is_empty() {
            return Err(Error::EmptyQuery);
        }
        let limit = options.limit.filter(|limit| *limit > 0).unwrap_or(DEFAULT_LIMIT);
        let entries = self.snapshot()?;

        let mut found: Vec<Match> = entries
            .iter()
            .filter(|(path, entry)| !entry.skipped && options.visible.as_ref().is_none_or(|visible| visible(path)))
            .filter_map(|(path, entry)| find(path, entry, &terms))
            .collect();
        found.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.entry.modified.cmp(&a.entry.modified))
                .then_with(|| a.path.cmp(&b.path))
        });
        found.truncate(limit);

        Ok(found
            .into_iter()
            .map(|found| Hit {
                title: found.entry.title.clone(),
                score: found.score,
                modified: found.entry.modified,
                snippets: found
                    .lines
                    .iter()
                    .map(|line| Snippet {
                        line: line.line + 1,
                        text: snippet_text(
                            &found.entry.lines[line.line],
                            &found.entry.folded[line.line],
                            line.at,
                            line.length,
                        ),
                    })
                    .collect(),
                path: found.path,
            })
            .collect())
    }
}

/// The lines of a note as search numbers them: without a byte order mark.
pub fn lines(text: &str) -> Vec<String> {
    split_lines(text.strip_prefix(super::frontmatter::BYTE_ORDER_MARK).unwrap_or(text))
}
