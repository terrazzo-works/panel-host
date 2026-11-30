//! 关于 / 检查更新 / 更新。
//!
//! 版本信息来源是 GitHub Releases API 的列表接口（`/releases?per_page=50`），
//! 不是 `/releases/latest`：`latest` 只会给"最新正式版"，而这个项目主要是靠
//! `-preview.N` 发版的，用它就永远查不到新版。
//!
//! 更新 = 下载对应平台的压缩包 → 校验 sha256 → 解包 → 用它替换自己。替换策略见
//! [`swap_binary`]：Unix 上 `rename` 是原子的，正在跑的进程不受影响；Windows 不能
//! 覆盖正在运行的 exe，所以先把旧的改名成 `.old`、再把新的放到原名，`.old` 留给
//! 下一次启动删掉。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::install;
use crate::prefs::UpdateChannel;
use crate::version::{self, Tag};

/// 默认查 `terrazzo-works/panel-host` 的 releases。
pub const DEFAULT_API: &str = "https://api.github.com/repos/terrazzo-works/panel-host";

/// Releases JSON 的上限。50 条 release 的正文加起来也就几百 KB。
const MAX_JSON: u64 = 4 * 1024 * 1024;

/// 允许用环境变量指向别的仓库（自建镜像 / 测试）。
pub fn api_base() -> String {
    std::env::var("TERRAZZO_UPDATE_API").unwrap_or_else(|_| DEFAULT_API.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: Tag,
    /// Release 页面地址，界面上只展示不跳转。
    pub url: String,
    /// Release notes 正文。
    pub notes: String,
    pub assets: Vec<Asset>,
}

/// 一次检查的结果：当前版本 + 远端已知的最新 release。
#[derive(Debug, Clone)]
pub struct Checked {
    pub current: Tag,
    pub latest: Option<Release>,
}

impl Checked {
    /// 比当前版本新的那个 release（没有就是 `None`，也就是"已是最新"）。
    pub fn newer(&self) -> Option<&Release> {
        self.latest
            .as_ref()
            .filter(|release| release.tag > self.current)
    }
}

pub fn check(channel: UpdateChannel) -> Result<Checked, String> {
    check_at(&api_base(), channel).map_err(|err| format!("{err:#}"))
}

fn check_at(api: &str, channel: UpdateChannel) -> Result<Checked> {
    let url = format!("{api}/releases?per_page=50");
    let body = install::fetch_bytes_with(&url, MAX_JSON, token().as_deref())
        .context("读取 releases 失败")?;
    let json: Value = serde_json::from_slice(&body).context("releases 不是合法的 JSON")?;
    let list = json.as_array().context("releases 应该是一个数组")?;

    Ok(Checked {
        current: version::current(),
        latest: newest(list, channel),
    })
}

/// 可选的 GitHub token：匿名 API 每小时只有 60 次，装了很多面板反复点会碰到。
fn token() -> Option<String> {
    std::env::var("TERRAZZO_UPDATE_TOKEN")
        .or_else(|_| std::env::var("GITHUB_TOKEN"))
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// 通道过滤 + 取最大。稳定通道直接把预发布当不存在。
fn newest(list: &[Value], channel: UpdateChannel) -> Option<Release> {
    list.iter()
        .filter_map(parse_release)
        .filter(|release| channel.allows_prerelease() || !release.tag.is_prerelease())
        .max_by(|a, b| a.tag.cmp(&b.tag))
}

/// 解析单个 release。草稿和不合规的 tag 直接跳过 —— 列表里混进别的东西不该让
/// 整个检查失败。
fn parse_release(value: &Value) -> Option<Release> {
    if value.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }

    let tag = Tag::parse(value.get("tag_name")?.as_str()?).ok()?;

    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(Asset {
                        name: item.get("name")?.as_str()?.to_owned(),
                        url: item.get("browser_download_url")?.as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(Release {
        tag,
        url: string(value, "html_url"),
        notes: string(value, "body"),
        assets,
    })
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// 发布产物文件名里的 target 段，必须和 `release.yml` 里的命名一致。
pub fn target_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "windows" => format!("{arch}-pc-windows-msvc"),
        "macos" => "universal-apple-darwin".to_owned(),
        _ => format!("{arch}-unknown-linux-gnu"),
    }
}

/// 下载、校验、解包并替换当前可执行文件；返回被替换的路径。
pub fn install(release: &Release) -> Result<String, String> {
    install_release(release).map_err(|err| format!("{err:#}"))
}

fn install_release(release: &Release) -> Result<String> {
    let target = target_triple();
    let suffix = |ext: &str| format!("-{target}.{ext}");

    let archive = release
        .assets
        .iter()
        .find(|asset| {
            asset.name.ends_with(&suffix("tar.gz")) || asset.name.ends_with(&suffix("zip"))
        })
        .with_context(|| format!("{} 里没有面向 {target} 的产物", release.tag))?;

    let checksum_name = format!("{}.sha256", archive.name);
    let checksum = release
        .assets
        .iter()
        .find(|asset| asset.name == checksum_name)
        .with_context(|| format!("缺少 {checksum_name}，不安装没有校验和的二进制"))?;

    let scratch = install::Scratch::new()?;

    let archive_path = scratch.path().join(&archive.name);
    install::fetch(&archive.url, &archive_path)?;

    let expected = String::from_utf8(install::fetch_bytes(&checksum.url, MAX_JSON)?)
        .context("校验文件不是 UTF-8")?;
    verify(&archive_path, &expected)?;

    let unpacked = scratch.path().join("unpacked");
    install::unpack(&archive_path, &unpacked)?;

    let binary = find_binary(&unpacked).context("压缩包里没有 panel-host 可执行文件")?;

    swap_binary(&binary)
}

/// `shasum -a 256` 的输出是 `<hex>  <文件名>`，只比第一个字段。
///
/// 插件的索引条目也用这个：发布产物旁边的 `.sha256` 与索引里的 `sha256` 是同一个
/// 东西，校验逻辑只写一份。
pub(crate) fn verify_file(archive: &Path, expected: &str) -> Result<()> {
    verify(archive, expected)
}

fn verify(archive: &Path, expected: &str) -> Result<()> {
    let want = expected
        .split_whitespace()
        .next()
        .context("校验文件是空的")?
        .to_ascii_lowercase();

    let bytes = fs::read(archive).with_context(|| format!("读取 {}", archive.display()))?;
    let got = hex(&Sha256::digest(&bytes));

    if got != want {
        bail!("校验失败：算出 {got}，期望 {want}");
    }

    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// 在解包目录里找可执行文件。压缩包里是 `<name>-<target>/panel-host[.exe]`，
/// 所以按文件名找，不写死层级。
fn find_binary(dir: &Path) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();

        if path.is_dir() {
            if let Some(found) = find_binary(&path) {
                return Some(found);
            }
            continue;
        }

        let name = path.file_name()?.to_string_lossy();
        if name == "panel-host" || name == "panel-host.exe" {
            return Some(path);
        }
    }

    None
}

/// 用 `new` 替换当前可执行文件。
fn swap_binary(new: &Path) -> Result<String> {
    let exe = std::env::current_exe().context("找不到当前可执行文件")?;
    let file_name = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "panel-host".to_owned());
    let staged = exe.with_file_name(format!("{file_name}.new"));

    fs::copy(new, &staged).with_context(|| format!("写入 {}", staged.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(&staged)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&staged, permissions)?;

        // rename 是原子的：正在运行的进程继续用旧 inode，新进程用新文件。
        fs::rename(&staged, &exe).with_context(|| format!("替换 {}", exe.display()))?;
    }

    #[cfg(windows)]
    {
        // 正在运行的 exe 不能被覆盖，但可以被改名。先挪开旧的，再把新的放过去；
        // 失败就挪回来，别让用户丢了程序。
        let old = exe.with_extension("old");
        let _ = fs::remove_file(&old);

        fs::rename(&exe, &old).with_context(|| format!("把 {} 改名失败", exe.display()))?;
        if let Err(err) = fs::rename(&staged, &exe) {
            let _ = fs::rename(&old, &exe);
            return Err(err).with_context(|| format!("把新程序放到 {} 失败", exe.display()));
        }
    }

    Ok(exe.display().to_string())
}

