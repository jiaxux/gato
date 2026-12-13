/**
 * Cross-agent Slash Command query detection, fuzzy ranking, command
 * classification, and terminal-output delta extraction for Gato Desktop Chat.
 *
 * Pure TypeScript module (zero DOM or Tauri dependencies) so it is fast,
 * deterministic, and 100% unit-testable.
 */

export type SlashCommandCategory =
  | "workflow"
  | "session"
  | "interactive"
  | "info"
  | "custom";

export type SlashCommandBehavior =
  | "prompt"
  | "interactive"
  | "terminal_output"
  | "local_action";

export type SlashCommandSource = "builtin" | "user" | "project" | "skill";

export interface AgentSlashCommand {
  command: string;
  label: string;
  description: string;
  category: SlashCommandCategory | string;
  behavior: SlashCommandBehavior | string;
  takesArgs: boolean;
  argHint: string | null;
  agents: string[];
  source?: SlashCommandSource | string;
}

export interface SlashQueryState {
  /** Index of the leading `/` in the composer text. */
  start: number;
  /** End index of the active command token (up to caret or end of token). */
  end: number;
  /** Substring after `/` currently typed (without the leading `/`). */
  query: string;
}

export interface SlashSelectionResult {
  text: string;
  caret: number;
  /** True when the chosen command takes no required args and can execute immediately on Enter/Click. */
  submitImmediately: boolean;
}

export type LocalSlashAction =
  | "gato_rico"
  | "gato_forever"
  | "gato_home"
  | "fork_session"
  | "side_question";

export interface ClassifiedSlashInput {
  isSlash: boolean;
  /** Normalized command including leading slash (e.g. `"/swarm"`, `"/swarm board"`, `"/gato"`). */
  command: string;
  /** Trimmed arguments after the matched command, or `""`. */
  args: string;
  /** Trimmed full input text. */
  raw: string;
  /** Matching catalog command when known. */
  matched: AgentSlashCommand | null;
  /** Resolved execution strategy. */
  behavior: SlashCommandBehavior;
  /** Local UI/action handler when `behavior === "local_action"`. */
  localAction: LocalSlashAction | null;
  /** True when the command resets/clears the conversation (`/clear`, `/new`). */
  clearsConversation: boolean;
  /** True when a non-interactive prompt/unknown command should capture short terminal confirmation deltas. */
  captureTerminalConfirmation: boolean;
}

export interface TerminalDeltaResult {
  text: string;
  lineCount: number;
  truncated: boolean;
  hasMeaningfulOutput: boolean;
}

export const MAX_SLASH_PICKER_RESULTS = 14;
const MAX_DELTA_LINES = 160;
const MAX_DELTA_CHARS = 12_000;

// eslint-disable-next-line no-control-regex
const ANSI_ESCAPE_RE = /\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])/g;
// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

const KNOWN_INTERACTIVE_COMMANDS = new Set([
  "/resume",
  "/model",
  "/models",
  "/permissions",
  "/approvals",
  "/config",
  "/settings",
  "/mcp",
  "/agents",
  "/hooks",
  "/theme",
  "/themes",
  "/vim",
  "/sessions",
  "/chat",
  "/memory",
  "/login",
  "/logout",
  "/plugins",
  "/skills",
  "/keybindings",
  "/swarm board",
]);

const KNOWN_TERMINAL_OUTPUT_COMMANDS = new Set([
  "/status",
  "/cost",
  "/context",
  "/help",
  "/doctor",
  "/usage",
  "/stats",
  "/tools",
  "/about",
  "/diff",
  "/version",
  "/export",
]);

const CONFIRMATION_CAPTURE_COMMANDS = new Set([
  "/compact",
  "/compress",
  "/clear",
  "/new",
  "/rename",
]);

const CLEAR_CONVERSATION_COMMANDS = new Set(["/clear", "/new"]);

export function canonicalAgentKey(rawTool: string): string {
  const lower = rawTool.trim().toLowerCase();
  switch (lower) {
    case "agy":
    case "antigravity":
    case "antigravity-cli":
    case "antigravity_cli":
      return "antigravity";
    case "claude":
    case "claude-code":
    case "claude_code":
    case "aoe-agent":
      return "claude";
    case "codex":
    case "codex-cli":
    case "codex_cli":
    case "openai-codex":
      return "codex";
    case "gemini":
    case "gemini-cli":
    case "gemini_cli":
      return "gemini";
    case "opencode":
    case "open-code":
    case "open_code":
      return "opencode";
    case "cursor":
    case "cursor-agent":
    case "cursor_agent":
      return "cursor";
    case "copilot":
    case "github-copilot":
    case "gh-copilot":
      return "copilot";
    case "kimi":
    case "kimi-cli":
    case "kimi-code":
      return "kimi";
    case "qwen":
    case "qwen-code":
    case "qwen-cli":
      return "qwen";
    default:
      return lower;
  }
}

