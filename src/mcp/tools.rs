//! What an agent can do with the notes: list the vaults, the tags and the notes, read and
//! search them and, when it is enabled, create and change them.
//!
//! Some paths can be excluded from every tool, to keep what is in them from the models that
//! agents are built on. An excluded path is, to every tool, a path where there is no note: it
//! is not counted, listed or found, and asking for it gets the answer that a note that is not
//! there gets.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, LazyLock};

use serde_json::Value;

use crate::go::{Json, json_float, object, quote};
use crate::notebook::Notebook;
use crate::vault::paths::{is_clean, lower, title};
use crate::vault::time::Moment;
use crate::vault::{self, Error, Filter, Hit, Note, NoteMeta, SearchOptions, Vault, frontmatter};

/// The tools as the Go app described them: names, descriptions, annotations and schemas.
static DEFINITIONS: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("tools.json")).expect("the tool definitions are JSON"));

/// The tools that create and change notes.
const WRITE_TOOLS: [&str; 3] = ["create_note", "update_note", "append_to_note"];

pub const UNAVAILABLE: &str = "Notes unavailable; try again";
const NO_VAULT: &str = "Vault not found";
const PAGING: &str = "limit must be 1 to 100 and offset must be nonnegative";

fn offered(tool: &Value, write: bool) -> bool {
    write || !tool["name"].as_str().is_some_and(|name| WRITE_TOOLS.contains(&name))
}

/// The tools on offer; the ones that write only when writing is enabled.
pub fn definitions(write: bool) -> Value {
    DEFINITIONS
        .iter()
        .filter(|tool| offered(tool, write))
        .cloned()
        .collect()
}

pub fn input_schema(name: &str, write: bool) -> Option<Value> {
    DEFINITIONS
        .iter()
        .find(|tool| tool["name"] == name && offered(tool, write))
        .map(|tool| tool["inputSchema"].clone())
}

/// What an agent is told of an error. Only these fixed texts are relayed: any other error can
/// hold the absolute path of a vault, so it is logged, and the agent is told only that the
/// notes are unavailable.
fn safe(error: &Error) -> String {
    match error {
        Error::NotFound => "Note not found",
        Error::InvalidPath => "Invalid path",
        Error::NotNote => "Not a UTF-8 Markdown note",
        Error::TooLarge => "Note exceeds 2 MiB",
        Error::Exists => "Note already exists",
        Error::Conflict { .. } => "Note changed since it was read; read it again and retry",
        Error::ReadOnly => "Notes are read-only",
        Error::EmptyQuery => "Query is empty",
        Error::Failed(cause) => {
            tracing::error!("mcp: {cause}");
            UNAVAILABLE
        }
    }
    .to_owned()
}

/// A vault as the tools may see it: without what is excluded. It is the only way that the tools
/// reach a vault, and each of its methods looks at the exclude of a path before the vault is
/// asked about it. So a tool cannot forget it.
struct Scope {
    vault: Arc<Vault>,
    visible: Filter,
}

impl Scope {
    fn name(&self) -> &str {
        self.vault.name()
    }

    /// The notes that may be shown, newest first.
    fn notes(&self) -> Result<Vec<NoteMeta>, String> {
        self.vault.notes(Some(&self.visible)).map_err(|error| safe(&error))
    }

    /// All the notes that may be shown and match: the caller cuts the pages, to say how many
    /// there are in all.
    fn search(&self, query: &str) -> Result<Vec<Hit>, String> {
        let options = SearchOptions {
            limit: Some(usize::MAX),
            visible: Some(self.visible.clone()),
        };

        self.vault.search(query, &options).map_err(|error| safe(&error))
    }

    /// Reads a note, unless it is excluded: then it is not found. What is wrong with the path
    /// itself is told first, for it is the same for every path with that fault and says nothing
    /// of what is excluded.
    fn read(&self, path: &str) -> vault::Result<Note> {
        if !is_clean(path) {
            return Err(Error::InvalidPath);
        }
        if !vault::paths::is_note(path) {
            return Err(Error::NotNote);
        }
        if !(self.visible)(path) {
            return Err(Error::NotFound);
        }

        self.vault.read(path)
    }

