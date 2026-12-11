//! Every request the Go app was recorded answering, sent to this app over copies of the same
//! invented vaults, in the same order: statuses, headers and bodies, and after each one the
//! bytes and modes of every file and folder on disk. Go: `internal/httpapi`, `internal/mcp`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::config::notebook::{Settings, VaultSpec};
use app::notebook::Notebook;
use app::vault::Clock;
use base64::Engine;
use common::{fixture, strings, text};
use laravel::http::Method;
use laravel::testing::prelude::*;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// 2026-07-10T12:00:00Z: when the files of the invented vaults were last changed. The files an
/// exchange touches are stamped a second apart from an hour later, and the clock of the vaults
/// starts two hours later.
const VAULT_TIME: u64 = 1_783_684_800;
const STAMP_TIME: u64 = VAULT_TIME + 3600;
const CLOCK_TIME: u64 = VAULT_TIME + 7200;

/// The generated API documentation, which this app does not have, and the files of the page,
/// which are now built by Vite under `/build`.
const GONE: [&str; 6] = [
    "docs",
    "openapi",
    "guard: post on docs",
    "asset",
    "asset missing",
    "favicon missing",
];
/// The page itself: the Go app answered with its built file, this one with its own.
const PAGE: [&str; 3] = ["page", "page head", "page with query"];
/// What the test client cannot send: the same header twice.
const UNSENDABLE: [&str; 1] = ["mcp policy: origin twice"];

/// The headers an answer is compared by. Others are the server's own business.
const HEADERS: [&str; 12] = [
    "content-type",
    "x-content-type-options",
    "x-frame-options",
    "cache-control",
    "allow",
    "etag",
    "location",
    "referrer-policy",
    "content-security-policy",
    "last-modified",
    "accept-ranges",
    "content-range",
];

fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap()
}

static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| pattern(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z"));
static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| pattern("[0-9a-f]{60}"));
static ADDITIONAL: LazyLock<Regex> = LazyLock::new(|| pattern(r"unexpected additional properties \[([^\]]*)\]"));

fn decode(encoded: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()
}

fn filled(fill: &Value) -> Vec<u8> {
    let mut data = text(fill, "prefix").as_bytes().to_vec();
    data.extend(
        text(fill, "fill")
            .repeat(fill["size"].as_u64().unwrap() as usize)
            .as_bytes(),
    );
    data.extend(text(fill, "suffix").as_bytes());

    data
}

fn mode_of(value: &Value) -> Option<u32> {
    value
        .as_str()
        .filter(|mode| !mode.is_empty())
        .map(|mode| u32::from_str_radix(mode, 8).unwrap())
}

fn set_modified(path: &Path, seconds: u64, nanos: u32) {
    let time = UNIX_EPOCH + Duration::new(seconds, nanos);
    let times = std::fs::FileTimes::new().set_modified(time).set_accessed(time);
    std::fs::File::open(path).unwrap().set_times(times).unwrap();
}