const LOCAL_GATO_COMMANDS: ReadonlyArray<AgentSlashCommand> = [
  {
    command: "/btw",
    label: "Side Question",
    description: "Ask a quick side question without interrupting the main chat",
    category: "session",
    behavior: "local_action",
    takesArgs: true,
    argHint: "[question]",
    agents: ["*"],
    source: "builtin",
  },
  {
    command: "/fork",
    label: "Fork Session",
    description: "Fork this conversation into a parallel Gato session",
    category: "session",
    behavior: "local_action",
    takesArgs: true,
    argHint: "[title]",
    agents: ["*"],
    source: "builtin",
  },
  {
    command: "/gato",
    label: "Summon Rico",
    description: "Summon Rico (NY12 Golden Shell British Shorthair)",
    category: "custom",
    behavior: "local_action",
    takesArgs: false,
    argHint: null,
    agents: ["*"],
    source: "builtin",
  },
  {
    command: "/gato-forever",
    label: "Rico Forever",
    description: "Keep Rico on screen to playfully follow your mouse cursor",
    category: "custom",
    behavior: "local_action",
    takesArgs: false,
    argHint: null,
    agents: ["*"],
    source: "builtin",
  },
  {
    command: "/gato-home",
    label: "Send Rico Home",
    description: "Send Rico happily back home off-screen",
    category: "custom",
    behavior: "local_action",
    takesArgs: false,
    argHint: null,
    agents: ["*"],
    source: "builtin",
  },
];

/**
 * Instant 0ms fallback slash catalog used before the Tauri IPC
 * `list_agent_slash_commands` call completes (or in browser/test environments).
 */
