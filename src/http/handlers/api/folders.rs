use laravel::prelude::*;

use super::Made;
use crate::http::body::{Field, json_fields};
use crate::http::{blocking, json, refusal, vault_not_found};
use crate::notebook::Notebook;

/// Creates a folder and the folders above it that are missing. It never changes what is there.
pub async fn store(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let fields = match json_fields(&request, &[Field("path", true)]) {
        Ok(fields) => fields,
        Err(invalid) => return invalid,
    };
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = fields.text("path").to_owned();
    let made = {
        let path = path.clone();
        blocking(move || vault.mkdir(&path)).await
    };

    match made {
        Ok(()) => json(StatusCode::CREATED, &Made { path: &path }),
        Err(error) => refusal(&error),
    }
}
