<p align="center">
  <img src="assets/logo.png" alt="Gato — Wizard Rico" width="160">
</p>

<h1 align="center">Gato</h1>

<p align="center">
  <strong>Wizard Rico's command center for your fleet of AI coding agents — in one calm Kanagawa terminal, locally or over SSH.</strong>
</p>

<p align="center">
  <a href="https://github.com/jiaxux/gato/stargazers"><img src="https://img.shields.io/github/stars/jiaxux/gato?style=flat-square&labelColor=1F1F28&color=E6C384&logo=github&logoColor=DCD7BA" alt="GitHub Stars"></a>
  <a href="https://github.com/jiaxux/gato/commits/main"><img src="https://img.shields.io/github/last-commit/jiaxux/gato?style=flat-square&labelColor=1F1F28&color=7AA89F" alt="Last Commit"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-E6C384?style=flat-square&labelColor=1F1F28" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-native%20TUI-E6C384?style=flat-square&labelColor=1F1F28&logo=rust&logoColor=E6C384" alt="Rust">
  <img src="https://img.shields.io/badge/Lua%205.4-init.lua-7E9CD8?style=flat-square&labelColor=1F1F28&logo=lua&logoColor=7E9CD8" alt="Lua 5.4">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Kitty%20Graphics-Ghostty%20%2F%20Kitty%20%2F%20WezTerm-957FB8?style=flat-square&labelColor=1F1F28" alt="Kitty Graphics — Ghostty / Kitty / WezTerm">
  <img src="https://img.shields.io/badge/Kanagawa%20Wave-TUI-D27E99?style=flat-square&labelColor=1F1F28" alt="Kanagawa Wave">
  <img src="https://img.shields.io/badge/SSH%20Ready-PDF%20%2F%20Image%20%2F%20Video-7AA89F?style=flat-square&labelColor=1F1F28" alt="SSH Ready">
  <img src="https://img.shields.io/badge/Platform-macOS%20%26%20Linux-98BB6C?style=flat-square&labelColor=1F1F28" alt="macOS & Linux">
  <img src="https://img.shields.io/badge/Mobile%20PWA-Tailscale%20%2F%20iPhone-FFA066?style=flat-square&labelColor=1F1F28" alt="iPhone PWA over Tailscale">
  <img src="https://img.shields.io/badge/Multiplexer-tmux-7AA89F?style=flat-square&labelColor=1F1F28&logo=tmux&logoColor=7AA89F" alt="tmux">
</p>

<p align="center">
  <sub><strong>Supported Agents:</strong></sub><br>
  <img src="https://img.shields.io/badge/Antigravity-7E9CD8?style=flat-square" alt="Antigravity">
  <img src="https://img.shields.io/badge/Claude%20Code-FFA066?style=flat-square" alt="Claude Code">
  <img src="https://img.shields.io/badge/Codex-7AA89F?style=flat-square" alt="Codex">
  <img src="https://img.shields.io/badge/Gemini-957FB8?style=flat-square" alt="Gemini">
  <img src="https://img.shields.io/badge/OpenCode-98BB6C?style=flat-square" alt="OpenCode">
  <img src="https://img.shields.io/badge/Cursor-E6C384?style=flat-square" alt="Cursor">
  <img src="https://img.shields.io/badge/Copilot-7E9CD8?style=flat-square" alt="Copilot">
  <img src="https://img.shields.io/badge/Kimi-D27E99?style=flat-square" alt="Kimi">
  <img src="https://img.shields.io/badge/Qwen-957FB8?style=flat-square" alt="Qwen">
</p>

---

Running one AI coding agent in a terminal tab is easy. Running **five** across branches, git worktrees, and a remote GPU box over SSH? That's how tabs multiply like gremlins at midnight.

**Gato** (`gato`) puts **Wizard Rico** at the helm: a razor-sharp, full-height **Kanagawa Wave** terminal command center that launches, monitors, and orchestrates parallel AI agents side by side — complete with real **Kitty Graphics** brand logos, clickable inline **Image / PDF / Video** previews right over SSH, and **Neovim-style `init.lua`** configuration.

---

## 1. Command a Fleet of Agents

<p align="center">
  <img src="assets/demos/dashboard-kanagawa.gif" alt="Gato Kanagawa Wave multi-agent dashboard demo" width="880">
</p>

Stop tab-hunting. Watch your whole fleet breathe in one zero-clutter, full-height **Kanagawa Wave** TUI — no noisy top bars, no wasted chrome, just dual-tone rounded panes (`#16161D` / `#1F1F28`), a glowing `▎` focus rail, live pulsing status indicators, and flicker-free VT previews.

