#!/usr/bin/env bash
# Build Gato (`gato`) from this checkout and install it.
#
#   ./install.sh                         fast optimized local build (dev-release, ~15-30s incremental)
#   ./install.sh --no-serve              TUI-only build (skips web dashboard & Node/npm)
#   ./install.sh --release               Thin-LTO release build (smaller binary)
#   ./install.sh --dist                  Fat-LTO distribution build (smallest binary, slowest)
#   INSTALL_DIR=~/bin ./install.sh       install somewhere else
#
# Run it again after `git pull` to update. On macOS, missing tools (tmux,
# Node.js, Rust) are installed with Homebrew.
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"
OS="$(uname -s)"
PROFILE="dev-release"
WITH_SERVE=1

step() { printf '\n\033[1;34m==>\033[0m \033[1m%s\033[0m\n' "$*"; }
ok()   { printf '\033[1;32m  ok\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    --release) PROFILE="release" ;;
    --dist|--lto) PROFILE="dist" ;;
    --no-serve|--tui-only) WITH_SERVE=0 ;;
    *) die "unknown option: $1 (try ./install.sh --help)" ;;
  esac
  shift
done

app_dir() {
  local xdg_base="${XDG_CONFIG_HOME:-$HOME/.config}"
  local gato_xdg="$xdg_base/gato"
  local gato_dot="$HOME/.gato"
  if [ "$OS" != Darwin ]; then
    echo "$gato_xdg"
  elif [ -d "$gato_xdg" ]; then
    echo "$gato_xdg"
  elif [ -d "$gato_dot" ]; then
    echo "$gato_dot"
  elif [ -n "${XDG_CONFIG_HOME:-}" ]; then
    echo "$gato_xdg"
  else
    echo "$gato_dot"
  fi
}

migrate_existing_data() {
  local target="$1"
  [ -d "$target" ] && return 0
  local xdg_base="${XDG_CONFIG_HOME:-$HOME/.config}"
  local src=""
  if [ "$OS" != Darwin ]; then
    for candidate in "$xdg_base/armada" "$xdg_base/agent-of-empires"; do
      if [ -d "$candidate" ]; then src="$candidate"; break; fi
    done
  else
    for candidate in "$xdg_base/armada" "$HOME/.armada" "$xdg_base/agent-of-empires" "$HOME/.agent-of-empires"; do
      if [ -d "$candidate" ]; then src="$candidate"; break; fi
    done
  fi
  if [ -n "$src" ]; then
    mkdir -p "$(dirname "$target")"
    cp -a "$src" "$target"
  fi
}

step "Checking tools"
if [ "$OS" = Darwin ] && ! have brew; then
  # A fresh Homebrew install may not be on this shell's PATH yet.
  for b in /opt/homebrew/bin/brew /usr/local/bin/brew; do
    if [ -x "$b" ]; then eval "$("$b" shellenv)"; break; fi
  done
fi

missing=""
have tmux  || missing="$missing tmux"
if [ "$WITH_SERVE" = 1 ]; then
  have npm || missing="$missing node"
fi
have cargo || missing="$missing rust"

if [ -n "$missing" ]; then
  if [ "$OS" = Darwin ]; then
    have brew || die "Homebrew is needed to install:$missing. Get it from https://brew.sh, then run ./install.sh again."
    echo "Installing$missing with Homebrew..."
    # shellcheck disable=SC2086 # word splitting is intended
    brew install $missing
  else
    die "Missing:$missing. Install them with your package manager (Rust from https://rustup.rs), then run ./install.sh again."
  fi
fi
if [ "$WITH_SERVE" = 1 ]; then
  # `have npm` only proves the file exists. A Homebrew node whose shared
  # libraries were upgraded underneath it (llhttp, icu4c) is present but
  # can't start, and `npm ci` would otherwise fail minutes into the Rust build.
  node_version="$(node --version 2>&1)" \
    || die "node is installed but won't run: ${node_version}. Reinstall it (brew upgrade node, or your package manager), then run ./install.sh again."
  ok "$(tmux -V), node $node_version, $(cargo --version | cut -d' ' -f1-2)"
else
  ok "$(tmux -V), $(cargo --version | cut -d' ' -f1-2) (TUI-only)"
fi

