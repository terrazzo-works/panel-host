//! Release tag helper: strict SemVer-tag parsing, baseline selection and
//! "latest tag" resolution for `--update` / `upgrade`.
//!
//! `scripts/release-info.sh` owns the CI-side validation; this binary is the
//! Rust parity used by the application and by tests, so a rule change has to be
//! made in both places deliberately.
//!
//! ```text
//! tag-tool version
//! tag-tool validate v0.2.0-preview.3
//! tag-tool latest    < tags.txt      # newest tag by SemVer, NOT by list order
//! tag-tool baseline v0.2.0 < tags.txt
//! ```

use std::io::Read;

// `Tag` 的解析与比较和宿主共用一份实现（宿主「检查更新」要用同一套规则）。
#[path = "../version.rs"]
mod version;

use version::Tag;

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
        "version" => {
            // 编译进二进制的版本（发布流水线传 PANEL_HOST_VERSION，本地构建用
            // crate 版本），和宿主「关于」里显示的是同一份。
            println!("{}", version::current());
            0
        }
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
                    println!("{tag}");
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
                    println!("{base}");
                    0
                }
                None => {
                    println!("none");
                    0
                }
            }
        }
        other => {
            eprintln!("unknown command `{other}` (expected version|validate|latest|baseline)");
            2
        }
    };

    std::process::exit(exit);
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
        assert_eq!(tag.to_string(), "v0.0.1-preview.1");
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

        assert_eq!(latest(&listed).unwrap().to_string(), "v0.2.0-preview.10");
    }

    #[test]
    fn latest_prefers_the_newest_stable_over_previews() {
        let listed = tags(&["v0.1.0", "v0.2.0-preview.10", "v0.2.0", "v0.1.9"]);
        assert_eq!(latest(&listed).unwrap().to_string(), "v0.2.0");
    }

    #[test]
    fn preview_baseline_is_any_previous_tag() {
        let all = tags(&["v0.1.0", "v0.2.0-preview.1", "v0.2.0-preview.2"]);
        let current = Tag::parse("v0.2.0-preview.3").unwrap();
        assert_eq!(
            baseline(&current, &all).unwrap().to_string(),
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
        assert_eq!(baseline(&current, &all).unwrap().to_string(), "v0.1.0");
    }

    #[test]
    fn patch_baseline_uses_previous_patch() {
        let all = tags(&["v0.2.0", "v0.2.1", "v0.3.0-preview.1"]);
        let current = Tag::parse("v0.2.2").unwrap();
        assert_eq!(baseline(&current, &all).unwrap().to_string(), "v0.2.1");
    }

    #[test]
    fn first_release_has_no_baseline() {
        let current = Tag::parse("v0.1.0").unwrap();
        assert!(baseline(&current, &[]).is_none());
    }
}
