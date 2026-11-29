//! Release tag helper: strict SemVer-tag parsing, baseline selection and
//! "latest tag" resolution for `--update` / `upgrade`.
//!
//! `scripts/release-info.sh` owns the CI-side validation; this binary is the
//! Rust parity used by the application and by tests, so a rule change has to be
//! made in both places deliberately.
//!
//! ```text
//! tag-tool validate v0.2.0-preview.3
//! tag-tool latest    < tags.txt      # newest tag by SemVer, NOT by list order
//! tag-tool baseline v0.2.0 < tags.txt
//! ```

use std::io::Read;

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
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Tag {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;

        match self.core().cmp(&other.core()) {
            Ordering::Equal => match (self.preview, other.preview) {
                // A release outranks any pre-release of the same core version.
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            },
            other_ordering => other_ordering,
        }
    }
}

/// Newest tag by SemVer. Release listings are sorted lexically (e.g.
/// `preview.10` appears below `preview.9`), so selection must never depend on
/// the order the caller supplies.
pub fn latest<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Option<&'a Tag> {
    tags.into_iter().max()
}

/// The tag a release's notes should start from.
///
/// * preview → the highest tag of any kind below it
/// * stable / patch → the highest **non-preview** tag below it, which folds the
///   whole preview period into the stable release notes
pub fn baseline(current: &Tag, tags: &[Tag]) -> Option<Tag> {
    let allow_preview = current.is_prerelease();
    tags.iter()
        .filter(|candidate| **candidate < *current && (allow_preview || !candidate.is_prerelease()))
        .max()
        .copied()
}

fn read_tags() -> Vec<Tag> {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    input
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| Tag::parse(line).ok())
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "latest".to_owned());

    let exit = match command.as_str() {
        "validate" => {
            let Some(raw) = args.next() else {
                eprintln!("usage: tag-tool validate <tag>");
                std::process::exit(2);
            };
            match Tag::parse(&raw) {
                Ok(tag) => {
                    println!("kind={}", tag.kind());
                    println!("prerelease={}", tag.is_prerelease());
                    0
                }
                Err(err) => {
                    eprintln!("invalid tag: {err}");
                    1
                }
            }
        }
        "latest" => {
            let tags = read_tags();
            match latest(&tags) {
                Some(tag) => {
                    println!("{}", render(tag));
                    0
                }
                None => {
                    eprintln!("no tags on stdin");
                    1
                }
            }
        }
        "baseline" => {
            let Some(raw) = args.next() else {
                eprintln!("usage: tag-tool baseline <tag> < tags.txt");
                std::process::exit(2);
            };
            let tag = match Tag::parse(&raw) {
                Ok(tag) => tag,
                Err(err) => {
                    eprintln!("invalid tag: {err}");
                    std::process::exit(1);
                }
            };
            let tags = read_tags();
            match baseline(&tag, &tags) {
                Some(base) => {
                    println!("{}", render(&base));
                    0
                }
                None => {
                    println!("none");
                    0
                }
            }
        }
        other => {
            eprintln!("unknown command `{other}` (expected validate|latest|baseline)");
            2
        }
    };

    std::process::exit(exit);
}

