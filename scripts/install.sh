#!/usr/bin/env bash
set -euo pipefail

REPO="jiaxux/gato"
DEFAULT_INSTALL_DIR="$HOME/.local/bin"
INSTALL_DIR="${INSTALL_DIR:-$DEFAULT_INSTALL_DIR}"
BINARY_NAME="gato"

info() { printf "\033[34m[info]\033[0m %s\n" "$1"; }
success() { printf "\033[32m[ok]\033[0m %s\n" "$1"; }
warn() { printf "\033[33m[warn]\033[0m %s\n" "$1" >&2; }
error() { printf "\033[31m[error]\033[0m %s\n" "$1" >&2; exit 1; }

# Fail fast if the system's glibc is older than the released Linux binary needs.
# Matches the GitHub Actions runners in .github/workflows/release.yml:
#   linux-amd64 -> ubuntu-22.04 (glibc 2.35)
#   linux-arm64 -> ubuntu-24.04-arm (glibc 2.39)
check_glibc() {
    local platform="$1"
    [ "$(uname -s)" = "Linux" ] || return 0
    command -v ldd >/dev/null 2>&1 || return 0

    local min_glibc="2.35"
    if [ "$platform" = "linux-arm64" ]; then
        min_glibc="2.39"
    fi

    local sys_glibc
    sys_glibc=$(ldd --version 2>/dev/null | head -1 | grep -oE '[0-9]+\.[0-9]+$' | head -1 || true)
    [ -n "$sys_glibc" ] || return 0

    if [ "$(printf '%s\n%s\n' "$min_glibc" "$sys_glibc" | sort -V | head -1)" != "$min_glibc" ]; then
        error "Your system's glibc ($sys_glibc) is older than this prebuilt binary requires ($min_glibc).
Build from source instead:
  git clone https://github.com/${REPO}.git && cd gato && ./install.sh
See https://github.com/${REPO}#build-from-source for details."
    fi
}

detect_platform() {
    local os arch
    os=$(uname -s | tr '[:upper:]' '[:lower:]')
    arch=$(uname -m)

    case "$os" in
        linux) os="linux" ;;
        darwin) os="darwin" ;;
        *) error "Unsupported OS: $os (see https://github.com/${REPO})" ;;
    esac

    case "$arch" in
        x86_64|amd64) arch="amd64" ;;
        aarch64|arm64) arch="arm64" ;;
        *) error "Unsupported architecture: $arch (see https://github.com/${REPO})" ;;
    esac

    echo "${os}-${arch}"
}

get_latest_version() {
    curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
        | grep '"tag_name"' \
        | head -n 1 \
        | sed -E 's/.*"([^"]+)".*/\1/'
}

verify_checksum() {
    local archive_path="$1"
    local archive_name="$2"
    local checksums_url="$3"
    local tmp_dir="$4"

    local checksums_file="$tmp_dir/SHA256SUMS.txt"
    if ! curl -fsSL "$checksums_url" -o "$checksums_file" 2>/dev/null; then
        warn "SHA256SUMS.txt not found for this release; skipping checksum verification."
        return 0
    fi

    local expected
    expected=$(awk -v f="$archive_name" '$2 == f || $2 == "*"f { print $1; exit }' "$checksums_file")
    if [ -z "$expected" ]; then
        warn "No checksum entry found for $archive_name in SHA256SUMS.txt; skipping verification."
        return 0
    fi

    local actual=""
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$archive_path" | awk '{ print $1 }')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$archive_path" | awk '{ print $1 }')
    else
        warn "Neither sha256sum nor shasum found; skipping checksum verification."
        return 0
    fi

    if [ "$actual" != "$expected" ]; then
        error "Checksum mismatch for $archive_name!
  expected: $expected
  actual:   $actual"
    fi
    success "SHA256 checksum verified"
}

detect_shell_rc() {
    local shell_name
    shell_name=$(basename "${SHELL:-}")
    case "$shell_name" in
        zsh)  echo "$HOME/.zshrc" ;;
        bash)
            if [ -f "$HOME/.bashrc" ]; then echo "$HOME/.bashrc"
            else echo "$HOME/.bash_profile"
            fi
            ;;
        fish) echo "$HOME/.config/fish/config.fish" ;;
        *)    echo "" ;;
    esac
}

