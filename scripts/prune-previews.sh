#!/usr/bin/env bash
# Deletes preview releases whose stable counterpart has shipped and aged past
# the retention window.
#
#   scripts/prune-previews.sh [--apply] [--retention-days N] [--repo owner/name]
#
# Rules:
#   * only `vX.Y.Z-preview.N` releases are candidates (any patch level)
#   * the stable release `vX.Y.0` must exist and be published at least
#     `--retention-days` days ago (`0` = prune as soon as the stable ships)
#   * stable (`vX.Y.0`) and patch (`vX.Y.Z`, Z>=1) releases are never touched
#
# Default is a dry run: it prints what it would delete and exits 0. Pass
# `--apply` (or DRY_RUN=false) to actually delete. The scheduled workflow runs
# with --apply; manual runs default to dry_run=true.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
DRY_RUN="${DRY_RUN:-true}"

while [ $# -gt 0 ]; do
    case "$1" in
        --apply) DRY_RUN="false"; shift ;;
        --dry-run) DRY_RUN="true"; shift ;;
        --retention-days) RETENTION_DAYS="${2:?}"; shift 2 ;;
        --retention-days=*) RETENTION_DAYS="${1#*=}"; shift ;;
        --repo) REPO="${2:?}"; shift 2 ;;
        -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "prune-previews: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

[ -n "$REPO" ] || REPO="$(gh repo view --json nameWithOwner -q .nameWithOwner)"
command -v jq >/dev/null 2>&1 || { echo "prune-previews: jq is required" >&2; exit 1; }

case "$RETENTION_DAYS" in
    ''|*[!0-9]*) echo "prune-previews: --retention-days must be a non-negative integer" >&2; exit 2 ;;
esac

NOW="$(date -u +%s)"
echo "repo=$REPO retention_days=$RETENTION_DAYS dry_run=$DRY_RUN"

RELEASES="$(gh release list --repo "$REPO" --limit 500 \
    --json tagName,isPrerelease,publishedAt)"

STABLES="$(printf '%s' "$RELEASES" | jq -r '
    .[] | select(.isPrerelease == false) | .tagName' )"

STABLE_PUBLISHED="$(printf '%s' "$RELEASES" | jq -r '
    .[] | select(.isPrerelease == false) | "\(.tagName)\t\(.publishedAt // "")"')"

DELETED=0
KEPT=0

while IFS= read -r tag; do
    [ -n "$tag" ] || continue
    # Only vX.Y.Z-preview.N
    if ! printf '%s' "$tag" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-preview\.(0|[1-9][0-9]*)$'; then
        continue
    fi

    stable="$(printf '%s' "$tag" | sed -E 's/^(v[0-9]+\.[0-9]+\.[0-9]+)-preview\.[0-9]+$/\1/')"

    if ! printf '%s\n' "$STABLES" | grep -qxF "$stable"; then
        echo "keep   $tag (no stable $stable yet)"
        KEPT=$((KEPT + 1))
        continue
    fi

    published="$(printf '%s\n' "$STABLE_PUBLISHED" | awk -F'\t' -v s="$stable" '$1 == s { print $2 }')"
    if [ -z "$published" ]; then
        echo "keep   $tag (stable $stable has no publish date yet)"
        KEPT=$((KEPT + 1))
        continue
    fi

    published_epoch="$(date -u -d "$published" +%s 2>/dev/null || echo 0)"
    age_days=$(( (NOW - published_epoch) / 86400 ))

    if [ "$age_days" -lt "$RETENTION_DAYS" ]; then
        echo "keep   $tag (stable $stable is ${age_days}d old, retention ${RETENTION_DAYS}d)"
        KEPT=$((KEPT + 1))
        continue
    fi

    if [ "$DRY_RUN" = "true" ]; then
        echo "would delete $tag (stable $stable published ${age_days}d ago)"
    else
        echo "deleting $tag (stable $stable published ${age_days}d ago)"
        gh release delete "$tag" --repo "$REPO" --yes --cleanup-tag
    fi
    DELETED=$((DELETED + 1))
done <<< "$(printf '%s' "$RELEASES" | jq -r '.[] | select(.isPrerelease == true) | .tagName')"

echo "done: ${DELETED} pruned, ${KEPT} kept, dry_run=$DRY_RUN"

{
    echo "### Preview prune"
    echo ""
    echo "- repository: \`$REPO\`"
    echo "- retention: ${RETENTION_DAYS}d"
    echo "- dry run: ${DRY_RUN}"
    echo "- pruned: ${DELETED}, kept: ${KEPT}"
} >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