/// Makes the files, folders and links of an invented vault.
fn build(root: &Path, entries: &[Value]) {
    for entry in entries {
        let path = root.join(text(entry, "path"));
        match text(entry, "type") {
            "dir" => std::fs::create_dir_all(&path).unwrap(),
            "symlink" => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(text(entry, "target"), &path).unwrap();
            }
            _ => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let data = match (entry.get("fill"), entry.get("base64")) {
                    (Some(fill), _) => filled(fill),
                    (_, Some(encoded)) => decode(encoded.as_str().unwrap()),
                    _ => entry["text"].as_str().unwrap_or_default().as_bytes().to_vec(),
                };
                std::fs::write(&path, data).unwrap();
                set_modified(
                    &path,
                    VAULT_TIME + entry["seconds"].as_u64().unwrap_or(0),
                    entry["nanos"].as_u64().unwrap_or(0) as u32,
                );
            }
        }
    }
    // Modes last: a folder that cannot be written is filled first.
    for entry in entries.iter().rev() {
        if let Some(mode) = mode_of(&entry["mode"]).filter(|_| text(entry, "type") != "symlink") {
            std::fs::set_permissions(root.join(text(entry, "path")), std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }
}

struct Replay {
    /// The directory of each vault, in the order they are configured.
    vaults: Vec<(String, PathBuf)>,
    clock: Arc<Mutex<SystemTime>>,
    stamps: u64,
    disk: Vec<Value>,
}

/// Everything under `dir`, depth first with the names of each folder in byte order.
fn walk(dir: &Path, relative: &str, visit: &mut dyn FnMut(&Path, &str, &std::fs::Metadata)) {
    let Ok(info) = std::fs::symlink_metadata(dir) else {
        return;
    };
    visit(dir, relative, &info);
    if !info.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<std::ffi::OsString> = entries.map(|entry| entry.unwrap().file_name()).collect();
    names.sort();
    for name in names {
        let child = if relative == "." {
            name.to_string_lossy().into_owned()
        } else {
            format!("{relative}/{}", name.to_string_lossy())
        };
        walk(&dir.join(&name), &child, visit);
    }
}

impl Replay {
    fn tick(&self, hold: bool) {
        if !hold {
            *self.clock.lock().unwrap() += Duration::from_secs(3);
        }
    }

    /// Everything in the vaults, as the recorder listed it.
    fn snapshot(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for (name, root) in &self.vaults {
            walk(root, ".", &mut |path, relative, info| {
                let mut entry = json!({ "vault": name, "path": relative });
                let mode = format!("{:04o}", info.permissions().mode() & 0o777);
                if info.is_symlink() {
                    entry["type"] = json!("symlink");
                    entry["target"] = json!(std::fs::read_link(path).unwrap().to_string_lossy());
                } else if info.is_dir() {
                    entry["type"] = json!("dir");
                    entry["mode"] = json!(mode);
                } else {
                    entry["type"] = json!("file");
                    entry["mode"] = json!(mode);
                    if info.len() > 0 {
                        entry["size"] = json!(info.len());
                    }
                    let data = std::fs::read(path).unwrap();
                    entry["sha256"] = json!(hex::encode(Sha256::digest(&data)));
                    if let Ok(text) = String::from_utf8(data)
                        && !text.is_empty()
                        && text.len() < 4096
                    {
                        entry["text"] = json!(text);
                    }
                }
                out.push(entry);
            });
        }

        out
    }

    /// Gives every file that an exchange wrote a modification time that the recording gave it
    /// too: the next second after the stamp time, in the order of the vaults and of the paths.
    fn restamp(&mut self) {
        for (_, root) in &self.vaults {
            let mut files = Vec::new();
            walk(root, ".", &mut |path, relative, info| {
                if info.is_file() {
                    files.push((relative.to_owned(), path.to_path_buf(), info.modified().unwrap()));
                }
            });
            files.sort();
            for (_, path, modified) in files {
                let seconds = modified.duration_since(UNIX_EPOCH).unwrap().as_secs();
                // Any time on 2026-07-10 is one that was given.
                if (VAULT_TIME - 43_200..VAULT_TIME + 43_200).contains(&seconds) {
                    continue;
                }
                self.stamps += 1;
                set_modified(&path, STAMP_TIME + self.stamps, 0);
            }
        }
    }

    fn apply(&self, op: &Value) {
        let root = &self
            .vaults
            .iter()
            .find(|(name, _)| name == text(op, "vault"))
            .unwrap()
            .1;
        let path = root.join(op["path"].as_str().unwrap_or_default());
        match text(op, "do") {
            "write" => std::fs::write(&path, text(op, "text")).unwrap(),
            "remove" => {
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    std::fs::remove_dir_all(&path).unwrap();
                } else {
                    std::fs::remove_file(&path).unwrap();
                }
            }
            "chmod" => {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode_of(&op["mode"]).unwrap()))
                    .unwrap();
            }
            "mkdir" => std::fs::create_dir_all(&path).unwrap(),
            "symlink" => std::os::unix::fs::symlink(text(op, "target"), &path).unwrap(),
            "rename" => std::fs::rename(&path, root.join(text(op, "target"))).unwrap(),
            "remove_vault" => std::fs::remove_dir_all(root).unwrap(),
            "make_vault" => std::fs::create_dir_all(root).unwrap(),
            other => panic!("unknown op {other}"),
        }
    }
}

