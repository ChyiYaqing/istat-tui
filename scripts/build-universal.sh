#!/usr/bin/env bash
set -euo pipefail

# Build or combine x86_64 + arm64 binaries into a single macOS Universal Binary using `lipo`.
# Usage:
#   1) Cross-build locally (requires rustup with both x86_64-apple-darwin & aarch64-apple-darwin):
#        ./scripts/build-universal.sh
#   2) Combine pre-built native binaries from two hosts:
#        ./scripts/build-universal.sh <x86_64-bin> <arm64-bin> [out_path]

usage() {
    cat >&2 <<'EOF'
Usage:
  build-universal.sh
  build-universal.sh <x86_64-bin> <arm64-bin> [out_path]
EOF
    exit 2
}

check_min_macos_13() {
    local bin="$1"
    local minos
    minos="$(otool -l "$bin" | awk '
        /cmd LC_BUILD_VERSION/ { mode="bv"; next }
        /cmd LC_VERSION_MIN_MACOSX/ { mode="vm"; next }
        /cmd / { mode="" }
        mode=="bv" && /minos / { print $2; exit }
        mode=="vm" && /version / { print $2; exit }
    ')"
    if [[ -z "$minos" ]]; then
        echo "error: could not determine minimum macOS version for '$bin'" >&2
        exit 1
    fi
    if [[ ! "$minos" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
        echo "error: unexpected minimum macOS version format '$minos' for '$bin'" >&2
        exit 1
    fi
    local major minor patch
    IFS='.' read -r major minor patch <<< "$minos"
    minor="${minor:-0}"
    patch="${patch:-0}"
    if (( 10#$major > 13 || (10#$major == 13 && (10#$minor > 0 || 10#$patch > 0)) )); then
        echo "error: '$bin' requires macOS $minos (> 13.0); rebuild with MACOSX_DEPLOYMENT_TARGET=13.0" >&2
        exit 1
    fi
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

case $# in
    0)
        export MACOSX_DEPLOYMENT_TARGET="13.0"
        cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml" --target x86_64-apple-darwin
        cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml" --target aarch64-apple-darwin
        X86_BIN="$TARGET_DIR/x86_64-apple-darwin/release/istat"
        ARM_BIN="$TARGET_DIR/aarch64-apple-darwin/release/istat"
        OUT_BIN="$TARGET_DIR/universal/istat"
        ;;
    2|3)
        X86_BIN="$1"
        ARM_BIN="$2"
        OUT_BIN="${3:-$TARGET_DIR/universal/istat}"
        ;;
    *)
        usage
        ;;
esac

for bin in "$X86_BIN" "$ARM_BIN"; do
    if [[ ! -f "$bin" ]]; then
        echo "error: binary not found: $bin" >&2
        exit 1
    fi
done

X86_ARCHS="$(lipo -archs "$X86_BIN")"
ARM_ARCHS="$(lipo -archs "$ARM_BIN")"
if [[ "$X86_ARCHS" != "x86_64" ]]; then
    echo "error: expected single x86_64 slice in '$X86_BIN', got: $X86_ARCHS" >&2
    exit 1
fi
if [[ "$ARM_ARCHS" != "arm64" ]]; then
    echo "error: expected single arm64 slice in '$ARM_BIN', got: $ARM_ARCHS" >&2
    exit 1
fi

check_min_macos_13 "$X86_BIN"
check_min_macos_13 "$ARM_BIN"

mkdir -p "$(dirname "$OUT_BIN")"
lipo -create -output "$OUT_BIN" "$X86_BIN" "$ARM_BIN"
chmod +x "$OUT_BIN"

OUT_ARCHS="$(lipo -archs "$OUT_BIN")"
if [[ " $OUT_ARCHS " != *" x86_64 "* || " $OUT_ARCHS " != *" arm64 "* ]]; then
    echo "error: universal binary '$OUT_BIN' missing expected architectures (got: $OUT_ARCHS)" >&2
    exit 1
fi

lipo -info "$OUT_BIN"
otool -arch all -l "$OUT_BIN" | awk '/^\/|minos /{print}'
ls -lh "$OUT_BIN"
