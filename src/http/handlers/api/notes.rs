use laravel::prelude::*;

use super::{Note, path};
use crate::http::body::{Field, json_fields};
use crate::http::{blocking, json, refusal, vault_not_found};
use crate::notebook::Notebook;

/// A note. The content is the text of the file exactly as it is: line endings and a byte order
/// mark are kept. A note that is over 2 MiB is 413, and one that is not UTF-8 is 415.
pub async fn show(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = path(&request);
    let read = blocking(move || vault.read(&path?)).await;

    match read {
        Ok(note) => json(StatusCode::OK, &Note::from(note)),
        Err(error) => refusal(&error),
    }
}

/// Saves a note: replaces its text, if it still has the revision that was loaded. Otherwise
/// nothing is written and the answer is 409 with the revision on disk now. A note that was
/// deleted since it was loaded is 404 and is not made again.
pub async fn update(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let fields = match json_fields(&request, &[Field("content", true), Field("revision", true)]) {
        Ok(fields) => fields,
        Err(invalid) => return invalid,
    };
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = path(&request);
    let written = blocking(move || vault.write(&path?, fields.text("content"), fields.text("revision"))).await;

    match written {
        Ok(note) => json(StatusCode::OK, &Note::from(note)),
        Err(error) => refusal(&error),
    }
}

/// Creates a note and the folders above it. It never replaces anything.
pub async fn store(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let fields = match json_fields(&request, &[Field("path", true), Field("content", false)]) {
        Ok(fields) => fields,
        Err(invalid) => return invalid,
    };
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let created = blocking(move || vault.create(fields.text("path"), fields.text("content"))).await;

    match created {
        Ok(note) => json(StatusCode::CREATED, &Note::from(note)),
        Err(error) => refusal(&error),
    }
}
