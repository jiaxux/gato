/**
 * Modern Editorial Session Chat Pane for Gato Desktop.
 *
 * Unifies structured ACP sessions, live local JSONL transcripts (Claude, Codex,
 * Antigravity, Gemini), and clean Terminal Mirror fallback into a calm,
 * 2026 Orca / Claude Desktop-grade editorial conversation canvas:
 * - Zero double-header chrome: whisper-quiet floating top-right utility pill
 *   (expanding `/` search, 1-click Raw Terminal flip, optional ACP switch).
 * - Unified `TurnActivityTimeline` per assistant turn combining thinking & tool
 *   steps behind one borderless inline summary + vertical hairline rail.
 * - Client-side defensive turn coalescing so adjacent assistant steps merge
 *   cleanly into a single cohesive editorial turn.
 * - Bottom-pinned default viewport (`useLayoutEffect` + `ResizeObserver` +
 *   short-thread `justify-end`) with smooth scroll-fade scrim above a single
 *   elevated Liquid Glass composer (`backdrop-filter` strictly on 1 layer).
 * - Calm inline Waiting-for-Input / Approval quick-action bar (`Approve`,
 *   `Deny`, `Raw Terminal`) when the agent pauses for confirmation.
 */

import React, {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
} from "react";
import {
  ArrowDown,
  ArrowUp,
  AtSign,
  Brain,
  Check,
  ChevronRight,
  Copy,
  FileCode2,
  FilePen,
  FileText,
  Globe,
  Loader2,
  Plus,
  Search,
  Sparkles,
  Square,
  Terminal as TerminalIcon,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import {
  gatoIpc,
  type AcpPromptImage,
  type ChatTimelineItem,
  type ChatTimelineToolCall,
  type GatoSession,
  type SessionChatTimeline,
  type ThemePalette,
} from "../lib/ipc";
import type { LocalMediaInfo } from "../lib/mediaUrl";
import { getToolIconPath, type NotifyFn } from "../lib/uiTypes";
import { RichMessageContent } from "./RichMessageContent";

interface ChatScrollMemoryEntry {
  atBottom: boolean;
  distFromBottom: number;
}

const MAX_SCROLL_MEMORY_ENTRIES = 64;
const sessionChatScrollMemory = new Map<string, ChatScrollMemoryEntry>();

function saveSessionChatScrollMemory(sessionId: string, entry: ChatScrollMemoryEntry): void {
  if (!sessionId) return;
  if (sessionChatScrollMemory.has(sessionId)) {
    sessionChatScrollMemory.delete(sessionId);
  }
  sessionChatScrollMemory.set(sessionId, entry);
  if (sessionChatScrollMemory.size > MAX_SCROLL_MEMORY_ENTRIES) {
    const oldestKey = sessionChatScrollMemory.keys().next().value;
    if (oldestKey !== undefined) {
      sessionChatScrollMemory.delete(oldestKey);
    }
  }
}

/** Test helper to clear module-level per-session chat scroll memory between Vitest cases. */
export function resetSessionChatScrollMemoryForTests(): void {
  sessionChatScrollMemory.clear();
}

export interface SessionChatPaneProps {
  session: GatoSession;
  theme?: ThemePalette;
  /** Pause background polling when pane is hidden/inactive. */
  isActive?: boolean;
  /** Tighter spacing when mounted in the right split companion pane. */
  compact?: boolean;
  /** Quick 1-click flip back to raw Agent Terminal view. */
  onSwitchToTerminal?: () => void;
  /** Open a clicked workspace file path in Files tab or external app. */
  onOpenFile?: (path: string) => void;
  /** Notify parent shell when session view mode or state changes. */
  onRefreshSessions?: () => void;
  /** Toast notification callback. */
  onNotify: NotifyFn;
  /** Optional local media resolver override (primarily for tests). */
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
}

interface TimelineMeta {
  source: SessionChatTimeline["source"];
  viewMode: SessionChatTimeline["viewMode"];
  canSendAcp: boolean;
  canCancel: boolean;
  agentRunning: boolean;
  artifactDir: string | null;
  transcriptPath: string | null;
}

interface AttachedImage {
  id: string;
  name: string;
  mimeType: string;
  dataBase64: string;
  previewUrl: string;
}

interface MentionQueryState {
  start: number;
  end: number;
  query: string;
}

type ToolCategory =
  | "read"
  | "edit"
  | "command"
  | "search"
  | "web"
  | "agent"
  | "other";

interface ClassifiedTool {
  category: ToolCategory;
  doneVerb: string;
  runningVerb: string;
  Icon: typeof FileText;
}

const TIMELINE_LIMIT = 200;
const RUNNING_POLL_MS = 1500;
const IDLE_POLL_MS = 4000;
const MAX_COMPOSER_HEIGHT_PX = 180;
const MAX_MENTION_RESULTS = 12;

const QUICK_PROMPTS: ReadonlyArray<{ label: string; prompt: string }> = [
  {
    label: "Summarize progress",
    prompt: "Summarize what we have done so far and what remains.",
  },
  {
    label: "Review git diff",
    prompt: "Review the current git diff and flag any potential issues.",
  },
  {
    label: "Explain architecture",
    prompt: "Give a concise overview of this project's architecture.",
  },
  {
    label: "Run tests",
    prompt: "Run the test suite and report any failures.",
  },
];

// Hoisted date formatters avoid per-card Intl instantiation
const SAME_DAY_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
});

const OTHER_DAY_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

function formatTurnTime(raw: string | null | undefined): string {
  if (!raw) return "";
  const date = new Date(raw);
  if (Number.isNaN(date.getTime())) return raw;
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return sameDay ? SAME_DAY_FMT.format(date) : OTHER_DAY_FMT.format(date);
}

function formatToolDisplayName(tool: string): string {
  const clean = tool.trim();
  if (!clean) return "Agent";
  return clean.charAt(0).toUpperCase() + clean.slice(1);
}

function toolInitials(tool: string): string {
  const clean = tool.trim();
  if (!clean) return "AI";
  return clean.slice(0, 2).toUpperCase();
}

function countWords(text: string): number {
  const trimmed = text.trim();
  if (!trimmed) return 0;
  return trimmed.split(/\s+/).length;
}

function formatThinkingWordHint(text: string): string {
  const words = countWords(text);
  if (words <= 0) return "";
  return `~${words.toLocaleString()} ${words === 1 ? "word" : "words"}`;
}

function basenameOfPath(rawPath: string): string {
  const cleaned = rawPath.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return rawPath;
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || cleaned;
}

function stripToolPrefix(rawName: string): string {
  return rawName
    .trim()
    .replace(/^default_api:/i, "")
    .replace(/^functions\./i, "")
    .replace(/^mcp__[^_]+__/i, "");
}

function classifyToolCall(rawName: string): ClassifiedTool {
  const clean = stripToolPrefix(rawName);
  const lower = clean.toLowerCase();

  if (
    lower === "read" ||
    lower === "cat" ||
    lower === "ls" ||
    lower.includes("read_file") ||
    lower.includes("view_file") ||
    lower.includes("view_code") ||
    lower.includes("open_file") ||
    lower.includes("list_dir") ||
    lower.includes("list_files") ||
    lower.includes("read_board") ||
    lower.includes("read_notebook")
  ) {
    const isList = lower.includes("list_") || lower === "ls";
    return {
      category: "read",
      doneVerb: isList ? "Listed" : "Read",
      runningVerb: isList ? "Listing" : "Reading",
      Icon: FileText,
    };
  }

  if (
    lower === "edit" ||
    lower === "write" ||
    lower === "patch" ||
    lower.includes("edit_file") ||
    lower.includes("write_file") ||
    lower.includes("write_to_file") ||
    lower.includes("replace_file") ||
    lower.includes("apply_patch") ||
    lower.includes("str_replace") ||
    lower.includes("notebook_edit") ||
    lower.includes("create_file") ||
    lower.includes("delete_file")
  ) {
    const isWrite = lower.includes("write") || lower.includes("create");
    return {
      category: "edit",
      doneVerb: isWrite ? "Wrote" : "Edited",
      runningVerb: isWrite ? "Writing" : "Editing",
      Icon: FilePen,
    };
  }

  if (
    lower === "bash" ||
    lower === "shell" ||
    lower === "exec" ||
    lower === "terminal" ||
    lower.includes("run_command") ||
    lower.includes("command") ||
    lower.includes("execute") ||
    lower.includes("manage_task")
  ) {
    return {
      category: "command",
      doneVerb: "Ran",
      runningVerb: "Running",
      Icon: TerminalIcon,
    };
  }

  if (
    lower === "grep" ||
    lower === "rg" ||
    lower === "glob" ||
    lower === "find" ||
    lower.includes("grep") ||
    lower.includes("find_by_name") ||
    lower.includes("search_files") ||
    lower.includes("codebase_search") ||
    lower.includes("list_code_def")
  ) {
    return {
      category: "search",
      doneVerb: "Searched",
      runningVerb: "Searching",
      Icon: Search,
    };
  }

  if (
    lower.includes("web") ||
    lower.includes("fetch_url") ||
    lower.includes("read_url") ||
    lower.includes("browser") ||
    lower.includes("browse")
  ) {
    return {
      category: "web",
      doneVerb: "Searched web",
      runningVerb: "Searching web",
      Icon: Globe,
    };
  }

  if (
    lower.includes("swarm") ||
    lower.includes("subagent") ||
    lower.includes("agent") ||
    lower.includes("workflow") ||
    lower.includes("post_message") ||
    lower.includes("send_message") ||
    lower.includes("update_steps") ||
    lower.includes("ask_question") ||
    lower.includes("schedule")
  ) {
    return {
      category: "agent",
      doneVerb: lower.includes("update_steps") ? "Updated plan" : "Coordinated",
      runningVerb: lower.includes("update_steps") ? "Updating plan" : "Coordinating",
      Icon: Sparkles,
    };
  }

  const pretty = clean
    .replace(/[_-]+/g, " ")
    .replace(/\b\w/g, (ch) => ch.toUpperCase());
  return {
    category: "other",
    doneVerb: pretty || "Used tool",
    runningVerb: pretty || "Running tool",
    Icon: Wrench,
  };
}

function cleanToolSummaryText(summary: string | null | undefined): string {
  if (!summary) return "";
  const singleLine = summary.replace(/\s+/g, " ").trim();
  if (!singleLine) return "";
  return singleLine;
}

