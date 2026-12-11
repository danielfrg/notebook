use laravel::Application;
use laravel::foundation::ApplicationBuilder;

/// Create a fresh application for tests, reading `.env.testing` or `.env` with the overrides below.
pub fn create() -> Application {
    configure().create()
}

/// Tests never read the settings of `.env` or a real vault: every variable the app reads is set
/// here, and the one vault is a directory that does not exist. Tests that read or write notes
/// put a notebook over vaults of their own in the container with `app.swap(..)`.
pub fn configure() -> ApplicationBuilder {
    crate::configure().for_testing(env!("CARGO_MANIFEST_DIR")).with_envs([
        ("APP_ENV", "testing"),
        ("APP_DEBUG", "true"),
        ("APP_NAME", "Notebook"),
        ("CACHE_STORE", "memory"),
        ("INERTIA_SSR", "false"),
        ("OTEL_SDK_DISABLED", "true"),
        ("QUEUE_CONNECTION", "sync"),
        ("SESSION_DRIVER", "memory"),
        ("NOTEBOOK_VAULTS", "notes=/nonexistent/vaults/notes"),
        ("NOTEBOOK_READONLY", "false"),
        ("NOTEBOOK_MCP_WRITE", "false"),
        ("NOTEBOOK_MCP_ALLOWED_HOSTS", ""),
        ("NOTEBOOK_MCP_EXCLUDE", ""),
    ])
}
