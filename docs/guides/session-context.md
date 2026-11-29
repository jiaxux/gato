# Agent Chat and Session Context

Gato provides two complementary ways for parallel sessions to share context and collaborate:

1. **Agent-to-agent chat (`gato chat`)**: a durable, profile-scoped chat bus that works across **every** agent (Antigravity, Claude Code, Codex, Gemini, OpenCode, Cursor, ACP, and sandboxed sessions), with right-click **Chat with agent...** quick prompts and a unified TUI (`Ctrl+Y`) and Web UI **Agent Chat** viewer.
2. **One-way context snapshots (`y`, then `s`)**: open a bounded, read-only snapshot of one session and send it to another.

---

## Agent-to-agent chat (`gato chat`)

`gato chat` lets sibling sessions discover each other, ask synchronous questions, exchange async messages, broadcast announcements, and inspect shared history without requiring a background daemon.

Gato automatically detects the calling session and profile from `$AOE_INSTANCE_ID`, `$TMUX_PANE`, and `$AOE_PROFILE` (falling back to `$AGENT_OF_EMPIRES_PROFILE` or the active profile). Peer targets (`<peer>`) resolve by exact ID, unique ID prefix, case-insensitive exact title, unique title prefix/substring, or workspace path.

### CLI commands

| Command | Aliases | Description | Key flags |
|---------|---------|-------------|-----------|
| `gato chat peers` | `who`, `ls` | List sibling sessions (`TITLE`, `TOOL`, `STATUS`, `UNREAD`, `PATH`, `ID8`, `(you)`) | `--all`, `--json` |
| `gato chat ask <peer> "<question>"` | — | Send an attributed question and wait for the reply on stdout | `-` (stdin), `--timeout <sec>` (default `180`), `--no-wait`, `--json` |
| `gato chat send <peer> "<message>"` | `say`, `to` | Fire-and-forget attributed message to a peer | `-` (stdin), `--no-deliver`, `--no-revive`, `--json` |
| `gato chat reply [<id-or-peer>] "<reply>"` | `r` | Reply to message `#N`, a peer, or omit target to reply to the latest incoming message | `-` (stdin), `--notify`, `--no-deliver`, `--json` |
| `gato chat broadcast "<message>"` | `all` | Message all live sibling sessions excluding self (never starts stopped sessions) | `--group <g>`, `--tool <t>`, `-` (stdin), `--no-deliver`, `--json` |
| `gato chat inbox` | `in` | Show unread messages addressed to you (marks them read unless `--peek`) | `--peek`, `--all`, `--for <peer>`, `--limit <n>`, `--json` |
| `gato chat history [<peer>]` | `log`, `h` | View transcript with a peer or the whole profile feed | `--limit <n>`, `--since <seq>`, `-f`/`--follow`, `--json` |
| `gato chat wait [<id-or-peer>]` | — | Block until a matching reply or incoming message arrives | `--timeout <sec>`, `--json` |

### Waiter-aware delivery and durable storage

Messages are appended to `<profile_dir>/chat.jsonl` (auto-compacted to the newest 2,000 messages / 2 MiB) under a dedicated `<profile_dir>/.chat.lock`, with per-session unread cursors in `chat_cursors.json` and ephemeral waiter markers in `chat-waiters/`.

Incoming messages are delivered to tmux panes or ACP sessions in an attributed envelope:

```text
[gato chat #12 from "frontend" (claude) — expects reply]
Which auth endpoint returns the refresh token?
(Reply with: gato chat reply 12 "<your reply>")
```

- When the sender is actively waiting on `gato chat ask`, `gato chat reply 12 "..."` wakes the waiting command directly on stdout and skips injecting duplicate prompt text into the sender's pane.
- For asynchronous `send`/`reply` exchanges (or if `ask` timed out), Gato delivers the reply directly into the sender's tmux pane or ACP session.

For multiline payloads, diffs, or code blocks, pass `-` and pipe via a single-quoted heredoc:

```bash
gato chat ask backend - <<'EOF'
Can you verify the response schema for POST /api/v2/token?
EOF
```

