//! Cross-agent slash command catalog, dynamic user/project skill & command
//! discovery, and PTY slash-delivery planning for Gato Desktop Chat.
//!
//! Ensures users never lose agent capabilities or miss terminal-only output
//! when working from Gato Desktop's Chat view across Antigravity (`agy`),
//! Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Copilot, Kimi, and Qwen.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Cache TTL for dynamically discovered slash commands & skills.
const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(15);
/// Maximum entries scanned per command/skill directory to keep UI snappy.
const MAX_ENTRIES_PER_DIR: usize = 64;
/// Maximum total dynamically discovered commands returned per query.
const MAX_DISCOVERED_COMMANDS: usize = 120;
/// Maximum bytes read from any single markdown/SKILL/TOML file header.
const MAX_DOC_READ_BYTES: u64 = 8 * 1024;
/// Maximum description length surfaced in the `/` picker.
const MAX_DESCRIPTION_CHARS: usize = 112;
/// Maximum single-line byte length delivered as literal non-bracketed keystrokes.
pub const MAX_LITERAL_SLASH_BYTES: usize = 1024;
/// Default pause (ms) between literal slash text and `Enter` so agent TUIs
/// finish dismissing autocomplete / paste-burst guards before submit.
pub const SLASH_ENTER_DELAY_MS: u64 = 150;

/// Single slash command surfaced in Gato Desktop's Chat `/` picker and
/// command dispatcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSlashCommand {
    /// Leading-slash command string (e.g. `"/swarm"`, `"/resume"`, `"/gato"`).
    pub command: String,
    /// Human-readable short display label.
    pub label: String,
    /// Concise 1-line description shown in the picker.
    pub description: String,
    /// Category: `"workflow"` | `"session"` | `"interactive"` | `"info"` | `"custom"`.
    pub category: String,
    /// Execution behavior:
    /// - `"prompt"`: send cleanly to the agent (with optional terminal confirmation capture)
    /// - `"interactive"`: deliver to PTY and reveal Live Terminal for TUI navigation
    /// - `"terminal_output"`: deliver to PTY and capture ANSI-stripped output delta inline
    /// - `"local_action"`: handled locally inside Gato Desktop (e.g. `/gato`, `/fork`)
    pub behavior: String,
    /// Whether the command accepts arguments after a space.
    pub takes_args: bool,
    /// Optional argument hint shown in the picker (e.g. `"<task>"`, `"[model]"`).
    pub arg_hint: Option<String>,
    /// Canonical agent identifiers matching this command (`["*"]` for all agents).
    pub agents: Vec<String>,
    /// Provenance tag: `"builtin"` | `"user"` | `"project"` | `"skill"`.
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_source() -> String {
    "builtin".to_string()
}

/// How a slash command should be written into a terminal-backed agent PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashDeliveryPlan {
    /// Deliver exact UTF-8 literal keystrokes (NO DECSET 2004 bracketed paste!)
    /// followed by `enter_delay_ms` and `\r`. Prevents agents from ignoring `/`
    /// commands wrapped in bracketed paste markers when length >= 16 bytes.
    LiteralKeys {
        payload: String,
        enter_delay_ms: u64,
    },
    /// Multi-line or oversized input falls back to standard daemon input delivery
    /// (bracketed paste) so embedded newlines do not prematurely submit line 1.
    DaemonSend { message: String },
}

/// Normalize any Gato tool / agent identifier into a canonical agent key.
pub fn canonical_agent_key(raw_tool: &str) -> String {
    let lower = raw_tool.trim().to_ascii_lowercase();
    match lower.as_str() {
        "agy" | "antigravity" | "antigravity-cli" | "antigravity_cli" => "antigravity".to_string(),
        "claude" | "claude-code" | "claude_code" | "aoe-agent" => "claude".to_string(),
        "codex" | "codex-cli" | "codex_cli" | "openai-codex" => "codex".to_string(),
        "gemini" | "gemini-cli" | "gemini_cli" => "gemini".to_string(),
        "opencode" | "open-code" | "open_code" => "opencode".to_string(),
        "cursor" | "cursor-agent" | "cursor_agent" => "cursor".to_string(),
        "copilot" | "github-copilot" | "gh-copilot" => "copilot".to_string(),
        "kimi" | "kimi-cli" | "kimi-code" => "kimi".to_string(),
        "qwen" | "qwen-code" | "qwen-cli" => "qwen".to_string(),
        other => other.to_string(),
    }
}

