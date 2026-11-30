//! 版本号：`vMAJOR.MINOR.PATCH[-preview.N]` 的解析与比较。
//!
//! 同一份实现被两个二进制共用：宿主（「关于 / 检查更新」要判断有没有新版）和
//! `src/bin/tag-tool.rs`。两者用 `#[path]` 引同一个文件，规则只写一遍 —— 复制一份
//! 迟早会漂移。CI 侧的 `scripts/release-info.sh` 是另一份实现，改规则时要一起改。

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tag {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// `Some(n)` for `vX.Y.Z-preview.n`.
    pub preview: Option<u64>,
}

impl Tag {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let body = raw
            .strip_prefix('v')
            .ok_or_else(|| format!("`{raw}` must start with `v`"))?;

        let (core, pre) = match body.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (body, None),
        };

        let mut parts = core.split('.');
        let (major, minor, patch) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(a), Some(b), Some(c), None) => (a, b, c),
            _ => return Err(format!("`{raw}` is not vMAJOR.MINOR.PATCH")),
        };

        let major = number(major, raw)?;
        let minor = number(minor, raw)?;
        let patch = number(patch, raw)?;

        let preview = match pre {
            None => None,
            Some(pre) => {
                let digits = pre.strip_prefix("preview.").ok_or_else(|| {
                    format!("`{raw}`: only `-preview.N` pre-releases are supported")
                })?;
                // SemVer: numeric identifiers must not have leading zeroes.
                // Padding to fix GitHub's lexical release list is explicitly
                // rejected here, in `scripts/release-info.sh`, and skipped by
                // the updater.
                if digits.len() > 1 && digits.starts_with('0') {
                    return Err(format!(
                        "`{raw}`: numeric pre-release identifiers must not have leading zeroes"
                    ));
                }
                Some(number(digits, raw)?)
            }
        };

        Ok(Self {
            major,
            minor,
            patch,
            preview,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        self.preview.is_some()
    }

    pub fn kind(&self) -> &'static str {
        match self.preview {
            Some(_) => "preview",
            None if self.patch >= 1 => "patch",
            None => "stable",
        }
    }

    fn core(&self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }
}

/// 这个二进制编译时对应的版本。
///
/// 发布流水线通过 `PANEL_HOST_VERSION` 把 tag 名（`v0.0.1-preview.12`）编进来，
/// 因为 `CARGO_PKG_VERSION` 只有 `0.0.1` —— 光靠它分不出预览版与正式版，检查更新
/// 会把"自己就是 preview.12"当成"已经比 preview.12 新"。本地构建没有这个变量，
/// 退回 crate 版本。
pub fn current() -> Tag {
    if let Some(raw) = option_env!("PANEL_HOST_VERSION") {
        if let Ok(tag) = Tag::parse(raw) {
            return tag;
        }
    }

    Tag::parse(&format!("v{}", env!("CARGO_PKG_VERSION")))
        .expect("the crate version is always vMAJOR.MINOR.PATCH")
}

impl std::fmt::Display for Tag {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.preview {
            Some(preview) => write!(
                formatter,
                "v{}.{}.{}-preview.{preview}",
                self.major, self.minor, self.patch
            ),
            None => write!(formatter, "v{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

fn number(raw: &str, tag: &str) -> Result<u64, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{tag}`: `{raw}` is not a number"));
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return Err(format!("`{tag}`: `{raw}` has leading zeroes"));
    }
    raw.parse::<u64>()
        .map_err(|_| format!("`{tag}`: `{raw}` is out of range"))
}

impl PartialOrd for Tag {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Tag {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.core().cmp(&other.core()) {
            // A release outranks any pre-release of the same core version.
            Ordering::Equal => match (self.preview, other.preview) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            },
            other_ordering => other_ordering,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_tag_kinds() {
        assert_eq!(
            Tag::parse("v0.2.0").unwrap(),
            Tag {
                major: 0,
                minor: 2,
                patch: 0,
                preview: None
            }
        );
        assert_eq!(Tag::parse("v0.2.0-preview.3").unwrap().preview, Some(3));
        assert!(Tag::parse("0.2.0").is_err());
        assert!(Tag::parse("v0.2").is_err());
    }

    #[test]
    fn previews_sort_numerically_not_lexically() {
        let nine = Tag::parse("v0.2.0-preview.9").unwrap();
        let ten = Tag::parse("v0.2.0-preview.10").unwrap();
        assert!(ten > nine);
    }

    #[test]
    fn a_release_outranks_its_previews() {
        let stable = Tag::parse("v0.2.0").unwrap();
        let preview = Tag::parse("v0.2.0-preview.9").unwrap();
        assert!(stable > preview);
    }

    #[test]
    fn tags_round_trip_through_display() {
        assert_eq!(
            Tag::parse("v0.2.0-preview.12").unwrap().to_string(),
            "v0.2.0-preview.12"
        );
        assert_eq!(Tag::parse("v1.0.0").unwrap().to_string(), "v1.0.0");
    }

    #[test]
    fn the_current_version_is_parseable() {
        let current = current();
        assert_eq!(Tag::parse(&current.to_string()).unwrap(), current);
    }
}