/// 启动时调用：上一次更新留在旁边的 `.old` 现在没人占用了（Windows 专用）。
#[cfg(windows)]
pub fn cleanup_previous() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(exe.with_extension("old"));
    }
}

#[cfg(not(windows))]
pub fn cleanup_previous() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_with(tags: &[&str]) -> Vec<Release> {
        tags.iter()
            .map(|raw| Release {
                tag: Tag::parse(raw).unwrap(),
                url: String::new(),
                notes: String::new(),
                assets: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn the_newest_valid_tag_wins_and_drafts_are_ignored() {
        let json: Value = serde_json::from_str(
            r#"[
                {"tag_name":"v0.0.1-preview.9","html_url":"a","body":"x","assets":[]},
                {"tag_name":"v0.0.1-preview.10","html_url":"b","body":"y","assets":[]},
                {"tag_name":"v0.0.1-preview.11","draft":true,"assets":[]},
                {"tag_name":"not-a-tag","assets":[]}
            ]"#,
        )
        .unwrap();

        let parsed: Vec<Release> = json
            .as_array()
            .unwrap()
            .iter()
            .filter_map(parse_release)
            .collect();
        assert_eq!(parsed.len(), 2, "drafts and junk tags are skipped");

        let latest = parsed.into_iter().max_by(|a, b| a.tag.cmp(&b.tag)).unwrap();
        assert_eq!(latest.tag, Tag::parse("v0.0.1-preview.10").unwrap());
        assert_eq!(latest.url, "b");
    }

    #[test]
    fn the_stable_channel_ignores_previews() {
        let json: Value = serde_json::from_str(
            r#"[
                {"tag_name":"v0.1.0","html_url":"stable","assets":[]},
                {"tag_name":"v0.2.0-preview.3","html_url":"preview","assets":[]},
                {"tag_name":"v0.2.0-preview.10","html_url":"preview-10","assets":[]}
            ]"#,
        )
        .unwrap();
        let list = json.as_array().unwrap();

        assert_eq!(
            newest(list, UpdateChannel::Stable).map(|release| release.tag.to_string()),
            Some("v0.1.0".to_owned())
        );
        assert_eq!(
            newest(list, UpdateChannel::Preview).map(|release| release.tag.to_string()),
            Some("v0.2.0-preview.10".to_owned()),
            "预览通道要同时考虑稳定版和预览版，按 SemVer 取最大"
        );
    }

    #[test]
    fn a_channel_without_releases_reports_nothing() {
        let json: Value =
            serde_json::from_str(r#"[{"tag_name":"v0.2.0-preview.3","html_url":"p","assets":[]}]"#)
                .unwrap();

        assert!(newest(json.as_array().unwrap(), UpdateChannel::Stable).is_none());
    }

    #[test]
    fn only_a_strictly_newer_tag_counts_as_an_update() {
        let current = Tag::parse("v0.0.1-preview.12").unwrap();

        let same = Checked {
            current,
            latest: release_with(&["v0.0.1-preview.12"]).pop(),
        };
        assert!(same.newer().is_none());

        let older = Checked {
            current,
            latest: release_with(&["v0.0.1-preview.4"]).pop(),
        };
        assert!(older.newer().is_none());

        let newer = Checked {
            current,
            latest: release_with(&["v0.0.1-preview.13"]).pop(),
        };
        assert_eq!(
            newer.newer().map(|release| release.tag.to_string()),
            Some("v0.0.1-preview.13".to_owned())
        );
    }

    #[test]
    fn the_target_matches_the_release_asset_names() {
        let target = target_triple();
        assert!(
            target.ends_with("-unknown-linux-gnu")
                || target.ends_with("-pc-windows-msvc")
                || target == "universal-apple-darwin",
            "unexpected target: {target}"
        );
    }

    #[test]
    fn a_mismatching_checksum_is_rejected() {
        let dir = std::env::temp_dir().join(format!("terrazzo-update-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let archive = dir.join("f");
        fs::write(&archive, b"hello").unwrap();

        // sha256("hello")
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        verify(&archive, &format!("{good}  f")).unwrap();
        assert!(verify(&archive, &format!("{}  f", "0".repeat(64))).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_binary_is_found_inside_the_packaged_directory() {
        let dir = std::env::temp_dir().join(format!("terrazzo-binary-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let nested = dir.join("panel-host-abc1234-x86_64-unknown-linux-gnu");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("panel-host"), b"#!/bin/true\n").unwrap();
        fs::write(nested.join("README.md"), b"docs").unwrap();

        let found = find_binary(&dir).unwrap();
        assert_eq!(found.file_name().unwrap(), "panel-host");

        let _ = fs::remove_dir_all(&dir);
    }
}
