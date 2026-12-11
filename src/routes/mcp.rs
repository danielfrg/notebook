use laravel::http::middleware::LimitBody;
use laravel::prelude::*;

use crate::http::handlers::mcp;
use crate::http::middleware::protect_mcp;

/// For agents, not browsers: no session, no CSRF; `protect_mcp` checks the host and origin and
/// reads the body itself.
pub fn routes(route: &mut Router) {
    route
        .any("/mcp", mcp::store)
        .middleware(protect_mcp)
        .middleware(LimitBody::none());
}
