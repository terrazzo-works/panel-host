#!/usr/bin/env bash
# Resolves and validates a release tag BEFORE anything is built or published.
#
#   scripts/release-info.sh --tag v0.2.0-preview.3 [--json] [--github-output]
#
# Tag policy (see README "发版"):
#
#   vX.Y.Z-preview.N  preview  · must be on main · baseline = nearest previous tag
#   vX.Y.0            stable   · must be on main · baseline = previous stable/patch
#   vX.Y.Z (Z>=1)     patch    · main or release/X.Y · requires vX.Y.0 to exist
#
# The baseline decides what the auto-generated release notes aggregate: a stable
# release folds in its whole preview period, a preview only reports the delta
# since the tag before it.
#
# A zero-padded preview (`v0.2.0-preview.010`) is refused: SemVer forbids leading
# zeroes in numeric identifiers, and padding to "fix" GitHub's lexical release
# list would make the version invisible to `tag-tool latest` / `--update`.
set -euo pipefail

TAG=""
MODE="human"
GITHUB_OUTPUT_MODE=0

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --tag) TAG="${2:?--tag needs a value}"; shift 2 ;;
        --tag=*) TAG="${1#--tag=}"; shift ;;
        --json) MODE="json"; shift ;;
        --github-output) GITHUB_OUTPUT_MODE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "release-info: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

fail() { echo "release-info: $*" >&2; exit 1; }
die()  { fail "$*"; }

[ -n "$TAG" ] || { usage >&2; exit 2; }

CORE_RE='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
PREVIEW_RE='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-preview\.(0|[1-9][0-9]*)$'
PADDED_PREVIEW_RE='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-preview\.0[0-9]+$'

if printf '%s' "$TAG" | grep -Eq "$PREVIEW_RE"; then
    KIND="preview"
elif printf '%s' "$TAG" | grep -Eq "$CORE_RE"; then
    PATCH_PART="${TAG##*.}"
    if [ "$PATCH_PART" -ge 1 ]; then KIND="patch"; else KIND="stable"; fi
else
    if printf '%s' "$TAG" | grep -Eq "$PADDED_PREVIEW_RE"; then
        die "tag '$TAG' pads the preview number with a leading zero; SemVer forbids it (write preview.10, not preview.010) — refusing to release"
    fi
    die "tag '$TAG' must look like vX.Y.Z-preview.N, vX.Y.0 or vX.Y.Z"
fi

CORE="${TAG%%-*}"
MAJOR="$(printf '%s' "$CORE" | cut -d. -f1 | tr -d v)"
MINOR="$(printf '%s' "$CORE" | cut -d. -f2)"
PATCH_PART="$(printf '%s' "$CORE" | cut -d. -f3)"

if [ "$KIND" = "patch" ]; then
    RELEASE_TAG="v${MAJOR}.${MINOR}.0"
    git rev-parse -q --verify "refs/tags/$RELEASE_TAG" >/dev/null 2>&1 \
        || die "patch '$TAG' requires '$RELEASE_TAG' to exist (patch releases build on a released minor)"
fi

PRERELEASE="false"
[ "$KIND" = "preview" ] && PRERELEASE="true"

# --- baseline ---------------------------------------------------------------
# `sort -V` gives semantic order; GitHub's release list is lexical, so never use
# its ordering here.
WORK="$(mktemp)"
trap 'rm -f "$WORK"' EXIT

git tag --list 'v*' | {
    if [ "$KIND" = "preview" ]; then
        cat
    else
        # A stable/patch release aggregates everything since the previous
        # stable/patch, i.e. the entire preview period.
        grep -v -- '-preview\.' || true
    fi
} | sort -V > "$WORK"

BASELINE="$(awk -v cur="$TAG" '
    { if ($0 == cur) { print prev; found = 1; exit } prev = $0 }
    END { if (!found) exit 0 }
' "$WORK")"

if [ -z "$BASELINE" ] && git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
    BASELINE="$(git describe --tags --abbrev=0 "${TAG}^" 2>/dev/null || true)"
fi

[ -n "${BASELINE:-}" ] || BASELINE="none"
RANGE="none"
[ "$BASELINE" != "none" ] && RANGE="${BASELINE}..${TAG}"

# --- branch policy ----------------------------------------------------------
BRANCH_OK="unknown"
TAG_EXISTS="false"
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1 && TAG_EXISTS="true"

if [ "$TAG_EXISTS" = "true" ] && git rev-parse -q --verify "refs/remotes/origin/main" >/dev/null 2>&1; then
    if git merge-base --is-ancestor "${TAG}^{commit}" "refs/remotes/origin/main" 2>/dev/null; then
        BRANCH_OK="true"
    else
        BRANCH_OK="false"
        if [ "$KIND" = "patch" ]; then
            # release/X.Y branches are allowed for patches.
            for branch in $(git branch -r --list "origin/release/${MAJOR}.${MINOR}"); do
                if git merge-base --is-ancestor "${TAG}^{commit}" "$branch" 2>/dev/null; then
                    BRANCH_OK="true"
                fi
            done
        fi
    fi
fi

if [ "$BRANCH_OK" = "false" ]; then
    die "tag '$TAG' is not on main$( [ "$KIND" = patch ] && printf ' or release/%s.%s' "$MAJOR" "$MINOR")"
fi

# --- output -----------------------------------------------------------------
emit() {
    local key="$1" value="$2"
    [ "$GITHUB_OUTPUT_MODE" -eq 1 ] && printf '%s=%s\n' "$key" "$value" >> "${GITHUB_OUTPUT:-/dev/stdout}"
    return 0
}

emit tag "$TAG"
emit kind "$KIND"
emit prerelease "$PRERELEASE"
emit baseline "$BASELINE"
emit range "$RANGE"
emit branch_ok "$BRANCH_OK"

case "$MODE" in
    json)
        printf '{"tag":"%s","kind":"%s","prerelease":%s,"baseline":"%s","range":"%s","branch_ok":"%s"}\n' \
            "$TAG" "$KIND" "$PRERELEASE" "$BASELINE" "$RANGE" "$BRANCH_OK"
        ;;
    human)
        echo "tag        : $TAG"
        echo "kind       : $KIND"
        echo "prerelease : $PRERELEASE"
        echo "baseline   : $BASELINE"
        echo "range      : $RANGE"
        ;;
esac
