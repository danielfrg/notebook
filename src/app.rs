use laravel::Application;
use laravel::crypt::Encrypter;
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::{HandleCors, SecurityHeaders, Timeout, TrustHosts};

use crate::config::notebook::Notebook as Config;
use crate::http::middleware::front;
use crate::notebook::Notebook;
use crate::routes;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_services(|app| {
            // Settings that cannot be read, excludes that are not patterns and a vault that is
            // not there stop the app from starting.
            app.singleton(async |app| {
                let settings = app
                    .config()
                    .section::<Config>()
                    .settings()
                    .map_err(laravel::Error::msg)?;
                Notebook::open(&settings).map_err(laravel::Error::msg)
            });
        })
        .with_config(|config, _| {
            // The framework's own name is its default; this app has one.
            if config.app.name == "Laravel" {
                "Notebook".clone_into(&mut config.app.name);
            }
            // The app keeps no session. Without `APP_KEY` the framework still has a key, one
            // that lasts as long as the process.
            if config.app.key.as_deref().is_none_or(|key| key.trim().is_empty()) {
                config.app.key = Some(Encrypter::generate_key(config.app.cipher));
            }
        })
        .booted(async |app| {
            if !serving() || matches!(app.config().app.env, laravel::config::app::Environment::Testing) {
                return Ok(());
            }
            let notebook = app.resolve::<Notebook>().await?;
            for vault in notebook.vaults.all() {
                tracing::info!("Vault {:?} is open", vault.name());
            }

            Ok(())
        })
        .with_routing(|routing, _| {
            routing
                .routes(routes::api::routes)
                .routes(routes::mcp::routes)
                .routes(routes::web::routes);
        })
        .with_middleware(|middleware, _| {
            // The app answers on any host, as it always has: its probes arrive by address. MCP
            // keeps its own host rules.
            middleware.remove::<TrustHosts>();
            // No other site reads the API, and OPTIONS is a method like any other the routes
            // do not take.
            middleware.remove::<HandleCors>();
            // Answers carry the headers they always have and no others: the routes set their
            // own, and nothing says where the page may be framed.
            middleware.remove::<SecurityHeaders>();
            // A first search of a large vault on a slow disk takes as long as it takes.
            middleware.append(Timeout::none());
            middleware.prepend(front);
        })
}

/// Whether the process was started to serve, and not to run a command.
fn serving() -> bool {
    std::env::args().nth(1).is_none_or(|command| command == "serve")
}

pub fn create() -> Application {
    configure().create()
}