- **Bring every agent you love**: first-class support for **Antigravity**, **Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, **Cursor CLI**, and **Copilot CLI** — plus Mistral Vibe, Pi.dev, Oh My Pi (OMP), Factory Droid, Hermes, Kiro CLI, Qwen Code, and Kimi Code.
- **Real Kitty Graphics brand logos**: crisp 48×48 transparent PNG logos rendered directly in the sidebar on Ghostty, Kitty, WezTerm, Konsole, and remote SSH + tmux sessions — with clean Unicode fallbacks everywhere else.
- **First-class Antigravity lifecycle hooks**: session resume, `/fork`, approval cues, and instant live-send switching (`Enter` to type straight into an agent, `Ctrl+Q` to hop back to the fleet).

---

## 2. Click Any Image, PDF, or Video — Even Over SSH

<p align="center">
  <img src="assets/demos/chat-media-split.gif" alt="Gato clickable SSH chat media split preview demo" width="880">
</p>

Your agent on a remote A100 server just printed `figures/loss.png`, `paper.pdf`, and `demos/rollout.mp4`. Normally you'd `scp` three files to your laptop and lose your train of thought. With Gato, **just click the path right inside the chat**.

- **Side-by-side split beside live-send**: clicking any file path or Markdown link (`relative`, `/absolute`, `~/...`, `file://`) docks a crisp Kitty Graphics preview right next to your active chat — keep reading and typing without breaking flow.
- **Instant toggles & workspace Media Browser**: press `Ctrl+B m` inside live-send to toggle the docked split, or hit `M` (`Shift+M`) / `Ctrl+V` from the sidebar to browse every image, PDF, and video in the workspace (with chat-mentioned files pinned at the top with `★`, fuzzy search `/`, and refresh `r`).
- **PDF page-turning & video scrubbing**: turn PDF pages via `pdftoppm` (`◀ Pg` / `Pg ▶`, scroll wheel, or `f` for Full view with `h`/`l`, `H`/`L` ±5 pages, `g`/`G`), scrub video frames via `ffmpeg`, and toggle **3×3 video contact sheets** (`c`).
- **Zero-config SSH + remote tmux detection**: automatically probes Kitty Graphics support across local terminals and remote tmux (`client_termtype` + fast `a=q` probe). Override anytime with `GATO_KITTY_ICONS=0|1`.
- **Auto-installed `gato-media` agent skill**: `./install.sh` automatically installs [`skills/gato-media/SKILL.md`](skills/gato-media/SKILL.md) into `~/.agents/skills`, `~/.claude/skills`, and `~/.codex/skills` so your agents always print clean, clickable image, PDF, and video paths directly in chat.

---

## 3. Minimalist Craft, Zero Chaos

<p align="center">
  <img src="assets/demos/wizard-rico-hero.gif" alt="Gato Wizard Rico hero artwork and Inactive buffer demo" width="880">
</p>

Power tools shouldn't feel stressful. Gato keeps your workspace calm, isolated, and reversible — watched over by our 2D **Wizard Rico × Great Wave** Kitty hero banner whenever a pane rests or parks.

- **Inactive buffer (`b`)**: done with a chat for now, not forever? Press `b` to park it neatly into `Inactive` without killing tmux or cluttering active work; resume it anytime (`Enter`) and it glides right back to active view (`B` opens *New Session from Project*).
- **Native rename bijection**: rename or `/fork` a session in Gato and native chat titles stay in sync across Antigravity, Claude, and Codex.
- **Bulletproof kill & crash isolation**: dedicated tmux socket, exact-match targets, and parent-verified PID-tree teardown mean killing or crashing one runaway agent never touches its siblings.
- **Git worktrees & inline diff view**: spin up parallel feature branches in isolated worktrees so agents never step on each other's files.
- **Built-in `yazi` over SSH (`Alt+f`)**: when `yazi` is installed, `./install.sh` auto-wires `[tools.yazi]` with tmux Kitty Graphics passthrough enabled.
- **Optional Web Dashboard (`gato serve`)**: check in on your fleet from a browser or phone with live terminal streaming.

---

## 4. Configure Everything in Lua (Neovim-Style)

<p align="center">
  <img src="assets/demos/init-lua-live.gif" alt="Gato Neovim-style init.lua live reload demo" width="880">
</p>

Tired of fighting static config files across macOS, Linux, and remote SSH hosts? Gato embeds **Lua 5.4** so you can script your setup in `~/.gato/init.lua` (macOS) or `~/.config/gato/init.lua` (Linux), split modules into `~/.gato/lua/`, and watch changes hot-reload live — while `config.toml` stays as a zero-drama fallback.

```lua
-- ~/.gato/init.lua
local gato = require("gato")

-- Split large setups into modules under ~/.gato/lua/
local my_tools = require("tools") -- loads ~/.gato/lua/tools.lua

gato.setup({
  theme = {
    name = "kanagawa-wave",
    -- Automatically downsample to xterm-256 on mosh transports
    color_mode = gato.env("MOSH_CONNECTION") and "palette" or "truecolor",
    -- Per-token hex overrides (hot-reloads live!)
    colors = {
      accent = "#7AA89F",
      background = "#1F1F28",
    },
  },

  session = {
    strict_hotkeys = false,
    -- Automatically show host diagnostics strip when connected over SSH
    show_diagnostics_pane = gato.is_ssh(),
  },

  keys = {
    media_preview = "M",
    diff = "D",
  },

  tools = my_tools or {
    yazi = { command = "yazi", hotkey = "Alt+f" },
    lazygit = { command = "lazygit", hotkey = "Alt+g" },
  },
})
```