# aws-lc-sys (the TLS library behind reqwest and rustls) refuses GCC 9.x and
# 10.1: they miscompile memcmp at -O3 (https://gcc.gnu.org/bugzilla/show_bug.cgi?id=95189).
# Ubuntu 20.04 still ships GCC 9.4 as `cc`. Run the same probe aws-lc-sys runs
# and, if it fails, build with a newer compiler that is already installed.
memcmp_ok() {
  local dir rc=1
  dir="$(mktemp -d)"
  printf '%s\n' '#include <stdio.h>' '#include <string.h>' \
    'int main(void) { char a[] = "\0abc"; int r = memcmp(a, "\0\0\0\0", 4); printf("%d\n", r); return r == 0; }' \
    > "$dir/probe.c"
  if "$1" -O3 -o "$dir/probe" "$dir/probe.c" 2>/dev/null && "$dir/probe" >/dev/null; then rc=0; fi
  rm -rf "$dir"
  return $rc
}

if [ "$OS" != Darwin ]; then
  have "${CC:-cc}" || die "No C compiler found. Install one (e.g. sudo apt install build-essential), then run ./install.sh again."
  if ! memcmp_ok "${CC:-cc}"; then
    for c in gcc-15 gcc-14 gcc-13 gcc-12 gcc-11 gcc-10 clang; do
      have "$c" && memcmp_ok "$c" || continue
      export CC="$c"
      case "$c" in
        gcc-*) have "g++-${c#gcc-}" && export CXX="g++-${c#gcc-}" ;;
        clang) have clang++ && export CXX=clang++ ;;
      esac
      break
    done
    [ -n "${CC:-}" ] && memcmp_ok "$CC" \
      || die "$(${CC:-cc} --version | head -1) miscompiles memcmp (GCC bug 95189), so the TLS library won't build with it. Install a newer compiler (e.g. sudo apt install gcc-11, or clang) and run ./install.sh again, or pick one explicitly: CC=gcc-11 ./install.sh"
    ok "building with CC=$CC (the default C compiler has GCC bug 95189)"
  fi
fi

# Homebrew on Linux ships its own glibc, and its `ld` and `pkg-config` come
# first on PATH. pkg-config then hands cargo Homebrew's libgit2 and liblzma,
# built for that newer glibc, and linking them into a binary that runs on the
# system glibc fails with `undefined reference to ...@GLIBC_2.34`. For the
# build, point pkg-config at the system .pc files (the PKG_CONFIG* variables,
# unlike PATH, also make cargo redo cached *-sys probes) and shadow just the
# binutils with the system ones; node, npm, cargo, and rustc keep resolving as
# they do now (Homebrew's are fine, they only run).
build_path="$PATH"
if [ "$OS" != Darwin ] && have brew && [ -x /usr/bin/pkg-config ]; then
  export PKG_CONFIG=/usr/bin/pkg-config
  PKG_CONFIG_LIBDIR="$(/usr/bin/pkg-config --variable pc_path pkg-config)"
  export PKG_CONFIG_LIBDIR
  sysbin="$(mktemp -d)"
  trap 'rm -rf "$sysbin"' EXIT
  for t in ld ar ranlib nm objcopy strip; do
    [ -x "/usr/bin/$t" ] && ln -s "/usr/bin/$t" "$sysbin/$t"
  done
  build_path="$sysbin:$PATH"
  ok "linking with the system binutils and pkg-config, not Homebrew's"
fi

# On Linux, automatically use mold or lld if installed for 3-5x faster linking.
link_rustflags="${RUSTFLAGS:-}"
if [ "$OS" != Darwin ] && [ -z "$link_rustflags" ]; then
  if have mold; then
    link_rustflags="-C link-arg=-fuse-ld=mold"
    ok "using mold linker for faster links"
  elif have lld || have ld.lld; then
    link_rustflags="-C link-arg=-fuse-ld=lld"
    ok "using lld linker for faster links"
  fi
fi

cargo_args=(build --profile "$PROFILE" --locked --bin gato)
if [ "$WITH_SERVE" = 1 ]; then
  cargo_args+=(--features serve)
fi
step "Building gato (profile: $PROFILE; first build compiles deps, incremental rebuilds take ~15-30s)"
cd "$REPO_DIR"
if [ -n "$link_rustflags" ]; then
  PATH="$build_path" RUSTFLAGS="$link_rustflags" cargo "${cargo_args[@]}"
else
  PATH="$build_path" cargo "${cargo_args[@]}"
fi

step "Installing to $INSTALL_DIR"
mkdir -p "$INSTALL_DIR" 2>/dev/null || true
[ -w "$INSTALL_DIR" ] || die "Can't write to $INSTALL_DIR. Pick another folder, e.g. INSTALL_DIR=~/bin ./install.sh"
# Copy, then rename into place: a running gato keeps its old inode, and
# macOS never sees a half-written binary.
tmp="$INSTALL_DIR/.gato.tmp.$$"
cp "target/$PROFILE/gato" "$tmp"
chmod 755 "$tmp"
mv -f "$tmp" "$INSTALL_DIR/gato"
ok "$("$INSTALL_DIR/gato" --version) at $INSTALL_DIR/gato"

