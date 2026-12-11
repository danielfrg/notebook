//! The page and the probes.

mod common;

use std::path::{Path, PathBuf};

use app::config::notebook::{Settings, VaultSpec};
use app::notebook::Notebook;
use laravel::testing::prelude::*;

/// A notebook over one empty vault made for the test.
fn notebook(name: &str) -> (Notebook, PathBuf) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pages-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings {
        vaults: vec![VaultSpec {
            name: "notes".to_owned(),
            path: dir.clone(),
        }],
        ..Settings::default()
    };

    (Notebook::open(&settings).unwrap(), dir)
}

#[laravel::test]
async fn the_app_is_one_page_that_reads_the_api(app: Application) {
    let (notebook, dir) = notebook("page");
    app.swap(notebook);

    let response = app.get("/").await;
    response
        .assert_ok()
        .assert_header("cache-control", "no-cache")
        .assert_header("referrer-policy", "no-referrer")
        .assert_see("<title>Notebook</title>")
        .assert_inertia()
        .component("App");
    assert!(response.header("set-cookie").is_none(), "the page keeps no session");
    std::fs::remove_dir_all(dir).unwrap();
}

#[laravel::test]
async fn the_page_and_the_probes_answer_on_any_host(app: Application) {
    let (notebook, dir) = notebook("hosts");
    app.swap(notebook);

    // The probes arrive by address, and the app has no list of hosts of its own to check.
    for host in ["192.0.2.10:8080", "notes.example.com", "localhost"] {
        app.get("/").header("host", host).await.assert_ok();
        for path in ["/healthz", "/readyz"] {
            let response = app.get(path).header("host", host).await;
            response.assert_ok().assert_header("cache-control", "no-store");
            assert_eq!(response.text(), "ok\n");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[laravel::test]
async fn a_vault_that_went_away_is_not_ready(app: Application) {
    let (notebook, dir) = notebook("gone");
    app.swap(notebook);
    std::fs::remove_dir_all(dir).unwrap();

    let response = app.get("/readyz").await;
    response.assert_status(503).assert_header("cache-control", "no-store");
    assert_eq!(response.text(), "Vault unavailable\n");
    app.get("/healthz").await.assert_ok();
}

#[laravel::test]
async fn paths_that_are_gone_or_never_were_are_not_found(app: Application) {
    let (notebook, dir) = notebook("paths");
    app.swap(notebook);

    for path in [
        "/api/docs",
        "/api/openapi.json",
        "/api/openapi.yaml",
        "/assets/app.js",
        "/index.html",
        "/notes/Welcome.md",
        "/api",
    ] {
        let response = app.get(path).await;
        response.assert_status(404);
        assert_eq!(response.text(), "404 page not found\n", "{path}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