export function getFallbackSlashCommands(tool: string): AgentSlashCommand[] {
  const agent = canonicalAgentKey(tool);

  const byAgent: Record<string, AgentSlashCommand[]> = {
    antigravity: [
      cmd("/swarm", "Swarm", "Run parallel agents collaborating on a shared message board", "workflow", "prompt", true, "<task>", agent),
      cmd("/swarm board", "Swarm Board", "Open the live swarm board and worker panes in terminal", "interactive", "interactive", false, null, agent),
      cmd("/resume", "Resume", "Browse and resume a previous Antigravity conversation", "interactive", "interactive", true, "[query]", agent),
      cmd("/plan", "Plan", "Draft a careful step-by-step plan before execution", "workflow", "prompt", true, "<task>", agent),
      cmd("/goal", "Goal", "Run an autonomous long-running task until fully achieved", "workflow", "prompt", true, "<objective>", agent),
      cmd("/boost", "Boost", "Boost reasoning depth for complex engineering work", "workflow", "prompt", true, "[task]", agent),
      cmd("/grill-me", "Grill Me", "Interactive design interview to sharpen requirements", "workflow", "prompt", true, "[topic]", agent),
      cmd("/teamwork", "Teamwork", "Coordinate specialized agents to tackle a shared goal", "workflow", "prompt", true, "<task>", agent),
      cmd("/learn", "Learn", "Save a workflow rule or lesson for future sessions", "workflow", "prompt", true, "[lesson]", agent),
      cmd("/schedule", "Schedule", "Create a recurring cron schedule or one-shot timer", "workflow", "prompt", true, "<schedule>", agent),
      cmd("/browser", "Browser", "Open or automate the integrated browser workflow", "workflow", "prompt", true, "[url or task]", agent),
      cmd("/compact", "Compact", "Summarize conversation context to free context window", "session", "prompt", true, "[focus]", agent),
      cmd("/clear", "Clear", "Clear conversation history and start fresh", "session", "prompt", false, null, agent),
      cmd("/new", "New Thread", "Start a fresh conversation thread", "session", "prompt", false, null, agent),
      cmd("/model", "Model", "Switch the active AI model", "interactive", "interactive", true, "[model]", agent),
      cmd("/mcp", "MCP", "Inspect and manage connected MCP servers", "interactive", "interactive", false, null, agent),
      cmd("/permissions", "Permissions", "Manage tool approvals and sandbox permissions", "interactive", "interactive", false, null, agent),
      cmd("/config", "Config", "Open Antigravity configuration settings", "interactive", "interactive", false, null, agent),
      cmd("/status", "Status", "Show active session, model, and workspace status", "info", "terminal_output", false, null, agent),
      cmd("/context", "Context", "Inspect current context window usage", "info", "terminal_output", false, null, agent),
      cmd("/cost", "Cost", "Show token usage and quota summary", "info", "terminal_output", false, null, agent),
      cmd("/help", "Help", "Show available slash commands and keybindings", "info", "terminal_output", false, null, agent),
    ],
    claude: [
      cmd("/resume", "Resume", "Resume a previous Claude Code conversation", "interactive", "interactive", true, "[session]", agent),
      cmd("/compact", "Compact", "Compact conversation with optional focus instructions", "session", "prompt", true, "[instructions]", agent),
      cmd("/clear", "Clear", "Clear conversation history and reset context", "session", "prompt", false, null, agent),
      cmd("/plan", "Plan", "Enter plan mode to design changes before editing", "workflow", "prompt", true, "[task]", agent),
      cmd("/review", "Review", "Review code changes or a pull request", "workflow", "prompt", true, "[pr or diff]", agent),
      cmd("/init", "Init", "Initialize repository with a CLAUDE.md guide", "workflow", "prompt", false, null, agent),
      cmd("/model", "Model", "Switch or inspect the active Claude model", "interactive", "interactive", true, "[model]", agent),
      cmd("/permissions", "Permissions", "View or update tool permission allow/deny rules", "interactive", "interactive", false, null, agent),
      cmd("/mcp", "MCP", "Manage MCP server connections and authentication", "interactive", "interactive", false, null, agent),
      cmd("/config", "Config", "Open Claude Code settings and preferences", "interactive", "interactive", false, null, agent),
      cmd("/agents", "Agents", "Manage custom subagents", "interactive", "interactive", false, null, agent),
      cmd("/hooks", "Hooks", "Inspect and manage Claude Code lifecycle hooks", "interactive", "interactive", false, null, agent),
      cmd("/status", "Status", "Show Claude Code version, model, and connectivity", "info", "terminal_output", false, null, agent),
      cmd("/cost", "Cost", "Show token usage and session cost statistics", "info", "terminal_output", false, null, agent),
      cmd("/context", "Context", "Visualize current context window allocation", "info", "terminal_output", false, null, agent),
      cmd("/doctor", "Doctor", "Check Claude Code installation and environment health", "info", "terminal_output", false, null, agent),
      cmd("/usage", "Usage", "Show plan usage and rate limit status", "info", "terminal_output", false, null, agent),
      cmd("/help", "Help", "Display available Claude Code slash commands", "info", "terminal_output", false, null, agent),
    ],
    codex: [
      cmd("/resume", "Resume", "Resume a previous Codex conversation", "interactive", "interactive", false, null, agent),
      cmd("/new", "New", "Start a new conversation during this session", "session", "prompt", false, null, agent),
      cmd("/compact", "Compact", "Summarize conversation to preserve context budget", "session", "prompt", false, null, agent),
      cmd("/review", "Review", "Review current code changes and flag issues", "workflow", "prompt", true, "[instructions]", agent),
      cmd("/init", "Init", "Create an AGENTS.md guide for this workspace", "workflow", "prompt", false, null, agent),
      cmd("/plan", "Plan", "Draft a step-by-step plan before making edits", "workflow", "prompt", true, "[task]", agent),
      cmd("/model", "Model", "Choose the active model and reasoning effort", "interactive", "interactive", true, "[model]", agent),
      cmd("/approvals", "Approvals", "Configure what Codex can execute without asking", "interactive", "interactive", false, null, agent),
      cmd("/permissions", "Permissions", "Inspect and change sandbox & approval mode", "interactive", "interactive", false, null, agent),
      cmd("/mcp", "MCP", "List configured MCP tools and servers", "interactive", "interactive", false, null, agent),
      cmd("/status", "Status", "Show session configuration and token usage", "info", "terminal_output", false, null, agent),
      cmd("/diff", "Diff", "Show git diff including untracked files", "info", "terminal_output", false, null, agent),
      cmd("/help", "Help", "Show available Codex slash commands", "info", "terminal_output", false, null, agent),
    ],
    gemini: [
      cmd("/resume", "Resume", "Browse and resume a previous Gemini conversation", "interactive", "interactive", false, null, agent),
      cmd("/compress", "Compress", "Compress chat history into a compact summary", "session", "prompt", false, null, agent),
      cmd("/clear", "Clear", "Clear the conversation screen and history", "session", "prompt", false, null, agent),
      cmd("/init", "Init", "Analyze project and create a GEMINI.md guide", "workflow", "prompt", false, null, agent),
      cmd("/model", "Model", "Select the active Gemini model", "interactive", "interactive", false, null, agent),
      cmd("/settings", "Settings", "Open interactive Gemini CLI settings", "interactive", "interactive", false, null, agent),
      cmd("/mcp", "MCP", "List configured MCP servers and tools", "info", "terminal_output", false, null, agent),
      cmd("/tools", "Tools", "List available Gemini CLI tools", "info", "terminal_output", false, null, agent),
      cmd("/memory", "Memory", "Show or refresh GEMINI.md context memory", "info", "terminal_output", true, "[show|refresh]", agent),
      cmd("/stats", "Stats", "Show token counts and session statistics", "info", "terminal_output", false, null, agent),
      cmd("/status", "Status", "Show active session status", "info", "terminal_output", false, null, agent),
      cmd("/help", "Help", "Show available Gemini CLI commands", "info", "terminal_output", false, null, agent),
    ],
    opencode: [
      cmd("/new", "New Session", "Start a fresh OpenCode conversation", "session", "prompt", false, null, agent),
      cmd("/sessions", "Sessions", "Browse and switch between OpenCode sessions", "interactive", "interactive", false, null, agent),
      cmd("/resume", "Resume", "Resume a previous OpenCode session", "interactive", "interactive", false, null, agent),
      cmd("/compact", "Compact", "Summarize and compact the current session", "session", "prompt", false, null, agent),
      cmd("/init", "Init", "Create or update AGENTS.md for this repository", "workflow", "prompt", false, null, agent),
      cmd("/review", "Review", "Review recent code changes", "workflow", "prompt", true, "[target]", agent),
      cmd("/models", "Models", "Open interactive provider and model selector", "interactive", "interactive", false, null, agent),
      cmd("/model", "Model", "Switch active provider or model", "interactive", "interactive", true, "[model]", agent),
      cmd("/status", "Status", "Show OpenCode session status", "info", "terminal_output", false, null, agent),
      cmd("/help", "Help", "Show OpenCode slash commands", "info", "terminal_output", false, null, agent),
    ],
  };

  const base = byAgent[agent] ?? [
    cmd("/resume", "Resume", "Resume a previous conversation", "interactive", "interactive", false, null, agent),
    cmd("/plan", "Plan", "Plan changes step-by-step before editing", "workflow", "prompt", true, "[task]", agent),
    cmd("/review", "Review", "Review current code changes", "workflow", "prompt", true, "[target]", agent),
    cmd("/compact", "Compact", "Compact conversation context", "session", "prompt", false, null, agent),
    cmd("/clear", "Clear", "Clear conversation history", "session", "prompt", false, null, agent),
    cmd("/model", "Model", "Switch the active AI model", "interactive", "interactive", true, "[model]", agent),
    cmd("/status", "Status", "Show current session status", "info", "terminal_output", false, null, agent),
    cmd("/cost", "Cost", "Show token usage and session cost", "info", "terminal_output", false, null, agent),
    cmd("/context", "Context", "Inspect context window usage", "info", "terminal_output", false, null, agent),
    cmd("/help", "Help", "Show available slash commands", "info", "terminal_output", false, null, agent),
  ];

  const seen = new Set(base.map((item) => item.command.toLowerCase()));
  const out = [...base];
  for (const local of LOCAL_GATO_COMMANDS) {
    if (!seen.has(local.command.toLowerCase())) {
      out.push(local);
    }
  }
  return out;
}