fn render(tag: &Tag) -> String {
    match tag.preview {
        Some(preview) => format!(
            "v{}.{}.{}-preview.{preview}",
            tag.major, tag.minor, tag.patch
        ),
        None => format!("v{}.{}.{}", tag.major, tag.minor, tag.patch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<Tag> {
        list.iter().map(|raw| Tag::parse(raw).unwrap()).collect()
    }

    #[test]
    fn parses_the_three_tag_kinds() {
        assert_eq!(Tag::parse("v0.2.0").unwrap().kind(), "stable");
        assert_eq!(Tag::parse("v0.2.3").unwrap().kind(), "patch");
        let preview = Tag::parse("v0.2.0-preview.10").unwrap();
        assert_eq!(preview.kind(), "preview");
        assert_eq!(preview.preview, Some(10));
        assert!(preview.is_prerelease());
    }

    #[test]
    fn rejects_zero_padded_preview() {
        // Zero padding would "fix" GitHub's lexical list order but violates
        // SemVer and hides the version from `--update`.
        assert!(Tag::parse("v0.2.0-preview.010").is_err());
        assert!(Tag::parse("v0.02.0").is_err());
    }

    #[test]
    fn rejects_unsupported_shapes() {
        assert!(Tag::parse("0.2.0").is_err());
        assert!(Tag::parse("v0.2").is_err());
        assert!(Tag::parse("v0.2.0-beta.1").is_err());
    }

    #[test]
    fn previews_may_target_any_patch() {
        // Needed for the very first release line: v0.0.1-preview.N.
        let tag = Tag::parse("v0.0.1-preview.1").unwrap();
        assert_eq!(tag.kind(), "preview");
        assert!(tag.is_prerelease());
        assert_eq!(render(&tag), "v0.0.1-preview.1");
    }

    #[test]
    fn previews_sort_numerically_not_lexically() {
        assert!(Tag::parse("v0.2.0-preview.10").unwrap() > Tag::parse("v0.2.0-preview.9").unwrap());
        assert!(Tag::parse("v0.2.0-preview.2").unwrap() > Tag::parse("v0.2.0-preview.1").unwrap());
    }

    #[test]
    fn release_outranks_its_previews() {
        assert!(Tag::parse("v0.2.0").unwrap() > Tag::parse("v0.2.0-preview.99").unwrap());
        assert!(Tag::parse("v0.3.0").unwrap() > Tag::parse("v0.2.9").unwrap());
    }

    #[test]
    fn latest_ignores_release_list_order() {
        // This is the order GitHub's Releases API returns (lexical by tag name),
        // where preview.9 sorts after preview.10.
        let listed = tags(&[
            "v0.2.0-preview.10",
            "v0.2.0-preview.9",
            "v0.2.0-preview.2",
            "v0.2.0-preview.1",
        ]);

        assert_eq!(render(latest(&listed).unwrap()), "v0.2.0-preview.10");
    }

    #[test]
    fn latest_prefers_the_newest_stable_over_previews() {
        let listed = tags(&["v0.1.0", "v0.2.0-preview.10", "v0.2.0", "v0.1.9"]);
        assert_eq!(render(latest(&listed).unwrap()), "v0.2.0");
    }

    #[test]
    fn preview_baseline_is_any_previous_tag() {
        let all = tags(&["v0.1.0", "v0.2.0-preview.1", "v0.2.0-preview.2"]);
        let current = Tag::parse("v0.2.0-preview.3").unwrap();
        assert_eq!(
            render(&baseline(&current, &all).unwrap()),
            "v0.2.0-preview.2"
        );
    }

    #[test]
    fn stable_baseline_skips_the_whole_preview_period() {
        let all = tags(&[
            "v0.1.0",
            "v0.2.0-preview.1",
            "v0.2.0-preview.9",
            "v0.2.0-preview.10",
        ]);
        let current = Tag::parse("v0.2.0").unwrap();
        // Notes for v0.2.0 aggregate everything since v0.1.0, not since a preview.
        assert_eq!(render(&baseline(&current, &all).unwrap()), "v0.1.0");
    }

    #[test]
    fn patch_baseline_uses_previous_patch() {
        let all = tags(&["v0.2.0", "v0.2.1", "v0.3.0-preview.1"]);
        let current = Tag::parse("v0.2.2").unwrap();
        assert_eq!(render(&baseline(&current, &all).unwrap()), "v0.2.1");
    }

    #[test]
    fn first_release_has_no_baseline() {
        let current = Tag::parse("v0.1.0").unwrap();
        assert!(baseline(&current, &[]).is_none());
    }
}