    /// What the vault checks before it looks at the disk, in its own order, and then that the
    /// path is not excluded: past that, an excluded path is not found, whatever is asked of it.
    fn check_write(&self, path: &str, content: &str) -> vault::Result<()> {
        self.vault.check_write(path, content)?;
        if !(self.visible)(path) {
            return Err(Error::NotFound);
        }

        Ok(())
    }

    fn write(&self, path: &str, content: &str, expected_revision: &str) -> vault::Result<Note> {
        self.check_write(path, content)?;

        self.vault.write(path, content, expected_revision)
    }

    fn create(&self, path: &str, content: &str) -> vault::Result<Note> {
        self.check_write(path, content)?;

        self.vault.create(path, content)
    }

    /// Adds text at the end of a note. The text that was there is kept to the byte, and a line
    /// break is added only to start the new text on a line of its own: when the note is not
    /// empty and does not end in one. The note is written back over the revision that was read,
    /// so a change that comes between is a conflict and is not overwritten.
    fn append(&self, path: &str, text: &str) -> vault::Result<Note> {
        let note = self.read(path)?;
        let mut content = note.content;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(text);

        self.write(path, &content, &note.revision)
    }
}

fn scope(notebook: &Notebook, name: &str) -> Result<Scope, String> {
    let vault = notebook.vault(name).ok_or(NO_VAULT)?;

    Ok(Scope {
        visible: notebook.visible(name),
        vault,
    })
}

/// One vault if it is named, or every vault in the order they are configured.
fn scopes(notebook: &Notebook, name: &str) -> Result<Vec<Scope>, String> {
    if !name.is_empty() {
        return Ok(vec![scope(notebook, name)?]);
    }

    Ok(notebook
        .vaults
        .all()
        .iter()
        .map(|vault| Scope {
            visible: notebook.visible(vault.name()),
            vault: vault.clone(),
        })
        .collect())
}

fn text<'a>(arguments: &'a Value, name: &str) -> &'a str {
    arguments[name].as_str().unwrap_or_default()
}

/// A whole number argument; nothing when it is left out or null. One that no whole number of
/// the machine holds is refused in the words of Go's decoder.
fn integer(arguments: &Value, tool: &str, name: &str) -> Result<Option<i64>, String> {
    let Some(number) = arguments[name].as_f64() else {
        return Ok(None);
    };
    if let Some(value) = arguments[name].as_i64() {
        return Ok(Some(value));
    }
    // A whole number sent as `2.0` is still that number.
    #[allow(clippy::cast_possible_truncation)]
    if number.fract() == 0.0 && number.abs() < 9.0e15 {
        return Ok(Some(number as i64));
    }
    let input = match tool {
        "list_notes" => "ListNotesInput",
        _ => "SearchInput",
    };

    Err(format!(
        "json: cannot unmarshal {} into Go struct field mcp.{input}.{name} of type int",
        quote(&json_float(number))
    ))
}

const DEFAULT_LIMIT: i64 = 20;

/// A page of a long list: a limit of 1 to 100 and an offset that is not negative.
#[derive(Clone, Copy)]
struct Paging {
    limit: usize,
    offset: usize,
}

impl Paging {
    fn of(arguments: &Value, tool: &str) -> Result<Self, String> {
        let limit = integer(arguments, tool, "limit")?.unwrap_or(DEFAULT_LIMIT);
        let offset = integer(arguments, tool, "offset")?.unwrap_or(0);
        match (usize::try_from(limit), usize::try_from(offset)) {
            (Ok(limit @ 1..=100), Ok(offset)) => Ok(Self { limit, offset }),
            _ => Err(PAGING.to_owned()),
        }
    }

    /// Where the page is in a list of `total` items, and the offset of the page after it,
    /// which is nothing on the last one. An offset past the end is an empty page.
    fn bounds(self, total: usize) -> (usize, usize, Option<usize>) {
        let start = self.offset.min(total);
        let end = start + self.limit.min(total - start);

        (start, end, (end < total).then_some(end))
    }
}

