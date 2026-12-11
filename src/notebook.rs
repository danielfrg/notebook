//! The vaults one instance serves, with the settings the API and MCP share.

use std::collections::HashMap;
use std::sync::Arc;

use crate::config::notebook::Settings;
use crate::vault::{Clock, Filter, Registry, Vault, glob, system_clock};

pub struct Notebook {
    pub vaults: Registry,
    /// Every change is refused.
    pub read_only: bool,
    /// MCP has the tools that create and change notes: asked for, and not read-only.
    pub mcp_write: bool,
    /// The hosts, besides localhost, that MCP answers to.
    pub mcp_hosts: Vec<String>,
    /// By vault name: what the MCP tools may show of it.
    visible: HashMap<String, Filter>,
}

impl Notebook {
    /// Opens every configured vault, in the order they are configured. It fails if the excludes
    /// of a vault are not patterns, or if a vault cannot be opened, and the error names the
    /// variable and the vault: an exclude that hides nothing from the MCP tools, or a vault
    /// that is not there, is a start that should not happen.
    pub fn open(settings: &Settings) -> Result<Self, String> {
        Self::open_with_clock(settings, &system_clock())
    }

    pub fn open_with_clock(settings: &Settings, clock: &Clock) -> Result<Self, String> {
        let mut visible = HashMap::new();
        for spec in &settings.vaults {
            let patterns = settings.mcp_exclude.get(&spec.name).cloned().unwrap_or_default();
            let filter = glob::exclude(&patterns)
                .map_err(|error| format!("NOTEBOOK_MCP_EXCLUDE: vault {:?}: {error}", spec.name))?;
            visible.insert(spec.name.clone(), filter);
        }
        let vaults = settings
            .vaults
            .iter()
            .map(|spec| {
                Vault::open_with_clock(&spec.name, &spec.path, settings.read_only, clock.clone())
                    .map_err(|error| format!("NOTEBOOK_VAULTS: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            vaults: Registry::new(vaults)?,
            read_only: settings.read_only,
            mcp_write: settings.mcp_write && !settings.read_only,
            mcp_hosts: settings.mcp_allowed_hosts.clone(),
            visible,
        })
    }

    pub fn vault(&self, name: &str) -> Option<Arc<Vault>> {
        self.vaults.get(name)
    }

    /// What the MCP tools may show of a vault. A vault without a filter shows nothing.
    pub fn visible(&self, name: &str) -> Filter {
        self.visible
            .get(name)
            .cloned()
            .unwrap_or_else(|| Arc::new(|_: &str| false))
    }

    /// Whether MCP answers a request made to `host`: localhost always, and the allowed hosts.
    pub fn allows_mcp_host(&self, host: &str) -> bool {
        ["localhost", "127.0.0.1", "::1"].contains(&host) || self.mcp_hosts.iter().any(|allowed| allowed == host)
    }
}
