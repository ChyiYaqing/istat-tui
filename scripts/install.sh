#!/usr/bin/env bash
set -euo pipefail

# Install locally built `istat` binary (prefers Universal Binary if present, otherwise release build).
# Usage:
#   ./scripts/install.sh [--prefix <dir>]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

PREFIX=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            [[ $# -ge 2 ]] || { echo "error: --prefix requires a directory argument" >&2; exit 2; }
            PREFIX="$2"
            shift 2
            ;;
        -h|--help)
            echo "Usage: install.sh [--prefix <dir>]"
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            exit 2
            ;;
    esac
done

if [[ -z "$PREFIX" ]]; then
    if [[ -w "/usr/local/bin" ]]; then
        PREFIX="/usr/local"
    else
        PREFIX="$HOME/.local"
    fi
fi

SRC_BIN=""
if [[ -x "$TARGET_DIR/universal/istat" ]]; then
    SRC_BIN="$TARGET_DIR/universal/istat"
elif [[ -x "$TARGET_DIR/release/istat" ]]; then
    SRC_BIN="$TARGET_DIR/release/istat"
else
    echo "error: no built binary found in '$TARGET_DIR/universal/istat' or '$TARGET_DIR/release/istat'." >&2
    echo "Run 'MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --release' first." >&2
    exit 1
fi

DEST_DIR="$PREFIX/bin"
mkdir -p "$DEST_DIR"
install -m 755 "$SRC_BIN" "$DEST_DIR/istat"
echo "Installed $SRC_BIN -> $DEST_DIR/istat"
"$DEST_DIR/istat" --version

if [[ ":$PATH:" != *":$DEST_DIR:"* ]]; then
    echo "Note: '$DEST_DIR' is not currently in your PATH. Add it to your shell profile:"
    printf '  export PATH=%q:"$PATH"\n' "$DEST_DIR"
fi
