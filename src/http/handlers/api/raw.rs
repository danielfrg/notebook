use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use laravel::prelude::*;

use super::path;
use crate::http::files::serve;
use crate::http::{blocking, refusal, vault_not_found};
use crate::notebook::Notebook;
use crate::vault::Error;
use crate::vault::paths::image_type;

/// An image of a vault, for the notes that show it. Only images are served, which rules out
/// the notes and anything that a browser would run, such as `.svg`, and the headers keep even a
/// file that is not an image from running. The type comes from the extension and never from the
/// file, so a file named `.png` that holds a page is sent as an image that the browser cannot
/// show, and not as a page.
pub async fn show(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let path = match path(&request) {
        Ok(path) => path,
        Err(error) => return refusal(&error),
    };
    let Some(content_type) = image_type(&path) else {
        return refusal(&Error::InvalidPath);
    };
    let asset = match blocking(move || vault.open_asset(&path)).await {
        Ok(asset) => asset,
        Err(error) => return refusal(&error),
    };
    let headers = vec![
        (CONTENT_TYPE, content_type.to_owned()),
        (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (CONTENT_SECURITY_POLICY, "sandbox".to_owned()),
        // An image is stored, and asked about each time.
        (CACHE_CONTROL, "no-cache".to_owned()),
    ];

    serve(
        request.method(),
        request.headers(),
        asset.file,
        asset.size,
        asset.modified,
        headers,
    )
    .await
}
