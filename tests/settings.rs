//! What the Go code read each variable as, or the error that stopped the start, asked of this
//! code. Go: `cmd/notebook` and `internal/mcp`.

mod common;

use std::path::Path;

use app::config::notebook::{
    Notebook as Config, VaultSpec, parse_allowed_hosts, parse_bool, parse_excludes, parse_vaults,
};
use app::notebook::Notebook;
use common::{fixture, strings, text};

fn error_of<T>(parsed: &Result<T, String>) -> &str {
    parsed.as_ref().err().map_or("", String::as_str)
}

#[test]
fn vaults_are_read_as_before() {
    let recorded = fixture("settings.json");
    let cases = recorded["vaults"].as_array().unwrap();
    for case in cases {
        let value = text(case, "value");
        let parsed = parse_vaults(value);
        assert_eq!(error_of(&parsed), text(case, "error"), "{value:?}");
        let expected: Vec<(String, String)> = case["vaults"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|vault| (text(vault, "Name").to_owned(), text(vault, "Path").to_owned()))
            .collect();
        let ours: Vec<(String, String)> = parsed
            .unwrap_or_default()
            .into_iter()
            .map(|vault| (vault.name, vault.path.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(ours, expected, "{value:?}");
    }
    assert_eq!(cases.len(), 25);
}

#[test]
fn a_relative_vault_path_is_made_absolute() {
    let vaults = parse_vaults("notes=./vaults/../vaults/notes/").unwrap();

    assert_eq!(vaults[0].path, std::env::current_dir().unwrap().join("vaults/notes"));
}

#[test]
fn excludes_are_read_as_before() {
    let recorded = fixture("settings.json");
    let known: Vec<VaultSpec> = ["notes", "work"]
        .iter()
        .map(|name| VaultSpec {
            name: (*name).to_owned(),
            path: Path::new("/vaults").join(name),
        })
        .collect();
    let cases = recorded["excludes"].as_array().unwrap();
    for case in cases {
        let value = text(case, "value");
        let parsed = parse_excludes(value, &known);
        assert_eq!(error_of(&parsed), text(case, "error"), "{value:?}");
        let expected: Vec<(String, Vec<String>)> = case["excludes"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(vault, patterns)| (vault.clone(), strings(patterns)))
            .collect();
        let ours: Vec<(String, Vec<String>)> = parsed.unwrap_or_default().into_iter().collect();
        assert_eq!(ours, expected, "{value:?}");
    }
    assert_eq!(cases.len(), 20);
}

#[test]
fn allowed_hosts_are_read_as_before() {
    let recorded = fixture("settings.json");
    let cases = recorded["hosts"].as_array().unwrap();
    for case in cases {
        let value = text(case, "value");
        let parsed = parse_allowed_hosts(value);
        assert_eq!(error_of(&parsed), text(case, "error"), "{value:?}");
        assert_eq!(parsed.unwrap_or_default(), strings(&case["hosts"]), "{value:?}");
    }
    assert_eq!(cases.len(), 24);
}

#[test]
fn booleans_are_read_as_before() {
    let recorded = fixture("settings.json");
    let cases = recorded["bools"].as_array().unwrap();
    for case in cases {
        let value = text(case, "value");
        let parsed = parse_bool(value);
        assert_eq!(error_of(&parsed), text(case, "error"), "{value:?}");
        assert_eq!(parsed.unwrap_or_default(), case["bool"], "{value:?}");
    }
    assert_eq!(cases.len(), 19);
    // A variable left blank is its default.
    assert_eq!(parse_bool(""), Ok(false));
}

fn config(vaults: &str) -> Config {
    Config {
        vaults: vaults.to_owned(),
        readonly: String::new(),
        mcp_write: String::new(),
        mcp_allowed_hosts: String::new(),
        mcp_exclude: String::new(),
    }
}

#[test]
fn an_error_names_its_variable() {
    assert_eq!(
        config("").settings().unwrap_err(),
        "NOTEBOOK_VAULTS: at least one vault is required, for example notes=/path/to/notes"
    );
    let with = |change: fn(&mut Config)| {
        let mut config = config("notes=/vaults/notes");
        change(&mut config);
        config.settings().unwrap_err()
    };
    assert_eq!(
        with(|config| config.readonly = "yes".to_owned()),
        "NOTEBOOK_READONLY: strconv.ParseBool: parsing \"yes\": invalid syntax"
    );
    assert_eq!(
        with(|config| config.mcp_write = "on".to_owned()),
        "NOTEBOOK_MCP_WRITE: strconv.ParseBool: parsing \"on\": invalid syntax"
    );
    assert_eq!(
        with(|config| config.mcp_allowed_hosts = "https://notes.example.com".to_owned()),
        "NOTEBOOK_MCP_ALLOWED_HOSTS: MCP allowed hosts must contain exact hostnames or IP addresses"
    );
    assert_eq!(
        with(|config| config.mcp_exclude = "work:Private".to_owned()),
        "NOTEBOOK_MCP_EXCLUDE: exclude \"work:Private\" names an unknown vault"
    );
}

#[test]
fn the_write_tools_need_both_settings_and_read_only_wins() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let open = |readonly: &str, mcp_write: &str| {
        let mut config = config(&format!("notes={}", dir.display()));
        config.readonly = readonly.to_owned();
        config.mcp_write = mcp_write.to_owned();
        Notebook::open(&config.settings().unwrap()).unwrap()
    };

    assert!(!open("", "").mcp_write);
    assert!(open("", "true").mcp_write);
    assert!(!open("true", "true").mcp_write);
    assert!(open("true", "true").read_only);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_vault_that_is_not_there_stops_the_start() {
    let settings = config("notes=/nonexistent/vaults/notes").settings().unwrap();
    let error = Notebook::open(&settings).err().unwrap();

    assert!(error.starts_with("NOTEBOOK_VAULTS: vault \"notes\": "), "{error}");
}
