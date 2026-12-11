//! The JSON API of the vaults. Every handler finds its vault first, and hands what the vault
//! refuses to [`refusal`](crate::http::refusal).

pub mod entries;
pub mod files;
pub mod folders;
pub mod moves;
pub mod notes;
pub mod raw;
pub mod revisions;
pub mod search;
pub mod vaults;

use laravel::prelude::*;
use serde::Serialize;

use crate::http::query;
use crate::vault::time::Moment;
use crate::vault::{self, Error};

/// A note as the API sends it. `content` is the text of the file as it is.
#[derive(Serialize)]
struct Note {
    path: String,
    content: String,
    revision: String,
    size: u64,
    modified: Moment,
}

impl From<vault::Note> for Note {
    fn from(note: vault::Note) -> Self {
        Self {
            path: note.path,
            content: note.content,
            revision: note.revision,
            size: note.size,
            modified: note.modified,
        }
    }
}

/// The answer to an operation that makes a path.
#[derive(Serialize)]
struct Made<'a> {
    path: &'a str,
}

/// The `path` of the query: a path in the vault, with `/` between the names. One that is not
/// text is no path.
fn path(request: &Request) -> Result<String, Error> {
    query::text(request.uri().query(), "path").ok_or(Error::InvalidPath)
}
