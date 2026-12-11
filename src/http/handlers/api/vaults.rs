use laravel::prelude::*;
use serde::Serialize;

use crate::http::json;
use crate::notebook::Notebook;

#[derive(Serialize)]
struct VaultInfo<'a> {
    name: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Vaults<'a> {
    /// True when this instance refuses every change.
    read_only: bool,
    /// In the order they are configured.
    vaults: Vec<VaultInfo<'a>>,
}

pub async fn index(notebook: Inject<Notebook>) -> Response {
    let vaults = notebook
        .vaults
        .all()
        .iter()
        .map(|vault| VaultInfo { name: vault.name() })
        .collect();

    json(
        StatusCode::OK,
        &Vaults {
            read_only: notebook.read_only,
            vaults,
        },
    )
}