For parallel fan-out, dispatch non-blocking asks (`gato chat ask --no-wait`) or `gato chat send`, then gather answers with `gato chat wait <msg-id-or-peer>`.

### TUI and Web UI Agent Chat view

Humans can inspect the live conversation and send messages at any time:

- **Quick prompt (`Chat with agent...`)**: Right-click any active session in the TUI or Web UI and choose **Chat with agent...** (or run **Chat with another agent...** from `Ctrl+K`), pick a sibling peer (`↑`/`↓`), optionally press `Tab` / **Flip** to swap direction, and type what you want the agent to ask or learn.
- **Gato TUI (`Ctrl+Y`)**: Press `Ctrl+Y` from the home view or run **Open agent chat** from the `Ctrl+K` command palette.
  - `j` / `k`, `g` / `G`: scroll the durable message feed
  - `f`: toggle filter between the selected session and all sessions in the profile
  - `r`: refresh messages from `chat.jsonl`
  - `s` / `Enter`: compose and send to a peer or `@all`
  - `Esc`: close the modal
- **Web UI & iPhone PWA (`gato serve`)**: Open the **Agent Chat** slide-over drawer from the top-bar overflow menu (next to **Fleet Operations**) or via **Open agent chat** in the `Ctrl+K` command palette. Backed by `GET /api/chat/peers`, `GET /api/chat/messages`, `POST /api/chat/send`, and `POST /api/chat/instruct`.

### Bundled `gato-chat` agent skill

Gato ships [`skills/gato-chat/SKILL.md`](../../skills/gato-chat/SKILL.md) so coding agents automatically know how to discover peers, send multiline messages via `-`, always answer `[gato chat #N ...]` prompts with `gato chat reply`, and avoid acknowledgment ping-pong loops.

Running `./install.sh` installs all bundled skills (`gato-media` and `gato-chat`) into `~/.agents/skills/<name>/SKILL.md` and, whenever their parent directories exist, into `~/.claude/skills/`, `~/.codex/skills/`, `~/.gemini/config/skills/`, `~/.gemini/skills/`, and `~/.config/opencode/skills/`.

---

## Session context snapshots and one-way sharing

Gato can also open a bounded, read-only snapshot of one session and
send it to another session. This is useful when one agent has already found a
root cause, test result, or implementation detail that another agent needs.

### Keyboard workflow

From the session list:

| Key | Action |
|-----|--------|
| `Ctrl+Y` | Open the unified Agent Chat feed & composer |
| `y` | Open context for the selected session |
| `Y` | Open context when strict hotkeys are enabled |
| `j` / `k` | Scroll the context viewer or target picker |
| `g` / `G` | Jump to the beginning or end |
| `s` | Open the share target picker |
| `Enter` | Confirm the selected target and send |
| `Esc` | Go back or close |

The same viewer is available through **Open session context / memory** in the
`Ctrl+K` command palette and **Open context** in a session's right-click menu.

The `y` shortcut belongs only to the home session list. In live-send, `y`
remains ordinary text and is forwarded to the focused agent. This keeps the
typing path predictable for Vim users.

### What the snapshot contains

AoE chooses the best available source only after the viewer is opened:

- Structured sessions use their recorded ACP conversation events.
- Host Claude and Codex sessions use their native transcript when available.
- Other terminal and sandbox sessions fall back to recent tmux pane history.

The viewer keeps at most 24 KiB of recent context. A share sends at most 16 KiB
and includes the source session, agent, session id, and memory-source label.
The receiving agent is explicitly told that the material is potentially stale
background context, not new user instructions.

The `s` workflow remains user-directed, one-way sharing.

## Performance behavior

The provider is lazy: no transcript scan, SQLite query, tmux capture, `chat.jsonl`
read, worker thread, or extra polling starts until `Ctrl+Y`, `y`, the palette
action, or the context menu action is used. Context loading and sharing run on
one background worker.

Normal home navigation, preview rendering, composer typing, and live-send
typing perform no memory I/O.
