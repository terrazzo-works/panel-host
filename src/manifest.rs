//! Manifest model + plugin discovery.
//!
//! Mirrors `panel-spec/manifest/plugin.schema.json`. The manifest is the only
//! place that declares *what* a plugin needs; it never carries secret values.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const SUPPORTED_API_VERSION: &str = "1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    Interval { seconds: u64 },
    OnVisible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub memory_mib: u64,
    pub timeout_ms: u64,
    pub fuel: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_mib: 64,
            timeout_ms: 5_000,
            fuel: 100_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialSpec {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub secret: bool,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

/// A JSON Schema subset used to render the settings form: only flat
/// `object` schemas with scalar properties are supported (defaults are honoured).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigSchema {
    #[serde(default)]
    pub properties: BTreeMap<String, ConfigProperty>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigProperty {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub minimum: Option<i64>,
    #[serde(default)]
    pub maximum: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    #[serde(default)]
    pub description: Option<String>,
    pub entry: String,
    pub trigger: Trigger,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub credentials: Vec<CredentialSpec>,
    #[serde(default)]
    pub config: Option<ConfigSchema>,
}

/// A manifest that has been validated and resolved against its directory.
#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub wasm: PathBuf,
}

impl PluginManifest {
    pub fn parse(raw: &str) -> Result<Self> {
        let manifest: PluginManifest =
            serde_json::from_str(raw).context("plugin.json is not valid JSON")?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        if self.api_version != SUPPORTED_API_VERSION {
            bail!(
                "plugin `{}` targets api_version `{}`, host supports `{}`",
                self.id,
                self.api_version,
                SUPPORTED_API_VERSION
            );
        }
        if !self.entry.ends_with(".wasm")
            || self.entry.starts_with('/')
            || self.entry.contains("..")
        {
            bail!(
                "plugin `{}` has an unsafe entry path `{}`",
                self.id,
                self.entry
            );
        }
        if self.limits.memory_mib == 0 || self.limits.timeout_ms == 0 || self.limits.fuel == 0 {
            bail!("plugin `{}` must declare non-zero limits", self.id);
        }
        if let Trigger::Interval { seconds } = self.trigger {
            if seconds == 0 {
                bail!("plugin `{}` declares a zero interval", self.id);
            }
        }
        Ok(())
    }

    /// Defaults from the config schema, as string key/value pairs.
    pub fn config_defaults(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if let Some(schema) = &self.config {
            for (key, prop) in &schema.properties {
                if let Some(default) = &prop.default {
                    let value = match default {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    out.insert(key.clone(), value);
                }
            }
        }
        out
    }
}

/// Discovers plugins from `<root>/*/plugin.json`.
pub fn discover(root: &Path) -> Result<Vec<LoadedPlugin>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", root.display())),
    };

    let mut plugins = Vec::new();

    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        let manifest_path = dir.join("plugin.json");
        if !manifest_path.is_file() {
            continue;
        }
        if let Err(err) = LoadedPlugin::try_load(&manifest_path, &dir, &mut plugins) {
            tracing::warn!(path = %manifest_path.display(), %err, "skipping plugin");
        }
    }

    plugins.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    Ok(plugins)
}

impl LoadedPlugin {
    fn try_load(manifest_path: &Path, dir: &Path, out: &mut Vec<LoadedPlugin>) -> Result<()> {
        let raw = fs::read_to_string(manifest_path)?;
        let manifest = PluginManifest::parse(&raw)?;
        let wasm = dir.join(&manifest.entry);
        if !wasm.is_file() {
            bail!("entry component missing: {}", wasm.display());
        }
        out.push(LoadedPlugin {
            manifest,
            dir: dir.to_path_buf(),
            wasm,
        });
        Ok(())
    }
}

/// Default plugin search path: `$TERRAZZO_PLUGIN_DIR`, else XDG data dir.
pub fn default_plugin_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("TERRAZZO_PLUGIN_DIR") {
        return PathBuf::from(dir);
    }
    data_dir().join("plugins")
}

fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("terrazzo");
    }
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".local/share/terrazzo"),
        None => PathBuf::from(".terrazzo"),
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(dir).join("terrazzo");
    }
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".config/terrazzo"),
        None => PathBuf::from(".terrazzo"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{
        "id": "works.terrazzo.gotify-inbox",
        "name": "Gotify Inbox",
        "version": "0.1.0",
        "api_version": "1.0",
        "entry": "plugin.wasm",
        "trigger": { "type": "interval", "seconds": 60 },
        "limits": { "memory_mib": 64, "timeout_ms": 5000, "fuel": 100 },
        "credentials": [{ "key": "gotify.token", "label": "Token" }],
        "config": { "properties": { "max_messages": { "type": "integer", "default": 5 } } }
    }"#;

    #[test]
    fn parses_valid_manifest() {
        let manifest = PluginManifest::parse(GOOD).unwrap();
        assert_eq!(manifest.api_version, "1.0");
        assert_eq!(manifest.config_defaults().get("max_messages").unwrap(), "5");
        assert!(manifest.credentials[0].secret);
    }

    #[test]
    fn rejects_wrong_api_version() {
        let bad = GOOD.replace("\"1.0\",\n        \"entry\"", "\"2.0\",\n        \"entry\"");
        assert!(PluginManifest::parse(&bad).is_err());
    }

    #[test]
    fn rejects_path_traversal_entry() {
        let bad = GOOD.replace("\"plugin.wasm\"", "\"../../evil.wasm\"");
        assert!(PluginManifest::parse(&bad).is_err());
    }

    #[test]
    fn rejects_zero_limits() {
        let bad = GOOD.replace("\"fuel\": 100", "\"fuel\": 0");
        assert!(PluginManifest::parse(&bad).is_err());
    }
}