**Built-in `require("gato")` helpers**: `gato.setup(opts)` · `gato.is_ssh()` · `gato.os()` · `gato.hostname()` · `gato.env(name, default)` · `gato.config_dir()`. Syntax or runtime errors in `init.lua` never crash Gato — you get a clear warning and clean fallback to `config.toml`.

---

## 5. Control Your Fleet from iPhone over Tailscale

Step away from your desk without losing touch with your agents. `gato serve --remote` turns your Mac or Linux workstation into a private, mobile-first **PWA** with automatic **Tailscale Funnel** detection (stable `https://<machine>.ts.net` URL) or Cloudflare Tunnel fallback:

```bash
# Auto-detects Tailscale (stable .ts.net HTTPS URL), prints QR code, and stays running
gato serve --remote --passphrase "your-secret" --daemon

# Or supply the passphrase via environment variable instead of CLI history
AOE_SERVE_PASSPHRASE="your-secret" gato serve --remote --daemon
```

- **Install like a native iPhone app**: open the `.ts.net` URL in Safari on iOS and tap **Share → Add to Home Screen** — launches full-screen with Wizard Rico's app icon, Kanban/fleet view, live terminal + chat input, diffs, and Web Push notifications when an agent finishes or waits for approval.
- **Survives restarts**: because Tailscale gives your machine a permanent `.ts.net` hostname, your pinned iPhone app keeps working seamlessly after `gato serve --restart`.

---

## Quick Install

One command builds and installs `gato` to `~/.local/bin/gato`, initializes your config directory, and wires up `yazi` if present. On macOS, missing prerequisites (`tmux`, Node.js, Rust) are installed automatically via Homebrew.

```bash
git clone git@github.com:jiaxux/gato.git
cd gato
./install.sh
```

| Command | What it does |
| :--- | :--- |
| `./install.sh` | Fast optimized local build (`dev-release`, ~15–30s incremental) with Web Dashboard |
| `./install.sh --no-serve` | Lean TUI-only build (skips web dashboard & Node/npm) |
| `./install.sh --release` | Thin-LTO release build (smaller binary) |
| `./install.sh --dist` | Fat-LTO distribution build (smallest binary) |
| `INSTALL_DIR=~/bin ./install.sh` | Install into a custom directory |

Update anytime with `git pull && ./install.sh`.

### Optional Media & File Manager Extras

For inline PDF paging, video frame scrubbing / 3×3 contact sheets, and `Alt+f` file browsing (locally and on remote SSH hosts):

```bash
# macOS
brew install poppler ffmpeg yazi

# Ubuntu / Debian
sudo apt install poppler-utils ffmpeg
```

### Launch

```bash
gato                    # Open the Kanagawa command center
gato add --cmd claude   # Spin up a new Claude Code session
gato serve              # Start the local Web Dashboard
```

### Control from iPhone over Tailscale (Installable PWA)

Gato ships with a mobile-ready **Progressive Web App** (full-screen iOS Home Screen app with the Wizard Rico icon, live terminal control, approvals, diffs, and push notifications) that works over **Tailscale**:

```bash
# Option 1 — Private tailnet only (recommended: stays inside your Tailscale network)
gato serve --host 0.0.0.0 --passphrase "your-secret" --daemon
# Then on your iPhone (with Tailscale connected), open http://<your-mac-tailscale-ip>:8080

# Option 2 — Automatic HTTPS via Tailscale Funnel (stable https://<host>.ts.net URL)
gato serve --remote --passphrase "your-secret" --daemon
```

On iPhone Safari, tap **Share → Add to Home Screen** — Gato installs as a standalone app with live agent control and notifications from anywhere.

---

## Keybindings & Mouse

| Action | Key / Mouse |
| :--- | :--- |
| Preview image / PDF / video from chat | **Click** any file path or Markdown link in chat |
| Toggle docked media split while typing | `Ctrl+B` then `m` (in live-send) |
| Open full workspace Media Browser | `M` (`Shift+M`) or `Ctrl+V` |
| Toggle Split ↔ Full inside Media Previewer | `f` or click `↗ Full` / `◫ Split` |
| Turn PDF pages / scrub video frames | Scroll wheel, `◀` / `▶`, or `h`/`l` (`H`/`L`, `g`/`G`) |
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

Debug builds run in an isolated dev namespace (`~/.gato-dev` / `~/.config/gato-dev`, port `8081`) so hacking on Gato never touches your live sessions.

---

## Credits & License

Gato is lovingly built upon [Agent of Empires (AoE)](https://github.com/agent-of-empires/agent-of-empires) — huge thanks to the original creators and contributors for laying such a solid foundation.

Released under the [MIT License](LICENSE).