/// Compute the safest PTY delivery plan for a slash command typed in Chat.
///
/// Single-line slash commands (e.g. `"/resume"`, `"/swarm build feature X"`)
/// are delivered as literal non-bracketed keystrokes so `>= 16`-byte slash
/// commands never get wrapped in `\x1b[200~...\x1b[201~` (which disables slash
/// command dispatch in several agent TUIs). Bare no-arg commands receive a
/// single trailing space so autocomplete popups dismiss cleanly before `Enter`.
pub fn prepare_pty_slash_payload(raw_input: &str) -> SlashDeliveryPlan {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return SlashDeliveryPlan::DaemonSend {
            message: String::new(),
        };
    }

    let is_single_line = !trimmed.contains('\n') && !trimmed.contains('\r');
    let starts_with_slash = trimmed.starts_with('/');

    if starts_with_slash && is_single_line && trimmed.len() <= MAX_LITERAL_SLASH_BYTES {
        let has_args = trimmed.chars().any(char::is_whitespace);
        let payload = if has_args {
            trimmed.to_string()
        } else {
            format!("{trimmed} ")
        };
        SlashDeliveryPlan::LiteralKeys {
            payload,
            enter_delay_ms: SLASH_ENTER_DELAY_MS,
        }
    } else {
        SlashDeliveryPlan::DaemonSend {
            message: trimmed.to_string(),
        }
    }
}

struct BuiltinSpec {
    command: &'static str,
    label: &'static str,
    description: &'static str,
    category: &'static str,
    behavior: &'static str,
    takes_args: bool,
    arg_hint: Option<&'static str>,
}

fn spec_to_command(spec: &BuiltinSpec, agent_tag: &str) -> AgentSlashCommand {
    AgentSlashCommand {
        command: spec.command.to_string(),
        label: spec.label.to_string(),
        description: spec.description.to_string(),
        category: spec.category.to_string(),
        behavior: spec.behavior.to_string(),
        takes_args: spec.takes_args,
        arg_hint: spec.arg_hint.map(str::to_string),
        agents: vec![agent_tag.to_string()],
        source: "builtin".to_string(),
    }
}

const UNIVERSAL_LOCAL_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/btw",
        label: "Side Question",
        description: "Ask a quick side question without interrupting the main chat",
        category: "session",
        behavior: "local_action",
        takes_args: true,
        arg_hint: Some("[question]"),
    },
    BuiltinSpec {
        command: "/fork",
        label: "Fork Session",
        description: "Fork this conversation into a parallel Gato session",
        category: "session",
        behavior: "local_action",
        takes_args: true,
        arg_hint: Some("[title]"),
    },
    BuiltinSpec {
        command: "/gato",
        label: "Summon Rico",
        description: "Summon Rico (NY12 Golden Shell British Shorthair)",
        category: "custom",
        behavior: "local_action",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/gato-forever",
        label: "Rico Forever",
        description: "Keep Rico on screen to playfully follow your mouse cursor",
        category: "custom",
        behavior: "local_action",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/gato-home",
        label: "Send Rico Home",
        description: "Send Rico happily back home off-screen",
        category: "custom",
        behavior: "local_action",
        takes_args: false,
        arg_hint: None,
    },
];

const ANTIGRAVITY_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/swarm",
        label: "Swarm",
        description: "Run parallel agents collaborating on a shared message board",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<task>"),
    },
    BuiltinSpec {
        command: "/swarm board",
        label: "Swarm Board",
        description: "Open the live swarm board and worker panes in terminal",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Browse and resume a previous Antigravity conversation",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[query]"),
    },
    BuiltinSpec {
        command: "/plan",
        label: "Plan",
        description: "Draft a careful step-by-step plan before execution",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<task>"),
    },
    BuiltinSpec {
        command: "/goal",
        label: "Goal",
        description: "Run an autonomous long-running task until fully achieved",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<objective>"),
    },
    BuiltinSpec {
        command: "/boost",
        label: "Boost",
        description: "Boost reasoning depth for complex engineering work",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[task]"),
    },
    BuiltinSpec {
        command: "/grill-me",
        label: "Grill Me",
        description: "Interactive design interview to sharpen requirements",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[topic]"),
    },
    BuiltinSpec {
        command: "/teamwork",
        label: "Teamwork",
        description: "Coordinate specialized agents to tackle a shared goal",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<task>"),
    },
    BuiltinSpec {
        command: "/learn",
        label: "Learn",
        description: "Save a workflow rule or lesson for future sessions",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[lesson]"),
    },
    BuiltinSpec {
        command: "/schedule",
        label: "Schedule",
        description: "Create a recurring cron schedule or one-shot timer",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<schedule>"),
    },
    BuiltinSpec {
        command: "/browser",
        label: "Browser",
        description: "Open or automate the integrated browser workflow",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[url or task]"),
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Summarize conversation context to free context window",
        category: "session",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[focus]"),
    },
    BuiltinSpec {
        command: "/clear",
        label: "Clear",
        description: "Clear conversation history and start fresh",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/new",
        label: "New Thread",
        description: "Start a fresh conversation thread",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/rename",
        label: "Rename",
        description: "Rename the active conversation",
        category: "session",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<title>"),
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Switch the active AI model",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[model]"),
    },
    BuiltinSpec {
        command: "/mcp",
        label: "MCP",
        description: "Inspect and manage connected MCP servers",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/permissions",
        label: "Permissions",
        description: "Manage tool approvals and sandbox permissions",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/config",
        label: "Config",
        description: "Open Antigravity configuration settings",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show active session, model, and workspace status",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/context",
        label: "Context",
        description: "Inspect current context window usage",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/cost",
        label: "Cost",
        description: "Show token usage and quota summary",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Show available slash commands and keybindings",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
];

