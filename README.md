<p align="center">
  <img src="assets/logo.png" alt="Gato" width="128">
</p>

<h1 align="center">Gato</h1>

<p align="center">
  <strong>Terminal command center for parallel AI coding agents — locally and over SSH.</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-E6C384.svg?style=flat-square" alt="License: MIT"></a>
</p>

---

**Gato** (`gato`, also aliased as `aoe`) runs, monitors, and orchestrates parallel AI coding agents across branches, git worktrees, containers, and remote SSH workstations — pairing a modern **Kanagawa**-native TUI and **Kitty Graphics** visuals with chat-integrated inline Image, PDF, and Video previews, Fleet Operations, and an optional web dashboard.

## Highlights

### Multi-Agent Parallel Command Center
Run and supervise side-by-side sessions across **Antigravity**, **Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, **Cursor CLI**, **Copilot CLI**, **Mistral Vibe**, **Pi.dev**, **Oh My Pi (OMP)**, **Factory Droid**, **Hermes**, **Kiro CLI**, **Qwen Code**, and **Kimi Code** — with Antigravity first-class lifecycle hooks, session resume, `/fork` with native `/rename` sync, and flicker-free VT live previews.

### Kanagawa-Native Modern TUI & Kitty Graphics
- **Dual-tone Kanagawa Ink aesthetic**: rounded panes, elevated surface hierarchy (`sumiInk` / `fujiWhite` / `crystalBlue` / `waveAqua` / `carpYellow` / `sakuraPink` / `oniViolet`), subtle top command bar with live workspace status counts, and a clickable keycap status bar.
- **Kitty Graphics crests & crisp sidebar brand logos**: minimalist Japanese *kamon* Gato crests alongside slightly inset 48×48 transparent PNG brand logos for Antigravity, Claude, Codex/ChatGPT, Gemini, OpenCode, Copilot, Cursor, Kimi, and Qwen.
- **Zero-config SSH & tmux detection**: automatically probes Kitty Graphics support across Ghostty, Kitty, WezTerm, Konsole, **SSH + remote tmux** (`client_termtype`), and `TERM=xterm-256color` via a fast `a=q` capability probe, falling back cleanly to Unicode glyphs on unsupported terminals. Override any time with `GATO_KITTY_ICONS=0|1` (or legacy `ARMADA_KITTY_ICONS` / `AOE_KITTY_ICONS`).

### Chat-Integrated Inline Image / PDF / Video Previewer (over SSH)
Inspect plots, screenshots, papers, and recordings right beside your live agent stream without leaving the terminal:
- **Click any path directly in chat** (relative, absolute, `~/...`, `file://`, or Markdown link) to dock a **side-by-side media split** while continuing to read and type in live-send.
- **Live-send toggle & workspace browser**: press `Ctrl+B m` inside live-send to toggle the docked preview, or press `M` (`Shift+M`) / `Ctrl+V` from the sidebar to browse all workspace media with chat-mentioned files pinned at the top (`★`), fuzzy search (`/`), and refresh (`r`).
- **PDFs** (`pdftoppm` / `pdfinfo`): page through documents with `◀ Pg` / `Pg ▶` or mouse scroll, or expand to Full view (`f` / `⤢ Full`) for `h`/`l`, `H`/`L` (±5 pages), and `g`/`G`.
- **Videos** (`ffmpeg` / `ffprobe`): scrub frames (`◀ -5s` / `+5s ▶` or scroll) and toggle **3×3 contact sheets** (`c` / `3x3`).

### Isolation, Organization & Remote Access
- **Git Worktrees & Diff View**: spin up parallel feature branches in isolated worktrees and inspect diffs inline.
- **Inactive buffer (`b`)**: park or unbuffer chats into `Inactive` without killing them; chats automatically return to active view when resumed (`B` opens *New Session from Project*).
- **Native rename bijection**: renaming or forking a session keeps native chat titles in sync across Claude, Codex, and Antigravity.
- **Kill & crash isolation**: dedicated tmux socket (with automatic fallback to legacy default-socket sessions), exact-match targets, and parent-verified PID-tree teardown so killing or crashing one session never disrupts sibling chats.
- **Fleet Operations, Approval Autopilot & Sandboxing**: coordinate attention, approvals, and container isolation across active sessions.
- **SSH file manager (`yazi`)**: when `yazi` is installed, `./install.sh` automatically configures `[tools.yazi]` (`Alt+f` or `;`) with tmux Kitty Graphics passthrough enabled.
- **Web Dashboard (`gato serve`)**: optional browser & mobile dashboard with live terminal streaming and structured views.

