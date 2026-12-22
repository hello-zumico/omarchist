//! The public Omarchy plugin marketplace and the plugins Omarchy reports
//! as installed. The app reads the official catalog; installs and removals
//! are delegated to Omarchy's own `omarchy plugin` commands.
use std::collections::HashMap;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

use isahc::config::{Configurable, RedirectPolicy};
use isahc::{RequestExt, ResponseExt};
use serde::Deserialize;

use crate::error::{Error, Result};

/// The official community marketplace's public catalog.
pub const CATALOG_URL: &str = "https://plugins.omarchy.org/catalog.json";
const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

/// One marketplace listing, reduced to what the Plugins page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct MarketplacePlugin {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub version: String,
    pub category: String,
    pub kind: String,
    pub status: String,
    pub repo: String,
    pub tags: Vec<String>,
    pub installable: bool,
    pub install_command: String,
    pub install_note: String,
    pub stars: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawCatalog {
    plugins: Vec<RawPlugin>,
}

#[derive(Debug, Deserialize)]
struct RawPlugin {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(rename = "installAvailable", default)]
    installable: bool,
    #[serde(rename = "installCommand", default)]
    install_command: String,
    #[serde(rename = "installNote", default)]
    install_note: String,
    #[serde(default)]
    stars: Option<u64>,
}

/// A plugin the running Omarchy shell knows about.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InstalledPlugin {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, rename = "firstParty")]
    pub first_party: bool,
}

/// Downloads and parses the marketplace catalog. Entries without the
/// fields a card needs are skipped rather than breaking the whole page.
pub fn fetch_catalog() -> Result<Vec<MarketplacePlugin>> {
    let mut response = isahc::Request::get(CATALOG_URL)
        .timeout(TIMEOUT)
        .redirect_policy(RedirectPolicy::Limit(3))
        .header("Accept", "application/json")
        .header(
            "User-Agent",
            concat!("omarchist/", env!("CARGO_PKG_VERSION")),
        )
        .body(())
        .map_err(|e| Error::Network(format!("Could not build the catalog request: {e}")))?
        .send()
        .map_err(|e| Error::Network(format!("Could not reach the Omarchy marketplace: {e}")))?;
    if !response.status().is_success() {
        return Err(Error::Network(format!(
            "The Omarchy marketplace answered with status {}",
            response.status()
        )));
    }
    if response.effective_uri().map(|u| u.scheme_str()) != Some(Some("https")) {
        return Err(Error::Network(
            "The marketplace redirected away from https".into(),
        ));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .take(MAX_CATALOG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::Network(format!("Could not read the catalog: {e}")))?;
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(Error::Network("The plugin catalog was too large".into()));
    }
    parse_catalog(&bytes)
}

fn parse_catalog(bytes: &[u8]) -> Result<Vec<MarketplacePlugin>> {
    let catalog: RawCatalog = serde_json::from_slice(bytes)
        .map_err(|e| Error::json("Failed to parse the plugin catalog", e))?;
    Ok(catalog
        .plugins
        .into_iter()
        .filter_map(|plugin| {
            let id = plugin.id.trim().to_string();
            if id.is_empty() {
                return None;
            }
            Some(MarketplacePlugin {
                id,
                name: value_or(plugin.name, "Unnamed plugin"),
                description: plugin.description.trim().to_string(),
                author: value_or(plugin.author, "Unknown author"),
                version: plugin.version,
                category: value_or(plugin.category, "Other"),
                kind: value_or(plugin.kind, "Plugin"),
                status: plugin.status,
                repo: plugin.repo.trim().to_string(),
                tags: plugin.tags,
                installable: plugin.installable,
                install_command: plugin.install_command.trim().to_string(),
                install_note: plugin.install_note.trim().to_string(),
                stars: plugin.stars,
            })
        })
        .collect())
}

