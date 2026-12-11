use laravel::http::middleware::{LimitBody, LimitUploads};
use laravel::prelude::*;

use crate::http::handlers::api::{entries, files, folders, moves, notes, raw, revisions, search, vaults};
use crate::http::handlers::probes;

/// The probes and the JSON API: no session and no CSRF token. What changes something is held
/// back by the guard, which runs before any route is looked for and reads the body itself.
pub fn routes(route: &mut Router) {
    route.get("/healthz", probes::health);
    route.get("/readyz", probes::ready);

    route
        .prefix("/api")
        .middleware((LimitBody::none(), LimitUploads::none()))
        .group(|route| {
            route.get("/vaults", vaults::index);
            route.get("/vaults/{vault}/files", files::index);
            route.get("/vaults/{vault}/note", notes::show);
            route.put("/vaults/{vault}/note", notes::update);
            route.post("/vaults/{vault}/notes", notes::store);
            route.get("/vaults/{vault}/revision", revisions::show);
            route.post("/vaults/{vault}/folders", folders::store);
            route.post("/vaults/{vault}/move", moves::store);
            route.delete("/vaults/{vault}/entry", entries::destroy);
            route.get("/vaults/{vault}/search", search::index);
            route.get("/vaults/{vault}/raw", raw::show);
        });
}
