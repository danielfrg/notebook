use laravel::prelude::*;

use super::path;
use crate::http::{blocking, no_content, refusal, vault_not_found};
use crate::notebook::Notebook;

/// Deletes a note, an image or a folder: moves it, with what is in it, to
/// `.trash/<UTC yyyymmdd-hhmmss>-<name>` in the vault, which is hidden. Nothing is erased.
pub async fn destroy(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = path(&request);
    let trashed = blocking(move || vault.trash(&path?)).await;

    match trashed {
        Ok(()) => no_content(),
        Err(error) => refusal(&error),
    }
}