fn value_or(value: String, fallback: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

/// Reads the shell's plugin list. The shell is the authority because it
/// includes enabled state and plugins linked rather than copied in.
pub fn installed_plugins() -> Result<HashMap<String, InstalledPlugin>> {
    let output = Command::new("omarchy")
        .args(["plugin", "list", "--json"])
        .output()
        .map_err(|e| Error::io("Failed to run omarchy plugin list", e))?;
    if !output.status.success() {
        return Err(command_error("omarchy plugin list --json", &output));
    }
    let plugins: Vec<InstalledPlugin> = serde_json::from_slice(&output.stdout)
        .map_err(|e| Error::json("Failed to parse omarchy plugin list", e))?;
    Ok(plugins
        .into_iter()
        .map(|plugin| (plugin.id.clone(), plugin))
        .collect())
}

/// The HTTPS repository URL in a marketplace install command. Only the
/// exact command shape Omarchy documents is accepted; anything else is
/// treated as a manual listing instead of passed to `omarchy plugin add`.
fn install_url(command: &str) -> Option<&str> {
    let mut parts = command.split_whitespace();
    if parts.next() != Some("omarchy")
        || parts.next() != Some("plugin")
        || parts.next() != Some("add")
    {
        return None;
    }
    let url = parts.next()?;
    if !url.starts_with("https://") {
        return None;
    }
    parts
        .all(|part| matches!(part, "--enable" | "--yes" | "-y"))
        .then_some(url)
}

impl MarketplacePlugin {
    /// The validated URL Omarchy should clone, or `None` for manual setup.
    pub fn install_url(&self) -> Option<&str> {
        self.installable
            .then(|| install_url(&self.install_command))
            .flatten()
    }
}

/// Installs a marketplace plugin through Omarchy and enables it. The URL
/// comes from the catalog's install command and is never run by a shell.
pub fn install(plugin: &MarketplacePlugin) -> Result<()> {
    let url = plugin.install_url().ok_or_else(|| {
        Error::Invalid(if plugin.install_note.is_empty() {
            format!("'{}' cannot be installed automatically", plugin.name)
        } else {
            plugin.install_note.clone()
        })
    })?;
    run_omarchy(&["plugin", "add", url, "--enable", "--yes"])
}

/// Removes an installed plugin through Omarchy.
pub fn uninstall(id: &str) -> Result<()> {
    run_omarchy(&["plugin", "remove", id, "--yes"])
}

fn run_omarchy(args: &[&str]) -> Result<()> {
    let output = Command::new("omarchy")
        .args(args)
        .output()
        .map_err(|e| Error::io("Failed to run omarchy", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(
            &format!("omarchy {}", args.join(" ")),
            &output,
        ))
    }
}

fn command_error(command: &str, output: &std::process::Output) -> Error {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Error::Invalid(format!("{command} failed: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_entries_keep_the_fields_the_page_needs() {
        let plugins = parse_catalog(
            br#"{"plugins":[{"id":"one.plugin","name":"One","description":"Does one thing","author":"Alice","version":"1.0.0","category":"Productivity","kind":"Overlay","repo":"https://github.com/alice/one","installAvailable":true,"installCommand":"omarchy plugin add https://github.com/alice/one.git --enable","installNote":"Installs","tags":["one"],"stars":4}]}"#,
        )
        .unwrap();
        let plugin = &plugins[0];
        assert_eq!(plugin.id, "one.plugin");
        assert_eq!(plugin.tags, ["one"]);
        assert_eq!(
            plugin.install_url(),
            Some("https://github.com/alice/one.git")
        );
    }

    #[test]
    fn catalog_entries_tolerate_missing_optional_fields() {
        let plugins = parse_catalog(
            br#"{"plugins":[{"id":"two.plugin"},{"id":" "},{"id":"three.plugin","category":""}]}"#,
        )
        .unwrap();
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0].name, "Unnamed plugin");
        assert_eq!(plugins[0].category, "Other");
        assert_eq!(plugins[0].kind, "Plugin");
        assert_eq!(plugins[1].id, "three.plugin");
        assert_eq!(plugins[1].category, "Other");
    }

    #[test]
    fn install_url_accepts_only_the_documented_command_shape() {
        assert_eq!(
            install_url("omarchy plugin add https://github.com/a/plugin.git --enable"),
            Some("https://github.com/a/plugin.git")
        );
        assert_eq!(
            install_url("omarchy plugin add https://github.com/a/plugin.git --enable --yes"),
            Some("https://github.com/a/plugin.git")
        );
        assert!(install_url("omarchy plugin install https://github.com/a/plugin.git").is_none());
        assert!(install_url("omarchy plugin add ssh://github.com/a/plugin.git --enable").is_none());
        assert!(
            install_url("omarchy plugin add https://github.com/a/plugin.git --upload-pack=bad")
                .is_none()
        );
        assert!(
            install_url("omarchy plugin add https://github.com/a/plugin.git --enable; rm -rf /")
                .is_none()
        );
    }

    #[test]
    fn installed_plugin_list_uses_the_shell_schema() {
        let plugins: Vec<InstalledPlugin> = serde_json::from_str(
            r#"[{"id":"me.widget","name":"Mine","enabled":true,"firstParty":false}]"#,
        )
        .unwrap();
        assert_eq!(plugins[0].id, "me.widget");
        assert!(plugins[0].enabled);
        assert!(!plugins[0].first_party);
    }
}
