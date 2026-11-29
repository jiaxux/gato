#!/usr/bin/env bash
# Install `libghostty-vt` (Ghostty's standalone C ABI VT engine) so `gato`'s
# native mux automatically uses `libghostty-vt` at runtime via `dlopen`.
#
# Usage:
#   scripts/install-libghostty-vt.sh [--prefix DIR] [--version VER]
#   scripts/install-libghostty-vt.sh --from-source /path/to/ghostty [--prefix DIR]
#   scripts/install-libghostty-vt.sh --check
#
# Default prefix: ~/.local (installs ~/.local/lib/libghostty-vt.{dylib,so}
# and ~/.local/include/ghostty/).

set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"
VERSION="${LIBGHOSTTY_VT_VERSION:-1.0.0}"
FROM_SOURCE=""
CHECK_ONLY=0
TMP_DIR=""

cleanup_tmp() {
    if [[ -n "${TMP_DIR:-}" ]]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup_tmp EXIT

usage() {
    cat <<'EOF'
Usage: scripts/install-libghostty-vt.sh [OPTIONS]

Install libghostty-vt for gato's native Ghostty VT multiplexer backend.

Options:
  --prefix DIR         Install root (default: ~/.local)
  --version VER        Release version for prebuilt download (default: 1.0.0)
  --from-source DIR    Build libghostty-vt from a local Ghostty checkout (requires Zig 0.17+)
  --check              Inspect local libghostty-vt & Zig availability without installing
  -h, --help           Show this help message

Environment overrides:
  PREFIX                  Same as --prefix
  LIBGHOSTTY_VT_VERSION   Same as --version
  GATO_LIBGHOSTTY_VT      Explicit runtime library path read by gato
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            if [[ $# -lt 2 ]]; then
                echo "error: --prefix requires a directory argument" >&2
                usage >&2
                exit 2
            fi
            PREFIX="$2"
            shift 2
            ;;
        --version)
            if [[ $# -lt 2 ]]; then
                echo "error: --version requires a version argument" >&2
                usage >&2
                exit 2
            fi
            VERSION="$2"
            shift 2
            ;;
        --from-source)
            if [[ $# -lt 2 ]]; then
                echo "error: --from-source requires a directory argument" >&2
                usage >&2
                exit 2
            fi
            FROM_SOURCE="$2"
            shift 2
            ;;
        --check)
            CHECK_ONLY=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
    Darwin)
        LIB_NAME="libghostty-vt.dylib"
        ;;
    Linux)
        LIB_NAME="libghostty-vt.so"
        ;;
    *)
        echo "error: unsupported OS: $OS" >&2
        exit 1
        ;;
esac

check_status() {
    echo "Host: $OS ($ARCH)"
    if command -v zig >/dev/null 2>&1; then
        echo "Zig:  $(zig version) ($(command -v zig))"
    else
        echo "Zig:  not installed (Zig 0.17+ required for --from-source builds)"
    fi

    local found=0
    for candidate in \
        "${GATO_LIBGHOSTTY_VT:-}" \
        "$PREFIX/lib/$LIB_NAME" \
        "/opt/homebrew/lib/$LIB_NAME" \
        "/usr/local/lib/$LIB_NAME" \
        "/usr/lib/$LIB_NAME"; do
        if [[ -n "$candidate" && -f "$candidate" ]]; then
            echo "Found: $candidate"
            found=1
        fi
    done
    if [[ "$found" -eq 0 ]]; then
        echo "Status: $LIB_NAME not found (gato native mux will use built-in vt100 fallback)"
        return 1
    fi
    return 0
}

if [[ "$CHECK_ONLY" -eq 1 ]]; then
    check_status
    exit $?
fi

install_from_source() {
    local src_dir="$1"
    if [[ ! -d "$src_dir" || ! -f "$src_dir/build.zig" ]]; then
        echo "error: '$src_dir' does not look like a Ghostty source checkout (missing build.zig)" >&2
        exit 1
    fi
    if ! command -v zig >/dev/null 2>&1; then
        echo "error: zig not found on PATH (Ghostty 1.4 / libghostty-vt 1.x requires Zig 0.17+)" >&2
        exit 1
    fi
    local zig_ver
    zig_ver="$(zig version)"
    echo "Building libghostty-vt from $src_dir using zig $zig_ver..."

    (
        cd "$src_dir"
        zig build -Demit-lib-vt -Doptimize=ReleaseFast --prefix "$PREFIX"
    )

    if [[ ! -f "$PREFIX/lib/$LIB_NAME" ]]; then
        echo "error: build succeeded but $PREFIX/lib/$LIB_NAME was not produced" >&2
        echo "Check '$src_dir/zig-out/lib' for generated artifacts." >&2
        exit 1
    fi
    echo "Installed $PREFIX/lib/$LIB_NAME"
    echo "gato will automatically detect it at runtime (or set GATO_LIBGHOSTTY_VT=$PREFIX/lib/$LIB_NAME)."
}

install_prebuilt() {
    TMP_DIR="$(mktemp -d)"
    local tmp_dir="$TMP_DIR"

    local url=""
    if [[ "$OS" == "Darwin" ]]; then
        url="https://release.files.ghostty.org/libghostty-vt/${VERSION}/libghostty-vt-${VERSION}-macos.tar.gz"
    else
        url="https://release.files.ghostty.org/libghostty-vt/${VERSION}/libghostty-vt-${VERSION}-linux-${ARCH}.tar.gz"
    fi

    echo "Attempting to fetch prebuilt libghostty-vt ${VERSION} from:"
    echo "  $url"

    if ! curl -fsSL "$url" -o "$tmp_dir/libghostty-vt.tar.gz"; then
        cat >&2 <<EOF

Could not download prebuilt archive at:
  $url

Check available versions/archives at https://release.files.ghostty.org/libghostty-vt/
or build directly from a Ghostty checkout with Zig 0.17+:

  git clone https://github.com/ghostty-org/ghostty.git /tmp/ghostty
  $0 --from-source /tmp/ghostty --prefix "$PREFIX"

Note: gato's native mux works out of the box with its built-in vt100 engine even
without libghostty-vt installed.
EOF
        exit 1
    fi

    mkdir -p "$PREFIX/lib" "$PREFIX/include"
    tar -xzf "$tmp_dir/libghostty-vt.tar.gz" -C "$tmp_dir"

    local lib_file
    lib_file="$(find "$tmp_dir" -type f -name "$LIB_NAME" | head -n 1 || true)"
    if [[ -z "$lib_file" ]]; then
        echo "error: archive did not contain $LIB_NAME" >&2
        exit 1
    fi
    cp -f "$lib_file" "$PREFIX/lib/$LIB_NAME"

    local header_dir
    header_dir="$(find "$tmp_dir" -type d -name "ghostty" | head -n 1 || true)"
    if [[ -n "$header_dir" ]]; then
        cp -R "$header_dir" "$PREFIX/include/"
    fi

    echo "Installed $PREFIX/lib/$LIB_NAME"
    echo "Verify with: GATO_LIBGHOSTTY_VT=$PREFIX/lib/$LIB_NAME $0 --check"
}

if [[ -n "$FROM_SOURCE" ]]; then
    install_from_source "$FROM_SOURCE"
else
    install_prebuilt
fi