function buildActivitySummary(
  thinking: string | null,
  toolCalls: ChatTimelineToolCall[],
  streaming: boolean,
): { active: boolean; text: string; errorCount: number } {
  const hasThinking = Boolean(thinking && thinking.trim().length > 0);
  const runningCall = [...toolCalls].reverse().find((c) => c.status === "running");
  const errorCount = toolCalls.filter((c) => c.status === "error").length;
  const totalSteps = toolCalls.length + (hasThinking ? 1 : 0);

  if (runningCall || streaming) {
    if (runningCall) {
      const info = classifyToolCall(runningCall.name);
      const target = runningCall.filePath
        ? basenameOfPath(runningCall.filePath)
        : cleanToolSummaryText(runningCall.inputSummary);
      const action = target ? `${info.runningVerb} ${target}…` : `${info.runningVerb}…`;
      const suffix =
        totalSteps > 1 ? ` · ${totalSteps} ${totalSteps === 1 ? "step" : "steps"}` : "";
      return { active: true, text: `${action}${suffix}`, errorCount };
    }
    if (hasThinking && toolCalls.length === 0) {
      return { active: true, text: "Thinking…", errorCount };
    }
    const suffix =
      totalSteps > 0 ? ` · ${totalSteps} ${totalSteps === 1 ? "step" : "steps"}` : "";
    return { active: true, text: `Working…${suffix}`, errorCount };
  }

  if (toolCalls.length === 0 && hasThinking) {
    const hint = formatThinkingWordHint(thinking ?? "");
    return {
      active: false,
      text: hint ? `Thought · ${hint}` : "Thought",
      errorCount: 0,
    };
  }

  const counts: Record<ToolCategory, number> = {
    read: 0,
    edit: 0,
    command: 0,
    search: 0,
    web: 0,
    agent: 0,
    other: 0,
  };
  for (const tc of toolCalls) {
    counts[classifyToolCall(tc.name).category] += 1;
  }

  const buckets: string[] = [];
  if (counts.read > 0) {
    buckets.push(`Read ${counts.read} ${counts.read === 1 ? "file" : "files"}`);
  }
  if (counts.edit > 0) {
    buckets.push(`Edited ${counts.edit} ${counts.edit === 1 ? "file" : "files"}`);
  }
  if (counts.command > 0) {
    buckets.push(
      `Ran ${counts.command} ${counts.command === 1 ? "command" : "commands"}`,
    );
  }
  if (counts.search > 0) {
    buckets.push(
      `${counts.search} ${counts.search === 1 ? "search" : "searches"}`,
    );
  }
  if (counts.web > 0) {
    buckets.push(
      `${counts.web} web ${counts.web === 1 ? "lookup" : "lookups"}`,
    );
  }
  if (counts.agent > 0) {
    buckets.push(
      `${counts.agent} agent ${counts.agent === 1 ? "step" : "steps"}`,
    );
  }
  if (counts.other > 0) {
    buckets.push(
      `${counts.other} ${counts.other === 1 ? "tool" : "tools"}`,
    );
  }

  const detail = buckets.slice(0, 3).join(", ");
  const lead = `Worked through ${totalSteps} ${totalSteps === 1 ? "step" : "steps"}`;
  return {
    active: false,
    text: detail ? `${lead} · ${detail}` : lead,
    errorCount,
  };
}

/**
 * Defensive client-side turn coalescing: merges consecutive adjacent `assistant`
 * timeline items (e.g. tool-only steps followed by the final reply) into one
 * cohesive editorial turn. Fast-paths to return the exact input array reference
 * when already coalesced.
 */
export function coalesceTimelineItems(
  items: ChatTimelineItem[],
): ChatTimelineItem[] {
  let needsCoalesce = false;
  for (let i = 1; i < items.length; i += 1) {
    if (items[i - 1].role === "assistant" && items[i].role === "assistant") {
      needsCoalesce = true;
      break;
    }
  }
  if (!needsCoalesce) return items;

  const out: ChatTimelineItem[] = [];
  for (const item of items) {
    const prev = out[out.length - 1];
    if (prev && prev.role === "assistant" && item.role === "assistant") {
      const mergedMarkdown =
        prev.markdown.trim().length === 0
          ? item.markdown
          : item.markdown.trim().length === 0
            ? prev.markdown
            : `${prev.markdown}\n\n${item.markdown}`;

      const prevThinking = prev.thinking?.trim() ?? "";
      const currThinking = item.thinking?.trim() ?? "";
      const mergedThinking = !prevThinking
        ? currThinking || null
        : !currThinking
          ? prevThinking
          : `${prevThinking}\n\n${currThinking}`;

      out[out.length - 1] = {
        ...prev,
        markdown: mergedMarkdown,
        thinking: mergedThinking,
        toolCalls:
          item.toolCalls.length > 0
            ? [...prev.toolCalls, ...item.toolCalls]
            : prev.toolCalls,
        timestamp: item.timestamp ?? prev.timestamp,
        turnId: item.turnId ?? prev.turnId,
        streaming: prev.streaming || item.streaming,
      };
    } else {
      out.push(item);
    }
  }
  return out;
}

function timelineMetaEquals(a: TimelineMeta | null, b: TimelineMeta): boolean {
  if (!a) return false;
  return (
    a.source === b.source &&
    a.viewMode === b.viewMode &&
    a.canSendAcp === b.canSendAcp &&
    a.canCancel === b.canCancel &&
    a.agentRunning === b.agentRunning &&
    a.artifactDir === b.artifactDir &&
    a.transcriptPath === b.transcriptPath
  );
}

function itemMatchesQuery(item: ChatTimelineItem, lowerQuery: string): boolean {
  if (item.markdown.toLowerCase().includes(lowerQuery)) return true;
  if (item.thinking && item.thinking.toLowerCase().includes(lowerQuery)) return true;
  for (const tc of item.toolCalls) {
    if (tc.name.toLowerCase().includes(lowerQuery)) return true;
    if (tc.inputSummary && tc.inputSummary.toLowerCase().includes(lowerQuery))
      return true;
    if (tc.filePath && tc.filePath.toLowerCase().includes(lowerQuery)) return true;
    if (tc.outputPreview && tc.outputPreview.toLowerCase().includes(lowerQuery))
      return true;
  }
  return false;
}

function readFileAsDataUrl(
  file: File,
): Promise<{ dataBase64: string; previewUrl: string }> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () =>
      reject(new Error(`Failed to read ${file.name || "image"}`));
    reader.onload = () => {
      const previewUrl = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = previewUrl.indexOf(",");
      const dataBase64 =
        commaIdx >= 0 ? previewUrl.slice(commaIdx + 1) : previewUrl;
      resolve({ dataBase64, previewUrl });
    };
    reader.readAsDataURL(file);
  });
}

function extractDroppedFilePath(file: File, projectRoot: string): string | null {
  const withPath = file as File & { path?: string };
  if (typeof withPath.path === "string" && withPath.path.trim().length > 0) {
    const full = withPath.path.trim();
    const normRoot = projectRoot.replace(/\/+$/, "");
    if (normRoot && full.startsWith(`${normRoot}/`)) {
      return full.slice(normRoot.length + 1);
    }
    return full;
  }
  return file.name?.trim() || null;
}

function detectMentionQuery(
  text: string,
  caret: number,
): MentionQueryState | null {
  const before = text.slice(0, caret);
  const match = /(?:^|\s)@([^\s@]*)$/.exec(before);
  if (!match) return null;
  const query = match[1] ?? "";
  const atIndex = before.lastIndexOf("@");
  if (atIndex < 0) return null;
  return { start: atIndex, end: caret, query };
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through
  }
  try {
    if (typeof document !== "undefined") {
      const el = document.createElement("textarea");
      el.value = text;
      el.setAttribute("readonly", "");
      el.style.position = "fixed";
      el.style.opacity = "0";
      document.body.appendChild(el);
      el.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(el);
      return ok;
    }
  } catch {
    // Ignore
  }
  return false;
}

// ============================================================================
// Subcomponent: Unified TurnActivityTimeline (Thinking + Tool Calls)
// ============================================================================

const ActivityToolRow = memo(function ActivityToolRow({
  call,
  onOpenFile,
}: {
  call: ChatTimelineToolCall;
  onOpenFile?: (path: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const info = useMemo(() => classifyToolCall(call.name), [call.name]);
  const isRunning = call.status === "running";
  const isError = call.status === "error";
  const hasDetails = Boolean(call.inputSummary || call.outputPreview);
  const verb = isRunning ? info.runningVerb : info.doneVerb;
  const label = call.filePath
    ? basenameOfPath(call.filePath)
    : cleanToolSummaryText(call.inputSummary);
  const Icon = info.Icon;

  return (
    <div
      data-testid="activity-tool-row"
      data-tool-status={call.status}
      className="text-[12.5px]"
    >
      <div className="flex items-center gap-2 rounded-lg px-1.5 py-1 -mx-1.5 transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.36)]">
        <button
          type="button"
          onClick={() => hasDetails && setOpen((v) => !v)}
          aria-expanded={hasDetails ? open : undefined}
          disabled={!hasDetails}
          className={`flex min-w-0 flex-1 items-center gap-2 text-left ${
            hasDetails ? "cursor-pointer" : "cursor-default"
          }`}
        >
          {isRunning ? (
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--gato-running)]" />
          ) : isError ? (
            <XCircle className="h-3.5 w-3.5 shrink-0 text-[var(--gato-error)]" />
          ) : (
            <Icon className="h-3.5 w-3.5 shrink-0 text-[var(--gato-dimmed)]" />
          )}

          <span className="shrink-0 font-medium text-[var(--gato-text)]/90">
            {verb}
          </span>

          {!call.filePath && label && (
            <span className="min-w-0 flex-1 truncate text-[12px] text-[var(--gato-dimmed)]">
              {label}
            </span>
          )}

          {call.filePath && !onOpenFile && (
            <span
              title={call.filePath}
              className="min-w-0 truncate rounded-md bg-[rgb(var(--gato-surface-rgb)/0.5)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--gato-fresh-idle)]"
            >
              {label}
            </span>
          )}

          {hasDetails && (
            <ChevronRight
              className={`ml-auto h-3 w-3 shrink-0 text-[var(--gato-hint)] transition-transform duration-150 ${
                open ? "rotate-90" : ""
              }`}
            />
          )}
        </button>

        {call.filePath && onOpenFile && (
          <button
            type="button"
            data-testid="activity-file-chip"
            data-filepath={call.filePath}
            onClick={(e) => {
              e.stopPropagation();
              onOpenFile(call.filePath!);
            }}
            title={call.filePath}
            aria-label={`Open ${call.filePath}`}
            className="inline-flex max-w-[260px] shrink-0 items-center gap-1 rounded-md bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--gato-fresh-idle)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.14)] hover:text-[var(--gato-accent)] cursor-pointer"
          >
            <span className="truncate">{label}</span>
          </button>
        )}
      </div>

      {open && hasDetails && (
        <div
          data-testid="activity-step-details"
          className="mt-1 mb-1 ml-5 space-y-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.18)] bg-[rgb(var(--gato-surface-rgb)/0.28)] px-3 py-2 font-mono text-[11px]"
        >
          {call.inputSummary && (
            <div>
              <div className="mb-0.5 text-[9.5px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                Input
              </div>
              <pre className="m-0 max-h-36 overflow-auto whitespace-pre-wrap break-words text-[var(--gato-text)]/90">
                {call.inputSummary}
              </pre>
            </div>
          )}
          {call.outputPreview && (
            <div>
              <div className="mb-0.5 text-[9.5px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                Output
              </div>
              <pre className="m-0 max-h-52 overflow-auto whitespace-pre-wrap break-words text-[var(--gato-dimmed)]">
                {call.outputPreview}
              </pre>
            </div>
          )}
        </div>
      )}
    </div>
  );
});

