#!/usr/bin/env sh
# Refreshes the vendored WIT copy from panel-spec.
#
#   ./scripts/sync-wit.sh          # copy
#   ./scripts/sync-wit.sh --check  # fail when the copy drifted (CI)
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SOURCE="${PANEL_SPEC_WIT:-$ROOT/../panel-spec/wit/panel-plugin.wit}"
TARGET="$ROOT/wit/panel-plugin.wit"

[ -f "$SOURCE" ] || { echo "sync-wit: source not found: $SOURCE" >&2; exit 1; }

if [ "${1:-}" = "--check" ]; then
    if diff -u "$SOURCE" "$TARGET" > /dev/null 2>&1; then
        echo "sync-wit: ok (vendored WIT matches panel-spec)"
        exit 0
    fi
    echo "sync-wit: vendored WIT drifted from panel-spec:" >&2
    diff -u "$TARGET" "$SOURCE" >&2 || true
    exit 1
fi

cp "$SOURCE" "$TARGET"
echo "sync-wit: copied $SOURCE -> $TARGET"
wasm-tools component wit "$TARGET" > /dev/null && echo "sync-wit: WIT parses"
