//! 插件源：像软件源一样订阅一份索引，列出「可以安装的插件」。
//!
//! 索引是一份 YAML（也支持 JSON，两种格式共用一套结构体）。宿主只读它、不改它；
//! 用户订阅的 URL 列表连同**上次拉到的内容**一起存在 `sources.json` 里，所以断网
//! 时列表仍然在，只是不能刷新。
//!
//! 安装一条索引记录 = 下载它指向的压缩包（可选校验 sha256）→ 复用插件安装流程
//! （[`crate::install`]）解包并校验 `plugin.json`。索引本身不是可信来源，所以
//! **不**跳过任何校验步骤。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::install;
use crate::manifest;

/// `sources.json` 的 schema 版本。
pub const CURRENT_VERSION: u32 = 1;

/// 索引文件的上限：一份插件列表几 KB，1 MiB 已经很宽松。
const MAX_INDEX_BYTES: u64 = 1024 * 1024;

/// 一份索引文件。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Index {
    /// 索引格式版本。比宿主支持的还新就拒绝，免得按老规则误读。
    #[serde(default)]
    pub schema: u32,
    /// 源的名字（展示用）。
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub plugins: Vec<Entry>,
}

/// 索引里的一个可安装插件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Entry {
    /// 插件 id，和 `plugin.json` 里的 `id` 一致（用来判断"已安装"）。
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 插件声明的协议版本，展示用。
    #[serde(default)]
    pub api_version: Option<String>,
    /// 压缩包地址（`.zip` / `.tar.gz` / `.tar`）。
    pub download: String,
    /// 可选：压缩包的 sha256（发布时生成的那种）。
    #[serde(default)]
    pub sha256: Option<String>,
}

impl Entry {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    pub fn version(&self) -> &str {
        self.version.as_deref().unwrap_or("-")
    }
}

/// 用户订阅的一个源 + 上次拉取到的内容。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Subscription {
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 索引里声明的名字。
    #[serde(default)]
    pub name: Option<String>,
    /// 上次成功拉取的时间（展示用，UTC）。
    #[serde(default)]
    pub fetched: Option<String>,
    /// 上次拉取到的插件列表。
    #[serde(default)]
    pub plugins: Vec<Entry>,
}

impl Subscription {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.url)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Sources {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub sources: Vec<Subscription>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            sources: Vec::new(),
        }
    }
}

impl Sources {
    /// URL 已在列表里？（同一个源加两次没有意义）
    pub fn contains(&self, url: &str) -> bool {
        let url = url.trim();
        self.sources.iter().any(|source| source.url == url)
    }

    pub fn add(&mut self, url: impl Into<String>) -> usize {
        self.sources.push(Subscription {
            url: url.into(),
            enabled: true,
            name: None,
            fetched: None,
            plugins: Vec::new(),
        });
        self.version = CURRENT_VERSION;
        self.sources.len() - 1
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.sources.len() {
            self.sources.remove(index);
        }
    }

    /// 所有启用源里的插件条目：(源下标, 条目下标, 条目)。
    pub fn entries(&self) -> impl Iterator<Item = (usize, usize, &Entry)> {
        self.sources
            .iter()
            .enumerate()
            .filter(|(_, source)| source.enabled)
            .flat_map(|(index, source)| {
                source
                    .plugins
                    .iter()
                    .enumerate()
                    .map(move |(entry, item)| (index, entry, item))
            })
    }
}

