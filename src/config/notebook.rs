use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use laravel::config::Section;

use crate::go::quote;
use crate::vault::{NAME_PATTERN, glob, is_name};

/// The app's own settings, as the environment has them. [`Settings`] is what they mean.
#[derive(Debug, Clone, Section)]
pub struct Notebook {
    /// The vaults: `name=/path` entries, separated by commas.
    #[env("NOTEBOOK_VAULTS", default = "")]
    pub vaults: String,

    /// Whether every change is refused.
    #[env("NOTEBOOK_READONLY", default = "")]
    pub readonly: String,

    /// Whether MCP has the tools that create and change notes. Read-only wins.
    #[env("NOTEBOOK_MCP_WRITE", default = "")]
    pub mcp_write: String,

    /// Hostnames, besides localhost, that MCP answers to, separated by commas.
    #[env("NOTEBOOK_MCP_ALLOWED_HOSTS", default = "")]
    pub mcp_allowed_hosts: String,

    /// Paths hidden from every MCP tool: `vault:pattern` entries, separated by commas.
    #[env("NOTEBOOK_MCP_EXCLUDE", default = "")]
    pub mcp_exclude: String,
}

/// One configured vault: its name and the directory behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultSpec {
    pub name: String,
    pub path: PathBuf,
}

/// The settings with their defaults applied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    /// In the order they are configured.
    pub vaults: Vec<VaultSpec>,
    pub read_only: bool,
    /// As configured. The write tools exist only when this is set and `read_only` is not.
    pub mcp_write: bool,
    pub mcp_allowed_hosts: Vec<String>,
    /// By vault name: patterns in the form that is matched.
    pub mcp_exclude: BTreeMap<String, Vec<String>>,
}

impl Notebook {
    /// What the variables mean, or which one cannot be read: an error that names the variable
    /// and stops the app from starting.
    pub fn settings(&self) -> Result<Settings, String> {
        let named = |name: &'static str| move |error: String| format!("{name}: {error}");
        let vaults = parse_vaults(&self.vaults).map_err(named("NOTEBOOK_VAULTS"))?;
        let read_only = parse_bool(&self.readonly).map_err(named("NOTEBOOK_READONLY"))?;
        let mcp_write = parse_bool(&self.mcp_write).map_err(named("NOTEBOOK_MCP_WRITE"))?;
        let mcp_allowed_hosts =
            parse_allowed_hosts(&self.mcp_allowed_hosts).map_err(named("NOTEBOOK_MCP_ALLOWED_HOSTS"))?;
        let mcp_exclude = parse_excludes(&self.mcp_exclude, &vaults).map_err(named("NOTEBOOK_MCP_EXCLUDE"))?;

        Ok(Settings {
            vaults,
            read_only,
            mcp_write,
            mcp_allowed_hosts,
            mcp_exclude,
        })
    }
}

/// A boolean as Go's `strconv.ParseBool` reads one; a variable left blank is `false`.
pub fn parse_bool(value: &str) -> Result<bool, String> {
    match value {
        "" | "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        _ => Err(format!("strconv.ParseBool: parsing {}: invalid syntax", quote(value))),
    }
}

/// A path made absolute and clean, without looking at the disk: no `.`, `..`, doubled or
/// trailing slashes.
fn absolute(path: &str) -> std::io::Result<PathBuf> {
    let path = Path::new(path);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut clean = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            component => clean.push(component),
        }
    }

    Ok(clean)
}

/// `name=path,name2=path2`. Names are their own and match the pattern of a vault name; relative
/// paths become absolute.
pub fn parse_vaults(value: &str) -> Result<Vec<VaultSpec>, String> {
    if value.trim().is_empty() {
        return Err("at least one vault is required, for example notes=/path/to/notes".to_owned());
    }
    let mut vaults: Vec<VaultSpec> = Vec::new();
    for entry in value.split(',') {
        let Some((name, path)) = entry.split_once('=') else {
            return Err(format!("vault entry {} must look like name=path", quote(entry.trim())));
        };
        let (name, path) = (name.trim(), path.trim());
        if !is_name(name) {
            return Err(format!("vault name {} must match {NAME_PATTERN}", quote(name)));
        }
        if vaults.iter().any(|vault| vault.name == name) {
            return Err(format!("duplicate vault name {}", quote(name)));
        }
        if path.is_empty() {
            return Err(format!("vault {} has no path", quote(name)));
        }
        let path = absolute(path).map_err(|error| format!("vault {}: {error}", quote(name)))?;
        vaults.push(VaultSpec {
            name: name.to_owned(),
            path,
        });
    }

    Ok(vaults)
}

/// `vault:pattern,vault:pattern`. What a pattern may be, and the form it is kept in, is decided
/// by [`glob::normalize`] and nothing else, so the settings and the filter the MCP tools apply
/// cannot disagree: an exclude that silently hides nothing is worse than an error at startup.
pub fn parse_excludes(value: &str, vaults: &[VaultSpec]) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut excludes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if value.trim().is_empty() {
        return Ok(excludes);
    }
    for entry in value.split(',') {
        let Some((name, pattern)) = entry.split_once(':') else {
            return Err(format!("exclude {} must look like vault:pattern", quote(entry.trim())));
        };
        let name = name.trim();
        if !vaults.iter().any(|vault| vault.name == name) {
            return Err(format!("exclude {} names an unknown vault", quote(entry.trim())));
        }
        let canonical = glob::normalize(pattern).map_err(|error| format!("vault {}: {error}", quote(name)))?;
        excludes.entry(name.to_owned()).or_default().push(canonical);
    }

    Ok(excludes)
}

/// An exact DNS name or IP address: never a URL, a wildcard or a port.
pub fn valid_host(host: &str) -> bool {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if host.is_empty() || host.len() > 253 {
        return false;
    }

    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    })
}

/// A comma-separated list of exact hostnames or IP addresses, in lower case.
pub fn parse_allowed_hosts(value: &str) -> Result<Vec<String>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }

    value
        .split(',')
        .map(|part| {
            let host = part.trim().to_lowercase();
            let host = host
                .strip_prefix('[')
                .and_then(|host| host.strip_suffix(']'))
                .map_or(host.clone(), str::to_owned);
            if valid_host(&host) {
                Ok(host)
            } else {
                Err("MCP allowed hosts must contain exact hostnames or IP addresses".to_owned())
            }
        })
        .collect()
}