/// A time as the tools send it: in UTC and to the second, which is all that an agent can use
/// of it.
fn when(time: Moment) -> Json {
    Json::from(time.to_the_second().rfc3339())
}

fn tags(tags: &[String]) -> Json {
    Json::List(tags.iter().map(|tag| Json::from(tag.as_str())).collect())
}

/// A note as the tools that read or write one send it.
fn present(vault: &str, note: &Note) -> Json {
    let (values, _) = frontmatter::parse(&note.content);
    let values: BTreeMap<String, Json> = values.iter().map(|(key, value)| (key.clone(), value.json())).collect();

    object([
        ("vault", Json::from(vault)),
        ("path", Json::from(note.path.as_str())),
        ("title", Json::from(title(&note.path))),
        ("content", Json::from(note.content.as_str())),
        ("revision", Json::from(note.revision.as_str())),
        ("modified", when(note.modified)),
        ("tags", tags(&frontmatter::tags(&note.content))),
        ("frontmatter", Json::Map(values)),
    ])
}

/// Text in lower case, as Go's `strings.ToLower` makes it.
fn lowered(text: &str) -> String {
    text.chars().map(lower).collect()
}

/// Whether `tags` has `tag`, in any case and with or without the `#`, or a tag nested in it:
/// `project/alpha` is one of `project`.
fn has_tag(tags: &[String], tag: &str) -> bool {
    let tag = tag.trim();
    let want = lowered(tag.strip_prefix('#').unwrap_or(tag));
    let nested = format!("{want}/");

    tags.iter()
        .map(|tag| lowered(tag))
        .any(|tag| tag == want || tag.starts_with(&nested))
}

/// Runs a tool that answers with a note, on the vault called `name`.
fn on_note(notebook: &Notebook, name: &str, run: impl FnOnce(&Scope) -> vault::Result<Note>) -> Result<Json, String> {
    let scope = scope(notebook, name)?;
    let note = run(&scope).map_err(|error| safe(&error))?;

    Ok(present(name, &note))
}

fn list_vaults(notebook: &Notebook) -> Result<Json, String> {
    let mut vaults = Vec::new();
    for scope in scopes(notebook, "")? {
        vaults.push(object([
            ("name", Json::from(scope.name())),
            ("notes", Json::from(scope.notes()?.len())),
        ]));
    }

    Ok(object([("vaults", Json::List(vaults))]))
}

fn list_tags(notebook: &Notebook, arguments: &Value) -> Result<Json, String> {
    // By vault and tag: how many notes that may be shown have the tag.
    let mut counted: Vec<(String, String, usize)> = Vec::new();
    for scope in scopes(notebook, text(arguments, "vault"))? {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for note in scope.notes()? {
            for tag in note.tags {
                *counts.entry(tag).or_default() += 1;
            }
        }
        counted.extend(
            counts
                .into_iter()
                .map(|(tag, count)| (scope.name().to_owned(), tag, count)),
        );
    }
    counted.sort_by(|a, b| {
        lowered(&a.0)
            .cmp(&lowered(&b.0))
            .then_with(|| lowered(&a.1).cmp(&lowered(&b.1)))
            .then_with(|| a.1.cmp(&b.1))
    });

    Ok(object([(
        "tags",
        Json::List(
            counted
                .into_iter()
                .map(|(vault, tag, count)| {
                    object([
                        ("vault", Json::from(vault)),
                        ("tag", Json::from(tag)),
                        ("notes", Json::from(count)),
                    ])
                })
                .collect(),
        ),
    )]))
}