function cmd(
  command: string,
  label: string,
  description: string,
  category: SlashCommandCategory,
  behavior: SlashCommandBehavior,
  takesArgs: boolean,
  argHint: string | null,
  agent: string,
): AgentSlashCommand {
  return {
    command,
    label,
    description,
    category,
    behavior,
    takesArgs,
    argHint,
    agents: [agent],
    source: "builtin",
  };
}

/**
 * Detect whether the composer cursor sits inside a leading `/` slash command
 * token so the `/` command picker can open cleanly without ever colliding with:
 * - file paths mid-sentence (`"inspect /Users/dev/app.ts"`),
 * - absolute file paths at line start (`"/Users/dev/app.ts"` — contains a second `/`),
 * - URLs (`"https://example.com"`),
 * - arguments after a space (`"/swarm build feature"`).
 */
export function detectSlashQuery(
  text: string,
  caret: number,
): SlashQueryState | null {
  const clampedCaret = Math.max(0, Math.min(caret, text.length));
  const before = text.slice(0, clampedCaret);

  // Only trigger on the first line (never after a newline).
  if (before.includes("\n") || before.includes("\r")) {
    return null;
  }

  // Must start (ignoring leading spaces/tabs) with `/`.
  const match = /^([ \t]*)\/([^\s/]*)$/.exec(before);
  if (!match) {
    return null;
  }

  const leadingWs = match[1] ?? "";
  const query = match[2] ?? "";
  const start = leadingWs.length;

  // Extend `end` across the rest of the current non-whitespace token, but abort
  // if the full token contains another `/` (e.g. caret in `/Users|/dev/file`).
  let end = clampedCaret;
  while (end < text.length && !/\s/.test(text[end]!)) {
    if (text[end] === "/") {
      return null;
    }
    end += 1;
  }

  return { start, end, query };
}

function fuzzySubsequenceScore(haystack: string, needle: string): number {
  let hIdx = 0;
  let score = 0;
  let streak = 0;
  for (let nIdx = 0; nIdx < needle.length; nIdx += 1) {
    const ch = needle[nIdx]!;
    const found = haystack.indexOf(ch, hIdx);
    if (found < 0) return -1;
    if (found === hIdx) {
      streak += 1;
      score += 12 + streak * 4;
    } else {
      streak = 0;
      const prev = haystack[found - 1];
      const atBoundary = prev === "-" || prev === "_" || prev === ":" || prev === " ";
      score += atBoundary ? 10 : 4;
    }
    hIdx = found + 1;
  }
  return score;
}