/// What varies from one run to the next, replaced by a name: the time a file was written, the
/// boundary of a multipart answer, and the order the SDK listed unexpected properties in.
fn masked(body: &str) -> String {
    let body = TIMESTAMP.replace_all(body, |found: &regex::Captures<'_>| {
        if found[0].starts_with("2026-07-10T") {
            found[0].to_owned()
        } else {
            "{{now}}".to_owned()
        }
    });
    let body = BOUNDARY.replace_all(&body, "{{boundary}}");

    ADDITIONAL
        .replace_all(&body, |found: &regex::Captures<'_>| {
            let mut names: Vec<&str> = found[1].split(' ').collect();
            names.sort_unstable();
            format!("unexpected additional properties [{}]", names.join(" "))
        })
        .into_owned()
}

/// A problem that says the body is not JSON is worded by the parser: its message is not
/// compared.
fn without_parser_message(body: &str) -> String {
    let Ok(mut problem) = serde_json::from_str::<Value>(body) else {
        return body.to_owned();
    };
    if problem["status"] == 400
        && let Some(error) = problem.pointer_mut("/errors/0")
        && error["location"] == "body"
    {
        error["message"] = json!("{{parser}}");
        return problem.to_string();
    }

    body.to_owned()
}

const MALFORMED: &str = "malformed payload: unmarshaling jsonrpc message: ";