TMP_DIR=""
cleanup() {
    [ -n "${TMP_DIR:-}" ] && rm -rf "$TMP_DIR"
}
trap cleanup EXIT

main() {
    command -v curl >/dev/null 2>&1 || error "curl is required to download Gato."
    command -v tar >/dev/null 2>&1 || error "tar is required to extract Gato."

    info "Detecting platform..."
    local platform
    platform=$(detect_platform)
    success "Platform: $platform"

    check_glibc "$platform"

    local version="${GATO_VERSION:-}"
    if [ -z "$version" ]; then
        info "Fetching latest Gato release..."
        version=$(get_latest_version)
        if [ -z "$version" ]; then
            error "Failed to fetch latest release from https://github.com/${REPO}/releases"
        fi
    fi
    success "Release version: $version"

    local archive_name="gato-${platform}.tar.gz"
    local base_url="https://github.com/${REPO}/releases/download/${version}"
    local download_url="${base_url}/${archive_name}"
    local checksums_url="${base_url}/SHA256SUMS.txt"

    TMP_DIR=$(mktemp -d)

    info "Downloading ${download_url}..."
    curl -fsSL "$download_url" -o "$TMP_DIR/$archive_name" \
        || error "Download failed. Check available assets at https://github.com/${REPO}/releases/tag/${version}"
    success "Downloaded successfully"

    verify_checksum "$TMP_DIR/$archive_name" "$archive_name" "$checksums_url" "$TMP_DIR"

    info "Extracting..."
    tar xzf "$TMP_DIR/$archive_name" -C "$TMP_DIR"

    local extracted_bin=""
    if [ -f "$TMP_DIR/$BINARY_NAME" ]; then
        extracted_bin="$TMP_DIR/$BINARY_NAME"
    elif [ -f "$TMP_DIR/gato-${platform}" ]; then
        extracted_bin="$TMP_DIR/gato-${platform}"
    else
        error "Could not find '$BINARY_NAME' binary inside $archive_name"
    fi

    mkdir -p "$INSTALL_DIR" 2>/dev/null || true

    info "Installing to $INSTALL_DIR..."
    if [ -w "$INSTALL_DIR" ] || [ ! -e "$INSTALL_DIR" ]; then
        mv "$extracted_bin" "$INSTALL_DIR/$BINARY_NAME"
        chmod +x "$INSTALL_DIR/$BINARY_NAME"
    else
        warn "$INSTALL_DIR is not user-writable; falling back to sudo."
        warn "Consider re-running with INSTALL_DIR=\$HOME/.local/bin to avoid this."
        sudo mv "$extracted_bin" "$INSTALL_DIR/$BINARY_NAME"
        sudo chmod +x "$INSTALL_DIR/$BINARY_NAME"
    fi

    success "Installed $BINARY_NAME $version to $INSTALL_DIR/$BINARY_NAME"

    local legacy_path="/usr/local/bin/gato"
    if [ -e "$legacy_path" ] && [ "$INSTALL_DIR/$BINARY_NAME" != "$legacy_path" ]; then
        echo ""
        warn "Found another gato install at $legacy_path."
        warn "PATH order will decide which one runs. Remove the old copy if unintended:"
        warn "  sudo rm $legacy_path"
    fi

    if ! command -v "$BINARY_NAME" >/dev/null 2>&1; then
        echo ""
        warn "$INSTALL_DIR is not on your PATH."
        local rc_file
        rc_file=$(detect_shell_rc)
        if [ -n "$rc_file" ]; then
            info "Add it by running:"
            info "  echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> $rc_file"
            info "Then restart your shell, or run: source $rc_file"
        else
            info "Add this line to your shell rc file:"
            info "  export PATH=\"$INSTALL_DIR:\$PATH\""
        fi
    fi

    if ! command -v tmux >/dev/null 2>&1; then
        echo ""
        info "Note: tmux is required for terminal sessions but is not installed."
        info "Install it with:"
        info "  macOS:         brew install tmux"
        info "  Debian/Ubuntu: sudo apt install tmux"
        info "  Fedora/RHEL:   sudo dnf install tmux"
        info "  Arch:          sudo pacman -S tmux"
    fi

    echo ""
    success "Run 'gato' to get started!"
    info "Docs & Desktop App downloads: https://github.com/${REPO}"
}

main "$@"