const CLAUDE_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Resume a previous Claude Code conversation",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[session]"),
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Compact conversation with optional focus instructions",
        category: "session",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[instructions]"),
    },
    BuiltinSpec {
        command: "/clear",
        label: "Clear",
        description: "Clear conversation history and reset context",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/plan",
        label: "Plan",
        description: "Enter plan mode to design changes before editing",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[task]"),
    },
    BuiltinSpec {
        command: "/review",
        label: "Review",
        description: "Review code changes or a pull request",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[pr or diff]"),
    },
    BuiltinSpec {
        command: "/init",
        label: "Init",
        description: "Initialize repository with a CLAUDE.md guide",
        category: "workflow",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Switch or inspect the active Claude model",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[model]"),
    },
    BuiltinSpec {
        command: "/permissions",
        label: "Permissions",
        description: "View or update tool permission allow/deny rules",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/mcp",
        label: "MCP",
        description: "Manage MCP server connections and authentication",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/config",
        label: "Config",
        description: "Open Claude Code settings and preferences",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/agents",
        label: "Agents",
        description: "Manage custom subagents",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/hooks",
        label: "Hooks",
        description: "Inspect and manage Claude Code lifecycle hooks",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/memory",
        label: "Memory",
        description: "Edit CLAUDE.md memory files",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/theme",
        label: "Theme",
        description: "Change terminal color theme",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show Claude Code version, model, and connectivity",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/cost",
        label: "Cost",
        description: "Show token usage and session cost statistics",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/context",
        label: "Context",
        description: "Visualize current context window allocation",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/doctor",
        label: "Doctor",
        description: "Check Claude Code installation and environment health",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/usage",
        label: "Usage",
        description: "Show plan usage and rate limit status",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Display available Claude Code slash commands",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/rename",
        label: "Rename",
        description: "Rename the current Claude Code session",
        category: "session",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("<name>"),
    },
];

const CODEX_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Resume a previous Codex conversation",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/new",
        label: "New",
        description: "Start a new conversation during this session",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Summarize conversation to preserve context budget",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/review",
        label: "Review",
        description: "Review current code changes and flag issues",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[instructions]"),
    },
    BuiltinSpec {
        command: "/init",
        label: "Init",
        description: "Create an AGENTS.md guide for this workspace",
        category: "workflow",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/plan",
        label: "Plan",
        description: "Draft a step-by-step plan before making edits",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[task]"),
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Choose the active model and reasoning effort",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[model]"),
    },
    BuiltinSpec {
        command: "/approvals",
        label: "Approvals",
        description: "Configure what Codex can execute without asking",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/permissions",
        label: "Permissions",
        description: "Inspect and change sandbox & approval mode",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/mcp",
        label: "MCP",
        description: "List configured MCP tools and servers",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show session configuration and token usage",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/diff",
        label: "Diff",
        description: "Show git diff including untracked files",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Show available Codex slash commands",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
];

const GEMINI_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Browse and resume a previous Gemini conversation",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/chat",
        label: "Chat Checkpoints",
        description: "Save, list, or resume named conversation checkpoints",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("<list|save|resume>"),
    },
    BuiltinSpec {
        command: "/compress",
        label: "Compress",
        description: "Compress chat history into a compact summary",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Compact conversation context",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/clear",
        label: "Clear",
        description: "Clear the conversation screen and history",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/init",
        label: "Init",
        description: "Analyze project and create a GEMINI.md guide",
        category: "workflow",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Select the active Gemini model",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/settings",
        label: "Settings",
        description: "Open interactive Gemini CLI settings",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/theme",
        label: "Theme",
        description: "Change the Gemini CLI color theme",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/mcp",
        label: "MCP",
        description: "List configured MCP servers and tools",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/tools",
        label: "Tools",
        description: "List available Gemini CLI tools",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/memory",
        label: "Memory",
        description: "Show or refresh GEMINI.md context memory",
        category: "info",
        behavior: "terminal_output",
        takes_args: true,
        arg_hint: Some("[show|refresh]"),
    },
    BuiltinSpec {
        command: "/stats",
        label: "Stats",
        description: "Show token counts and session statistics",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show active session status",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Show available Gemini CLI commands",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
];