async fn replay(app: &Application, file: &str) -> (usize, usize) {
    let recorded = fixture(file);
    let settings = &recorded["settings"];
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("exchanges-{}-{number}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let mut vaults = Vec::new();
    for name in strings(&recorded["order"]) {
        let root = base.join(&name);
        std::fs::create_dir_all(&root).unwrap();
        build(&root, recorded["vaults"][&name].as_array().unwrap());
        vaults.push((name, root));
    }
    let clock = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(CLOCK_TIME)));
    let notebook = {
        let clock = clock.clone();
        let clock: Clock = Arc::new(move || *clock.lock().unwrap());
        let settings = Settings {
            vaults: vaults
                .iter()
                .map(|(name, path)| VaultSpec {
                    name: name.clone(),
                    path: path.clone(),
                })
                .collect(),
            read_only: settings["readonly"] == true,
            mcp_write: settings["mcp_write"] == true,
            mcp_allowed_hosts: strings(&settings["mcp_allowed_hosts"]),
            mcp_exclude: settings["mcp_exclude"]
                .as_object()
                .map(|excludes| {
                    excludes
                        .iter()
                        .map(|(vault, patterns)| (vault.clone(), strings(patterns)))
                        .collect()
                })
                .unwrap_or_default(),
        };
        Notebook::open_with_clock(&settings, &clock).unwrap()
    };
    app.swap(notebook);

    let mut replay = Replay {
        vaults,
        clock,
        stamps: 0,
        disk: Vec::new(),
    };
    replay.disk = replay.snapshot();
    let (mut answered, mut disks) = (0, 0);

    for (index, exchange) in recorded["exchanges"].as_array().unwrap().iter().enumerate() {
        let name = text(exchange, "name");
        let what = format!("{file} #{index} [{name}]");
        replay.tick(exchange["hold"] == true);

        if let Some(op) = exchange.get("op") {
            replay.apply(op);
        } else if !GONE.contains(&name) && !UNSENDABLE.contains(&name) {
            let (verb, path) = (text(exchange, "method"), text(exchange, "path"));
            let what = format!("{what} {verb} {path}");
            let mut request = app
                .request(Method::from_bytes(verb.as_bytes()).unwrap(), path)
                .header("host", text(exchange, "host"));
            let mut sent: Vec<&str> = Vec::new();
            for header in exchange["headers"].as_array().into_iter().flatten() {
                let (header, value) = (header[0].as_str().unwrap(), header[1].as_str().unwrap());
                // Of a header sent twice, the first one counts.
                if sent.iter().any(|sent| sent.eq_ignore_ascii_case(header)) {
                    continue;
                }
                sent.push(header);
                request = request.header(header, value);
            }
            let body = match (exchange.get("body_fill"), exchange.get("body_base64")) {
                (Some(fill), _) => filled(fill),
                (_, Some(encoded)) => decode(encoded.as_str().unwrap()),
                _ => exchange["body"].as_str().unwrap_or_default().as_bytes().to_vec(),
            };
            if !body.is_empty() {
                request = request.body(body);
            }
            let response = request.await;
            answered += 1;

            // The recording was made on a filesystem that takes the two spellings of an accent
            // for one name. One that does not has no such note.
            if name == "note: accents decomposed" && !cfg!(target_os = "macos") {
                assert_eq!(response.status().as_u16(), 404, "{what}");
                assert_eq!(
                    response.text(),
                    "{\"title\":\"Not Found\",\"status\":404,\"detail\":\"not found\"}\n"
                );
                continue;
            }
            assert_eq!(
                u64::from(response.status().as_u16()),
                exchange["status"].as_u64().unwrap(),
                "{what}: {}",
                response.text().chars().take(600).collect::<String>()
            );
            let recorded_header = |header: &str| -> Option<String> {
                exchange["response_headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(header))
                    .map(|(_, values)| strings(values).join(", "))
            };
            if PAGE.contains(&name) {
                assert_eq!(response.header("cache-control"), Some("no-cache"), "{what}");
                assert!(
                    response.header("content-type").unwrap().starts_with("text/html"),
                    "{what}"
                );
                assert!(
                    response.header("set-cookie").is_none(),
                    "{what}: the page sets no cookie"
                );
            } else {
                for header in HEADERS {
                    let ours = response.header(header).map(masked);
                    let theirs = recorded_header(header).map(|value| masked(&value));
                    assert_eq!(ours, theirs, "{what}: header {header}");
                }
                if recorded_header("accept-ranges").is_some()
                    || response.status().as_u16() == 412
                    || response.status().as_u16() == 416
                {
                    assert_eq!(
                        response.header("content-length").map(str::to_owned),
                        recorded_header("content-length"),
                        "{what}: header content-length"
                    );
                }
                assert!(response.header("set-cookie").is_none(), "{what}: sets a cookie");
                assert!(response.header("access-control-allow-origin").is_none(), "{what}: CORS");

                if verb != "HEAD" {
                    let actual = response.text();
                    {
                        let expected = match (exchange.get("response_fill"), exchange.get("response_base64")) {
                            (Some(fill), _) => String::from_utf8(filled(fill)).unwrap(),
                            (_, Some(encoded)) => {
                                String::from_utf8_lossy(&decode(encoded.as_str().unwrap())).into_owned()
                            }
                            _ => exchange["response_body"].as_str().unwrap_or_default().to_owned(),
                        };
                        if expected.starts_with(MALFORMED) && !expected.contains("cannot unmarshal") {
                            // A JSON syntax error is worded by the parser.
                            assert!(actual.starts_with(MALFORMED), "{what}: {actual}");
                        } else {
                            assert_eq!(
                                without_parser_message(&masked(&actual)),
                                without_parser_message(&masked(&expected)),
                                "{what}"
                            );
                        }
                    }
                }
            }
        }

        // The files on disk: every byte and mode, after every exchange.
        replay.restamp();
        if let Some(disk) = exchange.get("disk").and_then(Value::as_array) {
            replay.disk.clone_from(disk);
            disks += 1;
        }
        let ours = replay.snapshot();
        if ours != replay.disk {
            for (ours, theirs) in ours.iter().zip(&replay.disk) {
                assert_eq!(ours, theirs, "{what}: on disk");
            }
            assert_eq!(ours.len(), replay.disk.len(), "{what}: entries on disk");
        }
    }

    // Folders that were made unreadable are not left behind.
    let _ = std::fs::remove_dir_all(&base);

    (answered, disks)
}

#[laravel::test]
async fn the_app_answers_as_the_go_app_did(app: Application) {
    // Requests answered, and the times the files on disk changed and were compared.
    assert_eq!(replay(&app, "exchanges.json").await, (668, 68));
}

#[laravel::test]
async fn a_read_only_app_refuses_every_change(app: Application) {
    assert_eq!(replay(&app, "exchanges-readonly.json").await, (28, 0));
}

#[laravel::test]
async fn by_default_mcp_only_reads_and_only_on_localhost(app: Application) {
    assert_eq!(replay(&app, "exchanges-defaults.json").await, (28, 5));
}