const TurnActivityTimeline = memo(function TurnActivityTimeline({
  thinking,
  toolCalls,
  streaming,
  onOpenFile,
}: {
  thinking: string | null;
  toolCalls: ChatTimelineToolCall[];
  streaming: boolean;
  onOpenFile?: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [thoughtExpanded, setThoughtExpanded] = useState(false);

  const hasThinking = Boolean(thinking && thinking.trim().length > 0);
  const thinkingOnly = hasThinking && toolCalls.length === 0;
  const wordHint = useMemo(
    () => (hasThinking ? formatThinkingWordHint(thinking ?? "") : ""),
    [hasThinking, thinking],
  );
  const summary = useMemo(
    () => buildActivitySummary(thinking, toolCalls, streaming),
    [thinking, toolCalls, streaming],
  );

  return (
    <div data-testid="turn-activity-timeline" className="mb-2.5">
      {/* Borderless inline summary trigger */}
      <button
        type="button"
        data-testid="activity-timeline-toggle"
        aria-expanded={expanded}
        onClick={() => setExpanded((v) => !v)}
        className="group/act -ml-2 inline-flex max-w-full items-center gap-2 rounded-lg px-2 py-1 text-left text-[12.5px] text-[var(--gato-dimmed)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.42)] hover:text-[var(--gato-text)] cursor-pointer select-none"
      >
        {summary.active ? (
          <span className="gato-pulse-dot h-2 w-2 shrink-0 rounded-full bg-[var(--gato-running)]" />
        ) : (
          <Sparkles className="h-3.5 w-3.5 shrink-0 opacity-75 transition-colors group-hover/act:text-[var(--gato-accent)] group-hover/act:opacity-100" />
        )}

        <span className="min-w-0 truncate">
          {summary.text}
          {summary.errorCount > 0 && (
            <span className="text-[var(--gato-error)]">
              {" "}
              · {summary.errorCount} failed
            </span>
          )}
        </span>

        <ChevronRight
          className={`h-3.5 w-3.5 shrink-0 opacity-60 transition-transform duration-150 group-hover/act:opacity-100 ${
            expanded ? "rotate-90" : ""
          }`}
        />
      </button>

      {/* Vertical hairline rail when unfolded */}
      {expanded && (
        <div
          data-testid="activity-timeline-rail"
          className="ml-1.5 mt-1.5 mb-2 space-y-1.5 border-l border-[rgb(var(--gato-border-rgb)/0.28)] pl-3.5"
        >
          {thinkingOnly ? (
            <div
              data-testid="thinking-content"
              className="max-h-[300px] overflow-y-auto py-0.5 text-[12.5px] leading-[1.65] whitespace-pre-wrap text-[var(--gato-dimmed)]"
            >
              {thinking}
            </div>
          ) : (
            <>
              {hasThinking && (
                <div>
                  <button
                    type="button"
                    data-testid="thinking-toggle"
                    aria-expanded={thoughtExpanded}
                    onClick={() => setThoughtExpanded((v) => !v)}
                    className="-mx-1.5 flex w-[calc(100%+0.75rem)] items-center gap-2 rounded-lg px-1.5 py-1 text-left text-[12.5px] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.36)] cursor-pointer"
                  >
                    <Brain className="h-3.5 w-3.5 shrink-0 text-[var(--gato-branch)]" />
                    <span className="font-medium text-[var(--gato-text)]/90">
                      Thought
                    </span>
                    {wordHint && (
                      <span className="text-[12px] text-[var(--gato-dimmed)]">
                        {wordHint}
                      </span>
                    )}
                    <ChevronRight
                      className={`ml-auto h-3 w-3 shrink-0 text-[var(--gato-hint)] transition-transform duration-150 ${
                        thoughtExpanded ? "rotate-90" : ""
                      }`}
                    />
                  </button>
                  {thoughtExpanded && (
                    <div
                      data-testid="thinking-content"
                      className="mt-1 mb-1.5 ml-5 max-h-[280px] overflow-y-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.26)] px-3 py-2 text-[12px] leading-[1.62] whitespace-pre-wrap text-[var(--gato-dimmed)]"
                    >
                      {thinking}
                    </div>
                  )}
                </div>
              )}

              {toolCalls.map((call) => (
                <ActivityToolRow
                  key={call.id}
                  call={call}
                  onOpenFile={onOpenFile}
                />
              ))}
            </>
          )}
        </div>
      )}
    </div>
  );
});

// ============================================================================
// Subcomponent: Clean Terminal Mirror Card
// ============================================================================

const TerminalMirrorCard = memo(function TerminalMirrorCard({
  toolName,
  toolIconPath,
  snapshotText,
  onSwitchToTerminal,
}: {
  toolName: string;
  toolIconPath: string | null;
  snapshotText: string;
  onSwitchToTerminal?: () => void;
}) {
  const [snapshotOpen, setSnapshotOpen] = useState(false);
  const lineCount = useMemo(() => {
    const trimmed = snapshotText.trim();
    if (!trimmed) return 0;
    return trimmed.split("\n").length;
  }, [snapshotText]);

  return (
    <div
      data-testid="terminal-mirror-card"
      className="mx-auto w-full max-w-[640px] rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.34)] p-5 shadow-[0_10px_30px_-16px_rgba(0,0,0,0.45)]"
    >
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-3">
          <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[rgb(var(--gato-bg-rgb)/0.65)]">
            {toolIconPath ? (
              <img
                src={toolIconPath}
                alt={toolName}
                className="h-5 w-5 rounded-[4px] object-contain"
                draggable={false}
              />
            ) : (
              <TerminalIcon className="h-5 w-5 text-[var(--gato-accent)]" />
            )}
          </div>
          <div className="min-w-0">
            <h3 className="text-[14.5px] font-semibold tracking-tight text-[var(--gato-text)]">
              Live Terminal Session
            </h3>
            <p className="mt-0.5 text-[12.5px] leading-snug text-[var(--gato-dimmed)]">
              Running interactively in PTY mode — switch to the live terminal or send a prompt below.
            </p>
          </div>
        </div>

        {onSwitchToTerminal && (
          <button
            type="button"
            onClick={onSwitchToTerminal}
            className="inline-flex shrink-0 items-center gap-1.5 rounded-full px-3.5 py-1.5 text-[12px] font-medium transition-opacity hover:opacity-90 cursor-pointer"
            style={{
              backgroundColor: "var(--gato-accent)",
              color: "var(--gato-bg)",
            }}
          >
            <TerminalIcon className="h-3.5 w-3.5" />
            <span>Switch to Live Terminal</span>
          </button>
        )}
      </div>

      {lineCount > 0 && (
        <div className="mt-4 border-t border-[rgb(var(--gato-border-rgb)/0.16)] pt-3">
          <button
            type="button"
            data-testid="terminal-snapshot-toggle"
            aria-expanded={snapshotOpen}
            onClick={() => setSnapshotOpen((v) => !v)}
            className="-ml-1.5 inline-flex items-center gap-1.5 rounded-lg px-1.5 py-1 text-[12px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <ChevronRight
              className={`h-3.5 w-3.5 transition-transform duration-150 ${
                snapshotOpen ? "rotate-90" : ""
              }`}
            />
            <span>
              Terminal snapshot ({lineCount} {lineCount === 1 ? "line" : "lines"})
            </span>
          </button>

          {snapshotOpen && (
            <pre
              data-testid="terminal-snapshot-preview"
              className="mt-2 max-h-[320px] overflow-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[rgb(var(--gato-bg-rgb)/0.78)] px-3.5 py-3 font-mono text-[11.5px] leading-[1.55] whitespace-pre-wrap break-words text-[var(--gato-dimmed)]"
            >
              {snapshotText.trim()}
            </pre>
          )}
        </div>
      )}
    </div>
  );
});

// ============================================================================
// Memoized Editorial Timeline Turn Renderer
// ============================================================================

interface TimelineTurnProps {
  item: ChatTimelineItem;
  toolName: string;
  toolIconPath: string | null;
  sessionRoot: string;
  artifactDir?: string;
  compact: boolean;
  onOpenFile?: (path: string) => void;
  onChildNotify: (message: string, tone?: "info" | "success" | "error") => void;
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
}

const TimelineTurn = memo(function TimelineTurn({
  item,
  toolName,
  toolIconPath,
  sessionRoot,
  artifactDir,
  compact,
  onOpenFile,
  onChildNotify,
  resolveMedia,
}: TimelineTurnProps) {
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const handleCopyMarkdown = useCallback(() => {
    const payload = item.markdown.trim();
    if (!payload) return;
    void copyText(payload).then((ok) => {
      if (ok) {
        setCopied(true);
        onChildNotify("Copied message Markdown", "success");
        if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        copyTimerRef.current = setTimeout(() => setCopied(false), 1500);
      } else {
        onChildNotify("Failed to copy message", "error");
      }
    });
  }, [item.markdown, onChildNotify]);

  const timeLabel = useMemo(() => formatTurnTime(item.timestamp), [item.timestamp]);

  // System / status divider (e.g., "Conversation compacted")
  if (item.role === "system" || item.role === "status") {
    return (
      <div
        data-timeline-role={item.role}
        className="flex items-center gap-3 py-1 select-none"
      >
        <div className="h-px flex-1 bg-[rgb(var(--gato-border-rgb)/0.2)]" />
        <span className="shrink-0 text-[11px] font-medium text-[var(--gato-hint)]">
          {item.markdown}
          {timeLabel ? ` · ${timeLabel}` : ""}
        </span>
        <div className="h-px flex-1 bg-[rgb(var(--gato-border-rgb)/0.2)]" />
      </div>
    );
  }

  // User turn — calm right-aligned translucent pill (NO backdrop-blur on repeated cards)
  if (item.role === "user") {
    return (
      <article
        data-timeline-role="user"
        className="group/turn flex flex-col items-end"
      >
        <div className="max-w-[82%] rounded-[20px] rounded-br-[6px] border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-surface-rgb)/0.62)] px-4 py-2.5 shadow-[0_1px_2px_rgba(0,0,0,0.12)]">
          <RichMessageContent
            content={item.markdown}
            sessionRoot={sessionRoot}
            artifactDir={artifactDir}
            onOpenFile={onOpenFile}
            onNotify={onChildNotify}
            resolveMedia={resolveMedia}
            className="gato-chat-user-prose"
          />
        </div>
        <div className="mt-1 flex items-center gap-2 px-1.5 text-[11px] text-[var(--gato-hint)] opacity-0 transition-opacity duration-150 group-hover/turn:opacity-100 group-focus-within/turn:opacity-100">
          {item.markdown.trim() && (
            <button
              type="button"
              onClick={handleCopyMarkdown}
              aria-label="Copy user message"
              title="Copy message"
              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              {copied ? (
                <Check className="h-3 w-3 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3 w-3" />
              )}
              <span>{copied ? "Copied" : "Copy"}</span>
            </button>
          )}
          {timeLabel && <span className="font-mono text-[10.5px]">{timeLabel}</span>}
        </div>
      </article>
    );
  }

  // Assistant turn — serene editorial layout directly on the canvas
  const hasThinking = Boolean(item.thinking && item.thinking.trim().length > 0);
  const hasTools = item.toolCalls.length > 0;
  const hasActivity = hasThinking || hasTools;
  const hasMarkdown = item.markdown.trim().length > 0;

  return (
    <article
      data-timeline-role="assistant"
      className={`group/turn flex items-start ${compact ? "gap-2.5" : "gap-3.5"}`}
    >
      {/* Subtle 18x18 agent emblem in left gutter */}
      <div
        className="mt-[5px] flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-[5px] opacity-85 select-none"
        title={formatToolDisplayName(toolName)}
      >
        {toolIconPath ? (
          <img
            src={toolIconPath}
            alt={toolName}
            width={18}
            height={18}
            className="h-[18px] w-[18px] rounded-[4px] object-contain"
            draggable={false}
          />
        ) : (
          <span
            className="flex h-[18px] w-[18px] items-center justify-center rounded-[5px] bg-[rgb(var(--gato-surface-rgb)/0.75)] font-mono text-[8.5px] font-bold"
            style={{ color: "var(--gato-accent)" }}
          >
            {toolInitials(toolName)}
          </span>
        )}
      </div>

      {/* Main editorial column */}
      <div className="min-w-0 flex-1">
        {/* Unified Thinking + Tool Activity Timeline */}
        {hasActivity && (
          <TurnActivityTimeline
            thinking={item.thinking}
            toolCalls={item.toolCalls}
            streaming={item.streaming}
            onOpenFile={onOpenFile}
          />
        )}

        {/* Live thinking placeholder when streaming before first token/tool */}
        {item.streaming && !hasActivity && !hasMarkdown && (
          <div className="inline-flex items-center gap-2 py-1 text-[13px] text-[var(--gato-dimmed)]">
            <span className="gato-pulse-dot h-2 w-2 rounded-full bg-[var(--gato-running)]" />
            <span>Thinking…</span>
          </div>
        )}

        {/* Calm Editorial Prose + GFM Tables + Inline Media */}
        {hasMarkdown && (
          <RichMessageContent
            content={item.markdown}
            sessionRoot={sessionRoot}
            artifactDir={artifactDir}
            onOpenFile={onOpenFile}
            onNotify={onChildNotify}
            resolveMedia={resolveMedia}
            className="gato-chat-prose"
          />
        )}

        {/* Quiet hover-only bottom action strip */}
        {(hasMarkdown || timeLabel) && (
          <div className="mt-2 flex items-center gap-2 text-[11px] text-[var(--gato-hint)] opacity-0 transition-opacity duration-150 group-hover/turn:opacity-100 group-focus-within/turn:opacity-100">
            {hasMarkdown && (
              <button
                type="button"
                onClick={handleCopyMarkdown}
                aria-label="Copy assistant markdown"
                title="Copy Markdown"
                className="-ml-1.5 inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                {copied ? (
                  <>
                    <Check className="h-3 w-3 text-[var(--gato-running)]" />
                    <span>Copied</span>
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    <span>Copy Markdown</span>
                  </>
                )}
              </button>
            )}
            {hasMarkdown && timeLabel && <span aria-hidden="true">·</span>}
            {timeLabel && <span className="font-mono text-[10.5px]">{timeLabel}</span>}
          </div>
        )}
      </div>
    </article>
  );
});