fn list_notes(notebook: &Notebook, arguments: &Value) -> Result<Json, String> {
    let paging = Paging::of(arguments, "list_notes")?;
    let scope = scope(notebook, text(arguments, "vault"))?;
    // A folder only picks among the notes that may be shown: of one that is excluded, as of one
    // that is not there, there is nothing to list.
    let asked = text(arguments, "folder");
    let folder = asked.strip_suffix('/').unwrap_or(asked);
    if !asked.is_empty() && !is_clean(folder) {
        return Err(safe(&Error::InvalidPath));
    }
    let within = format!("{folder}/");
    let tag = text(arguments, "tag");
    let matching: Vec<NoteMeta> = scope
        .notes()?
        .into_iter()
        .filter(|note| asked.is_empty() || note.path.starts_with(&within))
        .filter(|note| tag.is_empty() || has_tag(&note.tags, tag))
        .collect();
    let (start, end, next) = paging.bounds(matching.len());

    Ok(object([
        (
            "notes",
            Json::List(
                matching[start..end]
                    .iter()
                    .map(|note| {
                        object([
                            ("path", Json::from(note.path.as_str())),
                            ("title", Json::from(note.title.as_str())),
                            ("modified", when(note.modified)),
                            ("size", Json::from(note.size)),
                            ("tags", tags(&note.tags)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("total", Json::from(matching.len())),
        ("next_offset", Json::from(next)),
    ]))
}

fn search_notes(notebook: &Notebook, arguments: &Value) -> Result<Json, String> {
    let paging = Paging::of(arguments, "search_notes")?;
    let tag = text(arguments, "tag");
    let mut all: Vec<(String, Hit)> = Vec::new();
    for scope in scopes(notebook, text(arguments, "vault"))? {
        let hits = scope.search(text(arguments, "query"))?;
        let tagged: Option<HashSet<String>> = if tag.is_empty() {
            None
        } else {
            Some(
                scope
                    .notes()?
                    .into_iter()
                    .filter(|note| has_tag(&note.tags, tag))
                    .map(|note| note.path)
                    .collect(),
            )
        };
        all.extend(
            hits.into_iter()
                .filter(|hit| tagged.as_ref().is_none_or(|tagged| tagged.contains(&hit.path)))
                .map(|hit| (scope.name().to_owned(), hit)),
        );
    }
    // The hits of a vault come ranked, and the ranking does not depend on the vault, so the
    // hits of all of them are ranked the same way. The sort is stable: among the notes that
    // tie, the vaults stay in their order.
    all.sort_by(|(_, a), (_, b)| b.score.cmp(&a.score).then_with(|| b.modified.cmp(&a.modified)));
    let (start, end, next) = paging.bounds(all.len());

    Ok(object([
        (
            "hits",
            Json::List(
                all[start..end]
                    .iter()
                    .map(|(vault, hit)| {
                        object([
                            ("vault", Json::from(vault.as_str())),
                            ("path", Json::from(hit.path.as_str())),
                            ("title", Json::from(hit.title.as_str())),
                            (
                                "snippets",
                                Json::List(
                                    hit.snippets
                                        .iter()
                                        .map(|snippet| {
                                            object([
                                                ("line", Json::from(snippet.line)),
                                                ("text", Json::from(snippet.text.as_str())),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("total", Json::from(all.len())),
        ("next_offset", Json::from(next)),
    ]))
}

/// Runs a tool whose arguments already passed its input schema. It reads and writes files, so
/// it runs off the threads that answer requests.
pub fn call(notebook: &Notebook, name: &str, arguments: &Value) -> Result<Json, String> {
    let (vault, path) = (text(arguments, "vault"), text(arguments, "path"));
    match name {
        "list_vaults" => list_vaults(notebook),
        "list_tags" => list_tags(notebook, arguments),
        "list_notes" => list_notes(notebook, arguments),
        "search_notes" => search_notes(notebook, arguments),
        "get_note" => on_note(notebook, vault, |scope| scope.read(path)),
        "create_note" => on_note(notebook, vault, |scope| scope.create(path, text(arguments, "content"))),
        "update_note" => on_note(notebook, vault, |scope| {
            scope.write(path, text(arguments, "content"), text(arguments, "revision"))
        }),
        "append_to_note" => {
            let added = text(arguments, "text");
            if added.is_empty() {
                return Err("Text is empty".to_owned());
            }
            on_note(notebook, vault, |scope| scope.append(path, added))
        }
        _ => Err(UNAVAILABLE.to_owned()),
    }
}