/**
 * Fuzzy-rank and filter `catalog` for `query` (the text after `/`).
 */
export function rankSlashCommands(
  catalog: ReadonlyArray<AgentSlashCommand>,
  query: string,
  maxResults = MAX_SLASH_PICKER_RESULTS,
): AgentSlashCommand[] {
  const q = query.trim().toLowerCase().replace(/^\/+/, "");
  if (!q) {
    return catalog.slice(0, maxResults);
  }

  const scored: Array<{ item: AgentSlashCommand; score: number; index: number }> = [];

  for (let i = 0; i < catalog.length; i += 1) {
    const item = catalog[i]!;
    const name = item.command.toLowerCase().replace(/^\/+/, "");
    const label = item.label.toLowerCase();
    const desc = item.description.toLowerCase();
    const isBuiltin = (item.source ?? "builtin") === "builtin";
    const builtinBonus = isBuiltin ? 25 : 0;

    let score = -1;
    if (name === q) {
      score = 1000 + builtinBonus;
    } else if (name.startsWith(q)) {
      score = 800 + builtinBonus - Math.min(40, name.length - q.length);
    } else if (name.includes(` ${q}`) || name.includes(`-${q}`) || name.includes(`:${q}`)) {
      score = 650 + builtinBonus;
    } else if (name.includes(q)) {
      score = 520 + builtinBonus;
    } else {
      const fuzzy = fuzzySubsequenceScore(name, q);
      if (fuzzy >= 0) {
        score = 350 + Math.min(120, fuzzy) + builtinBonus;
      } else if (label.startsWith(q)) {
        score = 300 + builtinBonus;
      } else if (label.includes(q)) {
        score = 240 + builtinBonus;
      } else if (desc.includes(q)) {
        score = 160 + builtinBonus;
      }
    }

    if (score >= 0) {
      scored.push({ item, score, index: i });
    }
  }

  scored.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return a.index - b.index;
  });

  return scored.slice(0, maxResults).map((entry) => entry.item);
}

/**
 * Pure circular keyboard index helper for `ArrowDown` / `ArrowUp` navigation.
 */
export function stepSlashActiveIndex(
  current: number,
  delta: 1 | -1,
  total: number,
): number {
  if (total <= 0) return 0;
  const normalized = Math.max(0, Math.min(current, total - 1));
  return (normalized + delta + total) % total;
}

/**
 * Apply a picked slash command into the composer draft.
 *
 * - `mode === "execute"` (Enter / click): immediately executes no-arg local,
 *   interactive, info, or reset commands when there are no trailing args, while
 *   inserting `"/cmd "` with focus ready when the command takes arguments.
 * - `mode === "complete"` (Tab): always completes into the composer with a
 *   trailing space so the user can add optional arguments.
 */
export function applySlashSelection(
  draft: string,
  queryState: SlashQueryState,
  selected: AgentSlashCommand,
  mode: "execute" | "complete" = "execute",
): SlashSelectionResult {
  const before = draft.slice(0, queryState.start);
  const after = draft.slice(queryState.end);
  const hasTrailingContent = after.trim().length > 0;

  if (mode === "execute" && !hasTrailingContent && !selected.takesArgs) {
    return {
      text: selected.command,
      caret: selected.command.length,
      submitImmediately: true,
    };
  }

  // Interactive no-arg commands like `/resume` or `/model` that accept optional args
  // still feel best launching immediately on Enter when the user hasn't typed args.
  const quickLaunchInteractive =
    mode === "execute" &&
    !hasTrailingContent &&
    selected.behavior === "interactive" &&
    selected.argHint !== null &&
    selected.argHint.startsWith("[");

  if (quickLaunchInteractive) {
    return {
      text: selected.command,
      caret: selected.command.length,
      submitImmediately: true,
    };
  }

  const needsSpace = after.length === 0 || !/^\s/.test(after);
  const insertion = needsSpace ? `${selected.command} ` : selected.command;
  const nextText = `${before}${insertion}${after}`;
  const nextCaret = before.length + insertion.length;

  return {
    text: nextText,
    caret: nextCaret,
    submitImmediately: false,
  };
}

/**
 * Classify a submitted Chat composer message against the active agent's slash
 * command catalog.
 *
 * Correctly distinguishes:
 * - File paths (`/Users/jixing/file.png` -> NOT a slash command!)
 * - Local Gato actions (`/gato` -> Rico cameo; `/fork` -> native Gato fork)
 * - Multi-word commands (`/swarm board` -> interactive vs `/swarm build X` -> prompt)
 * - Interactive TUI commands (`/resume`, `/model`, `/permissions`, `/config`, `/mcp`)
 * - Terminal-output info commands (`/status`, `/cost`, `/context`, `/help`, `/doctor`)
 * - Prompt / workflow commands (`/swarm <task>`, `/plan <task>`, `/compact`, `/clear`)
 * - Unknown `/foo` commands (prompt + terminal confirmation delta fallback)
 */
