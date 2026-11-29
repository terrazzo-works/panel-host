//! Plugin settings: non-secret config values on disk, secrets in the OS keychain.
//!
//! Credentials never live in `plugin.json`, in the settings JSON, or in this
//! process' environment. They are read from / written to the platform keychain
//! through a thin CLI shim (`secret-tool` on Linux, `security` on macOS). When no
//! keychain backend is available the host degrades to an in-memory store and says
//! so loudly — it never falls back to writing secrets to disk.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::manifest;

/// Read-only view used by the runtime when serving `get-credential`.
pub trait CredentialProvider: Send + Sync {
    fn get(&self, plugin_id: &str, key: &str) -> Option<String>;
}

pub trait CredentialStore: CredentialProvider {
    fn set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()>;
    /// Removes a credential; used by the CLI and by future "forget" actions.
    #[allow(dead_code)]
    fn delete(&self, plugin_id: &str, key: &str) -> Result<()>;
}

#[derive(Default)]
pub struct MemoryStore {
    values: std::sync::Mutex<BTreeMap<String, String>>,
}

impl MemoryStore {
    fn slot(plugin_id: &str, key: &str) -> String {
        format!("{plugin_id}:{key}")
    }
}

impl CredentialProvider for MemoryStore {
    fn get(&self, plugin_id: &str, key: &str) -> Option<String> {
        self.values
            .lock()
            .ok()?
            .get(&Self::slot(plugin_id, key))
            .cloned()
    }
}

impl CredentialStore for MemoryStore {
    fn set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()> {
        self.values
            .lock()
            .map_err(|_| anyhow::anyhow!("credential store poisoned"))?
            .insert(Self::slot(plugin_id, key), value.to_owned());
        Ok(())
    }

    fn delete(&self, plugin_id: &str, key: &str) -> Result<()> {
        self.values
            .lock()
            .map_err(|_| anyhow::anyhow!("credential store poisoned"))?
            .remove(&Self::slot(plugin_id, key));
        Ok(())
    }
}

/// OS keychain backed by the platform CLI helper.
pub struct KeychainStore {
    backend: Backend,
    /// Mirrors the last written value so a single process run does not pay a
    /// subprocess round-trip per `get-credential` call.
    cache: std::sync::Mutex<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    SecretTool,
    SecurityFramework,
}

impl Backend {
    pub fn detect() -> Option<Self> {
        if cfg!(target_os = "macos") && which("security") {
            return Some(Self::SecurityFramework);
        }
        if which("secret-tool") {
            return Some(Self::SecretTool);
        }
        None
    }
}

fn which(binary: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(binary))
                .any(|candidate| candidate.is_file())
        })
        .unwrap_or(false)
}

impl KeychainStore {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            cache: std::sync::Mutex::new(BTreeMap::new()),
        }
    }
}

fn service(plugin_id: &str) -> String {
    format!("terrazzo-panel/{plugin_id}")
}

impl CredentialProvider for KeychainStore {
    fn get(&self, plugin_id: &str, key: &str) -> Option<String> {
        let cache_key = format!("{plugin_id}:{key}");
        if let Ok(cache) = self.cache.lock() {
            if let Some(value) = cache.get(&cache_key) {
                return Some(value.clone());
            }
        }

        let output = match self.backend {
            Backend::SecretTool => Command::new("secret-tool")
                .args(["lookup", "service", &service(plugin_id), "key", key])
                .output(),
            Backend::SecurityFramework => Command::new("security")
                .args([
                    "find-generic-password",
                    "-s",
                    &service(plugin_id),
                    "-a",
                    key,
                    "-w",
                ])
                .output(),
        }
        .ok()?;

        if !output.status.success() {
            return None;
        }

        let value = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        if value.is_empty() {
            return None;
        }

        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(cache_key, value.clone());
        }
        Some(value)
    }
}