const OPENCODE_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/new",
        label: "New Session",
        description: "Start a fresh OpenCode conversation",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/sessions",
        label: "Sessions",
        description: "Browse and switch between OpenCode sessions",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Resume a previous OpenCode session",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Summarize and compact the current session",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/init",
        label: "Init",
        description: "Create or update AGENTS.md for this repository",
        category: "workflow",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/review",
        label: "Review",
        description: "Review recent code changes",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[target]"),
    },
    BuiltinSpec {
        command: "/models",
        label: "Models",
        description: "Open interactive provider and model selector",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Switch active provider or model",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[model]"),
    },
    BuiltinSpec {
        command: "/agents",
        label: "Agents",
        description: "Switch active OpenCode agent profile",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/themes",
        label: "Themes",
        description: "Select OpenCode terminal color theme",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show OpenCode session status",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Show OpenCode slash commands",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
];

const GENERIC_SPECS: &[BuiltinSpec] = &[
    BuiltinSpec {
        command: "/resume",
        label: "Resume",
        description: "Resume a previous conversation",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/plan",
        label: "Plan",
        description: "Plan changes step-by-step before editing",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[task]"),
    },
    BuiltinSpec {
        command: "/review",
        label: "Review",
        description: "Review current code changes",
        category: "workflow",
        behavior: "prompt",
        takes_args: true,
        arg_hint: Some("[target]"),
    },
    BuiltinSpec {
        command: "/compact",
        label: "Compact",
        description: "Compact conversation context",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/clear",
        label: "Clear",
        description: "Clear conversation history",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/new",
        label: "New",
        description: "Start a fresh conversation",
        category: "session",
        behavior: "prompt",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/model",
        label: "Model",
        description: "Switch the active AI model",
        category: "interactive",
        behavior: "interactive",
        takes_args: true,
        arg_hint: Some("[model]"),
    },
    BuiltinSpec {
        command: "/mcp",
        label: "MCP",
        description: "Inspect or configure MCP servers",
        category: "interactive",
        behavior: "interactive",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/status",
        label: "Status",
        description: "Show current session status",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/cost",
        label: "Cost",
        description: "Show token usage and session cost",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/context",
        label: "Context",
        description: "Inspect context window usage",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
    BuiltinSpec {
        command: "/help",
        label: "Help",
        description: "Show available slash commands",
        category: "info",
        behavior: "terminal_output",
        takes_args: false,
        arg_hint: None,
    },
];

fn builtin_specs_for_agent(agent: &str) -> &'static [BuiltinSpec] {
    match agent {
        "antigravity" => ANTIGRAVITY_SPECS,
        "claude" => CLAUDE_SPECS,
        "codex" => CODEX_SPECS,
        "gemini" => GEMINI_SPECS,
        "opencode" => OPENCODE_SPECS,
        _ => GENERIC_SPECS,
    }
}

#[derive(Debug, Clone)]
enum ScanKind {
    /// Directory containing `<name>.md` or `<name>.toml` (or 1-level nested `<ns>/<name>.md`).
    CommandFiles { source: &'static str },
    /// Directory containing `<skill-dir>/SKILL.md`.
    SkillDirs { source: &'static str },
}

#[derive(Debug, Clone)]
struct DiscoveryRoot {
    path: PathBuf,
    kind: ScanKind,
}

fn build_discovery_roots(
    agent: &str,
    home_dir: Option<&Path>,
    project_path: Option<&Path>,
) -> Vec<DiscoveryRoot> {
    let mut roots = Vec::new();

    // Project-scoped custom commands & skills have highest custom precedence.
    if let Some(proj) = project_path {
        match agent {
            "claude" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".claude/commands"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".claude/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            "codex" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".codex/prompts"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".codex/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            "opencode" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".opencode/command"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".opencode/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            "gemini" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".gemini/commands"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".gemini/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            "antigravity" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".agents/workflows"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".agent/workflows"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".gemini/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            "cursor" => {
                roots.push(DiscoveryRoot {
                    path: proj.join(".cursor/commands"),
                    kind: ScanKind::CommandFiles { source: "project" },
                });
                roots.push(DiscoveryRoot {
                    path: proj.join(".cursor/skills"),
                    kind: ScanKind::SkillDirs { source: "project" },
                });
            }
            _ => {}
        }
        roots.push(DiscoveryRoot {
            path: proj.join(".agents/skills"),
            kind: ScanKind::SkillDirs { source: "project" },
        });
    }

    // User-scoped custom commands & skills.
    if let Some(home) = home_dir {
        match agent {
            "claude" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".claude/commands"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".claude/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            "codex" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".codex/prompts"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".codex/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            "opencode" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".opencode/command"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".config/opencode/command"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".opencode/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            "gemini" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".gemini/commands"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".gemini/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            "antigravity" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".gemini/antigravity-cli/workflows"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".gemini/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".gemini/antigravity-cli/builtin/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            "cursor" => {
                roots.push(DiscoveryRoot {
                    path: home.join(".cursor/commands"),
                    kind: ScanKind::CommandFiles { source: "user" },
                });
                roots.push(DiscoveryRoot {
                    path: home.join(".cursor/skills"),
                    kind: ScanKind::SkillDirs { source: "skill" },
                });
            }
            _ => {}
        }

        // Cross-agent shared skills directory (`~/.agents/skills`, e.g. gato-chat, gato-media, rex).
        roots.push(DiscoveryRoot {
            path: home.join(".agents/skills"),
            kind: ScanKind::SkillDirs { source: "skill" },
        });
    }

    roots
}

fn read_prefix_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    let single_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut out = String::new();
    for ch in single_line.chars().take(max_chars.saturating_sub(1)) {
        out.push(ch);
    }
    if let Some(last_space) = out.rfind(' ') {
        if last_space > max_chars / 2 {
            out.truncate(last_space);
        }
    }
    out.push('…');
    out
}