export function classifySlashInput(
  rawInput: string,
  catalog: ReadonlyArray<AgentSlashCommand>,
): ClassifiedSlashInput {
  const raw = rawInput.trim();
  if (!raw.startsWith("/")) {
    return nonSlashResult(raw);
  }

  const firstTokenEnd = raw.search(/\s/);
  const firstToken = firstTokenEnd < 0 ? raw : raw.slice(0, firstTokenEnd);

  // Reject bare `/` or absolute filesystem paths like `/Users/jixing/foo.png` or `/tmp/a`.
  if (firstToken.length <= 1 || firstToken.slice(1).includes("/")) {
    return nonSlashResult(raw);
  }

  const lowerRaw = raw.toLowerCase();
  const lowerFirst = firstToken.toLowerCase();

  // 1. Built-in local Easter Eggs `/gato`, `/gato-forever`, `/gato-home` always work across all agents.
  if (
    lowerFirst === "/gato" ||
    lowerFirst === "/gato-forever" ||
    lowerFirst === "/gato-home"
  ) {
    const localAction: LocalSlashAction =
      lowerFirst === "/gato-forever"
        ? "gato_forever"
        : lowerFirst === "/gato-home"
          ? "gato_home"
          : "gato_rico";
    const matched =
      catalog.find((c) => c.command.toLowerCase() === lowerFirst) ??
      LOCAL_GATO_COMMANDS.find((c) => c.command === lowerFirst) ??
      null;
    return {
      isSlash: true,
      command: lowerFirst,
      args: firstTokenEnd < 0 ? "" : raw.slice(firstTokenEnd).trim(),
      raw,
      matched,
      behavior: "local_action",
      localAction,
      clearsConversation: false,
      captureTerminalConfirmation: false,
    };
  }

  // 2. Match longest catalog entry first (so `/swarm board` beats `/swarm`).
  let bestMatch: AgentSlashCommand | null = null;
  let bestLen = 0;

  for (const entry of catalog) {
    const entryLower = entry.command.trim().toLowerCase();
    if (!entryLower.startsWith("/")) continue;
    const isExact = lowerRaw === entryLower;
    const isPrefixWithBoundary =
      lowerRaw.startsWith(entryLower) &&
      raw.length > entryLower.length &&
      /\s/.test(raw[entryLower.length]!);

    if ((isExact || isPrefixWithBoundary) && entryLower.length > bestLen) {
      bestMatch = entry;
      bestLen = entryLower.length;
    }
  }

  // Also detect `/swarm board` even if caller passed an empty/partial catalog.
  if (
    !bestMatch &&
    (lowerRaw === "/swarm board" ||
      (lowerRaw.startsWith("/swarm board") &&
        raw.length > "/swarm board".length &&
        /\s/.test(raw["/swarm board".length]!)))
  ) {
    const args = raw.slice("/swarm board".length).trim();
    return {
      isSlash: true,
      command: "/swarm board",
      args,
      raw,
      matched: null,
      behavior: "interactive",
      localAction: null,
      clearsConversation: false,
      captureTerminalConfirmation: false,
    };
  }

  const matchedCommand = bestMatch ? bestMatch.command : firstToken;
  const matchedLower = matchedCommand.toLowerCase();
  const args = bestMatch
    ? raw.slice(bestLen).trim()
    : firstTokenEnd < 0
      ? ""
      : raw.slice(firstTokenEnd).trim();

  // Local `/btw` handling (opens/asks out-of-band Antigravity-style Side Question panel).
  if (matchedLower === "/btw") {
    return {
      isSlash: true,
      command: "/btw",
      args,
      raw,
      matched:
        bestMatch ??
        LOCAL_GATO_COMMANDS.find((c) => c.command === "/btw") ??
        null,
      behavior: "local_action",
      localAction: "side_question",
      clearsConversation: false,
      captureTerminalConfirmation: false,
    };
  }

  // Local `/fork` handling (native Gato fork with PTY fallback in SessionChatPane).
  if (matchedLower === "/fork") {
    return {
      isSlash: true,
      command: "/fork",
      args,
      raw,
      matched: bestMatch,
      behavior: "local_action",
      localAction: "fork_session",
      clearsConversation: false,
      captureTerminalConfirmation: true,
    };
  }

  // Resolve behavior from catalog entry or curated built-in fallback tables.
  let behavior: SlashCommandBehavior;
  if (bestMatch) {
    behavior = normalizeBehavior(bestMatch.behavior);
  } else if (KNOWN_INTERACTIVE_COMMANDS.has(matchedLower)) {
    behavior = "interactive";
  } else if (KNOWN_TERMINAL_OUTPUT_COMMANDS.has(matchedLower)) {
    behavior = "terminal_output";
  } else {
    behavior = "prompt";
  }

  // Special case: `/model sonnet` or `/model gpt-5` WITH explicit args in some CLIs
  // applies immediately without needing interactive menu, whereas bare `/model`
  // opens the interactive picker! Keep `/model` interactive when bare; when args are
  // provided for `/model <id>`, still capture terminal confirmation output!
  if (
    (matchedLower === "/model" || matchedLower === "/models") &&
    args.length > 0
  ) {
    behavior = "terminal_output";
  }

  const clearsConversation = CLEAR_CONVERSATION_COMMANDS.has(matchedLower);
  const captureTerminalConfirmation =
    behavior === "prompt" &&
    (CONFIRMATION_CAPTURE_COMMANDS.has(matchedLower) ||
      (matchedLower === "/swarm" && args.length === 0) ||
      bestMatch === null);

  return {
    isSlash: true,
    command: matchedCommand,
    args,
    raw,
    matched: bestMatch,
    behavior,
    localAction: null,
    clearsConversation,
    captureTerminalConfirmation,
  };
}