// ============================================================================
// Main SessionChatPane Component
// ============================================================================

export const SessionChatPane: React.FC<SessionChatPaneProps> = memo(({
  session,
  isActive = true,
  compact = false,
  onSwitchToTerminal,
  onOpenFile,
  onRefreshSessions,
  onNotify,
  resolveMedia,
}) => {
  const [timelineMeta, setTimelineMeta] = useState<TimelineMeta | null>(null);
  const [items, setItems] = useState<ChatTimelineItem[]>([]);
  const [optimisticItems, setOptimisticItems] = useState<ChatTimelineItem[]>([]);
  const [loadingInitial, setLoadingInitial] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);

  // Quiet floating utility controls
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [switchingView, setSwitchingView] = useState(false);

  // Smart scroll
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false);

  // Composer & approval state
  const [draft, setDraft] = useState("");
  const [attachedImages, setAttachedImages] = useState<AttachedImage[]>([]);
  const [sending, setSending] = useState(false);
  const [respondingApproval, setRespondingApproval] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [dragActive, setDragActive] = useState(false);

  // `@` file mention popover state
  const [mentionQuery, setMentionQuery] = useState<MentionQueryState | null>(null);
  const [sessionFiles, setSessionFiles] = useState<string[]>([]);
  const [loadingFiles, setLoadingFiles] = useState(false);
  const [mentionActiveIdx, setMentionActiveIdx] = useState(0);

  // Refs for stable polling & bottom-pinning
  const mountedRef = useRef(true);
  const sessionIdRef = useRef(session.id);
  sessionIdRef.current = session.id;
  const sessionToolRef = useRef(session.tool);
  sessionToolRef.current = session.tool;
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;

  const lastFingerprintRef = useRef<string | undefined>(undefined);
  const inFlightRef = useRef(false);
  const pendingRefetchRef = useRef(false);
  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const followUpTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const fileCacheRef = useRef<Map<string, string[]>>(new Map());
  const promptHistoryRef = useRef<Map<string, string[]>>(new Map());
  const historyCursorRef = useRef<number>(-1);
  const dragDepthRef = useRef(0);
  const initialScrollMemory = sessionChatScrollMemory.get(session.id);
  const stickToBottomRef = useRef(initialScrollMemory?.atBottom ?? true);
  const distFromBottomRef = useRef(initialScrollMemory?.distFromBottom ?? 0);
  const needsInitialScrollRestoreRef = useRef(true);
  const programmaticScrollRef = useRef(false);
  const programmaticClearRafRef = useRef<number | null>(null);
  const lastUserScrollInputAtRef = useRef(0);
  const lastViewportDimsRef = useRef({ clientWidth: 0, clientHeight: 0, scrollHeight: 0 });
  const prevTailSigRef = useRef("");

  const scrollViewportRef = useRef<HTMLDivElement | null>(null);
  const threadContentRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const isRunning =
    session.status === "Running" ||
    session.status === "Starting" ||
    session.status === "Creating" ||
    Boolean(timelineMeta?.agentRunning);

  const isWaitingForInput = session.status === "Waiting";

  const isRunningRef = useRef(isRunning);
  isRunningRef.current = isRunning;

  const effectiveArtifactDir =
    timelineMeta?.artifactDir || session.artifact_dir || undefined;

  const handleChildNotify = useCallback(
    (message: string, tone?: "info" | "success" | "error") => {
      onNotify(message, tone, sessionToolRef.current);
    },
    [onNotify],
  );

  // Clean up timers on unmount
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (pollTimerRef.current) clearTimeout(pollTimerRef.current);
      if (followUpTimerRef.current) clearTimeout(followUpTimerRef.current);
    };
  }, []);

  // Core polling fetcher with fingerprint short-circuiting
  const clearPollTimer = useCallback(() => {
    if (pollTimerRef.current) {
      clearTimeout(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  const fetchTimelineRef = useRef<
    (opts?: { resetFingerprint?: boolean }) => Promise<void>
  >(async () => {});

  const scheduleNextPoll = useCallback(() => {
    clearPollTimer();
    if (!mountedRef.current || !isActiveRef.current) return;
    if (typeof document !== "undefined" && document.hidden) return;
    const delay = isRunningRef.current ? RUNNING_POLL_MS : IDLE_POLL_MS;
    pollTimerRef.current = setTimeout(() => {
      pollTimerRef.current = null;
      void fetchTimelineRef.current();
    }, delay);
  }, [clearPollTimer]);

  const fetchTimeline = useCallback(
    async (opts?: { resetFingerprint?: boolean }) => {
      const targetId = sessionIdRef.current;
      if (inFlightRef.current) {
        pendingRefetchRef.current = true;
        return;
      }
      inFlightRef.current = true;

      const sinceFp = opts?.resetFingerprint ? undefined : lastFingerprintRef.current;

      try {
        const res = await gatoIpc.getSessionChatTimeline(
          targetId,
          sinceFp,
          TIMELINE_LIMIT,
        );
        if (!mountedRef.current || sessionIdRef.current !== targetId) return;

        if (res.fingerprint) {
          lastFingerprintRef.current = res.fingerprint;
        }

        const nextMeta: TimelineMeta = {
          source: res.source,
          viewMode: res.viewMode,
          canSendAcp: res.canSendAcp,
          canCancel: res.canCancel,
          agentRunning: res.agentRunning,
          artifactDir: res.artifactDir,
          transcriptPath: res.transcriptPath,
        };
        setTimelineMeta((prev) =>
          timelineMetaEquals(prev, nextMeta) ? prev : nextMeta,
        );
        setLoadError(null);

        // Critical perf guarantee: unchanged response keeps previous `items` identity intact!
        if (!res.unchanged) {
          setItems(res.items);
          setOptimisticItems((prev) => {
            if (prev.length === 0) return prev;
            const realUsers = new Set(
              res.items
                .filter((it) => it.role === "user")
                .map((it) => it.markdown.trim()),
            );
            const remaining = prev.filter(
              (opt) => !realUsers.has(opt.markdown.trim()),
            );
            return remaining.length === prev.length ? prev : remaining;
          });
        }
      } catch (err) {
        if (!mountedRef.current || sessionIdRef.current !== targetId) return;
        const msg = err instanceof Error ? err.message : String(err);
        setLoadError(msg || "Failed to load session chat timeline");
      } finally {
        inFlightRef.current = false;
        if (mountedRef.current && sessionIdRef.current === targetId) {
          setLoadingInitial(false);
          if (pendingRefetchRef.current) {
            pendingRefetchRef.current = false;
            void fetchTimelineRef.current();
          } else {
            scheduleNextPoll();
          }
        }
      }
    },
    [scheduleNextPoll],
  );

  fetchTimelineRef.current = fetchTimeline;

  // Reset timeline cleanly & pin to bottom when session changes
  useEffect(() => {
    clearPollTimer();
    if (followUpTimerRef.current) {
      clearTimeout(followUpTimerRef.current);
      followUpTimerRef.current = null;
    }
    lastFingerprintRef.current = undefined;
    pendingRefetchRef.current = false;
    historyCursorRef.current = -1;
    prevTailSigRef.current = "";
    const savedScroll = sessionChatScrollMemory.get(session.id);
    stickToBottomRef.current = savedScroll?.atBottom ?? true;
    distFromBottomRef.current = savedScroll?.distFromBottom ?? 0;
    needsInitialScrollRestoreRef.current = true;
    lastViewportDimsRef.current = { clientWidth: 0, clientHeight: 0, scrollHeight: 0 };

    setTimelineMeta(null);
    setItems([]);
    setOptimisticItems([]);
    setLoadError(null);
    setLoadingInitial(true);
    setHasUnreadBelow(false);
    setSearchOpen(false);
    setSearchQuery("");
    setMentionQuery(null);
    setAttachedImages([]);

    if (isActiveRef.current) {
      void fetchTimeline({ resetFingerprint: true });
    }
  }, [session.id, clearPollTimer, fetchTimeline]);

  const prevActiveRef = useRef(isActive);

  // Pause / resume polling on `isActive` and `document.visibilitychange`
  useEffect(() => {
    const wasActive = prevActiveRef.current;
    prevActiveRef.current = isActive;

    if (!isActive) {
      clearPollTimer();
      return;
    }

    if (!wasActive && (typeof document === "undefined" || !document.hidden)) {
      if (!inFlightRef.current) {
        void fetchTimeline();
      }
    }

    const onVisibilityChange = () => {
      if (document.hidden) {
        clearPollTimer();
      } else if (isActiveRef.current) {
        void fetchTimeline();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", onVisibilityChange);
      clearPollTimer();
    };
  }, [isActive, clearPollTimer, fetchTimeline]);

  // Adjust poll cadence cleanly without firing a redundant immediate fetch
  useEffect(() => {
    if (!isActive || inFlightRef.current || !pollTimerRef.current) return;
    scheduleNextPoll();
  }, [isRunning, isActive, scheduleNextPoll]);

  // Press `/` anywhere in pane (outside inputs) to toggle inline search
  useEffect(() => {
    if (!isActive) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable ||
          target.closest?.('[data-gato-pane="sidebar"]'))
      ) {
        return;
      }
      e.preventDefault();
      setSearchOpen(true);
      window.requestAnimationFrame(() => searchInputRef.current?.focus());
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isActive]);

  // Auto-grow composer textarea
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    const nextH = Math.min(MAX_COMPOSER_HEIGHT_PX, Math.max(28, el.scrollHeight));
    el.style.height = `${nextH}px`;
  }, [draft]);

  // Combined real + optimistic items -> defensive client-side coalescing -> search filter
  const allItems = useMemo(
    () => (optimisticItems.length > 0 ? [...items, ...optimisticItems] : items),
    [items, optimisticItems],
  );

  const coalescedItems = useMemo(
    () => coalesceTimelineItems(allItems),
    [allItems],
  );

  const normalizedSearch = searchQuery.trim().toLowerCase();
  const visibleItems = useMemo(() => {
    if (!normalizedSearch) return coalescedItems;
    return coalescedItems.filter((it) => itemMatchesQuery(it, normalizedSearch));
  }, [coalescedItems, normalizedSearch]);

  const isTerminalMirror = timelineMeta?.source === "terminal_mirror";

  const mirrorSnapshotText = useMemo(() => {
    if (!isTerminalMirror) return "";
    return items
      .filter((it) => it.role !== "user")
      .map((it) => it.markdown)
      .filter((md) => md.trim().length > 0)
      .join("\n\n");
  }, [isTerminalMirror, items]);

  const mirrorUserTurns = useMemo(() => {
    if (!isTerminalMirror) return [];
    return visibleItems.filter((it) => it.role === "user");
  }, [isTerminalMirror, visibleItems]);

  const releaseProgrammaticScrollGuard = useCallback(() => {
    if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
      if (programmaticClearRafRef.current !== null) {
        window.cancelAnimationFrame(programmaticClearRafRef.current);
      }
      programmaticClearRafRef.current = window.requestAnimationFrame(() => {
        programmaticClearRafRef.current = null;
        programmaticScrollRef.current = false;
      });
    } else {
      programmaticScrollRef.current = false;
    }
  }, []);

  const applyProgrammaticScroll = useCallback(
    (viewport: HTMLDivElement, targetTop: number) => {
      programmaticScrollRef.current = true;
      viewport.scrollTop = targetTop;
      lastViewportDimsRef.current = {
        clientWidth: viewport.clientWidth,
        clientHeight: viewport.clientHeight,
        scrollHeight: viewport.scrollHeight,
      };
      releaseProgrammaticScrollGuard();
    },
    [releaseProgrammaticScrollGuard],
  );

  // Reliable programmatic bottom pinning (survives initial paint + async media/table layout)
  const pinViewportToBottom = useCallback(() => {
    const viewport = scrollViewportRef.current;
    if (!viewport) return;
    applyProgrammaticScroll(viewport, viewport.scrollHeight);
    if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
      window.requestAnimationFrame(() => {
        if (stickToBottomRef.current && scrollViewportRef.current) {
          applyProgrammaticScroll(
            scrollViewportRef.current,
            scrollViewportRef.current.scrollHeight,
          );
        }
      });
    }
  }, [applyProgrammaticScroll]);

  const restoreViewportFromMemory = useCallback(() => {
    const viewport = scrollViewportRef.current;
    if (!viewport) return;
    if (stickToBottomRef.current) {
      if (viewport.clientHeight > 0 && viewport.scrollHeight > viewport.clientHeight) {
        needsInitialScrollRestoreRef.current = false;
      }
      pinViewportToBottom();
      return;
    }
    if (viewport.clientHeight > 0 && viewport.scrollHeight > viewport.clientHeight) {
      needsInitialScrollRestoreRef.current = false;
    }
    const targetTop = Math.max(
      0,
      viewport.scrollHeight - viewport.clientHeight - distFromBottomRef.current,
    );
    applyProgrammaticScroll(viewport, targetTop);
    if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
      window.requestAnimationFrame(() => {
        const el = scrollViewportRef.current;
        if (!el || stickToBottomRef.current) return;
        if (el.clientHeight > 0 && el.scrollHeight > el.clientHeight) {
          needsInitialScrollRestoreRef.current = false;
        }
        const rafTarget = Math.max(
          0,
          el.scrollHeight - el.clientHeight - distFromBottomRef.current,
        );
        applyProgrammaticScroll(el, rafTarget);
      });
    }
  }, [applyProgrammaticScroll, pinViewportToBottom]);

  useEffect(() => {
    return () => {
      if (
        programmaticClearRafRef.current !== null &&
        typeof window !== "undefined" &&
        typeof window.cancelAnimationFrame === "function"
      ) {
        window.cancelAnimationFrame(programmaticClearRafRef.current);
        programmaticClearRafRef.current = null;
      }
    };
  }, []);

  const tailSignature = useMemo(() => {
    if (coalescedItems.length === 0) return "";
    const last = coalescedItems[coalescedItems.length - 1];
    return `${coalescedItems.length}:${last.id}:${last.markdown.length}:${last.toolCalls.length}:${last.thinking?.length ?? 0}:${last.streaming ? 1 : 0}`;
  }, [coalescedItems]);

  useLayoutEffect(() => {
    if (!tailSignature) return;
    if (tailSignature === prevTailSigRef.current) return;
    const hadPrev = prevTailSigRef.current.length > 0;
    prevTailSigRef.current = tailSignature;

    if (stickToBottomRef.current) {
      pinViewportToBottom();
      setHasUnreadBelow(false);
    } else if (needsInitialScrollRestoreRef.current) {
      restoreViewportFromMemory();
    } else if (hadPrev) {
      setHasUnreadBelow(true);
    }
  }, [tailSignature, session.id, pinViewportToBottom, restoreViewportFromMemory]);

  // Restore scroll position cleanly whenever a kept-alive chat pane becomes active again
  useEffect(() => {
    if (!isActive || coalescedItems.length === 0) return;
    restoreViewportFromMemory();
  }, [isActive, coalescedItems.length, restoreViewportFromMemory]);

  // Observe BOTH the scroll viewport and the thread content wrapper so window/split
  // resizes, sidebar toggles, and async media/table layout preserve bottom pinning
  // (or reading offset when scrolled up) instead of jumping toward the top.
  useEffect(() => {
    const viewport = scrollViewportRef.current;
    const contentEl = threadContentRef.current;
    if ((!viewport && !contentEl) || typeof ResizeObserver === "undefined") return;

    const syncAfterResize = () => {
      const el = scrollViewportRef.current;
      if (!el || el.clientWidth === 0 || el.clientHeight === 0) return;
      const prev = lastViewportDimsRef.current;
      const viewportResized =
        (prev.clientWidth > 0 && el.clientWidth !== prev.clientWidth) ||
        (prev.clientHeight > 0 && el.clientHeight !== prev.clientHeight);

      if (stickToBottomRef.current) {
        if (el.scrollHeight > el.clientHeight) {
          needsInitialScrollRestoreRef.current = false;
        }
        applyProgrammaticScroll(el, el.scrollHeight);
        return;
      }

      if (viewportResized || needsInitialScrollRestoreRef.current) {
        if (el.scrollHeight > el.clientHeight) {
          needsInitialScrollRestoreRef.current = false;
        }
        const preservedTop = Math.max(
          0,
          el.scrollHeight - el.clientHeight - distFromBottomRef.current,
        );
        applyProgrammaticScroll(el, preservedTop);
      } else {
        lastViewportDimsRef.current = {
          clientWidth: el.clientWidth,
          clientHeight: el.clientHeight,
          scrollHeight: el.scrollHeight,
        };
      }
    };

    const observer = new ResizeObserver(syncAfterResize);
    if (viewport) observer.observe(viewport);
    if (contentEl) observer.observe(contentEl);
    return () => observer.disconnect();
  }, [
    session.id,
    loadingInitial,
    isTerminalMirror,
    visibleItems.length,
    applyProgrammaticScroll,
  ]);

  const handleViewportScroll = useCallback(() => {
    if (programmaticScrollRef.current) return;
    const el = scrollViewportRef.current;
    if (!el || el.clientHeight === 0) return;

    const prev = lastViewportDimsRef.current;
    const userScrolling = Date.now() - lastUserScrollInputAtRef.current < 250;
    const viewportResized =
      (prev.clientWidth > 0 && el.clientWidth !== prev.clientWidth) ||
      (prev.clientHeight > 0 && el.clientHeight !== prev.clientHeight);
    const contentChanged = prev.scrollHeight > 0 && el.scrollHeight !== prev.scrollHeight;

    // WebKit often fires `scroll` BEFORE `ResizeObserver` when the window or split
    // resizes. Never let a layout/resize shift falsely clear `stickToBottomRef`!
    if ((viewportResized || contentChanged) && !userScrolling) {
      if (stickToBottomRef.current) {
        applyProgrammaticScroll(el, el.scrollHeight);
        return;
      }
      if (viewportResized) {
        const preservedTop = Math.max(
          0,
          el.scrollHeight - el.clientHeight - distFromBottomRef.current,
        );
        applyProgrammaticScroll(el, preservedTop);
        return;
      }
      // Scrolled up while new content streamed below: keep reading spot steady
      lastViewportDimsRef.current = {
        clientWidth: el.clientWidth,
        clientHeight: el.clientHeight,
        scrollHeight: el.scrollHeight,
      };
      const nextDist = Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
      distFromBottomRef.current = nextDist;
      saveSessionChatScrollMemory(sessionIdRef.current, {
        atBottom: false,
        distFromBottom: nextDist,
      });
      return;
    }

    lastViewportDimsRef.current = {
      clientWidth: el.clientWidth,
      clientHeight: el.clientHeight,
      scrollHeight: el.scrollHeight,
    };
    const distFromBottom = Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
    distFromBottomRef.current = distFromBottom;
    const nearBottom = distFromBottom < 96;
    stickToBottomRef.current = nearBottom;
    saveSessionChatScrollMemory(sessionIdRef.current, {
      atBottom: nearBottom,
      distFromBottom: nearBottom ? 0 : distFromBottom,
    });
    if (nearBottom) {
      setHasUnreadBelow(false);
    }
  }, [applyProgrammaticScroll]);

  const scrollToLatest = useCallback(() => {
    const el = scrollViewportRef.current;
    if (!el) return;
    stickToBottomRef.current = true;
    distFromBottomRef.current = 0;
    saveSessionChatScrollMemory(sessionIdRef.current, {
      atBottom: true,
      distFromBottom: 0,
    });
    setHasUnreadBelow(false);
    programmaticScrollRef.current = true;
    if (typeof el.scrollTo === "function") {
      el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    } else {
      el.scrollTop = el.scrollHeight;
    }
    releaseProgrammaticScrollGuard();
  }, [releaseProgrammaticScrollGuard]);

  // Workspace file loading for `@` mentions (cached per session)
  const ensureWorkspaceFilesLoaded = useCallback(async () => {
    if (session.ssh_host) return;
    const cached = fileCacheRef.current.get(session.id);
    if (cached) {
      setSessionFiles(cached);
      return;
    }
    setLoadingFiles(true);
    try {
      const resp = await gatoIpc.listSessionFiles(session.id);
      fileCacheRef.current.set(session.id, resp.files);
      if (mountedRef.current && sessionIdRef.current === session.id) {
        setSessionFiles(resp.files);
      }
    } catch {
      // Ignore quietly — user can still type paths manually
    } finally {
      if (mountedRef.current) {
        setLoadingFiles(false);
      }
    }
  }, [session.id, session.ssh_host]);

  const mentionMatches = useMemo(() => {
    if (!mentionQuery) return [];
    const q = mentionQuery.query.trim().toLowerCase();
    if (!q) return sessionFiles.slice(0, MAX_MENTION_RESULTS);
    const out: string[] = [];
    for (let i = 0; i < sessionFiles.length; i += 1) {
      const f = sessionFiles[i];
      if (f.toLowerCase().includes(q)) {
        out.push(f);
        if (out.length >= MAX_MENTION_RESULTS) break;
      }
    }
    return out;
  }, [mentionQuery, sessionFiles]);

  const handleSelectMention = useCallback(
    (filePath: string) => {
      if (!mentionQuery) return;
      const before = draft.slice(0, mentionQuery.start);
      const after = draft.slice(mentionQuery.end);
      const insertion = `@${filePath} `;
      const nextText = `${before}${insertion}${after}`;
      const nextCaret = before.length + insertion.length;
      setDraft(nextText);
      setMentionQuery(null);
      setMentionActiveIdx(0);
      window.requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(nextCaret, nextCaret);
        }
      });
    },
    [draft, mentionQuery],
  );

  const handleDraftChange = useCallback(
    (value: string, caretPos?: number) => {
      setDraft(value);
      historyCursorRef.current = -1;
      const caret = caretPos ?? value.length;
      const detected = detectMentionQuery(value, caret);
      setMentionQuery(detected);
      setMentionActiveIdx(0);
      if (detected) {
        void ensureWorkspaceFilesLoaded();
      }
    },
    [ensureWorkspaceFilesLoaded],
  );

  const handleTriggerMentionButton = useCallback(() => {
    if (session.ssh_host) {
      onNotify(
        "Workspace file mentions are unavailable for SSH sessions",
        "info",
        session.tool,
      );
      return;
    }
    const el = textareaRef.current;
    const caret = el?.selectionStart ?? draft.length;
    const needsSpace = caret > 0 && !/\s/.test(draft[caret - 1] ?? "");
    const insert = needsSpace ? " @" : "@";
    const next = `${draft.slice(0, caret)}${insert}${draft.slice(caret)}`;
    const nextCaret = caret + insert.length;
    handleDraftChange(next, nextCaret);
    window.requestAnimationFrame(() => {
      el?.focus();
      el?.setSelectionRange(nextCaret, nextCaret);
    });
  }, [draft, handleDraftChange, onNotify, session.ssh_host, session.tool]);

  // Image & file attachments (clipboard paste, drag-drop, file input)
  const attachImageFiles = useCallback(
    async (files: File[]) => {
      if (files.length === 0) return;
      if (session.ssh_host && !timelineMeta?.canSendAcp) {
        onNotify(
          "Image attachment is not available for Remote SSH terminal sessions",
          "error",
          session.tool,
        );
        return;
      }
      const nextImages: AttachedImage[] = [];
      for (const file of files) {
        try {
          const { dataBase64, previewUrl } = await readFileAsDataUrl(file);
          nextImages.push({
            id: `img-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
            name: file.name || "screenshot.png",
            mimeType: file.type || "image/png",
            dataBase64,
            previewUrl,
          });
        } catch (err) {
          onNotify(
            `Could not attach image: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool,
          );
        }
      }
      if (nextImages.length > 0) {
        setAttachedImages((prev) => [...prev, ...nextImages]);
      }
    },
    [onNotify, session.ssh_host, session.tool, timelineMeta?.canSendAcp],
  );

  const handleComposerPaste = useCallback(
    (e: ClipboardEvent<HTMLTextAreaElement>) => {
      const itemsList = e.clipboardData?.items;
      if (!itemsList) return;
      const imageFiles: File[] = [];
      for (let i = 0; i < itemsList.length; i += 1) {
        const entry = itemsList[i];
        if (entry && entry.type.startsWith("image/")) {
          const file = entry.getAsFile();
          if (file) imageFiles.push(file);
        }
      }
      if (imageFiles.length > 0) {
        e.preventDefault();
        void attachImageFiles(imageFiles);
      }
    },
    [attachImageFiles],
  );

  const handleComposerDragEnter = useCallback((e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    dragDepthRef.current += 1;
    setDragActive(true);
  }, []);

  const handleComposerDragOver = useCallback((e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
  }, []);

  const handleComposerDragLeave = useCallback((e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) {
      setDragActive(false);
    }
  }, []);

  const handleComposerDrop = useCallback(
    (e: DragEvent<HTMLDivElement>) => {
      if (!e.dataTransfer?.files?.length) return;
      e.preventDefault();
      dragDepthRef.current = 0;
      setDragActive(false);
      const dropped = Array.from(e.dataTransfer.files);
      const images = dropped.filter((f) => f.type.startsWith("image/"));
      const others = dropped.filter((f) => !f.type.startsWith("image/"));
      if (images.length > 0) {
        void attachImageFiles(images);
      }
      if (others.length > 0) {
        const mentions = others
          .map((f) => extractDroppedFilePath(f, session.project_path))
          .filter((p): p is string => Boolean(p))
          .map((p) => `@${p}`);
        if (mentions.length > 0) {
          setDraft((prev) => {
            const sep = prev.length > 0 && !/\s$/.test(prev) ? " " : "";
            return `${prev}${sep}${mentions.join(" ")} `;
          });
        }
      }
    },
    [attachImageFiles, session.project_path],
  );

  const handleFileInputChange = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => {
      const files = Array.from(e.target.files ?? []);
      e.target.value = "";
      if (files.length === 0) return;
      const images = files.filter((f) => f.type.startsWith("image/"));
      const others = files.filter((f) => !f.type.startsWith("image/"));
      if (images.length > 0) {
        void attachImageFiles(images);
      }
      if (others.length > 0) {
        const mentions = others
          .map((f) => extractDroppedFilePath(f, session.project_path))
          .filter((p): p is string => Boolean(p))
          .map((p) => `@${p}`);
        if (mentions.length > 0) {
          setDraft((prev) => {
            const sep = prev.length > 0 && !/\s$/.test(prev) ? " " : "";
            return `${prev}${sep}${mentions.join(" ")} `;
          });
        }
      }
    },
    [attachImageFiles, session.project_path],
  );

  // Quick 1-click Approve / Deny response for Waiting sessions
  const handleQuickApproval = useCallback(
    async (answer: "y" | "n") => {
      if (respondingApproval) return;
      setRespondingApproval(true);
      try {
        if (timelineMeta?.canSendAcp) {
          await gatoIpc.sendAcpPrompt(session.id, answer);
        } else {
          await gatoIpc.sendSessionInput(session.id, answer, true);
        }
        onNotify(
          answer === "y"
            ? `Approved prompt in ${session.title}`
            : `Denied prompt in ${session.title}`,
          "info",
          session.tool,
        );
        onRefreshSessions?.();
        void fetchTimeline();
      } catch (err) {
        onNotify(
          `Failed to send response: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) {
          setRespondingApproval(false);
        }
      }
    },
    [
      fetchTimeline,
      onNotify,
      onRefreshSessions,
      respondingApproval,
      session.id,
      session.title,
      session.tool,
      timelineMeta?.canSendAcp,
    ],
  );

  // Dual Send Path: ACP Structured (`sendAcpPrompt`) vs PTY (`pasteSessionImage` + `sendSessionInput`)
  const handleSend = useCallback(
    async (overridePrompt?: string) => {
      const text = (overridePrompt ?? draft).trim();
      const imagesToSend = overridePrompt !== undefined ? [] : attachedImages;
      if ((!text && imagesToSend.length === 0) || sending) return;

      const targetId = session.id;
      const useAcp = Boolean(timelineMeta?.canSendAcp);

      setSending(true);
      if (overridePrompt === undefined) {
        setDraft("");
        setAttachedImages([]);
      }
      setMentionQuery(null);
      historyCursorRef.current = -1;

      if (text) {
        const hist = promptHistoryRef.current.get(targetId) ?? [];
        if (hist[hist.length - 1] !== text) {
          hist.push(text);
          if (hist.length > 50) hist.shift();
          promptHistoryRef.current.set(targetId, hist);
        }
      }

      // Immediate optimistic user turn
      const optimisticId = `optimistic-${Date.now()}`;
      const optimisticMarkdown =
        text ||
        imagesToSend.map((img) => `Attached image: \`${img.name}\``).join(" ");
      const optimisticTurn: ChatTimelineItem = {
        id: optimisticId,
        role: "user",
        markdown: optimisticMarkdown,
        thinking: null,
        toolCalls: [],
        timestamp: new Date().toISOString(),
        turnId: null,
        streaming: false,
      };
      stickToBottomRef.current = true;
      distFromBottomRef.current = 0;
      saveSessionChatScrollMemory(sessionIdRef.current, {
        atBottom: true,
        distFromBottom: 0,
      });
      setOptimisticItems((prev) => [...prev, optimisticTurn]);

      try {
        if (useAcp) {
          const acpImages: AcpPromptImage[] | undefined =
            imagesToSend.length > 0
              ? imagesToSend.map((img) => ({
                  dataBase64: img.dataBase64,
                  mimeType: img.mimeType,
                  name: img.name,
                }))
              : undefined;
          await gatoIpc.sendAcpPrompt(targetId, text, acpImages);
        } else {
          for (const img of imagesToSend) {
            await gatoIpc.pasteSessionImage(
              targetId,
              img.dataBase64,
              img.mimeType,
            );
          }
          if (text) {
            await gatoIpc.sendSessionInput(targetId, text, true);
          }
        }

        // Trigger immediate timeline poll + short follow-up poll for JSONL flush
        void fetchTimeline();
        if (followUpTimerRef.current) clearTimeout(followUpTimerRef.current);
        followUpTimerRef.current = setTimeout(() => {
          followUpTimerRef.current = null;
          if (mountedRef.current && sessionIdRef.current === targetId) {
            void fetchTimeline();
          }
        }, 650);
      } catch (err) {
        if (mountedRef.current) {
          setOptimisticItems((prev) =>
            prev.filter((it) => it.id !== optimisticId),
          );
          if (overridePrompt === undefined) {
            setDraft(text);
            setAttachedImages(imagesToSend);
          }
          onNotify(
            `Failed to send prompt: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool,
          );
        }
      } finally {
        if (mountedRef.current) {
          setSending(false);
        }
      }
    },
    [
      attachedImages,
      draft,
      fetchTimeline,
      onNotify,
      sending,
      session.id,
      session.tool,
      timelineMeta?.canSendAcp,
    ],
  );

  // Dual Stop / Cancel Path: ACP (`cancelAcpTurn`) vs Terminal (`Ctrl+C`)
  const handleStop = useCallback(async () => {
    if (cancelling) return;
    setCancelling(true);
    try {
      if (timelineMeta?.canCancel) {
        await gatoIpc.cancelAcpTurn(session.id);
        onNotify(`Cancelled turn in ${session.title}`, "info", session.tool);
      } else {
        await gatoIpc.sendSessionInput(session.id, "\x03", false);
        onNotify(
          `Sent interrupt (Ctrl+C) to ${session.title}`,
          "info",
          session.tool,
        );
      }
      void fetchTimeline();
    } catch (err) {
      onNotify(
        `Could not stop agent: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) {
        setCancelling(false);
      }
    }
  }, [
    cancelling,
    fetchTimeline,
    onNotify,
    session.id,
    session.title,
    session.tool,
    timelineMeta?.canCancel,
  ]);

  // Switch between ACP Structured & Terminal backend modes when supported
  const handleToggleBackendViewMode = useCallback(async () => {
    if (switchingView) return;
    const nextView =
      timelineMeta?.viewMode === "structured" ? "terminal" : "structured";
    setSwitchingView(true);
    try {
      await gatoIpc.switchSessionView(session.id, nextView);
      onRefreshSessions?.();
      await fetchTimeline({ resetFingerprint: true });
      onNotify(
        `Switched ${session.title} to ${
          nextView === "structured" ? "ACP Structured" : "Terminal"
        } mode`,
        "success",
        session.tool,
      );
    } catch (err) {
      onNotify(
        `Could not switch session view: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) {
        setSwitchingView(false);
      }
    }
  }, [
    fetchTimeline,
    onNotify,
    onRefreshSessions,
    session.id,
    session.title,
    session.tool,
    switchingView,
    timelineMeta?.viewMode,
  ]);

  // Composer keybindings: Enter sends, Shift+Enter newline, Up recalls prompt, `@` menu nav
  const handleComposerKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>) => {
      if (e.nativeEvent.isComposing) return;

      if (mentionQuery && mentionMatches.length > 0) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          setMentionActiveIdx((i) => (i + 1) % mentionMatches.length);
          return;
        }
        if (e.key === "ArrowUp") {
          e.preventDefault();
          setMentionActiveIdx(
            (i) => (i - 1 + mentionMatches.length) % mentionMatches.length,
          );
          return;
        }
        if (e.key === "Enter" || e.key === "Tab") {
          e.preventDefault();
          const chosen =
            mentionMatches[Math.min(mentionActiveIdx, mentionMatches.length - 1)];
          if (chosen) handleSelectMention(chosen);
          return;
        }
        if (e.key === "Escape") {
          e.preventDefault();
          setMentionQuery(null);
          return;
        }
      }

      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        void handleSend();
        return;
      }

      if (e.key === "ArrowUp" && draft.length === 0) {
        const hist = promptHistoryRef.current.get(session.id) ?? [];
        if (hist.length > 0) {
          e.preventDefault();
          const nextCursor =
            historyCursorRef.current < 0
              ? hist.length - 1
              : Math.max(0, historyCursorRef.current - 1);
          historyCursorRef.current = nextCursor;
          setDraft(hist[nextCursor] ?? "");
        }
        return;
      }

      if (e.key === "ArrowDown" && historyCursorRef.current >= 0) {
        const hist = promptHistoryRef.current.get(session.id) ?? [];
        e.preventDefault();
        const nextCursor = historyCursorRef.current + 1;
        if (nextCursor >= hist.length) {
          historyCursorRef.current = -1;
          setDraft("");
        } else {
          historyCursorRef.current = nextCursor;
          setDraft(hist[nextCursor] ?? "");
        }
      }
    },
    [
      draft.length,
      handleSelectMention,
      handleSend,
      mentionActiveIdx,
      mentionMatches,
      mentionQuery,
      session.id,
    ],
  );

  const toolIconPath = getToolIconPath(session.tool);
  const canToggleAcpMode =
    session.acp_capable ||
    Boolean(session.acp_session_id) ||
    timelineMeta?.viewMode === "structured";
  const showStopButton = Boolean(timelineMeta?.canCancel) || isRunning;
  const canSubmit =
    (draft.trim().length > 0 || attachedImages.length > 0) && !sending;

  const isRenderingThread =
    !loadingInitial &&
    !isTerminalMirror &&
    coalescedItems.length > 0 &&
    visibleItems.length > 0;

  return (
    <div
      data-testid="session-chat-pane"
      data-chat-source={timelineMeta?.source ?? "loading"}
      className="relative flex flex-1 min-w-0 min-h-0 flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* ================================================================== */}
      {/* Whisper-Quiet Floating Top-Right Utility Cluster                   */}
      {/* ================================================================== */}
      <div
        data-testid="chat-floating-utilities"
        className={`pointer-events-none absolute z-20 flex items-center gap-1.5 select-none ${
          compact ? "top-2.5 right-3" : "top-3 right-4"
        }`}
      >
        {canToggleAcpMode && !compact && (
          <button
            type="button"
            disabled={switchingView}
            onClick={() => void handleToggleBackendViewMode()}
            title={
              timelineMeta?.viewMode === "structured"
                ? "ACP Structured active — click for Terminal mode"
                : "Enable ACP Structured mode"
            }
            className="pointer-events-auto inline-flex h-7 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[rgb(var(--gato-bg-rgb)/0.84)] px-2.5 text-[11px] font-medium text-[var(--gato-dimmed)] shadow-[0_4px_14px_-6px_rgba(0,0,0,0.4)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.4)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
          >
            <Sparkles className="h-3 w-3 text-[var(--gato-accent)]" />
            <span>
              {switchingView
                ? "Switching…"
                : timelineMeta?.viewMode === "structured"
                  ? "ACP"
                  : "Enable ACP"}
            </span>
          </button>
        )}

        <div className="pointer-events-auto inline-flex h-7 items-center gap-0.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[rgb(var(--gato-bg-rgb)/0.84)] px-1 shadow-[0_4px_14px_-6px_rgba(0,0,0,0.4)]">
          {searchOpen ? (
            <div className="flex items-center gap-1.5 pl-1.5 pr-1">
              <Search className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
              <input
                ref={searchInputRef}
                type="text"
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    setSearchQuery("");
                    setSearchOpen(false);
                  }
                }}
                placeholder="Search…"
                aria-label="Search chat messages"
                className="w-28 sm:w-40 bg-transparent text-[11.5px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
              />
              {normalizedSearch && (
                <span className="font-mono text-[10px] tabular-nums text-[var(--gato-hint)]">
                  {visibleItems.length}/{coalescedItems.length}
                </span>
              )}
              <button
                type="button"
                aria-label="Clear chat search"
                onClick={() => {
                  setSearchQuery("");
                  setSearchOpen(false);
                }}
                className="inline-flex h-5 w-5 items-center justify-center rounded-full text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3 w-3" />
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={() => {
                setSearchOpen(true);
                window.requestAnimationFrame(() => searchInputRef.current?.focus());
              }}
              aria-label="Search chat"
              title="Search messages (/)"
              className="inline-flex h-6 w-6 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <Search className="h-3.5 w-3.5" />
            </button>
          )}

          {onSwitchToTerminal && (
            <>
              <span
                aria-hidden="true"
                className="mx-0.5 h-3.5 w-px bg-[rgb(var(--gato-border-rgb)/0.24)]"
              />
              <button
                type="button"
                onClick={onSwitchToTerminal}
                aria-label="Switch to Raw Terminal"
                title="Switch to Raw Terminal"
                className="inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <TerminalIcon className="h-3.5 w-3.5" />
                {!compact && !searchOpen && (
                  <span className="hidden sm:inline">Raw Terminal</span>
                )}
              </button>
            </>
          )}
        </div>
      </div>

      {/* ================================================================== */}
      {/* Editorial Scroll Viewport (Flows directly beneath MainStage)       */}
      {/* ================================================================== */}
      <div
        ref={scrollViewportRef}
        onScroll={handleViewportScroll}
        onWheel={() => {
          lastUserScrollInputAtRef.current = Date.now();
        }}
        onTouchStart={() => {
          lastUserScrollInputAtRef.current = Date.now();
        }}
        onPointerDown={() => {
          lastUserScrollInputAtRef.current = Date.now();
        }}
        className="gato-chat-scroll relative flex-1 min-h-0 overflow-y-auto overflow-x-auto"
      >
        <div
          className={`mx-auto flex min-h-full w-full max-w-[760px] flex-col overflow-x-visible ${
            isRenderingThread ? "justify-end" : "justify-center"
          } ${compact ? "px-4 pt-11 pb-10" : "px-6 pt-12 pb-12"}`}
        >
          {/* Error Banner */}
          {loadError && (
            <div className="mb-6 flex items-center justify-between gap-2 rounded-2xl border border-[rgb(var(--gato-error-rgb)/0.3)] bg-[rgb(var(--gato-error-rgb)/0.08)] px-4 py-2.5 text-xs text-[var(--gato-error)]">
              <span className="truncate">{loadError}</span>
              <button
                type="button"
                onClick={() => void fetchTimeline({ resetFingerprint: true })}
                className="shrink-0 rounded-full border border-current/35 px-2.5 py-0.5 text-[11px] font-medium hover:bg-current/10 cursor-pointer"
              >
                Retry
              </button>
            </div>
          )}

          {/* Initial Loading State */}
          {loadingInitial && coalescedItems.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-16 text-xs text-[var(--gato-dimmed)]">
              <Loader2 className="mb-2.5 h-5 w-5 animate-spin text-[var(--gato-accent)]" />
              <span>Loading conversation…</span>
            </div>
          ) : isTerminalMirror ? (
            /* Clean Terminal Mirror Presentation */
            <div ref={threadContentRef} className="space-y-6 py-4">
              <TerminalMirrorCard
                toolName={session.tool}
                toolIconPath={toolIconPath}
                snapshotText={mirrorSnapshotText}
                onSwitchToTerminal={onSwitchToTerminal}
              />
              {mirrorUserTurns.length > 0 && (
                <div className="space-y-6">
                  {mirrorUserTurns.map((item) => (
                    <TimelineTurn
                      key={item.id}
                      item={item}
                      toolName={session.tool}
                      toolIconPath={toolIconPath}
                      sessionRoot={session.project_path}
                      artifactDir={effectiveArtifactDir}
                      compact={compact}
                      onOpenFile={onOpenFile}
                      onChildNotify={handleChildNotify}
                      resolveMedia={resolveMedia}
                    />
                  ))}
                </div>
              )}
            </div>
          ) : coalescedItems.length === 0 ? (
            /* Calm Editorial Empty State */
            <div
              data-testid="session-chat-empty"
              className="flex flex-col items-center justify-center py-12 text-center"
            >
              <div className="mb-4 flex h-11 w-11 items-center justify-center rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.45)]">
                {toolIconPath ? (
                  <img
                    src={toolIconPath}
                    alt={session.tool}
                    className="h-6 w-6 rounded-md object-contain"
                    draggable={false}
                  />
                ) : (
                  <Sparkles className="h-5 w-5 text-[var(--gato-accent)]" />
                )}
              </div>
              <h2 className="text-[16px] font-semibold tracking-tight text-[var(--gato-text)]">
                {session.title}
              </h2>
              <p className="mt-1.5 max-w-md text-[13px] leading-relaxed text-[var(--gato-dimmed)]">
                Ask {formatToolDisplayName(session.tool)} anything about this workspace.
              </p>

              <div className="mt-6 flex max-w-lg flex-wrap items-center justify-center gap-2">
                {QUICK_PROMPTS.map((chip) => (
                  <button
                    key={chip.label}
                    type="button"
                    onClick={() => {
                      setDraft(chip.prompt);
                      textareaRef.current?.focus();
                    }}
                    className="rounded-full border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-3.5 py-1.5 text-[12px] font-medium text-[var(--gato-text)]/90 transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.36)] hover:bg-[rgb(var(--gato-surface-rgb)/0.68)] cursor-pointer"
                  >
                    {chip.label}
                  </button>
                ))}
              </div>
            </div>
          ) : visibleItems.length === 0 ? (
            /* Search No Matches */
            <div className="py-16 text-center text-[13px] text-[var(--gato-dimmed)]">
              <p>
                No messages match{" "}
                <span className="font-mono text-[var(--gato-text)]">
                  "{searchQuery}"
                </span>
                .
              </p>
              <button
                type="button"
                onClick={() => setSearchQuery("")}
                className="mt-2.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] px-3 py-1 text-[11.5px] text-[var(--gato-accent)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
              >
                Clear filter
              </button>
            </div>
          ) : (
            /* Editorial Conversation Thread */
            <div ref={threadContentRef} className="space-y-7">
              {visibleItems.map((item) => (
                <TimelineTurn
                  key={item.id}
                  item={item}
                  toolName={session.tool}
                  toolIconPath={toolIconPath}
                  sessionRoot={session.project_path}
                  artifactDir={effectiveArtifactDir}
                  compact={compact}
                  onOpenFile={onOpenFile}
                  onChildNotify={handleChildNotify}
                  resolveMedia={resolveMedia}
                />
              ))}
            </div>
          )}
        </div>
      </div>

      {/* ================================================================== */}
      {/* Bottom Composer Dock with Smooth Scroll-Fade Scrim                 */}
      {/* ================================================================== */}
      <div
        data-testid="chat-composer-dock"
        className="pointer-events-none relative z-20 -mt-8 shrink-0 pt-8"
        style={{
          background: "linear-gradient(to top, var(--gato-bg) 55%, transparent)",
        }}
      >
        <div
          className={`mx-auto w-full max-w-[760px] ${
            compact ? "px-4 pb-3" : "px-6 pb-4"
          }`}
        >
          {/* Floating Jump-to-Latest Pill */}
          {hasUnreadBelow && (
            <div className="mb-2.5 flex justify-center">
              <button
                type="button"
                onClick={scrollToLatest}
                className="liquid-glass-menu pointer-events-auto inline-flex items-center gap-1.5 rounded-full px-3.5 py-1.5 text-[11.5px] font-medium text-[var(--gato-text)] cursor-pointer"
              >
                <span>Jump to latest</span>
                <ArrowDown className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
              </button>
            </div>
          )}

          {/* Calm Waiting-for-Input / Approval Bar */}
          {isWaitingForInput && (
            <div
              data-testid="waiting-approval-bar"
              className="pointer-events-auto mb-2.5 flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-[rgb(var(--gato-waiting-rgb)/0.3)] bg-[rgb(var(--gato-waiting-rgb)/0.08)] px-3.5 py-2"
            >
              <div className="flex min-w-0 items-center gap-2 text-[12px] font-medium text-[var(--gato-waiting)]">
                <span className="gato-pulse-dot h-2 w-2 shrink-0 rounded-full bg-[var(--gato-waiting)]" />
                <span className="truncate">Waiting for your input or approval</span>
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                <button
                  type="button"
                  disabled={respondingApproval}
                  onClick={() => void handleQuickApproval("y")}
                  className="inline-flex h-7 items-center gap-1 rounded-full bg-[rgb(var(--gato-running-rgb)/0.18)] px-3 text-[11.5px] font-medium text-[var(--gato-running)] transition-colors hover:bg-[rgb(var(--gato-running-rgb)/0.28)] cursor-pointer disabled:opacity-50"
                >
                  <Check className="h-3 w-3" />
                  <span>Approve</span>
                </button>
                <button
                  type="button"
                  disabled={respondingApproval}
                  onClick={() => void handleQuickApproval("n")}
                  className="inline-flex h-7 items-center gap-1 rounded-full bg-[rgb(var(--gato-error-rgb)/0.14)] px-3 text-[11.5px] font-medium text-[var(--gato-error)] transition-colors hover:bg-[rgb(var(--gato-error-rgb)/0.24)] cursor-pointer disabled:opacity-50"
                >
                  <X className="h-3 w-3" />
                  <span>Deny</span>
                </button>
                {onSwitchToTerminal && (
                  <button
                    type="button"
                    onClick={onSwitchToTerminal}
                    className="inline-flex h-7 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.85)] cursor-pointer"
                  >
                    <TerminalIcon className="h-3 w-3 text-[var(--gato-dimmed)]" />
                    <span>Raw Terminal</span>
                  </button>
                )}
              </div>
            </div>
          )}

          {/* Elevated Floating Liquid Glass Composer (Single backdrop-filter layer) */}
          <div
            onDragEnter={handleComposerDragEnter}
            onDragOver={handleComposerDragOver}
            onDragLeave={handleComposerDragLeave}
            onDrop={handleComposerDrop}
            className={`liquid-glass-composer pointer-events-auto relative rounded-[22px] ${
              dragActive
                ? "!border-[var(--gato-accent)] ring-2 ring-[rgb(var(--gato-accent-rgb)/0.3)]"
                : ""
            }`}
          >
            {/* `@` Workspace File Mention Popover */}
            {mentionQuery && (
              <div
                role="listbox"
                aria-label="Workspace file mentions"
                className="liquid-glass-menu absolute bottom-full left-0 right-0 z-30 mb-2 max-h-56 overflow-y-auto rounded-2xl p-1.5"
              >
                <div className="flex items-center justify-between px-2.5 py-1 font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                  <span>Workspace Files</span>
                  <span>↑↓ · ↵ · Esc</span>
                </div>
                {loadingFiles && sessionFiles.length === 0 ? (
                  <div className="flex items-center gap-2 px-2.5 py-2 text-xs text-[var(--gato-dimmed)]">
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    <span>Indexing workspace files…</span>
                  </div>
                ) : mentionMatches.length === 0 ? (
                  <div className="px-2.5 py-2 text-xs text-[var(--gato-dimmed)]">
                    No matching files
                  </div>
                ) : (
                  mentionMatches.map((path, idx) => {
                    const active =
                      idx === Math.min(mentionActiveIdx, mentionMatches.length - 1);
                    return (
                      <button
                        key={path}
                        type="button"
                        role="option"
                        aria-selected={active}
                        onMouseEnter={() => setMentionActiveIdx(idx)}
                        onMouseDown={(e) => {
                          e.preventDefault();
                          handleSelectMention(path);
                        }}
                        className={`flex w-full items-center gap-2 rounded-xl px-2.5 py-1.5 text-left font-mono text-[11.5px] transition-colors cursor-pointer ${
                          active
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)]"
                            : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)]"
                        }`}
                      >
                        <FileCode2 className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
                        <span className="truncate">{path}</span>
                      </button>
                    );
                  })
                )}
              </div>
            )}

            {/* Attached Image Chips */}
            {attachedImages.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.18)] px-4 pt-3 pb-2">
                {attachedImages.map((img) => (
                  <div
                    key={img.id}
                    data-testid="composer-image-chip"
                    className="inline-flex max-w-[200px] items-center gap-1.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-bg-rgb)/0.55)] p-1 pr-2 text-[11px] text-[var(--gato-text)]"
                  >
                    <img
                      src={img.previewUrl}
                      alt={img.name}
                      className="h-5 w-5 shrink-0 rounded-full object-cover"
                    />
                    <span className="truncate font-mono text-[10.5px]">
                      {img.name}
                    </span>
                    <button
                      type="button"
                      aria-label={`Remove ${img.name}`}
                      onClick={() =>
                        setAttachedImages((prev) =>
                          prev.filter((item) => item.id !== img.id),
                        )
                      }
                      className="shrink-0 rounded-full p-0.5 text-[var(--gato-hint)] hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                ))}
              </div>
            )}

            {/* Auto-growing Editorial Textarea */}
            <div className="px-4 pt-3.5 pb-1.5">
              <textarea
                ref={textareaRef}
                data-gato-chat-composer="true"
                rows={1}
                value={draft}
                onChange={(e) =>
                  handleDraftChange(e.target.value, e.target.selectionStart)
                }
                onKeyDown={handleComposerKeyDown}
                onPaste={handleComposerPaste}
                placeholder={
                  dragActive
                    ? "Drop images or files to attach…"
                    : `Message ${session.title}…`
                }
                aria-label="Message agent"
                className="w-full resize-none bg-transparent text-[14px] leading-[1.55] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
                style={{ maxHeight: MAX_COMPOSER_HEIGHT_PX }}
              />
            </div>

            {/* Quiet Bottom Action Row */}
            <div className="flex items-center justify-between gap-2 px-3 pb-2.5 pt-1">
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  aria-label="Attach image or file"
                  title="Attach image, PDF, video, or file"
                  className="inline-flex h-7 w-7 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                >
                  <Plus className="h-4 w-4" />
                </button>

                <button
                  type="button"
                  onClick={handleTriggerMentionButton}
                  aria-label="Mention workspace file"
                  title="Mention workspace file (@)"
                  className="inline-flex h-7 w-7 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                >
                  <AtSign className="h-3.5 w-3.5" />
                </button>

                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  accept="image/*,.pdf,.mp4,.mov,.webm"
                  onChange={handleFileInputChange}
                  className="hidden"
                  aria-hidden="true"
                  tabIndex={-1}
                />
              </div>

              <div className="flex items-center gap-2">
                {showStopButton && (
                  <button
                    type="button"
                    disabled={cancelling}
                    onClick={() => void handleStop()}
                    aria-label="Stop agent"
                    title={
                      timelineMeta?.canCancel
                        ? "Cancel active ACP turn"
                        : "Send interrupt (Ctrl+C)"
                    }
                    className="inline-flex h-[30px] items-center gap-1.5 rounded-full border border-[rgb(var(--gato-error-rgb)/0.38)] bg-[rgb(var(--gato-error-rgb)/0.14)] px-3 text-[11.5px] font-medium text-[var(--gato-error)] transition-colors hover:bg-[rgb(var(--gato-error-rgb)/0.24)] cursor-pointer disabled:opacity-50"
                  >
                    <span className="gato-pulse-dot h-1.5 w-1.5 rounded-full bg-[var(--gato-error)]" />
                    <Square className="h-2.5 w-2.5 fill-current" />
                    <span>Stop</span>
                  </button>
                )}

                <button
                  type="button"
                  disabled={!canSubmit}
                  onClick={() => void handleSend()}
                  aria-label="Send message"
                  title="Send message"
                  className="inline-flex h-[30px] w-[30px] items-center justify-center rounded-full transition-all cursor-pointer disabled:cursor-not-allowed disabled:opacity-35"
                  style={{
                    backgroundColor: canSubmit
                      ? "var(--gato-accent)"
                      : "rgb(var(--gato-surface-rgb) / 0.72)",
                    color: canSubmit ? "var(--gato-bg)" : "var(--gato-dimmed)",
                  }}
                >
                  {sending ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <ArrowUp className="h-4 w-4 stroke-[2.25]" />
                  )}
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
});

export default SessionChatPane;