# Updates come from `git pull && ./install.sh`.
step "Configuring gato"
GATO_DIR="$(app_dir)"
migrate_existing_data "$GATO_DIR"
cfg="$GATO_DIR/config.toml"
if [ ! -f "$cfg" ]; then
  mkdir -p "$(dirname "$cfg")"
  (umask 077; printf '[updates]\nupdate_check_mode = "off"\n' > "$cfg")
  ok "created $cfg"
elif grep -q '^[[:space:]]*update_check_mode' "$cfg"; then
  ok "kept your existing update_check_mode in $cfg"
elif grep -q '^\[updates\][[:space:]]*$' "$cfg"; then
  updated="$(awk '{ print } /^\[updates\][[:space:]]*$/ { print "update_check_mode = \"off\"" }' "$cfg")"
  printf '%s\n' "$updated" > "$cfg"
  ok "updated $cfg"
else
  printf '\n[updates]\nupdate_check_mode = "off"\n' >> "$cfg"
  ok "updated $cfg"
fi

# Wire up yazi as a persistent tool session (Alt+f / `;`) when installed, so
# file browsing with Kitty Graphics previews works out of the box locally and over SSH.
if have yazi; then
  if ! grep -q '^\[tools\.yazi\][[:space:]]*$' "$cfg" 2>/dev/null; then
    printf '\n[tools.yazi]\ncommand = "yazi"\nhotkey = "Alt+f"\n' >> "$cfg"
    ok "added [tools.yazi] (Alt+f) to $cfg"
  else
    ok "kept existing [tools.yazi] in $cfg"
  fi
fi

# Install bundled Gato skills (gato-media, gato-chat, etc.) into ~/.agents/skills
# and each detected AI coding agent's skills directory.
for skill_src in "$REPO_DIR"/skills/*/SKILL.md; do
  [ -f "$skill_src" ] || continue
  skill_name="$(basename "$(dirname "$skill_src")")"
  mkdir -p "$HOME/.agents/skills/$skill_name"
  cp "$skill_src" "$HOME/.agents/skills/$skill_name/SKILL.md"
  ok "installed $skill_name skill to $HOME/.agents/skills/$skill_name/SKILL.md"
  for agent_dir in \
    "$HOME/.claude" \
    "$HOME/.codex" \
    "$HOME/.gemini/config" \
    "$HOME/.gemini" \
    "$HOME/.config/opencode"; do
    if [ -d "$agent_dir" ]; then
      mkdir -p "$agent_dir/skills/$skill_name"
      cp "$skill_src" "$agent_dir/skills/$skill_name/SKILL.md"
      ok "installed $skill_name skill to $agent_dir/skills/$skill_name/SKILL.md"
    fi
  done
done

new_shell=0
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    line="export PATH=\"$INSTALL_DIR:\$PATH\""
    case "${SHELL##*/}" in
      zsh) rc="$HOME/.zshrc" ;;
      bash) if [ "$OS" = Darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
      *) rc="" ;;
    esac
    if [ -n "$rc" ]; then
      grep -qsF "$line" "$rc" || printf '\n# Added by gato install.sh\n%s\n' "$line" >> "$rc"
      ok "added $INSTALL_DIR to PATH in $rc"
      new_shell=1
    else
      warn "add $INSTALL_DIR to your PATH: $line"
    fi
    ;;
esac

other_gato="$(command -v gato 2>/dev/null || true)"
if [ -n "$other_gato" ] && [ "$other_gato" != "$INSTALL_DIR/gato" ]; then
  warn "another gato at $other_gato comes first on your PATH."
fi

if [ -f "$GATO_DIR/serve.pid" ]; then
  warn "the web dashboard is still running the old version. Restart it: gato serve --stop, then start it again."
fi

step "Done"
if [ "$new_shell" = 1 ]; then
  echo "Open a new terminal window first, so it picks up the new PATH."
fi
cat <<'EOF'
  gato           open the terminal command center
  gato serve     start the web dashboard
  ./install.sh   run again after `git pull` to update
EOF
if ! have pdftoppm || ! have ffmpeg; then
  if [ "$OS" = Darwin ]; then
    echo "  Tip: install poppler and ffmpeg (brew install poppler ffmpeg) for inline PDF & video previews."
  else
    echo "  Tip: install poppler-utils and ffmpeg (sudo apt install poppler-utils ffmpeg) for inline SSH PDF & video previews."
  fi
fi
if ! have yazi; then
  echo "  Tip: install yazi and re-run ./install.sh to enable the Alt+f file manager."
fi
