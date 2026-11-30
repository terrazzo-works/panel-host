//! Manifest model + plugin discovery.
//!
//! Mirrors `panel-spec/manifest/plugin.schema.json`. The manifest is the only
//! place that declares *what* a plugin needs; it never carries secret values.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const SUPPORTED_API_VERSION: &str = "2.0";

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

/// Installs a plugin directory into `root`, under its manifest id.
///
/// The manifest and the component are validated **before** anything is written,
/// so a broken source directory never leaves a half-installed plugin behind.
pub fn install_dir(src: &Path, root: &Path) -> Result<String> {
    let manifest_path = src.join("plugin.json");
    let raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = PluginManifest::parse(&raw)?;

    let wasm = src.join(&manifest.entry);
    if !wasm.is_file() {
        bail!("entry component missing: {}", wasm.display());
    }

    let id = manifest.id.clone();
    if !is_safe_id(&id) {
        bail!("plugin id `{id}` cannot be used as a directory name");
    }

    let dest = root.join(&id);
    if dest.exists() {
        bail!("plugin `{id}` is already installed at {}", dest.display());
    }

    fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    copy_tree(src, &dest)?;
    Ok(id)
}

/// Removes an installed plugin directory. Only the id is trusted here, so it is
/// re-validated before touching the filesystem.
pub fn uninstall(root: &Path, id: &str) -> Result<()> {
    if !is_safe_id(id) {
        bail!("refusing to remove unsafe plugin id `{id}`");
    }

    let dir = plugin_dir(root, id).with_context(|| format!("plugin `{id}` is not installed"))?;

    // 如果是软链接（开发时把 plugins/foo 指到代码目录），只删链接本身：
    // `remove_dir_all` 会顺着链接把**目标**目录清空，那是灾难。
    let metadata =
        fs::symlink_metadata(&dir).with_context(|| format!("reading {}", dir.display()))?;
    if metadata.file_type().is_symlink() {
        return fs::remove_file(&dir).with_context(|| format!("removing link {}", dir.display()));
    }

    fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))
}

/// 找到某个插件**真正**所在的目录。
///
/// 目录名不一定等于插件 id：宿主自己装的是 `plugins/<id>`，但手工装（把示例解压
/// 直接拷进去）用的是 `plugins/github-status`，而 id 在 `plugin.json` 里。只按 id
/// 拼路径会得到"not installed"——目录明明在，用户只是没用我们的命名。
fn plugin_dir(root: &Path, id: &str) -> Option<PathBuf> {
    let direct = root.join(id);
    if direct.is_dir() {
        return Some(direct);
    }

    // 退一步：扫各子目录的 plugin.json，找 id 对得上的那个。
    for entry in fs::read_dir(root).ok()?.flatten() {
        let dir = entry.path();
        let manifest = dir.join("plugin.json");
        if !manifest.is_file() {
            continue;
        }

        let Ok(raw) = fs::read_to_string(&manifest) else {
            continue;
        };
        if PluginManifest::parse(&raw).is_ok_and(|parsed| parsed.id == id) {
            return Some(dir);
        }
    }

    None
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && !id.starts_with('.')
}

fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dest.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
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
        "api_version": "2.0",
        "entry": "plugin.wasm",
        "trigger": { "type": "interval", "seconds": 60 },
        "limits": { "memory_mib": 64, "timeout_ms": 5000, "fuel": 100 },
        "credentials": [{ "key": "gotify.token", "label": "Token" }],
        "config": { "properties": { "max_messages": { "type": "integer", "default": 5 } } }
    }"#;

    /// `<tmp>/terrazzo-manifest-<pid>-<tag>`; tests run in one process, so the
    /// tag keeps them apart.
    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("terrazzo-manifest-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn installs_then_uninstalls_a_plugin_directory() {
        let base = scratch("install");
        let src = base.join("src");
        let root = base.join("plugins");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("plugin.json"), GOOD).unwrap();
        fs::write(src.join("plugin.wasm"), b"\0asm").unwrap();

        let id = install_dir(&src, &root).unwrap();
        assert_eq!(id, "works.terrazzo.gotify-inbox");
        assert!(root.join(&id).join("plugin.json").is_file());
        assert!(root.join(&id).join("plugin.wasm").is_file());
        assert_eq!(discover(&root).unwrap().len(), 1);

        // Installing twice must fail instead of silently overwriting.
        assert!(install_dir(&src, &root).is_err());

        uninstall(&root, &id).unwrap();
        assert!(discover(&root).unwrap().is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn uninstall_finds_a_plugin_whose_folder_is_not_named_after_its_id() {
        let base = scratch("uninstall-by-id");
        let root = base.join("plugins");
        // 手工安装的布局：目录名是示例名，id 在 manifest 里。
        let dir = root.join("gotify-inbox");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), GOOD).unwrap();
        fs::write(dir.join("plugin.wasm"), b"\0asm").unwrap();

        assert_eq!(discover(&root).unwrap().len(), 1);

        uninstall(&root, "works.terrazzo.gotify-inbox").unwrap();
        assert!(
            !dir.exists(),
            "the folder that held the plugin must be gone"
        );
        assert!(discover(&root).unwrap().is_empty());

        // 再卸一次要报"没装"，而不是删到别的东西。
        let err = uninstall(&root, "works.terrazzo.gotify-inbox")
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not installed"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&base);
    }

    /// 软链接只删链接，不能顺着删到目标目录里 —— 开发时 `plugins/foo` 指向代码
    /// 目录是很常见的做法。
    #[cfg(unix)]
    #[test]
    fn uninstall_removes_a_symlinked_plugin_without_touching_its_target() {
        let base = scratch("uninstall-link");
        let root = base.join("plugins");
        let real = base.join("dev-plugin");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("plugin.json"), GOOD).unwrap();
        fs::write(real.join("plugin.wasm"), b"\0asm").unwrap();

        std::os::unix::fs::symlink(&real, root.join("linked")).unwrap();

        uninstall(&root, "works.terrazzo.gotify-inbox").unwrap();

        assert!(!root.join("linked").exists(), "the link must be gone");
        assert!(
            real.join("plugin.json").is_file(),
            "the target directory must be untouched"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_validates_before_writing_anything() {
        let base = scratch("validate");
        let src = base.join("src");
        let root = base.join("plugins");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("plugin.json"), GOOD).unwrap();
        // entry component missing -> nothing may be created
        assert!(install_dir(&src, &root).is_err());
        assert!(!root.exists());

        assert!(uninstall(&root, "../etc").is_err());
        assert!(uninstall(&root, "").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_valid_manifest() {
        let manifest = PluginManifest::parse(GOOD).unwrap();
        assert_eq!(manifest.api_version, "2.0");
        assert_eq!(manifest.config_defaults().get("max_messages").unwrap(), "5");
        assert!(manifest.credentials[0].secret);
    }

    #[test]
    fn rejects_wrong_api_version() {
        let bad = GOOD.replace("\"api_version\": \"2.0\"", "\"api_version\": \"9.9\"");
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
