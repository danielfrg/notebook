//! What the Go code answered for invented inputs, asked of this code: paths, folding,
//! frontmatter, tags, globs, queries and snippets. Go: `internal/vault`.

mod common;

use app::go::{TYPED, lossy};
use app::vault::fold::{fold, is_combining_mark};
use app::vault::frontmatter::{self, tags};
use app::vault::search::{parse_query, snippet_text};
use app::vault::{glob, paths, revision};
use common::{bytes, fixture, strings, text};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[test]
fn paths_are_judged_as_before() {
    let cases = fixture("paths.json");
    let cases = cases.as_array().unwrap();
    for case in cases {
        let Ok(path) = String::from_utf8(bytes(&case["path"])) else {
            // What is not text never reaches the vault as a path.
            assert_eq!(case["valid"], false);
            continue;
        };
        assert_eq!(paths::is_clean(&path), case["valid"], "{path:?} valid");
        assert_eq!(paths::is_note(&path), case["is_note"], "{path:?} note");
        assert_eq!(paths::is_asset(&path), case["is_asset"], "{path:?} asset");
        assert_eq!(paths::title(&path).as_bytes(), bytes(&case["title"]), "{path:?} title");
    }
    assert_eq!(cases.len(), 52);
}

#[test]
fn text_is_folded_as_before() {
    let cases = fixture("fold.json");
    let cases = cases.as_array().unwrap();
    for case in cases {
        // Folding makes text of bytes that are not: each becomes a replacement character.
        let input = lossy(&bytes(&case["in"]));
        assert_eq!(fold(&input).as_bytes(), bytes(&case["out"]), "{input:?}");
    }
    assert_eq!(cases.len(), 27);
}

fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(common::fixtures().join(name)).unwrap()
}

fn code_point(hex: &str) -> u32 {
    u32::from_str_radix(hex, 16).unwrap()
}

/// Whether this code's tables have the character. The recorder's Unicode and this code's are
/// not the same version, and a character only one of them has is not compared.
fn is_assigned(c: char) -> bool {
    use unicode_general_category::{GeneralCategory, get_general_category};

    get_general_category(c) != GeneralCategory::Unassigned
}

/// Every character both Unicode versions have is of the classes it was: a letter, a digit, a
/// mark, white space, a control character, a combining mark.
#[test]
fn every_character_is_of_the_class_it_was() {
    let mut compared = 0;
    for line in fixture_text("classes.txt").lines() {
        let mut fields = line.split(' ');
        let (start, end, flags) = (
            code_point(fields.next().unwrap()),
            code_point(fields.next().unwrap()),
            fields.next().unwrap(),
        );
        let (classes, recorded_assigned) = flags.split_at(6);
        for c in (start..=end).filter_map(char::from_u32) {
            if recorded_assigned != "x" || !is_assigned(c) {
                continue;
            }
            let ours: String = [
                frontmatter::is_letter(c),
                frontmatter::is_digit(c),
                frontmatter::is_mark(c),
                c.is_whitespace(),
                c.is_control(),
                is_combining_mark(c),
            ]
            .map(|is| if is { 'x' } else { '-' })
            .iter()
            .collect();
            assert_eq!(ours, classes, "U+{:04X}", c as u32);
            compared += 1;
        }
    }
    assert!(compared > 290_000, "{compared} characters compared");
}

