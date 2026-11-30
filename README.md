<div align="center">

<a href="#1-native-desktop-app-gatoapp">
  <img src="assets/logo.png" alt="Gato — Good Agents Orchestrator (Rico)" width="172">
</a>

<h1>Gato</h1>

<p>
  <img src="assets/gato-subtitle.svg" alt="Good AgenTs Orchestrator" height="36">
</p>

<p><em>Rico's Native Liquid Glass Desktop App &amp; Kanagawa Terminal for Parallel AI Coding Agents</em></p>

<p>
  Orchestrate <strong>Antigravity</strong>, <strong>Claude Code</strong>, <strong>Codex</strong>, <strong>Gemini</strong> &amp; friends side by side —<br>
  in a native <strong>macOS / Linux Desktop App</strong> (Editorial Chat, <strong>KaTeX LaTeX</strong>, <strong>Retina PDF</strong> &amp; Split Diffs) or a razor-sharp 60fps <strong>Kanagawa Wave TUI</strong> with native <strong>Kitty Graphics</strong>, clickable <strong>SSH Media</strong> splits, <strong>Lua 5.4</strong> hot-reload, and an <strong>iPhone PWA</strong>.
</p>

<p>
  <a href="https://jiaxux.ing/gato/#demos"><strong>🎬 Watch 4K 60fps Demos</strong></a> &nbsp;·&nbsp;
  <a href="#1-native-desktop-app-gatoapp"><strong>🖥️ Desktop App</strong></a> &nbsp;·&nbsp;
  <a href="#2-command-a-fleet-of-agents-kanagawa-tui"><strong>🌊 Kanagawa TUI</strong></a> &nbsp;·&nbsp;
  <a href="#3-click-any-image-pdf-or-video--even-over-ssh"><strong>🖼️ SSH Media</strong></a> &nbsp;·&nbsp;
  <a href="#5-configure-everything-in-lua-neovim-style"><strong>🌙 Lua Config</strong></a> &nbsp;·&nbsp;
  <a href="#6-control-your-fleet-from-iphone-over-tailscale"><strong>📱 iPhone PWA</strong></a> &nbsp;·&nbsp;
  <a href="#quick-install"><strong>⚡ Install</strong></a>
</p>

<br>

<p>
  <a href="https://github.com/jiaxux/gato/stargazers"><img src="https://img.shields.io/github/stars/jiaxux/gato?style=for-the-badge&labelColor=16161D&color=E6C384&logo=github&logoColor=DCD7BA" alt="GitHub Stars"></a>
  <a href="https://github.com/jiaxux/gato/commits/main"><img src="https://img.shields.io/github/last-commit/jiaxux/gato?style=for-the-badge&labelColor=16161D&color=7AA89F&logo=git&logoColor=7AA89F" alt="Last Commit"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-98BB6C?style=for-the-badge&labelColor=16161D&logo=opensourceinitiative&logoColor=98BB6C" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Desktop-macOS%20%26%20Linux-7E9CD8?style=for-the-badge&labelColor=16161D&logo=apple&logoColor=7E9CD8" alt="Desktop macOS & Linux">
  <img src="https://img.shields.io/badge/Rust-Native%20TUI-FFA066?style=for-the-badge&labelColor=16161D&logo=rust&logoColor=FFA066" alt="Rust Native TUI">
  <img src="https://img.shields.io/badge/Lua%205.4-init.lua-957FB8?style=for-the-badge&labelColor=16161D&logo=lua&logoColor=957FB8" alt="Lua 5.4 init.lua">
</p>

<br>

<a href="https://jiaxux.ing/gato/#demos">
  <img src="assets/readme-fleet.png" alt="Gato — Native Desktop App, Kanagawa TUI Capabilities, and Supported AI Agent Fleet (Antigravity, Claude Code, Codex, Gemini, OpenCode, Cursor, Copilot, Kimi, Qwen)" width="880">
</a>

</div>

---

Running one AI coding agent in a terminal tab is easy. Running **five** across branches, git worktrees, and a remote GPU cluster over SSH? That's how tabs multiply like gremlins at midnight.

**Gato** (**G**ood **A**gen**T**s **O**rchestrator, `gato`) puts **Rico** at the helm across **two first-class cockpits** sharing one unified session engine:

