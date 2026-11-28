<h1 align="center">Armada</h1>

<p align="center">
  <strong>Terminal command center for parallel AI coding agents — locally and over SSH.</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-yellow.svg" alt="License: MIT"></a>
</p>

Armada (`armada`, also aliased as `aoe`) runs, monitors, and orchestrates many AI coding agents side by side across branches, worktrees, containers, and remote SSH workstations — with real sidebar brand logos, chat-integrated inline Image/PDF/Video previews over SSH, Fleet Operations, and an optional web dashboard.

## What's in Armada

- **Multi-agent support**: Antigravity, Claude Code, Codex CLI, Gemini CLI, OpenCode, Cursor CLI, Copilot CLI, Mistral Vibe, Pi.dev, Oh My Pi (OMP), Factory Droid, Hermes, Kiro CLI, Qwen Code, and Kimi Code.
- **Chat-integrated Inline Image / PDF / Video Previewer (works over SSH)**:
  - **Click any path right in the chat** (relative, absolute, `~/...`, `file://`, or Markdown link) or click a chip in the auto-detected `📎` media bar at the bottom of the chat pane to open a **side-by-side split** right beside the live chat — keep reading and typing in live-send while inspecting plots, papers, and videos.
  - **PDFs** (`pdftoppm` / `pdfinfo`): click `◀ Pg` / `Pg ▶` or scroll the preview pane to turn pages; expand to Full mode (`⤢ Full` or `f`) for `h`/`l`, `H`/`L` (±5 pages), `g`/`G`.
  - **Videos** (`ffmpeg` / `ffprobe`): scrub frames (`◀ -5s` / `+5s ▶` or scroll) and toggle **3×3 Contact Sheets** (`3x3` / `c`).
  - **Full workspace browser**: press `M` (`Shift+M`) or `Ctrl+V` from the sidebar (or `Ctrl+B m` inside live-send) to browse all workspace media with chat-mentioned files pinned at the top (`★`), fuzzy search (`/`), and refresh (`r`).
- **Real sidebar agent brand logos**: embedded 48×48 transparent PNG logos for Antigravity, Claude, Codex/ChatGPT, Gemini, OpenCode, Copilot, Cursor, Kimi, and Qwen rendered before each chat name via the **Kitty Graphics Protocol**. Auto-detects Ghostty, Kitty, WezTerm, Konsole, **SSH + remote tmux** (`client_termtype`), and `TERM=xterm-256color` via a fast Kitty `a=q` capability probe — with automatic 1-cell Unicode fallback on unsupported terminals (`ARMADA_KITTY_ICONS=0|1` or `AOE_KITTY_ICONS=0|1` to override).
- **Antigravity first-class support**: lifecycle hooks, session resume, `/fork` with automatic native `/rename` sync, and flicker/cursor-drift-free VT live previews.
- **Inactive buffer folder**: press `b` to park or unbuffer a chat into `Inactive` without killing it; chats return automatically when resumed (`B` opens *New Session from Project*).
- **Native chat rename bijection**: renaming or forking a session syncs the native chat title in Claude, Codex, and Antigravity.
- **Kill & crash isolation**: dedicated tmux socket (with automatic fallback to legacy default-socket sessions), exact-match targets, and parent-verified PID-tree teardown so killing or crashing one session never affects other chats.
- **Fleet Operations, Approval Autopilot, Git Worktrees, Diff View, Sandboxing & Web Dashboard** (`armada serve`).
- **SSH file manager (`yazi`)**: if `yazi` is installed, `./install.sh` automatically registers `[tools.yazi]` (`Alt+f` or `;`) with tmux passthrough enabled.

## Installation

Install with one script. On macOS it installs missing build tools (`tmux`, Node.js, Rust) via Homebrew, builds `armada` with the web dashboard, installs `~/.local/bin/armada` (and symlinks `aoe` -> `armada`), and configures `config.toml`:

```bash
git clone git@github.com:jiaxux/agents-of-empire.git
cd agents-of-empire
./install.sh
```

To update later:

```bash
git pull && ./install.sh
```

### Optional dependencies for inline PDF & video previews (including over SSH)

```bash
# macOS
brew install poppler ffmpeg yazi

# Ubuntu / Debian (remote Linux workstation)
sudo apt install poppler-utils ffmpeg
```

> **Seamless upgrade from Agent of Empires (`aoe`)**: Armada automatically creates `~/.armada` (macOS) / `~/.config/armada` (Linux) on fresh installs, and automatically detects and continues using existing `~/.agent-of-empires` / `~/.config/agent-of-empires` data and live tmux sessions without moving or interrupting anything. Both `armada` and `aoe` commands work identically.

## Quick Start

```bash
armada                        # Launch the TUI command center (or `aoe`)
armada add --cmd claude       # Create a session running Claude Code
armada serve                  # Start the web dashboard
```

### Key shortcuts

| Action | Key / Mouse |
| :--- | :--- |
| Preview image/PDF/video from chat | Click any media path in chat or chip in the `📎` bar |
| Toggle docked media split while typing in live-send | `Ctrl+B` then `m` |
| Open full Media Browser | `M` (`Shift+M`) or `Ctrl+V` (sidebar) |
| Toggle Split ↔ Full inside Media Previewer | `f` or click `⤢ Full` / `◫ Split` |
| Open `yazi` file manager | `Alt+f` |
| Park / unpark session to `Inactive` | `b` |
| Exit live-send back to sidebar | `Ctrl+Q` |
| Command palette / Help | `Ctrl+K` / `?` |

## Development

```bash
cargo check                       # Type-check
cargo test                        # Run tests
cargo fmt                         # Format
cargo clippy -- -D warnings       # Lint
cargo build --release --features serve --bin armada
```

Debug builds use an isolated namespace (`~/.armada-dev` / `~/.config/armada-dev`, `aoe_dev_` tmux prefix, port `8081`) so they never collide with your installed release build.

## Acknowledgments & License

Armada is built on and forked from [Agent of Empires](https://github.com/agent-of-empires/agent-of-empires) (`v1.15.0`, MIT License), originally inspired by [agent-deck](https://github.com/asheshgoplani/agent-deck).

MIT License — see [LICENSE](LICENSE) for details.
