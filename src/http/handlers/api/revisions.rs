use laravel::prelude::*;
use serde::Serialize;

use super::path;
use crate::http::{blocking, json, refusal, vault_not_found};
use crate::notebook::Notebook;
use crate::vault::time::Moment;

/// What is polled to see whether a note has changed.
#[derive(Serialize)]
struct Revision {
    revision: String,
    modified: Moment,
}

/// The revision and modification time that reading the note would report, without its content.
/// It has the errors of reading the note.
pub async fn show(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = path(&request);
    let current = blocking(move || vault.current_revision(&path?)).await;

    match current {
        Ok((revision, modified)) => json(StatusCode::OK, &Revision { revision, modified }),
        Err(error) => refusal(&error),
    }
}