- **Native Desktop App (`Gato.app`)** — a calm, Apple Liquid Glass macOS & Linux desktop workspace with Modern Editorial Chat, publication-grade **KaTeX LaTeX math**, a Retina **`pdf.js` PDF viewer & Lightbox**, cross-agent **`/` slash commands** (plus `/gato` Rico cameo!), **Split Shell & Diff Review**, and live **Agent Chat**.
- **Kanagawa Wave TUI (`gato`)** — a zero-clutter 60fps terminal command center with tmux-free **native Ghostty VT multiplexing** (`libghostty-vt`), real **Kitty Graphics** brand logos, clickable inline **Image / PDF / Video** splits over SSH, **Neovim-style `init.lua`** hot-reload, and an installable **iPhone PWA**.

> **Tip:** Want full **4K 60fps** clarity? Watch all 6 interactive UHD showcase videos at **[jiaxux.ing/gato](https://jiaxux.ing/gato/#demos)**.

---

## 1. Native Desktop App (`Gato.app`)

### Editorial Chat, KaTeX Math, Retina PDF & `/gato` Rico Cameo

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/desktop-chat-media.gif" alt="Gato Desktop App — Editorial Chat with spinning Thinking indicator, KaTeX LaTeX math, Retina PDF viewer + Lightbox, /slash picker, and /gato Rico cameo" width="880">
  </a>
</p>

Built with **Tauri v2 + Rust + React**, `Gato.app` pairs native macOS vibrancy and Apple Liquid Glass craft with zero-clutter ergonomics:

- **Modern Editorial Chat & live `"Thinking…"`**: crisp SF Pro typography, live spinning `"Thinking…"` indicator with elapsed timer and collapsible tool timelines, and instant session continuity across restarts.
- **Publication-grade KaTeX LaTeX & Retina PDF viewer**: lazy-loaded `katex` renders inline and display math (`$...$`, `$$...$$`, `\begin{equation|align}`) with 1-click *Copy LaTeX* and currency/shell guards; inline PDF cards and the fullscreen Lightbox render crisp HiDPI `pdfjs-dist` canvases with page stepping, zoom, paper tint (`Original | Dim | Dark`), live auto-reload on recompile, and `.tex` **`Source | PDF`** toggling.
- **Cross-agent `/` Slash Command Picker & `/gato` cameo**: type `/` in any chat for a Liquid Glass command picker across Claude Code, Antigravity, Codex, and Gemini (`/swarm`, `/resume`, `/status`, `/model`) — or type **`/gato`** to watch real Rico trot right across your workspace.

### Split Shell, Click-to-Comment Diff Review & Live Agent Chat

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/desktop-split-review.gif" alt="Gato Desktop App — Split View with SF Mono Light terminal, click-to-comment Diff Review, and Agent Chat drawer" width="880">
  </a>
</p>

- **Draggable Split Workspace (`Cmd+\`)**: pair **Agent Chat** side by side with a GPU-accelerated `xterm.js` **Shell** (crisp **SF Mono Light `300`**), **Diff Review**, **Lazygit**, **Files**, or **Localhost Preview**.
- **Orca-style Click-to-Comment Diff Review**: inspect branch diffs per worktree, click `+` on any hunk line to attach inline review notes, and batch-send structured `path:line` feedback straight back to the running agent.
- **Unified Agent Chat Drawer (`Peers`)**: watch your running agents coordinate in real time and jump in anytime.

---

## 2. Command a Fleet of Agents (Kanagawa TUI)

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/dashboard-kanagawa.gif" alt="Gato Kanagawa Wave multi-agent TUI dashboard with Kitty logos, native Ghostty mux, and Ctrl+Y Agent Chat" width="880">
  </a>
</p>

Stop tab-hunting. Watch your whole fleet breathe in one zero-clutter, full-height **Kanagawa Wave** TUI — dual-tone rounded panes (`#16161D` / `#1F1F28`), a glowing `▎` focus rail, aligned bold circle status spinners (`◔`/`◉`/`○`), and flicker-free VT previews powered by **`libghostty-vt` native multiplexing**.

- **Bring every agent you love**: first-class support for **Antigravity**, **Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, **Cursor CLI**, and **Copilot CLI** — plus Mistral Vibe, Pi.dev, Oh My Pi (OMP), Factory Droid, Hermes, Kiro CLI, Qwen Code, and Kimi Code.
- **Real Kitty Graphics brand logos & 2D section art**: crisp 48×48 transparent PNG agent logos plus custom 2D Kanagawa **Inactive**, **Archive**, and **Trash** icons on Ghostty, Kitty, WezTerm, Konsole, and remote SSH + tmux — with clean Unicode fallbacks everywhere else.
- **First-class Antigravity & Claude lifecycle hooks**: session resume, `/fork`, approval cues, `Ctrl+Y` live Agent Chat, and instant live-send switching (`Enter` to type straight into an agent, `Ctrl+Q` to hop back to the fleet).

---

## 3. Click Any Image, PDF, or Video — Even Over SSH

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/chat-media-split.gif" alt="Gato clickable SSH chat media split preview demo with PNG loss plot, multi-page PDF turn, and 3x3 video contact sheet" width="880">
  </a>
</p>

Your agent on a remote A100 server just printed `figures/loss.png`, `paper.pdf`, and `demos/rollout.mp4`. Normally you'd `scp` three files to your laptop and lose your train of thought. With Gato, **just click the path right inside the chat**.

- **Side-by-side split beside live-send**: clicking any file path or Markdown link (`relative`, `/absolute`, `~/...`, `file://`) docks a crisp 60fps Kitty Graphics preview right next to your active chat — keep reading and typing without breaking flow.
- **Instant toggles & workspace Media Browser**: press `Ctrl+B m` inside live-send to toggle the docked split, or hit `M` (`Shift+M`) / `Ctrl+V` from the sidebar to browse every image, PDF, and video in the workspace (with chat-mentioned files pinned at the top with `★`, fuzzy search `/`, and refresh `r`).
- **PDF page-turning & video scrubbing**: turn PDF pages via `pdftoppm` (`◀ Pg` / `Pg ▶`, scroll wheel, or `f` for Full view with `h`/`l`, `H`/`L` ±5 pages, `g`/`G`), scrub video frames via `ffmpeg`, and toggle **3×3 video contact sheets** (`c`).
- **Zero-config SSH + remote tmux detection**: automatically probes Kitty Graphics support across local terminals and remote tmux (`client_termtype` + fast `a=q` probe). Override anytime with `GATO_KITTY_ICONS=0|1`.
- **Auto-installed `gato-media` agent skill**: `./install.sh` automatically installs [`skills/gato-media/SKILL.md`](skills/gato-media/SKILL.md) into `~/.agents/skills` (plus detected Claude, Codex, Gemini, and OpenCode skill directories) so your agents always print clean, clickable image, PDF, and video paths directly in chat.

---

## 4. Minimalist Craft, Zero Chaos

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/wizard-rico-hero.gif" alt="Gato Wizard Rico hero artwork and Inactive buffer parking demo" width="880">
  </a>
</p>

Power tools shouldn't feel stressful. Gato keeps your workspace calm, isolated, and reversible — watched over by our 2D **Wizard Rico × Great Wave** Kitty hero banner whenever a pane rests or parks.

- **Inactive buffer (`b`)**: done with a chat for now, not forever? Press `b` to park it neatly into `Inactive` without killing its PTY or cluttering active work; resume it anytime (`Enter`) and it glides right back to active view (`B` opens *New Session from Project*).
- **Native rename bijection**: rename or `/fork` a session in Gato and native chat titles stay in sync across Antigravity, Claude, and Codex.
- **Bulletproof kill & crash isolation**: dedicated socket, exact-match targets, and parent-verified PID-tree teardown mean killing or crashing one runaway agent never touches its siblings.
- **Persistent native mux (`gato __muxd`) or `tmux`**: sessions stay alive in the background even when you quit Gato, with zero `tmux` dependency by default — or opt into `tmux` (`GATO_MUX=tmux`) if you want `tmux`'s upgrade longevity, copy-mode/splits, or remote ecosystem ([Native Mux vs. `tmux`](docs/guides/native-mux.md)).
- **Git worktrees & inline diff view**: spin up parallel feature branches in isolated worktrees so agents never step on each other's files.
- **Built-in `yazi` over SSH (`Alt+f`)**: when `yazi` is installed, `./install.sh` auto-wires `[tools.yazi]` with tmux Kitty Graphics passthrough enabled.

---

## 5. Configure Everything in Lua (Neovim-Style)

<p align="center">
  <a href="https://jiaxux.ing/gato/#demos">
    <img src="assets/demos/init-lua-live.gif" alt="Gato Neovim-style init.lua live hot-reload demo" width="880">
  </a>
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

## 6. Control Your Fleet from iPhone over Tailscale

Step away from your desk without losing touch with your agents. `gato serve --remote` turns your Mac or Linux workstation into a private, mobile-first **PWA** with automatic **Tailscale Funnel** detection (stable `https://<machine>.ts.net` URL) or Cloudflare Tunnel fallback:

```bash
# Auto-detects Tailscale (stable .ts.net HTTPS URL), prints QR code, and stays running
gato serve --remote --passphrase "your-secret" --daemon

# Or supply the passphrase via environment variable instead of CLI history
AOE_SERVE_PASSPHRASE="your-secret" gato serve --remote --daemon
```

- **Install like a native iPhone app**: open the `.ts.net` URL in Safari on iOS and tap **Share → Add to Home Screen** — launches full-screen with Rico's app icon, Kanban/fleet view, live terminal + chat input, diffs, and Web Push notifications when an agent finishes or waits for approval.
- **Survives restarts**: because Tailscale gives your machine a permanent `.ts.net` hostname, your pinned iPhone app keeps working seamlessly after `gato serve --restart`.

---

## 7. Let Your Agents Chat with Each Other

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
- **Inspect or jump in anytime (`Ctrl+Y` / Desktop `Peers` / Web UI)**: right-click any active session and choose **Chat with agent...** to instruct one agent to talk to a peer, press **`Ctrl+Y`** in the Gato TUI, or click **`Peers`** in `Gato.app` to read the unified live feed, filter by session, and send messages.
- **Auto-installed `gato-chat` agent skill**: `./install.sh` installs [`skills/gato-chat/SKILL.md`](skills/gato-chat/SKILL.md) alongside `gato-media` into `~/.agents/skills` and detected Claude, Codex, Gemini, and OpenCode skill directories so your agents know how to discover peers, ask questions, and reply out of the box. See [Session Context & Agent Chat](docs/guides/session-context.md) for the full guide.

---

## Quick Install

### Prebuilt Downloads (macOS & Linux)

- **Native Desktop App (`Gato.app` / Linux)**: Download the latest macOS `.dmg` (Apple Silicon & Intel) or Linux `.AppImage` / `.deb` directly from [**GitHub Releases**](https://github.com/jiaxux/gato/releases/latest).
  - **macOS note:** Release builds are ad-hoc signed. If Gatekeeper warns that Gato cannot be opened after dragging it to `/Applications`, clear the quarantine attribute once:
    ```bash
    xattr -cr /Applications/Gato.app
    ```
- **Terminal TUI, CLI & Web Dashboard** (installs prebuilt `gato` to `~/.local/bin/gato`):
  ```bash
  curl -fsSL https://raw.githubusercontent.com/jiaxux/gato/main/scripts/install.sh | bash
  ```

### Build from Source

One command builds and installs `gato` to `~/.local/bin/gato`, initializes your config directory, installs the bundled `gato-media` and `gato-chat` agent skills, and wires up `yazi` if present. On macOS, missing prerequisites (`tmux`, Node.js, Rust) are installed automatically via Homebrew.

```bash
git clone https://github.com/jiaxux/gato.git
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

Build the signed native macOS `.app` bundle or Linux AppImage / `.deb` from source:

```bash
# macOS (builds & signs desktop/src-tauri/target/release/bundle/macos/Gato.app)
./desktop/scripts/build-macos.sh

# Linux (builds AppImage / .deb via Tauri v2)
./desktop/scripts/build-linux.sh
```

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
gato                    # Open the Kanagawa command center TUI
gato add --cmd claude   # Spin up a new Claude Code session
gato serve              # Start the local Web Dashboard & iPhone PWA
```

### Control from iPhone over Tailscale (Installable PWA)

Gato ships with a mobile-ready **Progressive Web App** (full-screen iOS Home Screen app with Rico's icon, live terminal control, approvals, diffs, and push notifications) that works over **Tailscale**:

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
| Open Agent Chat feed & composer | `Ctrl+Y` (TUI) · `Peers` (Desktop) |
| Toggle Desktop Split View (`Agent \| Shell \| Diff`) | `Cmd+\` (macOS) · `Ctrl+\` (Linux) |
| Summon Rico cameo in Desktop Chat | Type `/gato` + `Enter` |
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