/// Every character both Unicode versions have folds as it did, for search and for the names of
/// exclude patterns.
#[test]
fn every_character_folds_as_before() {
    let recorded_assigned: Vec<(u32, u32)> = fixture_text("classes.txt")
        .lines()
        .filter(|line| line.ends_with('x'))
        .map(|line| {
            let mut fields = line.split(' ');
            (code_point(fields.next().unwrap()), code_point(fields.next().unwrap()))
        })
        .collect();
    let known = |c: char| {
        is_assigned(c)
            && recorded_assigned
                .binary_search_by(|(start, end)| {
                    if (c as u32) < *start {
                        std::cmp::Ordering::Greater
                    } else if (c as u32) > *end {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .is_ok()
    };

    let folds = fixture_text("folds.txt");
    let mut recorded = std::collections::HashMap::new();
    let mut hangul = "";
    for line in folds.lines() {
        let mut fields = line.split(' ');
        match (fields.next().unwrap(), fields.next().unwrap(), fields.next()) {
            ("hangul", hash, None) => hangul = hash,
            (point, folded, Some(name)) => {
                recorded.insert(code_point(point), (folded, name));
            }
            _ => panic!("{line}"),
        }
    }

    let mut compared = 0;
    let mut syllables = Sha256::new();
    for c in (0..=0x10ffff_u32).filter_map(char::from_u32) {
        let text = c.to_string();
        let (folded, name) = (hex::encode(fold(&text)), hex::encode(glob::fold_name(&text)));
        // The syllables of Hangul all fold to their letters: they are compared as one.
        if ('\u{ac00}'..='\u{d7a3}').contains(&c) {
            syllables.update(format!("{folded} {name}\n").as_bytes());
            continue;
        }
        if !known(c) {
            continue;
        }
        let same = hex::encode(&text);
        let (was_folded, was_name) = recorded.get(&(c as u32)).copied().unwrap_or((&same, &same));
        assert_eq!(folded, was_folded, "U+{:04X} folded", c as u32);
        assert_eq!(name, was_name, "U+{:04X} folded as a name", c as u32);
        compared += 1;
    }
    assert_eq!(hex::encode(syllables.finalize()), hangul);
    assert!(compared > 280_000, "{compared} characters compared");
}

#[test]
fn notes_are_read_as_before() {
    let cases = fixture("notes.json");
    let cases = cases.as_array().unwrap();
    for case in cases {
        let content = bytes(&case["content"]);
        assert_eq!(revision(&content), text(case, "revision"));
        let Ok(content) = String::from_utf8(content) else {
            // A note that is not UTF-8 is never opened, so nothing reads its frontmatter.
            continue;
        };
        let what = format!("{content:?}");

        let split = frontmatter::split(&content);
        assert_eq!(split.is_some(), case["has_front"], "{what}: has frontmatter");
        let (front, body) = split.unwrap_or(("", &content));
        assert_eq!(front.as_bytes(), bytes(&case["front"]), "{what}: frontmatter");
        assert_eq!(body.as_bytes(), bytes(&case["body"]), "{what}: body");

        let (values, parsed_body) = frontmatter::parse(&content);
        let values = app::go::Json::Map(values.iter().map(|(key, value)| (key.clone(), value.json())).collect());
        assert_eq!(values.write(TYPED), text(case, "values_json"), "{what}: values");
        assert_eq!(
            parsed_body.as_bytes(),
            bytes(&case["parsed_body"]),
            "{what}: parsed body"
        );

        assert_eq!(tags(&content), strings(&case["tags"]), "{what}: tags");

        let lines = app::vault::search::lines(&content);
        assert_eq!(lines, strings(&case["lines"]), "{what}: lines");
        let folded: Vec<String> = lines.iter().map(|line| fold(line)).collect();
        assert_eq!(folded, strings(&case["folded_lines"]), "{what}: folded lines");
    }
    assert_eq!(cases.len(), 264);
}

#[test]
fn globs_match_as_before() {
    let recorded = fixture("globs.json");
    let matches = recorded["matches"].as_array().unwrap();
    for case in matches {
        let (pattern, path) = (text(case, "pattern"), text(case, "path"));
        assert_eq!(glob::matches(pattern, path), case["match"], "{pattern:?} on {path:?}");
    }
    assert_eq!(matches.len(), 2160);

    let normalize = recorded["normalize"].as_array().unwrap();
    for case in normalize {
        let pattern = text(case, "pattern");
        match glob::normalize(pattern) {
            Ok(canonical) => {
                assert_eq!(canonical, text(case, "canonical"), "{pattern:?}");
                assert_eq!(text(case, "error"), "", "{pattern:?}");
            }
            Err(error) => assert_eq!(error, text(case, "error"), "{pattern:?}"),
        }
    }
    assert_eq!(normalize.len(), 21);
}

#[test]
fn queries_and_snippets_are_as_before() {
    let recorded = fixture("search.json");
    let queries = recorded["queries"].as_array().unwrap();
    for case in queries {
        let query = text(case, "query");
        assert_eq!(parse_query(query), strings(&case["terms"]), "{query:?}");
    }
    assert_eq!(queries.len(), 24);

    let snippets = recorded["snippets"].as_array().unwrap();
    for case in snippets {
        let line = text(case, "line");
        let folded = fold(line);
        let at = folded.find(text(case, "term")).unwrap();
        assert_eq!(Value::from(at), case["at"], "{line:?}");
        assert_eq!(
            snippet_text(line, &folded, at, case["length"].as_u64().unwrap() as usize),
            text(case, "text"),
            "{line:?}"
        );
    }
    assert_eq!(snippets.len(), 15);
}