function nonSlashResult(raw: string): ClassifiedSlashInput {
  return {
    isSlash: false,
    command: "",
    args: "",
    raw,
    matched: null,
    behavior: "prompt",
    localAction: null,
    clearsConversation: false,
    captureTerminalConfirmation: false,
  };
}

function normalizeBehavior(raw: string): SlashCommandBehavior {
  switch (raw) {
    case "interactive":
      return "interactive";
    case "terminal_output":
      return "terminal_output";
    case "local_action":
      return "local_action";
    default:
      return "prompt";
  }
}

/** Strip ANSI escape sequences and non-printable terminal control bytes. */
export function stripAnsi(raw: string): string {
  return raw
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    .replace(ANSI_ESCAPE_RE, "")
    .replace(CONTROL_CHAR_RE, "");
}

function isTerminalChromeLine(line: string): boolean {
  const t = line.trim();
  if (!t) return false;
  // Pure horizontal box rules / dividers (`─────`, `━━━━`, `════`, `-----`).
  if (/^[─━═┄┅┈┉\-_=~·•*╭╮╰╯┌┐└┘├┤┬┴┼│┃]+$/.test(t)) {
    return true;
  }
  // Bare prompt glyph with no content (`>`, `❯`, `›`, `$`, `%`, `λ`).
  if (/^[>❯›$%λ»]+$/.test(t)) {
    return true;
  }
  // Common TUI bottom hint bars (e.g. "? for shortcuts", "shift+tab to cycle").
  if (
    /^\?\s*for\s+shortcuts/i.test(t) ||
    /^ctrl\+c\s+to\s+(exit|cancel|interrupt)/i.test(t) ||
    /^esc\s+to\s+(cancel|close|interrupt)/i.test(t)
  ) {
    return true;
  }
  return false;
}

function isEchoedCommandLine(line: string, normalizedCommand: string): boolean {
  const t = line.trim();
  if (!t || !normalizedCommand) return false;
  const strippedPrompt = t.replace(/^[>❯›$%λ»\s]+/, "").trim().toLowerCase();
  return (
    strippedPrompt === normalizedCommand ||
    strippedPrompt.startsWith(`${normalizedCommand} `)
  );
}

/**
 * Extract ONLY the new meaningful terminal lines printed after executing
 * `command` (comparing `beforeRaw` snapshot against `afterRaw` snapshot),
 * stripping ANSI codes, echoed prompt lines, and TUI divider/footer chrome.
 */
