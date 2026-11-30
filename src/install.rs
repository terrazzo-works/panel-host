//! Turning "something the user has" into an installed plugin directory.
//!
//! Three sources end up in the same place: a directory that already contains
//! `plugin.json` and its component, a local archive (`.zip` / `.tar.gz` /
//! `.tar`), or an archive behind an `http(s)` URL. Archives are unpacked into a
//! scratch directory and then handed to [`manifest::install_dir`], so manifest
//! and component validation stays in exactly one place.
//!
//! Everything here blocks (network + disk), so callers run it on a worker
//! thread and report back through a message.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

use crate::manifest;

/// Upper bound for a downloaded archive. Plugins are small; a stuck or hostile
/// server must not be able to fill the disk.
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;

/// Where a plugin is being installed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A directory that already contains `plugin.json` and its component.
    Directory(PathBuf),
    /// A local `.zip` / `.tar.gz` / `.tar` archive.
    Archive(PathBuf),
    /// An `http(s)` URL pointing at one of those archives.
    Url(String),
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Self::Directory(path) => format!("目录 {}", path.display()),
            Self::Archive(path) => format!("压缩包 {}", path.display()),
            Self::Url(url) => format!("链接 {url}"),
        }
    }
}

/// Installs the plugin behind `source` into `root`, returning its id.
pub fn install(source: &Source, root: &Path) -> Result<String> {
    match source {
        Source::Directory(path) => manifest::install_dir(path, root),
        Source::Archive(path) => {
            let scratch = Scratch::new()?;
            unpack(path, scratch.path())?;
            let plugin = plugin_root(scratch.path())?;
            manifest::install_dir(&plugin, root)
        }
        Source::Url(url) => {
            let scratch = Scratch::new()?;
            let download = scratch.path().join("download.bin");
            fetch(url, &download)?;
            let unpacked = scratch.path().join("unpacked");
            unpack(&download, &unpacked)?;
            let plugin = plugin_root(&unpacked)?;
            manifest::install_dir(&plugin, root)
        }
    }
}

/// Finds the directory that actually holds `plugin.json`.
///
/// Archive builds usually wrap everything in one top-level folder
/// (`gotify-inbox-1.0/plugin.json`), so a single-child root is descended into.
fn plugin_root(dir: &Path) -> Result<PathBuf> {
    if dir.join("plugin.json").is_file() {
        return Ok(dir.to_owned());
    }

    let mut candidates: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            path.is_dir() && name != "__MACOSX" && !name.starts_with('.')
        })
        .collect();

    if candidates.len() == 1 {
        let only = candidates.remove(0);
        if only.join("plugin.json").is_file() {
            return Ok(only);
        }
        // One level of wrapping is the common case; a deeper tree means the
        // archive was built wrong, and guessing would pick the wrong folder.
        if let Ok(nested) = plugin_root(&only) {
            return Ok(nested);
        }
    }

    bail!("压缩包里没有找到 plugin.json（需要插件根目录或单层子目录里有它）")
}

pub(crate) fn unpack(archive: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;

    match sniff(archive)? {
        Kind::Zip => unpack_zip(archive, dest),
        Kind::TarGz => {
            let file =
                File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
            tar.unpack(dest).context("解压 tar.gz 失败")?;
            Ok(())
        }
        Kind::Tar => {
            let file =
                File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
            let mut tar = tar::Archive::new(file);
            tar.unpack(dest).context("解压 tar 失败")?;
            Ok(())
        }
    }
}

fn unpack_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("读取 zip 失败")?;

    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).context("读取 zip 条目失败")?;
        // `enclosed_name` rejects absolute paths and `..`: an archive must never
        // be able to write outside the scratch directory.
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        if relative
            .components()
            .any(|part| part.as_os_str() == "__MACOSX")
        {
            continue;
        }

        let out = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut target = File::create(&out)?;
            io::copy(&mut entry, &mut target)
                .with_context(|| format!("解压 {} 失败", out.display()))?;
        }
    }

    Ok(())
}

enum Kind {
    Zip,
    TarGz,
    Tar,
}

/// Prefers the extension, falls back to magic bytes: a downloaded file has no
/// useful name (we save it as `download.bin`).
fn sniff(archive: &Path) -> Result<Kind> {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if name.ends_with(".zip") {
        return Ok(Kind::Zip);
    }
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Ok(Kind::TarGz);
    }
    if name.ends_with(".tar") {
        return Ok(Kind::Tar);
    }

    let mut magic = [0u8; 4];
    let read = {
        use std::io::Read;
        let mut file =
            File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
        file.read(&mut magic).unwrap_or(0)
    };
    let magic = &magic[..read];

    if magic.starts_with(b"PK\x03\x04") || magic.starts_with(b"PK\x05\x06") {
        return Ok(Kind::Zip);
    }
    if magic.starts_with(&[0x1f, 0x8b]) {
        return Ok(Kind::TarGz);
    }

    bail!("看不懂这个压缩格式（支持 .zip / .tar.gz / .tar）")
}