---

## Installation

One command builds and installs `gato` to `~/.local/bin/gato`, symlinks `aoe -> gato`, disables upstream auto-update banners, and registers `yazi` if present. On macOS, missing build prerequisites (`tmux`, Node.js, Rust) are installed automatically via Homebrew.

```bash
git clone git@github.com:jiaxux/agents-of-empire.git
cd agents-of-empire
./install.sh
```

### Build & Install Options

| Command | Description |
| :--- | :--- |
| `./install.sh` | Fast optimized local build (`dev-release` profile, ~15–30s incremental) with Web Dashboard |
| `./install.sh --no-serve` | Lean TUI-only build (skips web dashboard & Node/npm) |
| `./install.sh --release` | Thin-LTO release build (smaller binary) |
| `./install.sh --dist` | Fat-LTO distribution build (smallest binary, slowest) |
| `INSTALL_DIR=~/bin ./install.sh` | Install to a custom directory |

To update an existing checkout:

```bash
git pull && ./install.sh
```

### Optional Media & File Manager Dependencies

For inline PDF paging, video frame scrubbing / contact sheets, and the `Alt+f` file browser (locally and on remote SSH hosts):

```bash
# macOS
brew install poppler ffmpeg yazi

# Ubuntu / Debian
sudo apt install poppler-utils ffmpeg
```

> **Seamless compatibility (`gato` / `armada` / `aoe`)**: Fresh installs use `~/.gato` (macOS) or `~/.config/gato` (Linux). Existing installs are detected automatically in precedence order **`gato` → `armada` → `agent-of-empires`** without moving files or interrupting live tmux sessions, and `aoe` is symlinked to `gato` so existing scripts and habits continue working unchanged.

---

## Quick Start

```bash
gato                    # Open the terminal command center (also `aoe`)
gato add --cmd claude   # Create a new Claude Code session
gato serve              # Start the optional web dashboard
```

### Keybindings & Mouse

| Action | Key / Mouse |
| :--- | :--- |
| Preview image / PDF / video from chat | Click any file path or Markdown link in the chat |
| Toggle docked media split while typing | `Ctrl+B` then `m` (in live-send) |
| Open full workspace Media Browser | `M` (`Shift+M`) or `Ctrl+V` (from sidebar) |
| Toggle Split ↔ Full inside Media Previewer | `f` or click `⤢ Full` / `◫ Split` |
| Page PDF / scrub video in Media Previewer | Mouse scroll, `◀` / `▶` controls, or `h`/`l` (`H`/`L`, `g`/`G`) |
| Toggle 3×3 video contact sheet | `c` or click `3x3` |
| Open `yazi` file manager | `Alt+f` |
| Park / unpark session in `Inactive` | `b` |
| New session / New from project | `n` / `B` |
| Enter live-send / Attach tmux | `Enter` / `Tab` |
| Exit live-send back to sidebar | `Ctrl+Q` |
| Command palette / Full keyboard help | `Ctrl+K` / `?` |

---

## Development

```bash
cargo check                                                    # Type-check
cargo test                                                     # Run test suite
cargo fmt --all                                                # Format
cargo clippy -- -D warnings                                    # Lint
cargo build --profile dev-release --features serve --bin gato  # Fast optimized build
cargo build --release --features serve --bin gato              # Thin-LTO release build
```

Debug builds use an isolated namespace (`~/.gato-dev` / `~/.config/gato-dev`, `aoe_dev_` tmux prefix, port `8081`) so development runs never collide with your installed release state.

---

## Acknowledgments & License

Gato is forked from and built upon [Agent of Empires](https://github.com/agent-of-empires/agent-of-empires) (`v1.15.0`, MIT License), originally inspired by [agent-deck](https://github.com/asheshgoplani/agent-deck).

Released under the [MIT License](LICENSE).