export function extractTerminalCommandDelta(
  beforeRaw: string,
  afterRaw: string,
  command: string,
): TerminalDeltaResult {
  const beforeLines = stripAnsi(beforeRaw)
    .split("\n")
    .map((l) => l.trimEnd());
  const afterLines = stripAnsi(afterRaw)
    .split("\n")
    .map((l) => l.trimEnd());

  // Trim trailing blank lines from both buffers before aligning.
  while (beforeLines.length > 0 && beforeLines[beforeLines.length - 1] === "") {
    beforeLines.pop();
  }
  while (afterLines.length > 0 && afterLines[afterLines.length - 1] === "") {
    afterLines.pop();
  }

  // Build anchor lines from `beforeLines` with trailing blank & TUI chrome lines
  // (such as `────` dividers and bare `❯ ` prompts) stripped so suffix matching
  // NEVER falsely anchors on the new bottom prompt bar rendered after output!
  const beforeAnchorLines = [...beforeLines];
  while (
    beforeAnchorLines.length > 0 &&
    (beforeAnchorLines[beforeAnchorLines.length - 1] === "" ||
      isTerminalChromeLine(beforeAnchorLines[beforeAnchorLines.length - 1]!))
  ) {
    beforeAnchorLines.pop();
  }

  let newLines: string[];

  if (beforeLines.length === 0) {
    newLines = afterLines;
  } else if (
    beforeLines.length === afterLines.length &&
    beforeLines.every((line, idx) => line === afterLines[idx])
  ) {
    newLines = [];
  } else {
    const anchorWindow = Math.min(40, beforeAnchorLines.length);
    let splitIdx = -1;

    // 1. Prefer longest contiguous suffix of `beforeAnchorLines` found in `afterLines`
    //    (handles scrolling terminals where top lines shifted off).
    const minMatchLen = anchorWindow >= 2 ? 2 : 1;
    for (let matchLen = anchorWindow; matchLen >= minMatchLen; matchLen -= 1) {
      const suffixStart = beforeAnchorLines.length - matchLen;
      for (let aStart = afterLines.length - matchLen; aStart >= 0; aStart -= 1) {
        let allEq = true;
        for (let k = 0; k < matchLen; k += 1) {
          if (beforeAnchorLines[suffixStart + k] !== afterLines[aStart + k]) {
            allEq = false;
            break;
          }
        }
        if (allEq) {
          splitIdx = aStart + matchLen;
          break;
        }
      }
      if (splitIdx >= 0) break;
    }

    // Single-line anchor fallback when only the last non-chrome line survived scrolling.
    if (splitIdx < 0 && beforeAnchorLines.length >= 2) {
      const lastAnchor = beforeAnchorLines[beforeAnchorLines.length - 1]!;
      for (let aIdx = afterLines.length - 1; aIdx >= 0; aIdx -= 1) {
        if (afterLines[aIdx] === lastAnchor) {
          splitIdx = aIdx + 1;
          break;
        }
      }
    }

    const normalizedCmd = command.trim().toLowerCase();

    if (splitIdx >= 0) {
      newLines = afterLines.slice(splitIdx);
      // If the echoed command appears inside the new slice, advance right past it.
      for (let i = newLines.length - 1; i >= 0; i -= 1) {
        if (isEchoedCommandLine(newLines[i]!, normalizedCmd)) {
          newLines = newLines.slice(i + 1);
          break;
        }
      }
    } else {
      // 2. Screen scrolled past all anchors or redrew in-place (alternate screen):
      //    anchor on the last echoed command line if present, else diff lines.
      let cmdLineIdx = -1;
      for (let i = afterLines.length - 1; i >= 0; i -= 1) {
        if (isEchoedCommandLine(afterLines[i]!, normalizedCmd)) {
          cmdLineIdx = i;
          break;
        }
      }
      if (cmdLineIdx >= 0) {
        newLines = afterLines.slice(cmdLineIdx + 1);
      } else {
        let commonPrefix = 0;
        const minLen = Math.min(beforeLines.length, afterLines.length);
        while (
          commonPrefix < minLen &&
          beforeLines[commonPrefix] === afterLines[commonPrefix]
        ) {
          commonPrefix += 1;
        }
        const beforeSet = new Set(
          beforeLines
            .map((l) => l.trim())
            .filter((l) => l.length > 0),
        );
        newLines = afterLines
          .slice(commonPrefix)
          .filter((l) => l.trim().length === 0 || !beforeSet.has(l.trim()));
      }
    }
  }

  // Strip leading echoed command line and leading/trailing TUI chrome & blank lines.
  const normalizedCmd = command.trim().toLowerCase();
  const cleaned: string[] = [];
  let sawContent = false;

  for (const line of newLines) {
    const trimmed = line.trim();
    if (!sawContent) {
      if (!trimmed) continue;
      if (isEchoedCommandLine(line, normalizedCmd)) continue;
      if (isTerminalChromeLine(line)) continue;
      sawContent = true;
    }
    if (isTerminalChromeLine(line)) {
      continue;
    }
    if (!trimmed) {
      if (cleaned.length > 0 && cleaned[cleaned.length - 1] !== "") {
        cleaned.push("");
      }
      continue;
    }
    cleaned.push(line);
  }

  while (cleaned.length > 0 && cleaned[cleaned.length - 1] === "") {
    cleaned.pop();
  }

  let truncated = false;
  let bounded = cleaned;
  if (bounded.length > MAX_DELTA_LINES) {
    bounded = bounded.slice(0, MAX_DELTA_LINES);
    truncated = true;
  }

  let text = bounded.join("\n").trim();
  if (text.length > MAX_DELTA_CHARS) {
    text = `${text.slice(0, MAX_DELTA_CHARS - 1).trimEnd()}…`;
    truncated = true;
  }

  const lineCount = text.length > 0 ? text.split("\n").length : 0;
  return {
    text,
    lineCount,
    truncated,
    hasMeaningfulOutput: text.length > 0,
  };
}