/// 解析索引：JSON 优先，不行再按 YAML —— 两种格式走同一套结构体。
pub fn parse(bytes: &[u8]) -> Result<Index> {
    let index = match serde_json::from_slice::<Index>(bytes) {
        Ok(index) => index,
        Err(json) => serde_yaml_ng::from_slice::<Index>(bytes).map_err(|yaml| {
            anyhow::anyhow!("索引既不是合法 JSON（{json}）也不是合法 YAML（{yaml}）")
        })?,
    };

    if index.schema > CURRENT_VERSION {
        bail!(
            "索引用的是更新的格式（schema {}），宿主只认到 {}",
            index.schema,
            CURRENT_VERSION
        );
    }

    let mut index = index;
    // 缺 id 或地址不是 http(s) 的条目直接丢掉：它们装不了，留着只会让人点出错误。
    index.plugins.retain(|entry| {
        let ok = !entry.id.trim().is_empty() && is_http(&entry.download);
        if !ok {
            tracing::warn!(id = %entry.id, download = %entry.download, "skipping unusable source entry");
        }
        ok
    });

    Ok(index)
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// 拉取一份索引（阻塞：调用方放在工作线程上）。
pub fn fetch(url: &str) -> Result<(Option<String>, Vec<Entry>)> {
    let bytes = install::fetch_bytes(url, MAX_INDEX_BYTES)
        .with_context(|| format!("下载索引 {url} 失败"))?;
    let index = parse(&bytes).with_context(|| format!("解析索引 {url} 失败"))?;
    Ok((index.name, index.plugins))
}

/// 从一条索引记录安装插件：下载 →（可选）校验 sha256 → 解包 → 安装。
pub fn install_entry(entry: &Entry, root: &Path) -> Result<String> {
    let scratch = install::Scratch::new()?;

    let file_name = entry
        .download
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("plugin-archive");
    let archive = scratch.path().join(file_name);

    install::fetch(&entry.download, &archive)?;

    if let Some(expected) = &entry.sha256 {
        crate::update::verify_file(&archive, expected)?;
    }

    install::install(&install::Source::Archive(archive), root)
}

pub fn path() -> PathBuf {
    manifest::config_dir().join("sources.json")
}

pub fn load() -> Sources {
    fs::read_to_string(path())
        .ok()
        .and_then(|raw| serde_json::from_str::<Sources>(&raw).ok())
        .map(|mut sources| {
            sources.version = CURRENT_VERSION;
            sources
        })
        .unwrap_or_default()
}

pub fn save(sources: &Sources) -> Result<()> {
    let path = path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_string_pretty(sources)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_structs_parse_yaml_and_json() {
        let yaml = r#"
schema: 1
name: Terrazzo 官方源
plugins:
  - id: works.terrazzo.github-status
    name: GitHub Status
    version: 0.0.1
    download: https://example.test/github-status.zip
    sha256: abc
"#;

        let json = r#"{
  "schema": 1,
  "name": "Terrazzo 官方源",
  "plugins": [
    {
      "id": "works.terrazzo.github-status",
      "name": "GitHub Status",
      "version": "0.0.1",
      "download": "https://example.test/github-status.zip",
      "sha256": "abc"
    }
  ]
}"#;

        let from_yaml = parse(yaml.as_bytes()).unwrap();
        let from_json = parse(json.as_bytes()).unwrap();

        assert_eq!(from_yaml.name.as_deref(), Some("Terrazzo 官方源"));
        assert_eq!(from_yaml.plugins, from_json.plugins);
        assert_eq!(from_yaml.plugins[0].label(), "GitHub Status");
        assert_eq!(from_yaml.plugins[0].version(), "0.0.1");
    }

    #[test]
    fn unusable_entries_are_dropped_instead_of_failing_the_whole_index() {
        let yaml = r#"
schema: 1
plugins:
  - id: good
    download: https://example.test/good.zip
  - id: ""
    download: https://example.test/no-id.zip
  - id: relative
    download: ./local.zip
  - id: ftp
    download: ftp://example.test/x.zip
"#;

        let index = parse(yaml.as_bytes()).unwrap();
        assert_eq!(index.plugins.len(), 1);
        assert_eq!(index.plugins[0].id, "good");
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let err = parse(b"schema: 9\nplugins: []\n").unwrap_err().to_string();
        assert!(err.contains("schema 9"), "unexpected error: {err}");
    }

    #[test]
    fn subscribing_twice_is_detected_and_removal_is_bounded() {
        let mut sources = Sources::default();
        sources.add("https://example.test/index.yaml");
        assert!(sources.contains(" https://example.test/index.yaml "));

        sources.add("https://other.test/index.yml");
        assert_eq!(sources.entries().count(), 0, "no plugins fetched yet");

        sources.remove(0);
        assert_eq!(sources.sources.len(), 1);

        sources.remove(5);
        assert_eq!(sources.sources.len(), 1);
    }

    #[test]
    fn only_enabled_sources_contribute_entries() {
        let entry = Entry {
            id: "works.terrazzo.github-status".to_owned(),
            download: "https://example.test/x.zip".to_owned(),
            ..Entry::default()
        };

        let mut sources = Sources::default();
        sources.add("https://a.test/index.yaml");
        sources.sources[0].plugins.push(entry.clone());

        assert_eq!(sources.entries().count(), 1);

        sources.sources[0].enabled = false;
        assert_eq!(sources.entries().count(), 0);
    }
}
