/**
 * Canonical AI agent brand icon resolution for Web Push, Service Worker,
 * and in-app toast notifications.
 *
 * Mirrors the 9 bundled brand PNGs under `web/public/agent-icons/` (and
 * server-side `src/tui/agent_icons.rs`), returning `null` for tools without
 * a bundled brand icon so callers cleanly fall back to Gato's default icon.
 */

const BUNDLED_AGENT_ICONS = new Set([
  "antigravity",
  "claude",
  "codex",
  "copilot",
  "cursor",
  "gemini",
  "kimi",
  "opencode",
  "qwen",
]);

const TOOL_DISPLAY_NAMES: Record<string, string> = {
  antigravity: "Antigravity",
  claude: "Claude",
  codex: "Codex",
  copilot: "GitHub Copilot",
  cursor: "Cursor",
  gemini: "Gemini",
  kimi: "Kimi",
  opencode: "OpenCode",
  qwen: "Qwen",
};

/** Same-origin strict allowlist for `/agent-icons/<canonical>.png` paths. */
const SAFE_AGENT_ICON_PATH_RE = /^\/agent-icons\/([a-z0-9-]+)\.png$/;

/** Map raw tool identifiers and aliases (e.g. `agy`, `claude-code`, `open-code`,
 *  `github-copilot`, `cursor-agent`, `agent`, `kimi-code`) to their bundled
 *  canonical icon slug, or `null` if no brand PNG is bundled. */
export function canonicalAgentIconName(tool: string | null | undefined): string | null {
  if (!tool) return null;
  const normalized = tool.trim().toLowerCase();
  if (!normalized) return null;

  if (BUNDLED_AGENT_ICONS.has(normalized)) return normalized;
  if (normalized === "agy" || normalized.startsWith("antigravity")) return "antigravity";
  if (normalized === "claude-code" || normalized.startsWith("claude")) return "claude";
  if (normalized.startsWith("codex")) return "codex";
  if (normalized === "github-copilot" || normalized.startsWith("copilot")) return "copilot";
  if (normalized === "agent" || normalized === "cursor-agent" || normalized.startsWith("cursor")) return "cursor";
  if (normalized.startsWith("gemini")) return "gemini";
  if (normalized === "kimi-code" || normalized.startsWith("kimi")) return "kimi";
  if (normalized === "open-code" || normalized.startsWith("opencode")) return "opencode";
  if (normalized.startsWith("qwen")) return "qwen";

  return null;
}

/** Return the same-origin `/agent-icons/<canonical>.png` URL for a tool, or `null`. */
export function getAgentIconUrl(tool: string | null | undefined): string | null {
  const canonical = canonicalAgentIconName(tool);
  return canonical ? `/agent-icons/${canonical}.png` : null;
}

/** Resolve a safe same-origin agent brand icon URL from an optional push/toast
 *  `icon` field and/or `tool` name. Rejects external URLs, protocol schemes,
 *  and path traversal; returns `null` when neither resolves to a known bundled icon. */
export function resolveSafeAgentIconUrl(icon?: string | null, tool?: string | null): string | null {
  if (typeof icon === "string") {
    const match = SAFE_AGENT_ICON_PATH_RE.exec(icon.trim());
    const slug = match?.[1];
    if (slug && BUNDLED_AGENT_ICONS.has(slug)) {
      return `/agent-icons/${slug}.png`;
    }
  }
  return getAgentIconUrl(tool);
}

/** Human-friendly display name for a known agent tool, or `null`. */
export function getAgentDisplayName(tool: string | null | undefined): string | null {
  const canonical = canonicalAgentIconName(tool);
  return canonical ? (TOOL_DISPLAY_NAMES[canonical] ?? null) : null;
}
