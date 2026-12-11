use laravel::inertia;
use laravel::prelude::*;

use crate::http::handlers::shell;
use crate::http::middleware::HandleInertiaRequests;

/// The page. It has no session: it holds nothing to keep.
pub fn routes(route: &mut Router) {
    route
        .middleware(inertia::middleware(HandleInertiaRequests))
        .group(|route| {
            route.get("/", shell::show);
        });
}
