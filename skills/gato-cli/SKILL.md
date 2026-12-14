---
name: gato-cli
description: >-
  Version-matched quick reference for Gato CLI commands: session lifecycle,
  worktree checkpoints, agent-to-agent chat, native mux, git/PR actions, and
  embedded skill retrieval.
---

# Gato CLI Quick Reference

Use `gato skill get <topic>` to print version-matched documentation directly from the `gato` binary (`gato-chat`, `gato-media`, `gato-worktree`, `gato-cli`).

## Sessions & Lifecycle

- `gato add <path> [-t <title>] [-c <tool>] [-w <branch>] [-b]` — Create a new agent session (optionally in a new git worktree).
- `gato list` / `gato ps` / `gato status` — Inspect sessions and live runtime status.
- `gato send <session> "<prompt>"` — Deliver input to a running session.
- `gato session start|stop|restart|attach <session>` — Control individual session processes.
- `gato worktree set <session> --comment "<note>" --status <status>` — Tag a worktree card with a checkpoint note and status badge.

## Agent Coordination & Media

- `gato chat peers|ask|send|reply|broadcast|inbox|history` — Profile-scoped agent-to-agent messaging (see `gato skill get gato-chat`).
- Printable clickable paths for images, PDFs, and videos (see `gato skill get gato-media`).

## Skills & Daemon

- `gato skill get <topic>` — Print an embedded skill or usage topic (`--list` to list all topics).
- `gato skill list|view|add|edit|adopt|remove|sync` — Manage external and Gato-managed skills.
- `gato serve` — Run the HTTP/WebSocket daemon powering Web, Desktop, remote sync, generic file uploads (`POST /api/sessions/{id}/upload-file`), git/PR actions, checkpoints, hibernation, and multi-agent token usage.