impl CredentialStore for KeychainStore {
    fn set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()> {
        let status = match self.backend {
            Backend::SecretTool => {
                let mut child = Command::new("secret-tool")
                    .args([
                        "store",
                        "--label",
                        &format!("Terrazzo Panel: {plugin_id} {key}"),
                        "service",
                        &service(plugin_id),
                        "key",
                        key,
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .context("spawning secret-tool")?;
                child
                    .stdin
                    .as_mut()
                    .context("secret-tool stdin")?
                    .write_all(value.as_bytes())?;
                child.wait().context("waiting for secret-tool")?
            }
            Backend::SecurityFramework => Command::new("security")
                .args([
                    "add-generic-password",
                    "-s",
                    &service(plugin_id),
                    "-a",
                    key,
                    "-w",
                    value,
                    "-U",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .context("spawning security")?,
        };

        if !status.success() {
            anyhow::bail!("keychain rejected the write for {plugin_id}:{key}");
        }

        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(format!("{plugin_id}:{key}"), value.to_owned());
        }
        Ok(())
    }

    fn delete(&self, plugin_id: &str, key: &str) -> Result<()> {
        let _ = match self.backend {
            Backend::SecretTool => Command::new("secret-tool")
                .args(["clear", "service", &service(plugin_id), "key", key])
                .status(),
            Backend::SecurityFramework => Command::new("security")
                .args([
                    "delete-generic-password",
                    "-s",
                    &service(plugin_id),
                    "-a",
                    key,
                ])
                .status(),
        };
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(&format!("{plugin_id}:{key}"));
        }
        Ok(())
    }
}

/// Upcasts a store handle to the read-only view the runtime needs.
pub fn provider_of(store: &Arc<dyn CredentialStore>) -> Arc<dyn CredentialProvider> {
    Arc::clone(store) as Arc<dyn CredentialProvider>
}

/// Picks the real keychain when available, otherwise an in-memory store.
pub fn open_credential_store() -> Box<dyn CredentialStore> {
    match Backend::detect() {
        Some(Backend::SecretTool) => {
            info!("credentials: libsecret keychain via secret-tool");
            Box::new(KeychainStore::new(Backend::SecretTool))
        }
        Some(Backend::SecurityFramework) => {
            info!("credentials: macOS keychain via security");
            Box::new(KeychainStore::new(Backend::SecurityFramework))
        }
        None => {
            warn!(
                "no OS keychain helper found (secret-tool / security); \
                 secrets stay in memory for this run only"
            );
            Box::new(MemoryStore::default())
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SettingsFile {
    pub config: BTreeMap<String, String>,
}

/// Persistent geometry + appearance of the panel window.
///
/// The panel is decoration-less, so its size, position and opacity can only come
/// from the app itself: edit mode reports them and this file remembers them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelPrefs {
    pub opacity: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
}

impl PanelPrefs {
    /// Below this the panel becomes unreadable; the slider stops here too.
    pub const MIN_OPACITY: f32 = 0.25;

    fn sanitised(mut self) -> Self {
        self.opacity = self.opacity.clamp(Self::MIN_OPACITY, 1.0);
        self.width = self.width.clamp(240.0, 3000.0);
        self.height = self.height.clamp(180.0, 3000.0);
        self
    }
}

impl Default for PanelPrefs {
    fn default() -> Self {
        Self {
            opacity: 0.88,
            width: 380.0,
            height: 520.0,
            x: None,
            y: None,
        }
    }
}

pub fn panel_prefs_path() -> PathBuf {
    manifest::config_dir().join("panel.json")
}

pub fn load_panel_prefs() -> PanelPrefs {
    fs::read_to_string(panel_prefs_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<PanelPrefs>(&raw).ok())
        .map(PanelPrefs::sanitised)
        .unwrap_or_default()
}

pub fn save_panel_prefs(prefs: &PanelPrefs) -> Result<()> {
    let path = panel_prefs_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_string_pretty(prefs)?)?;
    restrict_permissions(&path)?;
    Ok(())
}

/// Which plugins the user switched off.
///
/// Only the ids are stored: config values and keychain credentials survive a
/// disable, so re-enabling is instant and lossless.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginToggles {
    #[serde(default)]
    pub disabled: Vec<String>,
}

pub fn toggles_path() -> PathBuf {
    manifest::config_dir().join("plugins.json")
}

pub fn load_toggles() -> PluginToggles {
    fs::read_to_string(toggles_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<PluginToggles>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_toggles(toggles: &PluginToggles) -> Result<()> {
    let path = toggles_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_string_pretty(toggles)?)?;
    Ok(())
}

pub fn settings_path(plugin_id: &str) -> PathBuf {
    manifest::config_dir()
        .join("plugins")
        .join(format!("{plugin_id}.json"))
}

pub fn read_settings(path: &Path) -> Result<SettingsFile> {
    let raw = fs::read_to_string(path)?;
    let file: SettingsFile = serde_json::from_str(&raw)?;
    Ok(file)
}

pub fn write_settings(path: &Path, settings: &SettingsFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let raw = serde_json::to_string_pretty(settings)?;
    fs::write(path, raw).with_context(|| format!("writing {}", path.display()))?;
    restrict_permissions(path)?;
    Ok(())
}

fn restrict_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        fs::set_permissions(path, perms)?;
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrips() {
        let store = MemoryStore::default();
        store.set("works.terrazzo.demo", "token", "abc").unwrap();
        assert_eq!(
            store.get("works.terrazzo.demo", "token").as_deref(),
            Some("abc")
        );
        store.delete("works.terrazzo.demo", "token").unwrap();
        assert!(store.get("works.terrazzo.demo", "token").is_none());
    }

    #[test]
    fn panel_prefs_are_clamped_on_load() {
        let prefs = PanelPrefs {
            opacity: 0.01,
            width: 10.0,
            height: 99999.0,
            x: None,
            y: None,
        }
        .sanitised();

        assert_eq!(prefs.opacity, PanelPrefs::MIN_OPACITY);
        assert_eq!(prefs.width, 240.0);
        assert_eq!(prefs.height, 3000.0);
    }

    #[test]
    fn settings_file_is_owner_only() {
        let dir = std::env::temp_dir().join(format!("terrazzo-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_settings(
            &path,
            &SettingsFile {
                config: BTreeMap::from([("base_url".into(), "http://localhost".into())]),
            },
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(dir);
    }
}
