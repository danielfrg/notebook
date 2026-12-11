use laravel::prelude::*;
use serde::Serialize;

use crate::http::{blocking, json, refusal, respond, vault_not_found};
use crate::notebook::Notebook;
use crate::vault::time::Moment;
use crate::vault::{Entry, Listing};

#[derive(Serialize)]
struct File<'a> {
    path: &'a str,
    size: u64,
    modified: Moment,
}

impl<'a> From<&'a Entry> for File<'a> {
    fn from(entry: &'a Entry) -> Self {
        Self {
            path: &entry.path,
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// Everything that a vault shows.
#[derive(Serialize)]
struct Files<'a> {
    notes: Vec<File<'a>>,
    /// Images, which are shown and not edited.
    assets: Vec<File<'a>>,
    /// Every folder, the empty ones too.
    folders: &'a [String],
    /// Stable while nothing is added, removed, renamed or modified.
    fingerprint: &'a str,
}

/// Whether an `If-None-Match` header holds the entity tag, which is quoted, or `*`. The tag
/// counts as it is, weak or not, because a listing that has the same fingerprint is the same
/// listing.
fn etag_matches(header: &str, etag: &str) -> bool {
    header
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// The notes, images and folders of a vault. Hidden names and symlinks are never listed. A
/// client that has the listing sends its tag and is told that nothing changed.
pub async fn index(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let list: Listing = match blocking(move || vault.list()).await {
        Ok(list) => list,
        Err(error) => return refusal(&error),
    };
    let etag = format!("\"{}\"", list.fingerprint);
    if etag_matches(request.header("if-none-match").unwrap_or_default(), &etag) {
        return respond(StatusCode::NOT_MODIFIED, &[("etag", &etag)], "");
    }

    json(
        StatusCode::OK,
        &Files {
            notes: list.notes.iter().map(File::from).collect(),
            assets: list.assets.iter().map(File::from).collect(),
            folders: &list.folders,
            fingerprint: &list.fingerprint,
        },
    )
    .with_header("etag", etag)
}