pub(crate) fn fetch(url: &str, dest: &Path) -> Result<()> {
    let bytes = fetch_bytes(url, MAX_DOWNLOAD)?;

    if bytes.is_empty() {
        bail!("{url} 返回了空响应");
    }

    fs::write(dest, &bytes).with_context(|| format!("writing {}", dest.display()))?;
    Ok(())
}

/// 下载一个 URL 到内存，上限由调用方给。
pub(crate) fn fetch_bytes(url: &str, limit: u64) -> Result<Vec<u8>> {
    fetch_bytes_with(url, limit, None)
}

/// 同 [`fetch_bytes`]，但可以带一个 Bearer token（GitHub API 匿名只有 60 次/小时）。
pub(crate) fn fetch_bytes_with(url: &str, limit: u64, token: Option<&str>) -> Result<Vec<u8>> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("下载地址要以 http:// 或 https:// 开头");
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        // 状态码自己读：GitHub 的 403 多半是限流，和"文件没了"要说不一样的话。
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();

    let mut request = agent.get(url).header("User-Agent", "terrazzo-panel");
    if let Some(token) = token {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }

    let mut response = request.call().with_context(|| format!("下载 {url} 失败"))?;
    let status = response.status().as_u16();

    if !(200..300).contains(&status) {
        let remaining = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("-")
            .to_owned();
        bail!("{}", status_error(url, status, &remaining));
    }

    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .with_context(|| format!("读取 {url} 的响应体失败"))
}

/// 把 HTTP 状态码翻译成能照着做的错误信息。
fn status_error(url: &str, status: u16, rate_limit_remaining: &str) -> String {
    match status {
        401 => format!("{url} 返回 401：凭据无效（检查 TERRAZZO_UPDATE_TOKEN）"),
        403 | 429 if rate_limit_remaining == "0" => format!(
            "{url} 返回 {status}：GitHub API 限流（匿名每小时 60 次），稍后再试，\
             或设置 TERRAZZO_UPDATE_TOKEN 提高额度"
        ),
        403 | 429 => format!("{url} 返回 {status}：请求被拒绝（可能是限流）"),
        404 => format!("{url} 返回 404：找不到（仓库或发行版不存在）"),
        other => format!("{url} 返回 {other}"),
    }
}

/// A temporary directory that cleans itself up, so a failed install leaves no
/// half-unpacked archive behind.
///
/// 宿主的自我更新也用它（下载 → 解包 → 换二进制），所以是 crate 可见的。
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new() -> Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path =
            std::env::temp_dir().join(format!("terrazzo-install-{stamp}-{}", std::process::id()));
        fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(entries: &[(&str, &[u8])]) -> (Scratch, PathBuf) {
        let scratch = Scratch::new().unwrap();
        let path = scratch.path().join("plugin.zip");
        let file = File::create(&path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options: zip::write::SimpleFileOptions = Default::default();
        for (name, body) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
        (scratch, path)
    }

    #[test]
    fn finds_the_manifest_at_the_root() {
        let (scratch, zip_path) = zip_with(&[("plugin.json", b"{}"), ("plugin.wasm", b"\0asm")]);
        let out = scratch.path().join("out");
        unpack(&zip_path, &out).unwrap();

        assert_eq!(plugin_root(&out).unwrap(), out);
    }

    #[test]
    fn descends_into_a_single_wrapper_directory() {
        let (scratch, zip_path) = zip_with(&[
            ("gotify-inbox-1.0/plugin.json", b"{}"),
            ("gotify-inbox-1.0/plugin.wasm", b"\0asm"),
        ]);
        let out = scratch.path().join("out");
        unpack(&zip_path, &out).unwrap();

        assert_eq!(plugin_root(&out).unwrap(), out.join("gotify-inbox-1.0"));
    }

    #[test]
    fn an_archive_without_a_manifest_is_rejected() {
        let (scratch, zip_path) = zip_with(&[("README.md", b"hi")]);
        let out = scratch.path().join("out");
        unpack(&zip_path, &out).unwrap();

        assert!(plugin_root(&out).is_err());
    }

    #[test]
    fn sniffs_the_format_from_extension_or_magic() {
        let (scratch, zip_path) = zip_with(&[("plugin.json", b"{}")]);
        assert!(matches!(sniff(&zip_path).unwrap(), Kind::Zip));

        // A download saved without a useful name still gets recognised.
        let anonymous = scratch.path().join("download.bin");
        fs::copy(&zip_path, &anonymous).unwrap();
        assert!(matches!(sniff(&anonymous).unwrap(), Kind::Zip));
    }

    #[test]
    fn non_http_urls_are_refused() {
        let scratch = Scratch::new().unwrap();
        let target = scratch.path().join("x.bin");
        assert!(fetch("file:///etc/passwd", &target).is_err());
        assert!(!target.exists());
    }
}
