use laravel::prelude::*;

use super::Made;
use crate::http::body::{Field, json_fields};
use crate::http::{blocking, json, refusal, vault_not_found};
use crate::notebook::Notebook;

/// Moves or renames a note, an image or a folder. It makes the folders above the new path that
/// are missing, never replaces anything, keeps a note a note and an image an image, and does
/// not rewrite the links to it.
pub async fn store(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let fields = match json_fields(&request, &[Field("from", true), Field("to", true)]) {
        Ok(fields) => fields,
        Err(invalid) => return invalid,
    };
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let (from, to) = (fields.text("from").to_owned(), fields.text("to").to_owned());
    let moved = {
        let to = to.clone();
        blocking(move || vault.rename(&from, &to)).await
    };

    match moved {
        Ok(()) => json(StatusCode::OK, &Made { path: &to }),
        Err(error) => refusal(&error),
    }
}
