use laravel::prelude::*;

use crate::http::{blocking, respond, text};
use crate::notebook::Notebook;

const PLAIN: (&str, &str) = ("content-type", "text/plain; charset=utf-8");

/// The process answers.
pub async fn health() -> Response {
    respond(StatusCode::OK, &[PLAIN], "ok\n")
}

/// Every vault directory is still the one that was opened.
pub async fn ready(notebook: Inject<Notebook>) -> Response {
    let checked = blocking(move || notebook.vaults.all().iter().try_for_each(|vault| vault.ping())).await;
    if let Err(error) = checked {
        // The error says where the vault is on disk: that is for the log.
        tracing::error!("readyz: {error}");
        return text(StatusCode::SERVICE_UNAVAILABLE, "Vault unavailable");
    }

    respond(StatusCode::OK, &[PLAIN], "ok\n")
}