fn strip_quotes(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn humanize_command_label(slug: &str) -> String {
    let clean = slug.trim_start_matches('/').trim();
    if clean.is_empty() {
        return "Custom".to_string();
    }
    clean
        .split(['-', '_', ':', '/'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = first.to_uppercase().to_string();
                    word.push_str(chars.as_str());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sanitize_command_slug(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':') {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches(['-', ':', '_']).to_string();
    if cleaned.is_empty() || cleaned.len() > 64 {
        None
    } else {
        Some(cleaned)
    }
}

/// Extract `(name, description, arg_hint)` from a markdown document with
/// optional YAML frontmatter (`--- ... ---`), supporting inline scalars and
/// YAML folded/literal multiline blocks (`>`, `>-`, `|`, `|-`).
pub fn parse_markdown_frontmatter(
    content: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut arg_hint: Option<String> = None;

    let lines: Vec<&str> = content.lines().collect();
    let mut body_start = 0usize;

    if lines.first().is_some_and(|l| l.trim() == "---") {
        let mut idx = 1usize;
        while idx < lines.len() {
            let line = lines[idx];
            if line.trim() == "---" {
                body_start = idx + 1;
                break;
            }
            if let Some((raw_key, raw_val)) = line.split_once(':') {
                if !raw_key.starts_with([' ', '\t']) {
                    let key = raw_key.trim().to_ascii_lowercase();
                    let val_trimmed = raw_val.trim();
                    let resolved = if matches!(val_trimmed, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
                        let mut block = Vec::new();
                        let mut next_idx = idx + 1;
                        while next_idx < lines.len() {
                            let bline = lines[next_idx];
                            if bline.trim() == "---" {
                                break;
                            }
                            if bline.trim().is_empty() {
                                next_idx += 1;
                                continue;
                            }
                            if bline.starts_with([' ', '\t']) {
                                block.push(bline.trim());
                                next_idx += 1;
                            } else {
                                break;
                            }
                        }
                        idx = next_idx.saturating_sub(1);
                        block.join(" ")
                    } else {
                        strip_quotes(val_trimmed)
                    };

                    if !resolved.is_empty() {
                        match key.as_str() {
                            "name" => name = Some(resolved),
                            "description" => description = Some(resolved),
                            "argument-hint" | "argument_hint" | "args" => arg_hint = Some(resolved),
                            _ => {}
                        }
                    }
                }
            }
            idx += 1;
        }
    }

    // Fallback: extract first non-empty plain paragraph or heading from body.
    if description.is_none() {
        for line in &lines[body_start..] {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("```") {
                continue;
            }
            let cleaned = trimmed.trim_start_matches('#').trim();
            if !cleaned.is_empty() {
                description = Some(cleaned.to_string());
                break;
            }
        }
    }

    (name, description, arg_hint)
}

/// Extract `description` from a simple TOML custom command file (e.g. Gemini CLI).
fn parse_toml_command_description(content: &str) -> Option<String> {
    if let Ok(val) = toml::from_str::<toml::Value>(content) {
        if let Some(desc) = val.get("description").and_then(|v| v.as_str()) {
            let trimmed = desc.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn should_skip_internal_skill(slug: &str) -> bool {
    matches!(
        slug,
        "swarm_monitor" | "swarm_narrator" | "swarm_pane" | "swarm-monitor" | "swarm-narrator"
    )
}

fn scan_command_files_dir(
    dir: &Path,
    namespace: Option<&str>,
    source: &'static str,
    agent: &str,
    out: &mut Vec<AgentSlashCommand>,
) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();

    for path in entries.into_iter().take(MAX_ENTRIES_PER_DIR) {
        if out.len() >= MAX_DISCOVERED_COMMANDS {
            return;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }

        if path.is_dir() && namespace.is_none() {
            // Support 1-level namespaced commands (e.g. `.claude/commands/git/commit.md` -> `/git:commit`).
            scan_command_files_dir(&path, Some(file_name), source, agent, out);
            continue;
        }

        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("md") | Some("toml")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let content = read_prefix_utf8(&path, MAX_DOC_READ_BYTES).unwrap_or_default();
        let (fm_name, fm_desc, fm_hint) = if ext.as_deref() == Some("toml") {
            (None, parse_toml_command_description(&content), None)
        } else {
            parse_markdown_frontmatter(&content)
        };

        let raw_slug = match (namespace, fm_name.as_deref()) {
            (Some(ns), _) => format!("{ns}:{stem}"),
            (None, Some(n)) => n.to_string(),
            (None, None) => stem.to_string(),
        };
        let Some(slug) = sanitize_command_slug(&raw_slug) else {
            continue;
        };
        let desc = fm_desc
            .map(|d| truncate_clean(&d, MAX_DESCRIPTION_CHARS))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| format!("Custom {source} command /{slug}"));

        out.push(AgentSlashCommand {
            command: format!("/{slug}"),
            label: humanize_command_label(&slug),
            description: desc,
            category: "custom".to_string(),
            behavior: "prompt".to_string(),
            takes_args: true,
            arg_hint: fm_hint.or_else(|| Some("[args]".to_string())),
            agents: vec![agent.to_string()],
            source: source.to_string(),
        });
    }
}

fn scan_skill_dirs(
    dir: &Path,
    source: &'static str,
    agent: &str,
    out: &mut Vec<AgentSlashCommand>,
) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();

    for path in entries.into_iter().take(MAX_ENTRIES_PER_DIR) {
        if out.len() >= MAX_DISCOVERED_COMMANDS {
            return;
        }
        if !path.is_dir() {
            continue;
        }
        let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if dir_name.starts_with('.') {
            continue;
        }
        let skill_file = path.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let content = read_prefix_utf8(&skill_file, MAX_DOC_READ_BYTES).unwrap_or_default();
        let (fm_name, fm_desc, fm_hint) = parse_markdown_frontmatter(&content);
        let raw_slug = fm_name.as_deref().unwrap_or(dir_name);
        let Some(slug) = sanitize_command_slug(raw_slug) else {
            continue;
        };
        if should_skip_internal_skill(&slug) {
            continue;
        }
        let desc = fm_desc
            .map(|d| truncate_clean(&d, MAX_DESCRIPTION_CHARS))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| format!("Run /{slug} skill"));

        out.push(AgentSlashCommand {
            command: format!("/{slug}"),
            label: humanize_command_label(&slug),
            description: desc,
            category: "custom".to_string(),
            behavior: "prompt".to_string(),
            takes_args: true,
            arg_hint: fm_hint.or_else(|| Some("[args]".to_string())),
            agents: vec![agent.to_string()],
            source: source.to_string(),
        });
    }
}

/// Core uncached catalog builder with injectable `home_dir` for deterministic tests.
pub fn list_agent_slash_commands_with_dirs(
    tool: &str,
    project_path: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<AgentSlashCommand> {
    let agent = canonical_agent_key(tool);
    let mut out: Vec<AgentSlashCommand> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Agent-specific curated built-in commands first (preserves curated behavior/labels).
    for spec in builtin_specs_for_agent(&agent) {
        let key = spec.command.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(spec_to_command(spec, &agent));
        }
    }

    // 2. Universal local Gato Desktop commands (`/fork`, `/gato`).
    for spec in UNIVERSAL_LOCAL_SPECS {
        let key = spec.command.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(spec_to_command(spec, "*"));
        }
    }

    // 3. Dynamically discovered project + user custom commands & skills.
    let roots = build_discovery_roots(&agent, home_dir, project_path);
    let mut discovered = Vec::new();
    for root in roots {
        if discovered.len() >= MAX_DISCOVERED_COMMANDS {
            break;
        }
        if !root.path.is_dir() {
            continue;
        }
        match root.kind {
            ScanKind::CommandFiles { source } => {
                scan_command_files_dir(&root.path, None, source, &agent, &mut discovered);
            }
            ScanKind::SkillDirs { source } => {
                scan_skill_dirs(&root.path, source, &agent, &mut discovered);
            }
        }
    }

    for cmd in discovered {
        let key = cmd.command.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(cmd);
        }
    }

    out
}

struct CacheEntry {
    fetched_at: Instant,
    commands: Vec<AgentSlashCommand>,
}

fn slash_catalog_cache() -> &'static Mutex<HashMap<(String, String), CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String), CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return curated built-in slash commands for `tool` plus dynamically
/// discovered user & project custom commands/skills (TTL-cached & deduplicated).
pub fn list_agent_slash_commands(tool: &str, project_path: Option<&str>) -> Vec<AgentSlashCommand> {
    let agent = canonical_agent_key(tool);
    let normalized_project = project_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cache_key = (agent, normalized_project.clone().unwrap_or_default());

    if let Ok(guard) = slash_catalog_cache().lock() {
        if let Some(entry) = guard.get(&cache_key) {
            if entry.fetched_at.elapsed() < DISCOVERY_CACHE_TTL {
                return entry.commands.clone();
            }
        }
    }

    let home = dirs::home_dir();
    let proj_pb = normalized_project.as_deref().map(PathBuf::from);
    let commands = list_agent_slash_commands_with_dirs(tool, proj_pb.as_deref(), home.as_deref());

    if let Ok(mut guard) = slash_catalog_cache().lock() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(
            cache_key,
            CacheEntry {
                fetched_at: Instant::now(),
                commands: commands.clone(),
            },
        );
    }

    commands
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn normalizes_agent_aliases_cleanly() {
        assert_eq!(canonical_agent_key("agy"), "antigravity");
        assert_eq!(canonical_agent_key("Antigravity-CLI"), "antigravity");
        assert_eq!(canonical_agent_key("claude-code"), "claude");
        assert_eq!(canonical_agent_key("codex"), "codex");
        assert_eq!(canonical_agent_key("gemini-cli"), "gemini");
        assert_eq!(canonical_agent_key("OpenCode"), "opencode");
        assert_eq!(canonical_agent_key("cursor-agent"), "cursor");
        assert_eq!(canonical_agent_key("custom-tool"), "custom-tool");
    }

    #[test]
    fn antigravity_catalog_includes_core_commands_and_local_gato() {
        let tmp = TempDir::new().unwrap();
        let cmds = list_agent_slash_commands_with_dirs("agy", None, Some(tmp.path()));

        let find = |name: &str| cmds.iter().find(|c| c.command == name);

        let swarm = find("/swarm").expect("/swarm missing");
        assert_eq!(swarm.behavior, "prompt");
        assert!(swarm.takes_args);

        let swarm_board = find("/swarm board").expect("/swarm board missing");
        assert_eq!(swarm_board.behavior, "interactive");

        let resume = find("/resume").expect("/resume missing");
        assert_eq!(resume.behavior, "interactive");

        let status = find("/status").expect("/status missing");
        assert_eq!(status.behavior, "terminal_output");

        let gato = find("/gato").expect("/gato missing");
        assert_eq!(gato.behavior, "local_action");
        assert_eq!(gato.agents, vec!["*"]);

        let gato_forever = find("/gato-forever").expect("/gato-forever missing");
        assert_eq!(gato_forever.behavior, "local_action");
        assert_eq!(gato_forever.agents, vec!["*"]);

        let gato_home = find("/gato-home").expect("/gato-home missing");
        assert_eq!(gato_home.behavior, "local_action");
        assert_eq!(gato_home.agents, vec!["*"]);

        let fork = find("/fork").expect("/fork missing");
        assert_eq!(fork.behavior, "local_action");

        for expected in [
            "/plan",
            "/goal",
            "/boost",
            "/grill-me",
            "/teamwork",
            "/learn",
            "/schedule",
            "/browser",
            "/compact",
            "/clear",
            "/model",
            "/mcp",
            "/permissions",
            "/config",
            "/context",
            "/cost",
            "/help",
        ] {
            assert!(find(expected).is_some(), "missing {expected}");
        }
    }

    #[test]
    fn claude_codex_gemini_opencode_each_expose_native_commands() {
        let tmp = TempDir::new().unwrap();

        let claude = list_agent_slash_commands_with_dirs("claude", None, Some(tmp.path()));
        assert!(claude
            .iter()
            .any(|c| c.command == "/doctor" && c.behavior == "terminal_output"));
        assert!(claude
            .iter()
            .any(|c| c.command == "/permissions" && c.behavior == "interactive"));
        assert!(claude
            .iter()
            .any(|c| c.command == "/gato" && c.behavior == "local_action"));

        let codex = list_agent_slash_commands_with_dirs("codex", None, Some(tmp.path()));
        assert!(codex
            .iter()
            .any(|c| c.command == "/approvals" && c.behavior == "interactive"));
        assert!(codex
            .iter()
            .any(|c| c.command == "/new" && c.behavior == "prompt"));
        assert!(codex
            .iter()
            .any(|c| c.command == "/diff" && c.behavior == "terminal_output"));

        let gemini = list_agent_slash_commands_with_dirs("gemini", None, Some(tmp.path()));
        assert!(gemini
            .iter()
            .any(|c| c.command == "/compress" && c.behavior == "prompt"));
        assert!(gemini
            .iter()
            .any(|c| c.command == "/stats" && c.behavior == "terminal_output"));

        let opencode = list_agent_slash_commands_with_dirs("opencode", None, Some(tmp.path()));
        assert!(opencode
            .iter()
            .any(|c| c.command == "/sessions" && c.behavior == "interactive"));
        assert!(opencode
            .iter()
            .any(|c| c.command == "/models" && c.behavior == "interactive"));
    }

    #[test]
    fn discovers_project_and_user_commands_and_skills_without_duplicates() {
        let home = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();

        // Project-level Claude command (including nested namespace).
        let proj_cmds = project.path().join(".claude/commands");
        fs::create_dir_all(proj_cmds.join("git")).unwrap();
        fs::write(
            proj_cmds.join("deploy.md"),
            "---\ndescription: Deploy the current branch to staging\nargument-hint: <env>\n---\n# Deploy\n",
        )
        .unwrap();
        fs::write(
            proj_cmds.join("git/ship.md"),
            "# Ship PR\nRebase and push cleanly.\n",
        )
        .unwrap();
        // Duplicate of built-in `/review` should be ignored in favor of curated built-in.
        fs::write(proj_cmds.join("review.md"), "Custom override attempt").unwrap();

        // Shared user skill with folded YAML description.
        let shared_skill = home.path().join(".agents/skills/gato-chat");
        fs::create_dir_all(&shared_skill).unwrap();
        fs::write(
            shared_skill.join("SKILL.md"),
            "---\nname: gato-chat\ndescription: >-\n  Coordinate across sibling Gato agent sessions\n  using the local chat bus.\n---\n# Body\n",
        )
        .unwrap();

        // Internal swarm helper skill should be skipped.
        let internal_skill = home.path().join(".agents/skills/swarm_monitor");
        fs::create_dir_all(&internal_skill).unwrap();
        fs::write(
            internal_skill.join("SKILL.md"),
            "---\nname: swarm_monitor\ndescription: Internal monitor\n---\n",
        )
        .unwrap();

        let cmds =
            list_agent_slash_commands_with_dirs("claude", Some(project.path()), Some(home.path()));

        let deploy = cmds
            .iter()
            .find(|c| c.command == "/deploy")
            .expect("/deploy");
        assert_eq!(deploy.source, "project");
        assert_eq!(deploy.description, "Deploy the current branch to staging");
        assert_eq!(deploy.arg_hint.as_deref(), Some("<env>"));

        let ship = cmds
            .iter()
            .find(|c| c.command == "/git:ship")
            .expect("/git:ship");
        assert_eq!(ship.source, "project");
        assert_eq!(ship.description, "Ship PR");

        let gato_chat = cmds
            .iter()
            .find(|c| c.command == "/gato-chat")
            .expect("/gato-chat");
        assert_eq!(gato_chat.source, "skill");
        assert!(gato_chat
            .description
            .contains("Coordinate across sibling Gato"));

        assert!(!cmds.iter().any(|c| c.command == "/swarm_monitor"));

        // Ensure `/review` appears exactly once and keeps curated built-in metadata.
        let review_entries: Vec<_> = cmds.iter().filter(|c| c.command == "/review").collect();
        assert_eq!(review_entries.len(), 1);
        assert_eq!(review_entries[0].source, "builtin");
    }

    #[test]
    fn prepare_pty_slash_payload_uses_literal_keys_for_single_line_commands() {
        // Bare no-arg slash command gets trailing space to dismiss autocomplete dropdowns.
        assert_eq!(
            prepare_pty_slash_payload("/resume"),
            SlashDeliveryPlan::LiteralKeys {
                payload: "/resume ".to_string(),
                enter_delay_ms: SLASH_ENTER_DELAY_MS,
            }
        );

        // Long single-line slash command (> 16 bytes!) stays literal so bracketed paste
        // does not break agent slash-command detection.
        assert_eq!(
            prepare_pty_slash_payload("/swarm refactor the entire authentication pipeline cleanly"),
            SlashDeliveryPlan::LiteralKeys {
                payload: "/swarm refactor the entire authentication pipeline cleanly".to_string(),
                enter_delay_ms: SLASH_ENTER_DELAY_MS,
            }
        );

        // Multi-line command delegates to daemon paste delivery so line 1 is not submitted early.
        assert_eq!(
            prepare_pty_slash_payload("/swarm\n1. Fix A\n2. Fix B"),
            SlashDeliveryPlan::DaemonSend {
                message: "/swarm\n1. Fix A\n2. Fix B".to_string(),
            }
        );

        // Non-slash prompts stay on daemon send path.
        assert_eq!(
            prepare_pty_slash_payload("Explain this codebase"),
            SlashDeliveryPlan::DaemonSend {
                message: "Explain this codebase".to_string(),
            }
        );
    }

    #[test]
    fn parses_yaml_frontmatter_folded_and_inline_scalars() {
        let md = "---\nname: \"my-skill\"\ndescription: >-\n  First line of\n  description.\nargument_hint: <target>\n---\nBody text";
        let (name, desc, hint) = parse_markdown_frontmatter(md);
        assert_eq!(name.as_deref(), Some("my-skill"));
        assert_eq!(desc.as_deref(), Some("First line of description."));
        assert_eq!(hint.as_deref(), Some("<target>"));
    }
}
