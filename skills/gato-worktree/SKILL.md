---
name: gato-worktree
description: >-
  Guide to Gato git worktrees, declarative copy_files/symlink_files,
  .worktreeinclude, orca.yaml sharedDirectories, worktree card checkpoints,
  and shadow-tree workspace rewind.
---

# Gato Worktrees & Workspace Checkpoints

Gato isolates parallel agent sessions in per-branch git worktrees and provides declarative file propagation, status metadata, and lightweight shadow-tree checkpoints.

## CLI Commands

| Command | What it does |
| :--- | :--- |
| `gato worktree list` (`ls`) | List all worktrees in the current repository |
| `gato worktree info <session>` | Inspect branch, path, comment, and status for a session |
| `gato worktree set <session> --comment "<note>" --status <status>` | Update worktree card comment and/or status badge (`wip`, `ready`, `in_review`, `blocked`, `merged`; pass `""` to clear) |
| `gato worktree cleanup [--force]` | Dry-run or prune orphaned worktrees and sessions |

## Declarative File Propagation on Worktree Creation

When Gato creates a new worktree, it automatically propagates untracked local files and shared directories from the main repository:

1. **Copy (`copy_files` & `.worktreeinclude`)**:
   - Configure `worktree.copy_files = [".env", ".env.local"]` in global, profile, or `.agent-of-empires/config.toml`.
   - Or place newline-separated relative paths / globs in repo-root `.worktreeinclude`.
   - On macOS APFS volumes, Gato uses copy-on-write cloning (`cp -c` / `clonefile`) with automatic fallback to standard copy.
2. **Symlink (`symlink_files` & `orca.yaml`)**:
   - Configure `worktree.symlink_files = ["node_modules"]` in config.
   - Or declare `worktree.sharedDirectories` in repo-root `orca.yaml`.

## Workspace File Checkpoints

Gato's HTTP daemon (`gato serve`) exposes shadow-tree checkpoints built via `git write-tree` using an isolated temporary `GIT_INDEX_FILE` (leaving your real `.git/index` untouched):

- `GET  /api/sessions/{id}/checkpoints` — List recorded workspace snapshots.
- `POST /api/sessions/{id}/checkpoints` — Snapshot dirty tracked and untracked files (`{ "label": "..." }`).
- `POST /api/sessions/{id}/checkpoints/{checkpoint_id}/restore` — Cleanly revert the workspace to a snapshot.
