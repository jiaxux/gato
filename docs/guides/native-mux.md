# Native Mux (`gato __muxd`) vs. `tmux`

Gato ships with a built-in, detached PTY multiplexer daemon (`gato __muxd`) so you can run persistent background agent sessions **without requiring `tmux`**, while keeping `tmux` available as a first-class alternative whenever you prefer it.

## How Persistence Works

- **Native Mux (`gato __muxd`)**: Spawned detached in its own session (`setsid()`) listening on `<app_dir>/mux.sock` (or `/tmp/gato-mux-<euid>.sock`). Quitting or killing the Gato Desktop app, TUI, or `gato serve` only disconnects the client socket — every running agent and shell keeps running in the background and reattaches with a full VT snapshot when you reopen Gato.
- **`tmux` (Legacy / Opt-in)**: Standard external `tmux` server. Same background persistence; Gato only detaches its `tmux attach-session` client on exit.
- **Desktop `DirectPty` (Fallback only)**: If neither `gato __muxd` nor `tmux` is available (or `GATO_DESKTOP_MUX=direct` is set), the Desktop app spawns PTYs directly inside its own process. Switching tabs keeps them alive, **but quitting or killing the Desktop app terminates `DirectPty` sessions**.

## Side-by-Side Comparison

| Capability | Native Mux (`gato __muxd`) | `tmux` | Desktop `DirectPty` |
| :--- | :--- | :--- | :--- |
| **Survives quitting / killing Gato** | **Yes** (detached daemon) | **Yes** (external server) | **No** (dies with Desktop app) |
| **Survives upgrading `gato` binary** | Old daemon stays up until restarted; restarting it ends hosted PTYs | **Yes** (independent binary) | No |
| **Zero external dependencies** | **Yes** | Requires `tmux` installed | **Yes** |
| **Desktop / Web PTY latency** | Direct binary socket stream (no double-PTY) | `portable-pty` + `tmux attach` | Direct PTY |
| **Resize arbitration (`Fullscreen > Web > Preview`)** | **Built-in** | Manual / client size hooks | Single UI |
| **Nested splits, windows, copy-mode inside attach** | No (1 pane per session; splits live in Gato UI) | **Yes** (`~/.tmux.conf`, vi copy-mode, plugins) | No |
| **Remote SSH drop persistence** | Local daemon only (needs remote `tmux` on host) | **Yes** (remote `tmux` survives disconnects) | No |
| **VT engine & graphics passthrough** | `libghostty-vt` (if installed) or built-in `vt100` | Battle-tested `tmux` VT + passthrough | Direct to host terminal / xterm.js |
| **Ecosystem compatibility (`$TMUX`, `tmux ls`)** | No (exports `GATO_MUX_SESSION`) | **Yes** | No |

## Advantages of Native Mux (`gato __muxd`)

- **No `tmux` required**: works out of the box on macOS and Linux with zero external multiplexer setup or `~/.tmux.conf` conflicts.
- **Lower overhead & faster attach**: the Desktop app and Web dashboard stream raw PTY frames directly over a Unix domain socket instead of nesting a second local PTY around `tmux attach-session`.
- **Clean multi-client sizing**: passive preview panes never shrink an active fullscreen or web session.
- **Built-in `remain-on-exit` & snapshot persistence**: exited panes retain their final screen and exit code, and idle/exited screens are automatically snapshotted to disk.

## Drawbacks & Tradeoffs vs. `tmux`

Be aware of these real tradeoffs when choosing `native` over `tmux`:

1. **Upgrading `gato` vs. long-lived sessions**
   `tmux` is a separate, rarely-upgraded process that can keep sessions alive for months while you rebuild and restart `gato` freely. Because `gato __muxd` runs from the `gato` binary itself, upgrading `gato` leaves the old `gato __muxd` running until you restart it — and restarting `gato __muxd` terminates its hosted PTYs (last-screen snapshots are preserved, not live processes).

2. **Single-pane model & no `tmux` CLI / ecosystem**
   `gato __muxd` models **1 session = 1 PTY pane** (splits and tabs live in the Gato Desktop/Web/TUI layer). You do not get nested `tmux` splits/windows inside a single attached terminal, `Prefix+[` vi copy-mode / scrollback search, `~/.tmux.conf` plugins (`resurrect`, `continuum`, etc.), or standard `tmux ls` / `tmux attach` interoperability. Tools expecting `$TMUX` / `$TMUX_PANE` (such as `vim-tmux-navigator`) will not see `tmux`.

3. **Remote SSH persistence still relies on remote `tmux`**
   `gato __muxd` runs locally on your workstation. If your laptop sleeps or Wi-Fi drops, a plain local `ssh` process inside `gato __muxd` still disconnects unless remote `tmux` is enabled on the remote host.

4. **VT emulation & scrollback limits (especially without `libghostty-vt`)**
   `tmux` has ~18 years of battle-tested escape-sequence handling. `gato __muxd` dynamically loads `libghostty-vt` when available and otherwise falls back to the built-in Rust `vt100` engine. Under `vt100`, newer terminal extensions (Kitty graphics / Sixel passthrough, some Kitty keyboard protocol, colored underline, or complex grapheme edge cases) are less complete. Default scrollback is `2,000` lines, and non-alt-screen reconnect replays up to `500` lines.

5. **Maturity & single-daemon blast radius**
   `gato __muxd` is much younger than `tmux`; a bug or crash in `gato __muxd` takes down every live session hosted by that daemon at once.

## Switching Backends & Configuration

You can switch between `native` and `tmux` at any time via environment variable or `config.toml`:

```toml
# ~/.gato/config.toml (macOS) or ~/.config/gato/config.toml (Linux)
[mux]
backend = "native"        # "native" (default) or "tmux"
vt_engine = "auto"        # "auto" (prefers libghostty-vt, falls back to vt100), "ghostty", or "vt100"
scrollback_lines = 2000   # default 2000 (min 100)
```

Or override per invocation:

```bash
GATO_MUX=tmux gato                 # Force legacy tmux backend
GATO_MUX=native gato               # Force native gato __muxd backend
GATO_VT_BACKEND=vt100 gato         # Force built-in vt100 engine
GATO_DESKTOP_MUX=tmux ...          # Override backend in Gato Desktop ("auto" | "native" | "tmux" | "direct")
```

To enable `libghostty-vt` on macOS/Linux (optional, for higher-fidelity VT emulation in native mux), install `libghostty-vt.{dylib,so}` into `~/.local/lib/` or `/opt/homebrew/lib/` (or point `GATO_LIBGHOSTTY_VT` to it).
