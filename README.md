<div align="center">

<a href="#1-command-a-fleet-of-agents">
  <img src="assets/logo.png" alt="Gato — Good Agents Orchestrator (Wizard Rico)" width="172">
</a>

<h1>Gato</h1>

<p>
  <img src="assets/gato-subtitle.svg" alt="Good AgenTs Orchestrator" height="36">
</p>

<p><em>Wizard Rico's Kanagawa Command Center for Parallel AI Coding Agents</em></p>

<p>
  Orchestrate <strong>Antigravity</strong>, <strong>Claude Code</strong>, <strong>Codex</strong>, <strong>Gemini</strong> &amp; friends side by side in one calm 60fps terminal —<br>
  with native <strong>Kitty Graphics</strong>, clickable <strong>SSH Image / PDF / Video</strong> splits, <strong>Lua 5.4</strong> hot-reload, and a <strong>120Hz iPhone PWA</strong>.
</p>

<p>
  <a href="#quick-install"><strong>⚡ Quick Install</strong></a> &nbsp;·&nbsp;
  <a href="#1-command-a-fleet-of-agents"><strong>🎬 Live Demos</strong></a> &nbsp;·&nbsp;
  <a href="#2-click-any-image-pdf-or-video--even-over-ssh"><strong>🖼️ SSH Media</strong></a> &nbsp;·&nbsp;
  <a href="#4-configure-everything-in-lua-neovim-style"><strong>🌙 Lua Config</strong></a> &nbsp;·&nbsp;
  <a href="#5-control-your-fleet-from-iphone-over-tailscale"><strong>📱 iPhone PWA</strong></a> &nbsp;·&nbsp;
  <a href="#6-let-your-agents-chat-with-each-other"><strong>💬 Agent Chat</strong></a> &nbsp;·&nbsp;
  <a href="#keybindings--mouse"><strong>⌨️ Keybindings</strong></a>
</p>

<br>

<p>
  <a href="https://github.com/jiaxux/gato/stargazers"><img src="https://img.shields.io/github/stars/jiaxux/gato?style=for-the-badge&labelColor=16161D&color=E6C384&logo=github&logoColor=DCD7BA" alt="GitHub Stars"></a>
  <a href="https://github.com/jiaxux/gato/commits/main"><img src="https://img.shields.io/github/last-commit/jiaxux/gato?style=for-the-badge&labelColor=16161D&color=7AA89F&logo=git&logoColor=7AA89F" alt="Last Commit"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-98BB6C?style=for-the-badge&labelColor=16161D&logo=opensourceinitiative&logoColor=98BB6C" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-Native%20TUI-FFA066?style=for-the-badge&labelColor=16161D&logo=rust&logoColor=FFA066" alt="Rust Native TUI">
  <img src="https://img.shields.io/badge/Lua%205.4-init.lua-7E9CD8?style=for-the-badge&labelColor=16161D&logo=lua&logoColor=7E9CD8" alt="Lua 5.4 init.lua">
</p>

<br>

<a href="#1-command-a-fleet-of-agents">
  <img src="assets/readme-fleet.png" alt="Gato — Core Capabilities and Supported AI Agent Fleet (Antigravity, Claude Code, Codex, Gemini, OpenCode, Cursor, Copilot, Kimi, Qwen)" width="880">
</a>

</div>

---

Running one AI coding agent in a terminal tab is easy. Running **five** across branches, git worktrees, and a remote GPU box over SSH? That's how tabs multiply like gremlins at midnight.

**Gato** (**G**ood **A**gen**T**s **O**rchestrator, `gato`) puts **Wizard Rico** at the helm: a razor-sharp, full-height **Kanagawa Wave** terminal command center that launches, monitors, and orchestrates parallel AI agents side by side — complete with real **Kitty Graphics** brand logos, clickable inline **Image / PDF / Video** previews right over SSH, **Neovim-style `init.lua`** configuration, and a 120Hz **iPhone PWA** over Tailscale.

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
- **Auto-installed `gato-media` agent skill**: `./install.sh` automatically installs [`skills/gato-media/SKILL.md`](skills/gato-media/SKILL.md) into `~/.agents/skills` (plus detected Claude, Codex, Gemini, and OpenCode skill directories) so your agents always print clean, clickable image, PDF, and video paths directly in chat.

