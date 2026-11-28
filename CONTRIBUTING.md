# Contributing to Gato

Thank you for your interest in contributing to **Gato** ([github.com/jiaxux/gato](https://github.com/jiaxux/gato)).

## Getting Started

### Prerequisites

- **Rust** (1.85+ via [rustup.rs](https://rustup.rs))
- **tmux** (3.0+)
- **Node.js & npm** (optional — only needed when building with `--features serve` for the web dashboard)

### Clone & Build

```bash
git clone git@github.com:jiaxux/gato.git
cd gato
cargo build --profile dev-release --bin gato
```

To include the web dashboard (`gato serve`):

```bash
cargo build --profile dev-release --features serve --bin gato
```

Or run `./install.sh` (`--no-serve` for TUI-only) to build and install to `~/.local/bin/gato`.

## Development Workflow

Debug builds (`cargo run`) automatically use an isolated namespace (`~/.gato-dev` / `~/.config/gato-dev`, port `8081`) so they never interfere with your installed release binary.

### Checks Before Opening a PR

```bash
cargo fmt --all -- --check
cargo clippy -- -D warnings
cargo test
```

## Project Layout

- `src/cli/` — CLI subcommands and argument definitions
- `src/session/` — Session storage, config (`init.lua` & `config.toml`), groups, worktrees, and profiles
- `src/tui/` — Ratatui terminal interface, Kanagawa themes, Kitty Graphics icons, and inline media previewer
- `src/tmux/` — tmux session and VT live-preview integration
- `src/server/` & `web/` — Optional web dashboard (`serve` feature)
- `gato-plugin-api/` & `gato-settings-derive/` — Workspace helper crates

## Submitting Changes

1. Fork [github.com/jiaxux/gato](https://github.com/jiaxux/gato) and create a focused feature or fix branch.
2. Keep pull requests small, well-tested, and formatted with `cargo fmt --all`.
3. Open a pull request describing what changed and why.

## Code of Conduct

Please follow the guidelines in [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
