use laravel::inertia::{self, Page};
use laravel::prelude::*;

/// The page. It holds no notes: its own router reads the vault and the note from the location
/// hash, and everything else through the API. It points at assets named by their content, so it
/// is always asked about again.
pub async fn show() -> Response {
    let page: Page = inertia::render("App", ());

    page.with_header("cache-control", "no-cache").into_response()
}