---

## 3. Minimalist Craft, Zero Chaos

<p align="center">
  <img src="assets/demos/wizard-rico-hero.gif" alt="Gato Wizard Rico hero artwork and Inactive buffer demo" width="880">
</p>

Power tools shouldn't feel stressful. Gato keeps your workspace calm, isolated, and reversible — watched over by our 2D **Wizard Rico × Great Wave** Kitty hero banner whenever a pane rests or parks.

- **Inactive buffer (`b`)**: done with a chat for now, not forever? Press `b` to park it neatly into `Inactive` without killing tmux or cluttering active work; resume it anytime (`Enter`) and it glides right back to active view (`B` opens *New Session from Project*).
- **Native rename bijection**: rename or `/fork` a session in Gato and native chat titles stay in sync across Antigravity, Claude, and Codex.
- **Bulletproof kill & crash isolation**: dedicated socket, exact-match targets, and parent-verified PID-tree teardown mean killing or crashing one runaway agent never touches its siblings.
- **Persistent native mux (`gato __muxd`) or `tmux`**: sessions stay alive in the background even when you quit Gato, with zero `tmux` dependency by default — or opt into `tmux` (`GATO_MUX=tmux`) if you want `tmux`'s upgrade longevity, copy-mode/splits, or remote ecosystem ([Native Mux vs. `tmux`](docs/guides/native-mux.md)).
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

## 6. Let Your Agents Chat with Each Other

Need your `frontend` agent to check an endpoint contract with `backend`, or broadcast a schema freeze across every running session? `gato chat` gives your fleet a zero-daemon, profile-scoped chat bus that works across **every** agent — Antigravity, Claude Code, Codex, Gemini, OpenCode, Cursor, ACP, and sandboxed sessions.

```bash
gato chat peers                                       # Discover sibling sessions
gato chat ask backend "Which auth endpoint changed?"  # Ask & print reply on stdout
gato chat send frontend "API is live on :8080"        # Fire-and-forget attributed message
gato chat reply 12 "POST /api/v2/token"               # Reply to #12 (or omit ID for latest)
gato chat broadcast "Freezing schema until merge"     # Notify all live sibling sessions
gato chat history -f                                  # Live-tail the conversation feed
```

- **Waiter-aware delivery & durable history**: messages persist per profile in `chat.jsonl` with per-session `inbox` unread tracking; `gato chat ask` waits cleanly for `gato chat reply` on stdout without duplicate pane noise, while async replies deliver straight into the target session. Supports `-` stdin for multiline code/diffs and `gato chat wait` for parallel fan-out.
- **Inspect or jump in anytime (`Ctrl+Y` / right-click / Web UI)**: right-click any active session and choose **Chat with agent...** to instruct one agent to talk to a peer, or press **`Ctrl+Y`** in the Gato TUI (or open **Agent Chat** from the Web UI / iPhone PWA top-bar menu or `Ctrl+K` palette) to read the unified live feed, filter by session, and send messages.
- **Auto-installed `gato-chat` agent skill**: `./install.sh` installs [`skills/gato-chat/SKILL.md`](skills/gato-chat/SKILL.md) alongside `gato-media` into `~/.agents/skills` and detected Claude, Codex, Gemini, and OpenCode skill directories so your agents know how to discover peers, ask questions, and reply out of the box. See [Session Context & Agent Chat](docs/guides/session-context.md) for the full guide.

---

## Quick Install

One command builds and installs `gato` to `~/.local/bin/gato`, initializes your config directory, installs the bundled `gato-media` and `gato-chat` agent skills, and wires up `yazi` if present. On macOS, missing prerequisites (`tmux`, Node.js, Rust) are installed automatically via Homebrew.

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
| Open Agent Chat feed & composer | `Ctrl+Y` |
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
