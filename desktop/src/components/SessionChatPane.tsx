/**
 * Modern Editorial Session Chat Pane for Gato Desktop.
 *
 * Unifies structured ACP sessions, live local JSONL transcripts (Claude, Codex,
 * Antigravity, Gemini), and clean Terminal Mirror fallback into a calm,
 * 2026 Orca / Claude Desktop-grade editorial conversation canvas:
 * - Zero double-header chrome: whisper-quiet floating top-right utility pill
 *   (expanding `/` search and 1-click Raw Terminal flip).
 * - Unified `TurnActivityTimeline` per assistant turn combining thinking & tool
 *   steps behind one borderless inline summary + vertical hairline rail.
 * - Client-side defensive turn coalescing so adjacent assistant steps merge
 *   cleanly into a single cohesive editorial turn.
 * - Bottom-pinned default viewport (`useLayoutEffect` + `ResizeObserver` +
 *   short-thread `justify-end`) with solid opaque surfaces (zero backdrop-filter).
 * - Antigravity-style text quoting (`⌘L` / `Ctrl+L`, floating selection popover,
 *   per-message Quote button, removable composer quote chips) and non-blocking
 *   Side Question panel (`⌘E` / `Ctrl+E` / `/btw`).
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
  useSyncExternalStore,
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
  FileSpreadsheet,
  FileText,
  Film,
  Globe,
  History,
  Images,
  ListOrdered,
  Loader2,
  MessageSquarePlus,
  Paperclip,
  Pencil,
  Plus,
  Quote,
  RotateCcw,
  Save,
  Search,
  Send,
  Sparkles,
  Square,
  Terminal as TerminalIcon,
  Trash2,
  Upload,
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
  type PromptQueueItem,
  type SessionChatTimeline,
  type SessionUsageSummary,
  type ThemePalette,
  type WorkspaceCheckpoint,
  type WorkspaceMediaEntry,
} from "../lib/ipc";
import {
  GATO_INJECT_CHAT_PROMPT_EVENT,
  GATO_STAGE_DROPPED_FILES_EVENT,
  buildPtyAttachmentInput,
  classifyFileIconKind,
  consumePendingSessionAttachments,
  extractStagedPathFromPasteResult,
  formatCompactTokens,
  formatFileSize,
  getNativeDragHoverSnapshot,
  inferMimeFromFilename,
  isBlockedRemoteSshSession,
  isImageFile,
  isTauriDesktopRuntime,
  readFileAsBase64Payload,
  stagedResultToAttachedItem,
  subscribeNativeDragHover,
  type AttachedFileItem,
  type InjectChatPromptDetail,
  type StageDroppedFilesDetail,
} from "../lib/chatAttachments";
import {
  buildGatoMediaUrl,
  detectMediaKind,
  extractMediaFilename,
  extractMediaPathsFromText,
  isRemoteMediaUrl,
  splitMediaFragment,
  stripFileScheme,
  type LocalMediaInfo,
  type MediaKind,
} from "../lib/mediaUrl";
import {
  applySlashSelection,
  classifySlashInput,
  detectSlashQuery,
  extractTerminalCommandDelta,
  getFallbackSlashCommands,
  rankSlashCommands,
  stepSlashActiveIndex,
  type AgentSlashCommand,
  type SlashQueryState,
} from "../lib/slashCommands";
import {
  addOrDedupeQuote,
  classifyChatQuoteShortcut,
  createChatQuoteRef,
  extractDomSelectionInContainer,
  formatQuotedPrompt,
  formatQuoteSourceLabel,
  loadSideSessionState,
  type ChatQuoteRef,
  type ChatSelectionAnchor,
  type QuoteSourceRole,
} from "../lib/chatQuoteAndSide";
import { getToolIconPath, type NotifyFn } from "../lib/uiTypes";
import {
  WORKSPACE_STATE_STORAGE_KEY,
  formatRelativeLeftAge,
  getSessionBookmarkSnapshot,
  getSessionViewState,
  resetWorkspaceStateCacheForTests,
  subscribeSessionBookmark,
  updateSessionViewState,
} from "../lib/workspaceState";
import {
  InlineMediaCard,
  MediaLightboxModal,
  type MediaGalleryItem,
} from "./InlineMediaCard";
import { RichMessageContent } from "./RichMessageContent";
import { RicoWalkOverlay } from "./RicoWalkOverlay";
import { RicoCompanionOverlay } from "./RicoCompanionOverlay";
import { SelectionQuotePopover } from "./SelectionQuotePopover";
import {
  SideQuestionPanel,
  type SideQuestionCommandTrigger,
} from "./SideQuestionPanel";
import {
  SessionMediaDrawer,
  canonicalizeMediaPath,
  formatDisplayRelativePath,
  resolveExternalOpenPath,
  type ChatMediaEntry,
} from "./SessionMediaDrawer";

function readPersistedChatScroll(sessionId: string): {
  atBottom: boolean;
  distFromBottom: number;
} {
  if (!sessionId) return { atBottom: true, distFromBottom: 0 };
  const bookmark = getSessionViewState(sessionId).chatScroll;
  return {
    atBottom: bookmark.atBottom,
    distFromBottom: bookmark.atBottom ? 0 : bookmark.offsetFromBottom,
  };
}

function saveSessionChatScrollMemory(
  sessionId: string,
  entry: { atBottom: boolean; distFromBottom: number },
): void {
  if (!sessionId) return;
  updateSessionViewState(sessionId, {
    chatScroll: {
      atBottom: entry.atBottom,
      offsetFromBottom: entry.atBottom
        ? 0
        : Math.max(0, Math.round(entry.distFromBottom)),
    },
  });
}

/** Test helper to clear persisted per-session chat scroll state between Vitest cases. */
export function resetSessionChatScrollMemoryForTests(): void {
  if (typeof window !== "undefined") {
    try {
      window.localStorage?.removeItem(WORKSPACE_STATE_STORAGE_KEY);
    } catch {
      // ignore
    }
  }
  resetWorkspaceStateCacheForTests();
}

/** Format a cached history or saved snapshot epoch timestamp into a subtle relative age. */
export function formatRelativeSavedAge(
  savedAtMs: number | null | undefined,
  nowMs: number = Date.now(),
): string {
  if (!savedAtMs || !Number.isFinite(savedAtMs) || savedAtMs <= 0) {
    return "";
  }
  const diffSec = Math.max(0, Math.floor((nowMs - savedAtMs) / 1000));
  if (diffSec < 45) return "just now";
  if (diffSec < 3600) return `${Math.max(1, Math.round(diffSec / 60))}m ago`;
  if (diffSec < 86_400) return `${Math.round(diffSec / 3600)}h ago`;
  if (diffSec < 86_400 * 14) return `${Math.round(diffSec / 86_400)}d ago`;
  try {
    return new Date(savedAtMs).toLocaleDateString(undefined, {
      month: "short",
      day: "numeric",
    });
  } catch {
    return "";
  }
}

// ============================================================================
// Leaf-Isolated 1s Thinking Clock & Per-Session Thinking Start Memory
// - Ticks ONLY while >= 1 <ThinkingElapsedTimer> is mounted & document visible.
// - Never triggers re-renders of SessionChatPane or TimelineTurn every second.
// ============================================================================

const MAX_THINKING_MEMORY_ENTRIES = 64;
const sessionThinkingStartMemory = new Map<string, number>();

function getOrSetSessionThinkingStart(sessionId: string, candidateMs?: number): number {
  if (!sessionId) return candidateMs ?? Date.now();
  const existing = sessionThinkingStartMemory.get(sessionId);
  if (existing !== undefined) {
    return existing;
  }
  const startMs = candidateMs ?? Date.now();
  sessionThinkingStartMemory.set(sessionId, startMs);
  if (sessionThinkingStartMemory.size > MAX_THINKING_MEMORY_ENTRIES) {
    const oldestKey = sessionThinkingStartMemory.keys().next().value;
    if (oldestKey !== undefined) {
      sessionThinkingStartMemory.delete(oldestKey);
    }
  }
  return startMs;
}

function clearSessionThinkingStart(sessionId: string): void {
  if (!sessionId) return;
  sessionThinkingStartMemory.delete(sessionId);
}

/** Test helper to clear module-level per-session thinking start timestamps. */
export function resetSessionChatThinkingMemoryForTests(): void {
  sessionThinkingStartMemory.clear();
}

let thinkingClockNow = Date.now();
let thinkingClockTimer: ReturnType<typeof setInterval> | null = null;
let thinkingClockVisListener: (() => void) | null = null;
const thinkingClockListeners = new Set<() => void>();

function isDocumentHiddenForClock(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

function notifyThinkingClockListeners(): void {
  thinkingClockNow = Date.now();
  for (const cb of thinkingClockListeners) cb();
}

function subscribeThinkingClock(listener: () => void): () => void {
  thinkingClockListeners.add(listener);
  if (thinkingClockListeners.size === 1 && typeof window !== "undefined") {
    thinkingClockNow = Date.now();
    thinkingClockTimer = setInterval(() => {
      if (isDocumentHiddenForClock()) return;
      notifyThinkingClockListeners();
    }, 1000);
    if (typeof document !== "undefined") {
      thinkingClockVisListener = () => {
        if (!isDocumentHiddenForClock() && thinkingClockListeners.size > 0) {
          notifyThinkingClockListeners();
        }
      };
      document.addEventListener("visibilitychange", thinkingClockVisListener);
    }
  }
  return () => {
    thinkingClockListeners.delete(listener);
    if (thinkingClockListeners.size === 0) {
      if (thinkingClockTimer !== null) {
        clearInterval(thinkingClockTimer);
        thinkingClockTimer = null;
      }
      if (thinkingClockVisListener && typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", thinkingClockVisListener);
        thinkingClockVisListener = null;
      }
    }
  };
}

function getThinkingClockSnapshot(): number {
  return thinkingClockNow;
}

function formatThinkingElapsed(sinceMs: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  if (mins < 60) return `${mins}m${rem.toString().padStart(2, "0")}s`;
  const hrs = Math.floor(mins / 60);
  return `${hrs}h${(mins % 60).toString().padStart(2, "0")}m`;
}

function extractLatestThinkingExcerpt(
  text: string | null | undefined,
  maxChars = 150,
): { preview: string; hasMore: boolean } | null {
  if (!text) return null;
  const trimmed = text.trim();
  if (!trimmed) return null;
  const paragraphs = trimmed
    .split(/\n{2,}/)
    .map((p) => p.replace(/\s+/g, " ").trim())
    .filter((p) => p.length > 0);
  const latest = paragraphs[paragraphs.length - 1] ?? trimmed.replace(/\s+/g, " ").trim();
  if (!latest) return null;
  const truncated = latest.length > maxChars;
  const preview = truncated ? `${latest.slice(0, maxChars - 1).trimEnd()}…` : latest;
  const hasMore = truncated || paragraphs.length > 1 || trimmed.length > latest.length + 4;
  return { preview, hasMore };
}

function formatRunningToolAction(call: ChatTimelineToolCall): string {
  const info = classifyToolCall(call.name);
  const target = call.filePath
    ? basenameOfPath(call.filePath)
    : cleanToolSummaryText(call.inputSummary);
  return target ? `${info.runningVerb} ${target}` : info.runningVerb;
}

interface ChatDraftMemoryEntry {
  text: string;
  attachedImages: AttachedFileItem[];
  quotes: ChatQuoteRef[];
}

const MAX_DRAFT_MEMORY_ENTRIES = 64;
const EMPTY_TIMELINE_ITEMS: ReadonlyArray<ChatTimelineItem> = [];
const CHAT_DRAFT_STORAGE_KEY = "gato.desktop.chatDrafts.v1";
const MAX_PERSISTED_DRAFT_CHARS = 32_768;
const sessionChatDraftMemory = new Map<string, ChatDraftMemoryEntry>();

function readPersistedDraftMap(): Record<string, string> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage?.getItem(CHAT_DRAFT_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === "string" && v.length > 0) {
        out[k] = v;
      }
    }
    return out;
  } catch {
    return {};
  }
}

function writePersistedDraftText(sessionId: string, text: string): void {
  if (typeof window === "undefined" || !sessionId) return;
  try {
    const storage = window.localStorage;
    if (!storage) return;
    const map = readPersistedDraftMap();
    if (text.length === 0) {
      if (!(sessionId in map)) return;
      delete map[sessionId];
    } else {
      const capped =
        text.length > MAX_PERSISTED_DRAFT_CHARS
          ? text.slice(0, MAX_PERSISTED_DRAFT_CHARS)
          : text;
      if (map[sessionId] === capped) return;
      delete map[sessionId];
      map[sessionId] = capped;
      const keys = Object.keys(map);
      while (keys.length > MAX_DRAFT_MEMORY_ENTRIES) {
        const oldest = keys.shift();
        if (oldest !== undefined) delete map[oldest];
      }
    }
    if (Object.keys(map).length === 0) {
      storage.removeItem(CHAT_DRAFT_STORAGE_KEY);
    } else {
      storage.setItem(CHAT_DRAFT_STORAGE_KEY, JSON.stringify(map));
    }
  } catch {
    // Ignore private-mode / quota errors; in-memory map still preserves the draft.
  }
}

function loadSessionChatDraft(sessionId: string): ChatDraftMemoryEntry {
  if (!sessionId) return { text: "", attachedImages: [], quotes: [] };
  const inMemory = sessionChatDraftMemory.get(sessionId);
  if (inMemory) {
    return {
      text: inMemory.text,
      attachedImages: [...inMemory.attachedImages],
      quotes: [...inMemory.quotes],
    };
  }
  const persistedLegacy = readPersistedDraftMap()[sessionId] ?? "";
  if (persistedLegacy) {
    sessionChatDraftMemory.set(sessionId, {
      text: persistedLegacy,
      attachedImages: [],
      quotes: [],
    });
    return { text: persistedLegacy, attachedImages: [], quotes: [] };
  }
  const viewDraft = getSessionViewState(sessionId).chatDraft;
  if (viewDraft) {
    sessionChatDraftMemory.set(sessionId, {
      text: viewDraft,
      attachedImages: [],
      quotes: [],
    });
    return { text: viewDraft, attachedImages: [], quotes: [] };
  }
  return { text: "", attachedImages: [], quotes: [] };
}

function saveSessionChatDraft(
  sessionId: string,
  text: string,
  attachedImages: AttachedFileItem[],
  opts?: { immediate?: boolean; quotes?: ChatQuoteRef[] },
): void {
  if (!sessionId) return;
  const existingQuotes = sessionChatDraftMemory.get(sessionId)?.quotes ?? [];
  const quotes = opts?.quotes !== undefined ? opts.quotes : existingQuotes;
  if (text.length === 0 && attachedImages.length === 0 && quotes.length === 0) {
    sessionChatDraftMemory.delete(sessionId);
    writePersistedDraftText(sessionId, "");
    updateSessionViewState(
      sessionId,
      { chatDraft: "", hasChatDraft: false },
      opts,
    );
    return;
  }
  if (sessionChatDraftMemory.has(sessionId)) {
    sessionChatDraftMemory.delete(sessionId);
  }
  sessionChatDraftMemory.set(sessionId, {
    text,
    attachedImages: [...attachedImages],
    quotes: [...quotes],
  });
  if (sessionChatDraftMemory.size > MAX_DRAFT_MEMORY_ENTRIES) {
    const oldestKey = sessionChatDraftMemory.keys().next().value;
    if (oldestKey !== undefined) {
      sessionChatDraftMemory.delete(oldestKey);
    }
  }
  writePersistedDraftText(sessionId, text);
  if ((attachedImages.length > 0 || quotes.length > 0) && text.trim().length === 0) {
    updateSessionViewState(
      sessionId,
      { chatDraft: text, hasChatDraft: true },
      opts,
    );
  } else {
    updateSessionViewState(sessionId, { chatDraft: text }, opts);
  }
}

/** Test helper to clear per-session composer drafts (in-memory + localStorage). */
export function resetSessionChatDraftMemoryForTests(opts?: {
  keepPersisted?: boolean;
}): void {
  sessionChatDraftMemory.clear();
  if (opts?.keepPersisted) {
    resetWorkspaceStateCacheForTests();
    return;
  }
  if (typeof window !== "undefined") {
    try {
      window.localStorage?.removeItem(CHAT_DRAFT_STORAGE_KEY);
      window.localStorage?.removeItem(WORKSPACE_STATE_STORAGE_KEY);
    } catch {
      // ignore
    }
  }
  resetWorkspaceStateCacheForTests();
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
  /** Reveal Live Terminal (split or full) for interactive slash commands (`/resume`, `/model`). */
  onOpenTerminalForSlash?: (command: string) => void;
  /** Trigger native Gato session fork when user runs `/fork`. */
  onForkSession?: (sourceId: string) => void;
  /** Open a clicked workspace file path in Files tab or external app. */
  onOpenFile?: (path: string) => void;
  /** Notify parent shell when session view mode or state changes. */
  onRefreshSessions?: () => void;
  /** Summon persistent mouse-tracking Rico across the whole desktop window (`/gato-forever`). */
  onRicoForever?: () => void;
  /** Send persistent mouse-tracking Rico back home off-screen (`/gato-home`). */
  onRicoHome?: () => void;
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
  savedAtMs: number | null;
}

type AttachedImage = AttachedFileItem;

interface MentionQueryState {
  start: number;
  end: number;
  query: string;
}

interface SlashTerminalOutputEntry {
  id: string;
  command: string;
  output: string;
  loading: boolean;
  timestamp: string;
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
const MAX_TURN_TOOL_MEDIA = 6;
const WORKSPACE_MEDIA_LIMIT = 120;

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
    a.transcriptPath === b.transcriptPath &&
    a.savedAtMs === b.savedAtMs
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

interface TurnToolMediaItem {
  src: string;
  canonicalKey: string;
  kind: MediaKind;
}

/**
 * Extract deduplicated media paths referenced by a turn's `toolCalls`
 * (`filePath`, `outputPreview`, `inputSummary`) that are NOT already rendered
 * in the turn's `markdown` content. Capped at `MAX_TURN_TOOL_MEDIA` per turn.
 */
function extractTurnToolMedia(
  toolCalls: ChatTimelineToolCall[],
  markdown: string,
  sessionRoot: string,
): TurnToolMediaItem[] {
  if (toolCalls.length === 0) return [];

  const markdownKeys = new Set<string>();
  if (markdown) {
    for (const raw of extractMediaPathsFromText(markdown)) {
      const key = canonicalizeMediaPath(raw, sessionRoot);
      if (key) markdownKeys.add(key);
    }
  }

  const seen = new Set<string>(markdownKeys);
  const out: TurnToolMediaItem[] = [];

  const record = (raw: string | null | undefined) => {
    if (!raw || out.length >= MAX_TURN_TOOL_MEDIA) return;
    const trimmed = raw.trim();
    if (!trimmed) return;
    const kind = detectMediaKind(trimmed);
    if (!kind) return;
    const key = canonicalizeMediaPath(trimmed, sessionRoot);
    if (!key || seen.has(key)) return;
    seen.add(key);
    out.push({ src: trimmed, canonicalKey: key, kind });
  };

  for (const tc of toolCalls) {
    if (out.length >= MAX_TURN_TOOL_MEDIA) break;
    if (tc.filePath) {
      record(tc.filePath);
    }
    if (tc.outputPreview) {
      for (const candidate of extractMediaPathsFromText(tc.outputPreview)) {
        record(candidate);
      }
    }
    if (tc.inputSummary) {
      for (const candidate of extractMediaPathsFromText(tc.inputSummary)) {
        record(candidate);
      }
    }
  }

  return out;
}

/**
 * Extract deduplicated media paths mentioned across all chat turns (prose +
 * tool calls) for `SessionMediaDrawer` ("In Chat") and the shared gallery.
 */
function extractSessionChatMedia(
  items: ChatTimelineItem[],
  sessionRoot: string,
  artifactDir?: string,
): ChatMediaEntry[] {
  const entries: ChatMediaEntry[] = [];
  const indexByKey = new Map<string, number>();

  const record = (raw: string | null | undefined, origin: "chat" | "tool") => {
    if (!raw) return;
    const trimmed = raw.trim();
    if (!trimmed) return;
    const kind = detectMediaKind(trimmed);
    if (!kind) return;
    const key = canonicalizeMediaPath(trimmed, sessionRoot);
    if (!key) return;

    const existingIdx = indexByKey.get(key);
    if (existingIdx !== undefined) {
      // Preserve a `#page=N` fragment if an earlier mention lacked one
      const existing = entries[existingIdx];
      if (
        existing &&
        !splitMediaFragment(existing.src).fragment &&
        splitMediaFragment(trimmed).fragment
      ) {
        entries[existingIdx] = { ...existing, src: trimmed };
      }
      return;
    }

    indexByKey.set(key, entries.length);
    entries.push({
      src: trimmed,
      canonicalKey: key,
      kind,
      filename: extractMediaFilename(trimmed),
      relativePath: formatDisplayRelativePath(trimmed, sessionRoot, artifactDir),
      origin,
    });
  };

  for (const item of items) {
    for (const tc of item.toolCalls) {
      if (tc.filePath) record(tc.filePath, "tool");
      if (tc.outputPreview) {
        for (const p of extractMediaPathsFromText(tc.outputPreview)) {
          record(p, "tool");
        }
      }
      if (tc.inputSummary) {
        for (const p of extractMediaPathsFromText(tc.inputSummary)) {
          record(p, "tool");
        }
      }
    }
    if (item.markdown) {
      for (const p of extractMediaPathsFromText(item.markdown)) {
        record(p, "chat");
      }
    }
  }

  return entries;
}

function renderAttachmentIcon(item: AttachedFileItem): React.ReactNode {
  const kind = classifyFileIconKind(item.name, item.mimeType);
  switch (kind) {
    case "pdf":
      return <FileText className="h-3.5 w-3.5 shrink-0 text-[var(--gato-error)]" />;
    case "code":
      return <FileCode2 className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />;
    case "data":
      return <FileSpreadsheet className="h-3.5 w-3.5 shrink-0 text-[var(--gato-running)]" />;
    case "video":
      return <Film className="h-3.5 w-3.5 shrink-0 text-[var(--gato-waiting)]" />;
    case "doc":
      return <FileText className="h-3.5 w-3.5 shrink-0 text-[var(--gato-fresh-idle)]" />;
    default:
      return <Paperclip className="h-3.5 w-3.5 shrink-0 text-[var(--gato-dimmed)]" />;
  }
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
      <div className="flex items-center gap-2 rounded-lg px-1.5 py-1 -mx-1.5 transition-colors hover:bg-[var(--gato-hover)]">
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
              className="min-w-0 truncate rounded-md bg-[var(--gato-surface)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--gato-fresh-idle)]"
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
            className="inline-flex max-w-[260px] shrink-0 items-center gap-1 rounded-md bg-[var(--gato-surface)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--gato-fresh-idle)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.14)] hover:text-[var(--gato-accent)] cursor-pointer"
          >
            <span className="truncate">{label}</span>
          </button>
        )}
      </div>

      {open && hasDetails && (
        <div
          data-testid="activity-step-details"
          className="mt-1 mb-1 ml-5 space-y-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.18)] bg-[var(--gato-surface)] px-3 py-2 font-mono text-[11px]"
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
        className="group/act -ml-2 inline-flex max-w-full items-center gap-2 rounded-lg px-2 py-1 text-left text-[12.5px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer select-none"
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
                    className="-mx-1.5 flex w-[calc(100%+0.75rem)] items-center gap-2 rounded-lg px-1.5 py-1 text-left text-[12.5px] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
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
                      className="mt-1 mb-1.5 ml-5 max-h-[280px] overflow-y-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[var(--gato-surface)] px-3 py-2 text-[12px] leading-[1.62] whitespace-pre-wrap text-[var(--gato-dimmed)]"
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
      className="mx-auto w-full max-w-[640px] rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-surface)] p-5 shadow-[0_10px_30px_-16px_rgba(0,0,0,0.45)]"
    >
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-3">
          <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[var(--gato-bg)]">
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
              className="mt-2 max-h-[320px] overflow-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[var(--gato-bg)] px-3.5 py-3 font-mono text-[11.5px] leading-[1.55] whitespace-pre-wrap break-words text-[var(--gato-dimmed)]"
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
// Subcomponent: Inline Slash Command Terminal Output Card
// (Surfaces terminal-only output for `/status`, `/cost`, `/context`, `/help`,
//  `/compact` confirmations right inside Chat so zero info is ever missed)
// ============================================================================

const SlashTerminalOutputCard = memo(function SlashTerminalOutputCard({
  entry,
  onOpenTerminal,
  onDismiss,
  onChildNotify,
}: {
  entry: SlashTerminalOutputEntry;
  onOpenTerminal?: () => void;
  onDismiss: (id: string) => void;
  onChildNotify: (message: string, tone?: "info" | "success" | "error") => void;
}) {
  const [open, setOpen] = useState(true);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const lineCount = useMemo(() => {
    const trimmed = entry.output.trim();
    return trimmed ? trimmed.split("\n").length : 0;
  }, [entry.output]);

  const handleCopy = useCallback(() => {
    const text = entry.output.trim();
    if (!text) return;
    void copyText(text).then((ok) => {
      if (ok) {
        setCopied(true);
        onChildNotify(`Copied ${entry.command} output`, "success");
        if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        copyTimerRef.current = setTimeout(() => setCopied(false), 1500);
      } else {
        onChildNotify("Failed to copy terminal output", "error");
      }
    });
  }, [entry.command, entry.output, onChildNotify]);

  return (
    <div
      data-testid="slash-terminal-output-card"
      data-slash-command={entry.command}
      className="rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-surface)] px-3.5 py-2.5 shadow-[0_6px_20px_-12px_rgba(0,0,0,0.38)]"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          aria-expanded={open}
          className="-ml-1 inline-flex min-w-0 items-center gap-1.5 rounded-lg px-1 py-0.5 text-left text-[12px] font-medium text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
        >
          <ChevronRight
            className={`h-3.5 w-3.5 shrink-0 text-[var(--gato-hint)] transition-transform duration-150 ${
              open ? "rotate-90" : ""
            }`}
          />
          {entry.loading ? (
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--gato-accent)]" />
          ) : (
            <TerminalIcon className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
          )}
          <span className="text-[var(--gato-dimmed)]">Terminal output</span>
          <span aria-hidden="true" className="text-[var(--gato-hint)]">
            ·
          </span>
          <span className="truncate font-mono text-[11.5px] text-[var(--gato-text)]">
            {entry.command}
          </span>
          {!entry.loading && lineCount > 0 && (
            <span className="rounded-full bg-[var(--gato-bg)] px-1.5 py-0 font-mono text-[10px] text-[var(--gato-hint)]">
              {lineCount} {lineCount === 1 ? "line" : "lines"}
            </span>
          )}
        </button>

        <div className="flex shrink-0 items-center gap-1">
          {!entry.loading && entry.output.trim().length > 0 && (
            <button
              type="button"
              onClick={handleCopy}
              aria-label={`Copy ${entry.command} output`}
              className="inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              {copied ? (
                <Check className="h-3 w-3 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3 w-3" />
              )}
              <span>{copied ? "Copied" : "Copy"}</span>
            </button>
          )}
          {onOpenTerminal && (
            <button
              type="button"
              onClick={onOpenTerminal}
              className="inline-flex h-6 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[var(--gato-bg)] px-2 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.4)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <TerminalIcon className="h-3 w-3" />
              <span>Open Live Terminal</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => onDismiss(entry.id)}
            aria-label={`Dismiss ${entry.command} output`}
            className="inline-flex h-6 w-6 items-center justify-center rounded-full text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <X className="h-3 w-3" />
          </button>
        </div>
      </div>

      {open && (
        <div className="mt-2">
          {entry.loading ? (
            <div className="flex items-center gap-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[var(--gato-bg)] px-3 py-2 font-mono text-[11.5px] text-[var(--gato-dimmed)]">
              <Loader2 className="h-3 w-3 animate-spin text-[var(--gato-accent)]" />
              <span>Capturing terminal output…</span>
            </div>
          ) : entry.output.trim().length > 0 ? (
            <pre
              data-testid="slash-terminal-output-pre"
              className="m-0 max-h-[300px] overflow-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.18)] bg-[var(--gato-bg)] px-3 py-2.5 font-mono text-[11.5px] leading-[1.55] whitespace-pre-wrap break-words text-[var(--gato-text)]/90"
            >
              {entry.output}
            </pre>
          ) : (
            <div className="rounded-xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[var(--gato-bg)] px-3 py-2 text-[12px] text-[var(--gato-dimmed)]">
              Command sent to terminal — open Live Terminal to inspect full output.
            </div>
          )}
        </div>
      )}
    </div>
  );
});

// ============================================================================
// Subcomponent: Live Thinking / Working Indicator Row
// (Leaf-isolated 1s elapsed timer -> zero parent/thread re-renders per second)
// ============================================================================

const ThinkingElapsedTimer = memo(function ThinkingElapsedTimer({
  sinceMs,
}: {
  sinceMs: number;
}) {
  const nowMs = useSyncExternalStore(
    subscribeThinkingClock,
    getThinkingClockSnapshot,
    getThinkingClockSnapshot,
  );
  return (
    <span
      data-testid="chat-thinking-elapsed"
      className="ml-auto shrink-0 font-mono text-[11px] tabular-nums text-[var(--gato-hint)]"
    >
      {formatThinkingElapsed(sinceMs, nowMs)}
    </span>
  );
});

interface LiveThinkingRowProps {
  toolName: string;
  toolIconPath: string | null;
  sinceMs: number;
  compact: boolean;
  primaryLabel: string;
  activeActionLabel: string | null;
  liveThinkingText: string | null;
}

const LiveThinkingRow = memo(function LiveThinkingRow({
  toolName,
  toolIconPath,
  sinceMs,
  compact,
  primaryLabel,
  activeActionLabel,
  liveThinkingText,
}: LiveThinkingRowProps) {
  const [expanded, setExpanded] = useState(false);

  const excerpt = useMemo(
    () => extractLatestThinkingExcerpt(liveThinkingText),
    [liveThinkingText],
  );

  // Reset expansion cleanly when live thinking text clears
  useEffect(() => {
    if (!liveThinkingText) {
      setExpanded(false);
    }
  }, [liveThinkingText]);

  const ariaLabel = activeActionLabel
    ? `${formatToolDisplayName(toolName)} is ${primaryLabel.toLowerCase()}: ${activeActionLabel}`
    : `${formatToolDisplayName(toolName)} is ${primaryLabel.toLowerCase()}`;

  return (
    <div
      role="status"
      aria-live="polite"
      aria-label={ariaLabel}
      data-testid="chat-thinking-indicator"
      data-timeline-role="thinking"
      className={`gato-thinking-row flex items-start ${compact ? "gap-2.5" : "gap-3.5"}`}
    >
      {/* Subtle 18x18 agent emblem with calm breathing halo */}
      <div
        className="gato-thinking-emblem mt-[7px] flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-[5px] select-none"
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
            className="flex h-[18px] w-[18px] items-center justify-center rounded-[5px] bg-[var(--gato-surface)] font-mono text-[8.5px] font-bold"
            style={{ color: "var(--gato-running)" }}
          >
            {toolInitials(toolName)}
          </span>
        )}
      </div>

      {/* Serene Liquid Glass status card (no backdrop-filter inside scroll viewport) */}
      <div className="min-w-0 flex-1 max-w-[540px]">
        <div className="rounded-2xl border border-[rgb(var(--gato-running-rgb)/0.24)] bg-[var(--gato-surface)] px-3.5 py-2 shadow-[0_2px_10px_-6px_rgba(0,0,0,0.28)]">
          <div className="flex min-w-0 items-center gap-2">
            <Loader2
              data-testid="chat-thinking-spinner"
              className="gato-thinking-spinner h-3.5 w-3.5 shrink-0 text-[var(--gato-running)]"
              aria-hidden="true"
            />

            <span className="gato-thinking-shimmer shrink-0 text-[13px] font-medium tracking-[-0.005em]">
              {primaryLabel}…
            </span>

            {activeActionLabel ? (
              <>
                <span aria-hidden="true" className="shrink-0 text-[var(--gato-hint)]">
                  ·
                </span>
                <span
                  data-testid="chat-thinking-action"
                  className="min-w-0 truncate text-[12.5px] text-[var(--gato-dimmed)]"
                  title={activeActionLabel}
                >
                  {activeActionLabel}
                </span>
              </>
            ) : (
              <span
                className="inline-flex shrink-0 items-center gap-[3px] pl-0.5"
                aria-hidden="true"
              >
                <span
                  className="gato-thinking-dot h-[3.5px] w-[3.5px] rounded-full bg-[var(--gato-running)]"
                  style={{ animationDelay: "0ms" }}
                />
                <span
                  className="gato-thinking-dot h-[3.5px] w-[3.5px] rounded-full bg-[var(--gato-running)]"
                  style={{ animationDelay: "180ms" }}
                />
                <span
                  className="gato-thinking-dot h-[3.5px] w-[3.5px] rounded-full bg-[var(--gato-running)]"
                  style={{ animationDelay: "360ms" }}
                />
              </span>
            )}

            <ThinkingElapsedTimer sinceMs={sinceMs} />
          </div>

          {excerpt && (
            <div className="mt-1.5 border-t border-[rgb(var(--gato-border-rgb)/0.16)] pt-1.5">
              {excerpt.hasMore ? (
                <>
                  <button
                    type="button"
                    data-testid="chat-thinking-excerpt-toggle"
                    aria-expanded={expanded}
                    onClick={() => setExpanded((v) => !v)}
                    className="-mx-1 flex w-[calc(100%+0.5rem)] items-start gap-1.5 rounded-lg px-1 py-0.5 text-left text-[12px] leading-[1.5] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                  >
                    <Brain className="mt-[3px] h-3 w-3 shrink-0 text-[var(--gato-branch)] opacity-85" />
                    <span
                      data-testid="chat-thinking-excerpt"
                      className={`min-w-0 flex-1 ${expanded ? "font-medium text-[var(--gato-text)]/85" : "line-clamp-2"}`}
                    >
                      {expanded ? "Live reasoning" : excerpt.preview}
                    </span>
                    <ChevronRight
                      className={`mt-[3px] h-3 w-3 shrink-0 text-[var(--gato-hint)] transition-transform duration-150 ${
                        expanded ? "rotate-90" : ""
                      }`}
                    />
                  </button>
                  {expanded && liveThinkingText && (
                    <div
                      data-testid="chat-thinking-full"
                      className="mt-1 max-h-[200px] overflow-y-auto rounded-xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[var(--gato-bg)] px-2.5 py-2 text-[12px] leading-[1.6] whitespace-pre-wrap text-[var(--gato-dimmed)]"
                    >
                      {liveThinkingText.trim()}
                    </div>
                  )}
                </>
              ) : (
                <div className="flex items-start gap-1.5 text-[12px] leading-[1.5] text-[var(--gato-dimmed)]">
                  <Brain className="mt-[3px] h-3 w-3 shrink-0 text-[var(--gato-branch)] opacity-85" />
                  <span data-testid="chat-thinking-excerpt" className="min-w-0 flex-1">
                    {excerpt.preview}
                  </span>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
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
  sshHost?: string;
  compact: boolean;
  suppressEmptyStreamingPlaceholder?: boolean;
  onInspectGallery?: (src: string) => void;
  onOpenFile?: (path: string) => void;
  onQuoteText?: (text: string, role: QuoteSourceRole, turnId?: string) => void;
  onAskSideQuestion?: (
    text: string,
    role: QuoteSourceRole,
    turnId?: string,
  ) => void;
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
  sshHost,
  compact,
  suppressEmptyStreamingPlaceholder = false,
  onInspectGallery,
  onOpenFile,
  onQuoteText,
  onAskSideQuestion,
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

  const toolMediaItems = useMemo(
    () =>
      item.role === "assistant"
        ? extractTurnToolMedia(item.toolCalls, item.markdown, sessionRoot)
        : [],
    [item.role, item.toolCalls, item.markdown, sessionRoot],
  );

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

  // User turn — calm right-aligned solid card
  if (item.role === "user") {
    const hasUserText = item.markdown.trim().length > 0;
    return (
      <article
        data-timeline-role="user"
        data-chat-turn-role="user"
        data-chat-turn-id={item.id}
        className="group/turn flex flex-col items-end"
      >
        <div className="max-w-[82%] rounded-[20px] rounded-br-[6px] border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[var(--gato-surface)] px-4 py-2.5 shadow-[0_1px_2px_rgba(0,0,0,0.12)]">
          <RichMessageContent
            content={item.markdown}
            sessionRoot={sessionRoot}
            artifactDir={artifactDir}
            sshHost={sshHost}
            onInspectGallery={onInspectGallery}
            onOpenFile={onOpenFile}
            onNotify={onChildNotify}
            resolveMedia={resolveMedia}
            className="gato-chat-user-prose"
          />
        </div>
        <div
          data-no-quote-popover="true"
          className="mt-1 flex h-6 items-center gap-0.5 px-1 text-[11px] text-[var(--gato-hint)] opacity-0 transition-opacity duration-150 select-none group-hover/turn:opacity-100 group-focus-within/turn:opacity-100 group-data-[has-selection=true]/viewport:!opacity-0 group-data-[has-selection=true]/viewport:pointer-events-none"
        >
          {hasUserText && onQuoteText && (
            <button
              type="button"
              data-testid="turn-quote-btn"
              onClick={() => onQuoteText(item.markdown, "user", item.id)}
              aria-label="Quote user message"
              title="Quote this question into composer"
              className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <Quote className="h-3 w-3 shrink-0" />
              <span>Quote</span>
            </button>
          )}
          {hasUserText && onAskSideQuestion && (
            <button
              type="button"
              data-testid="turn-side-question-btn"
              onClick={() => onAskSideQuestion(item.markdown, "user", item.id)}
              aria-label="Ask side question about user message"
              title="Ask a side question about this message"
              className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <MessageSquarePlus className="h-3 w-3 shrink-0" />
              <span>Side Q</span>
            </button>
          )}
          {hasUserText && (
            <button
              type="button"
              onClick={handleCopyMarkdown}
              aria-label="Copy user message"
              title="Copy message"
              className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              {copied ? (
                <Check className="h-3 w-3 shrink-0 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3 w-3 shrink-0" />
              )}
              <span>{copied ? "Copied" : "Copy"}</span>
            </button>
          )}
          {hasUserText && timeLabel && (
            <span aria-hidden="true" className="px-0.5 text-[var(--gato-hint)]">
              ·
            </span>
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
      data-chat-turn-role="assistant"
      data-chat-turn-id={item.id}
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
            className="flex h-[18px] w-[18px] items-center justify-center rounded-[5px] bg-[var(--gato-surface)] font-mono text-[8.5px] font-bold"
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

        {/* Auto-extracted Turn Media Tray from Tool Calls (visible even when activity rail is collapsed) */}
        {toolMediaItems.length > 0 && (
          <div
            data-testid="turn-tool-media-tray"
            className={`mb-2.5 grid gap-2.5 empty:hidden ${
              toolMediaItems.length > 1 &&
              toolMediaItems.every((m) => m.kind === "image")
                ? "grid-cols-1 sm:grid-cols-2"
                : "grid-cols-1"
            }`}
          >
            {toolMediaItems.map((media) => (
              <InlineMediaCard
                key={media.canonicalKey}
                src={media.src}
                kind={media.kind}
                sessionRoot={sessionRoot}
                artifactDir={artifactDir}
                hideIfMissing={true}
                sshHost={sshHost}
                onInspectGallery={onInspectGallery}
                onOpenFile={onOpenFile}
                onNotify={onChildNotify}
                resolveMedia={resolveMedia}
              />
            ))}
          </div>
        )}

        {/* Live thinking placeholder when streaming before first token/tool */}
        {!suppressEmptyStreamingPlaceholder &&
          item.streaming &&
          !hasActivity &&
          !hasMarkdown && (
            <div className="inline-flex items-center gap-2 py-1 text-[13px] text-[var(--gato-dimmed)]">
              <Loader2 className="gato-thinking-spinner h-3.5 w-3.5 text-[var(--gato-running)]" />
              <span>Thinking…</span>
            </div>
          )}

        {/* Calm Editorial Prose + GFM Tables + Inline Media */}
        {hasMarkdown && (
          <RichMessageContent
            content={item.markdown}
            sessionRoot={sessionRoot}
            artifactDir={artifactDir}
            sshHost={sshHost}
            onInspectGallery={onInspectGallery}
            onOpenFile={onOpenFile}
            onNotify={onChildNotify}
            resolveMedia={resolveMedia}
            className="gato-chat-prose"
          />
        )}

        {/* Quiet hover-only bottom action strip (non-selectable, yields to selection popover) */}
        {(hasMarkdown || timeLabel) && (
          <div
            data-no-quote-popover="true"
            className="mt-1.5 flex h-6 items-center gap-0.5 text-[11px] text-[var(--gato-hint)] opacity-0 transition-opacity duration-150 select-none group-hover/turn:opacity-100 group-focus-within/turn:opacity-100 group-data-[has-selection=true]/viewport:!opacity-0 group-data-[has-selection=true]/viewport:pointer-events-none"
          >
            {hasMarkdown && onQuoteText && (
              <button
                type="button"
                data-testid="turn-quote-btn"
                onClick={() => onQuoteText(item.markdown, "assistant", item.id)}
                aria-label="Quote assistant reply"
                title="Quote into composer"
                className="-ml-1.5 inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <Quote className="h-3 w-3 shrink-0" />
                <span>Quote</span>
              </button>
            )}
            {hasMarkdown && onAskSideQuestion && (
              <button
                type="button"
                data-testid="turn-side-question-btn"
                onClick={() =>
                  onAskSideQuestion(item.markdown, "assistant", item.id)
                }
                aria-label="Ask side question about assistant reply"
                title="Ask a side question about this reply"
                className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <MessageSquarePlus className="h-3 w-3 shrink-0" />
                <span>Side Q</span>
              </button>
            )}
            {hasMarkdown && (
              <button
                type="button"
                onClick={handleCopyMarkdown}
                aria-label="Copy assistant markdown"
                title="Copy Markdown"
                className={`${!onQuoteText ? "-ml-1.5 " : ""}inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer`}
              >
                {copied ? (
                  <>
                    <Check className="h-3 w-3 shrink-0 text-[var(--gato-running)]" />
                    <span>Copied</span>
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3 shrink-0" />
                    <span>Copy</span>
                  </>
                )}
              </button>
            )}
            {hasMarkdown && timeLabel && (
              <span aria-hidden="true" className="px-0.5 text-[var(--gato-hint)]">
                ·
              </span>
            )}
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
  onOpenTerminalForSlash,
  onForkSession,
  onOpenFile,
  onRefreshSessions,
  onRicoForever,
  onRicoHome,
  onNotify,
  resolveMedia,
}) => {
  const initialViewRef = useRef<ReturnType<typeof getSessionViewState> | null>(null);
  if (initialViewRef.current === null) {
    initialViewRef.current = getSessionViewState(session.id);
  }
  const initialView = initialViewRef.current;

  const [timelineMeta, setTimelineMeta] = useState<TimelineMeta | null>(null);
  const [items, setItems] = useState<ChatTimelineItem[]>([]);
  const [optimisticItems, setOptimisticItems] = useState<ChatTimelineItem[]>([]);
  const [loadingInitial, setLoadingInitial] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);

  // Quiet floating utility controls (hydrated per-session from workspaceState)
  const [searchOpen, setSearchOpen] = useState<boolean>(
    () => initialView.chatSearchOpen,
  );
  const [searchQuery, setSearchQuery] = useState<string>(
    () => initialView.chatSearchQuery,
  );

  // Session Media Drawer & shared gallery lightbox state
  const [mediaDrawerOpen, setMediaDrawerOpen] = useState(false);
  const [workspaceMedia, setWorkspaceMedia] = useState<WorkspaceMediaEntry[]>([]);
  const [loadingWorkspaceMedia, setLoadingWorkspaceMedia] = useState(false);
  const [workspaceMediaError, setWorkspaceMediaError] = useState<string | null>(
    null,
  );
  const [lightboxState, setLightboxState] = useState<{
    initialIndex: number;
    extraItem?: MediaGalleryItem;
  } | null>(null);

  // Smart scroll
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false);

  // Composer & approval state (hydrated per-session once on mount so clicking
  // file links, switching tabs/sessions, or reopening the app never loses drafts)
  const initialDraftRef = useRef<ChatDraftMemoryEntry | null>(null);
  if (initialDraftRef.current === null) {
    const loaded = loadSessionChatDraft(session.id);
    const pendingFromModal = consumePendingSessionAttachments(session.id);
    if (pendingFromModal.length > 0) {
      loaded.attachedImages = [...loaded.attachedImages, ...pendingFromModal];
      saveSessionChatDraft(session.id, loaded.text, loaded.attachedImages, {
        quotes: loaded.quotes,
      });
    }
    initialDraftRef.current = loaded;
  }
  const [draft, setDraftState] = useState<string>(
    () => initialDraftRef.current!.text,
  );
  const [attachedImages, setAttachedImagesState] = useState<AttachedImage[]>(
    () => initialDraftRef.current!.attachedImages,
  );
  const [quotedRefs, setQuotedRefsState] = useState<ChatQuoteRef[]>(
    () => initialDraftRef.current!.quotes,
  );
  const draftRef = useRef<string>(draft);
  draftRef.current = draft;
  const attachedImagesRef = useRef<AttachedImage[]>(attachedImages);
  attachedImagesRef.current = attachedImages;
  const quotedRefsRef = useRef<ChatQuoteRef[]>(quotedRefs);
  quotedRefsRef.current = quotedRefs;

  // Tauri v2 native drag-and-drop hover state for this chat pane
  const nativeDragHover = useSyncExternalStore(
    subscribeNativeDragHover,
    getNativeDragHoverSnapshot,
    getNativeDragHoverSnapshot,
  );
  const isNativeChatDropActive =
    nativeDragHover.active &&
    nativeDragHover.target === "chat" &&
    nativeDragHover.sessionId === session.id;

  // Prompt Queue state (#3)
  const [promptQueue, setPromptQueue] = useState<PromptQueueItem[]>([]);
  const [queueBusy, setQueueBusy] = useState(false);
  const [editingQueueId, setEditingQueueId] = useState<string | null>(null);
  const [editingQueueText, setEditingQueueText] = useState("");

  // Session Token / Context Window Usage Ring state (#3)
  const [usageSummary, setUsageSummary] = useState<SessionUsageSummary | null>(
    null,
  );

  // Workspace File Checkpoints & Rewind state (#14)
  const [checkpoints, setCheckpoints] = useState<WorkspaceCheckpoint[]>([]);
  const [checkpointsOpen, setCheckpointsOpen] = useState(false);
  const [checkpointBusy, setCheckpointBusy] = useState(false);
  const [checkpointLabel, setCheckpointLabel] = useState("");
  const [confirmRestoreId, setConfirmRestoreId] = useState<string | null>(null);

  // Antigravity-style text selection popover + out-of-band Side Question panel state
  const isMacPlatform = useMemo(
    () =>
      typeof navigator !== "undefined" &&
      /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent),
    [],
  );
  const [selectionAnchor, setSelectionAnchor] =
    useState<ChatSelectionAnchor | null>(null);
  const selectionAnchorRef = useRef<ChatSelectionAnchor | null>(null);
  selectionAnchorRef.current = selectionAnchor;
  const [sidePanelOpen, setSidePanelOpen] = useState(false);
  const [sideCommand, setSideCommand] =
    useState<SideQuestionCommandTrigger | null>(null);
  const [sideMsgCount, setSideMsgCount] = useState<number>(
    () => loadSideSessionState(session.id).messages.length,
  );
  const sideCommandSeqRef = useRef(0);
  const sidePanelOpenRef = useRef(sidePanelOpen);
  sidePanelOpenRef.current = sidePanelOpen;
  const coalescedItemsRef = useRef<ChatTimelineItem[]>([]);
  const [sending, setSending] = useState(false);
  const [optimisticThinkingSince, setOptimisticThinkingSince] = useState<number | null>(
    null,
  );
  const [respondingApproval, setRespondingApproval] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [dragActive, setDragActive] = useState(false);

  // `@` file mention popover state
  const [mentionQuery, setMentionQuery] = useState<MentionQueryState | null>(null);
  const [sessionFiles, setSessionFiles] = useState<string[]>([]);
  const [loadingFiles, setLoadingFiles] = useState(false);
  const [mentionActiveIdx, setMentionActiveIdx] = useState(0);

  // `/` cross-agent slash command picker, inline terminal output cards & `/gato` Rico cameo
  const [slashQuery, setSlashQuery] = useState<SlashQueryState | null>(null);
  const [slashCatalog, setSlashCatalog] = useState<AgentSlashCommand[]>(() =>
    getFallbackSlashCommands(session.tool),
  );
  const [slashActiveIdx, setSlashActiveIdx] = useState(0);
  const [slashOutputCards, setSlashOutputCards] = useState<SlashTerminalOutputEntry[]>([]);
  const [ricoTriggerId, setRicoTriggerId] = useState(0);
  const [localRicoForever, setLocalRicoForever] = useState(false);
  const [localRicoForeverPulse, setLocalRicoForeverPulse] = useState(0);

  // Refs for stable polling & bottom-pinning
  const mountedRef = useRef(true);
  const sessionIdRef = useRef(session.id);
  sessionIdRef.current = session.id;
  const sessionToolRef = useRef(session.tool);
  sessionToolRef.current = session.tool;
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;

  const setDraft = useCallback(
    (next: string | ((prev: string) => string)) => {
      const resolved =
        typeof next === "function" ? next(draftRef.current) : next;
      draftRef.current = resolved;
      saveSessionChatDraft(
        sessionIdRef.current,
        resolved,
        attachedImagesRef.current,
        { quotes: quotedRefsRef.current },
      );
      setDraftState(resolved);
    },
    [],
  );

  const setAttachedImages = useCallback(
    (next: AttachedImage[] | ((prev: AttachedImage[]) => AttachedImage[])) => {
      const resolved =
        typeof next === "function" ? next(attachedImagesRef.current) : next;
      attachedImagesRef.current = resolved;
      saveSessionChatDraft(sessionIdRef.current, draftRef.current, resolved, {
        quotes: quotedRefsRef.current,
      });
      setAttachedImagesState(resolved);
    },
    [],
  );

  const setQuotedRefs = useCallback(
    (next: ChatQuoteRef[] | ((prev: ChatQuoteRef[]) => ChatQuoteRef[])) => {
      const resolved =
        typeof next === "function" ? next(quotedRefsRef.current) : next;
      quotedRefsRef.current = resolved;
      saveSessionChatDraft(
        sessionIdRef.current,
        draftRef.current,
        attachedImagesRef.current,
        { quotes: resolved },
      );
      setQuotedRefsState(resolved);
    },
    [],
  );

  const lastFingerprintRef = useRef<string | undefined>(undefined);
  const inFlightRef = useRef(false);
  const pendingRefetchRef = useRef(false);
  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const followUpTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const optimisticThinkingTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );
  const preSendAssistantSigRef = useRef<string>("");
  const lastAssistantSigRef = useRef<string>("");
  const fileCacheRef = useRef<Map<string, string[]>>(new Map());
  const slashCatalogCacheRef = useRef<Map<string, AgentSlashCommand[]>>(new Map());
  const slashCaptureTimersRef = useRef<Array<ReturnType<typeof setTimeout>>>([]);
  const promptHistoryRef = useRef<Map<string, string[]>>(new Map());
  const historyCursorRef = useRef<number>(-1);
  const workspaceMediaLoadedSessionRef = useRef<string | null>(null);
  const workspaceMediaReqSeqRef = useRef(0);
  const dragDepthRef = useRef(0);
  const initialScrollMemory = readPersistedChatScroll(session.id);
  const stickToBottomRef = useRef(initialScrollMemory.atBottom);
  const distFromBottomRef = useRef(initialScrollMemory.distFromBottom);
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

  const normalizedSessionStatus = session.status.trim().toLowerCase();
  const sessionIsBlockedOrStopped =
    normalizedSessionStatus === "waiting" ||
    normalizedSessionStatus === "stopped" ||
    normalizedSessionStatus === "error" ||
    normalizedSessionStatus === "deleting";
  const sessionIsActiveStatus =
    normalizedSessionStatus === "running" ||
    normalizedSessionStatus === "starting" ||
    normalizedSessionStatus === "creating";
  const sessionIsStarting =
    normalizedSessionStatus === "starting" ||
    normalizedSessionStatus === "creating";
  const isWaitingForInput = normalizedSessionStatus === "waiting";

  const isRunningRef = useRef(sessionIsActiveStatus);
  const prevStatusStateRef = useRef({
    id: session.id,
    status: normalizedSessionStatus,
  });

  const clearOptimisticThinking = useCallback(() => {
    if (optimisticThinkingTimerRef.current) {
      clearTimeout(optimisticThinkingTimerRef.current);
      optimisticThinkingTimerRef.current = null;
    }
    setOptimisticThinkingSince(null);
  }, []);

  const effectiveArtifactDir =
    timelineMeta?.artifactDir || session.artifact_dir || undefined;

  const handleChildNotify = useCallback(
    (message: string, tone?: "info" | "success" | "error") => {
      onNotify(message, tone, sessionToolRef.current);
    },
    [onNotify],
  );

  const clearSlashCaptureTimers = useCallback(() => {
    for (const timer of slashCaptureTimersRef.current) {
      clearTimeout(timer);
    }
    slashCaptureTimersRef.current = [];
  }, []);

  // Clean up timers on unmount
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (pollTimerRef.current) clearTimeout(pollTimerRef.current);
      if (followUpTimerRef.current) clearTimeout(followUpTimerRef.current);
      if (optimisticThinkingTimerRef.current) {
        clearTimeout(optimisticThinkingTimerRef.current);
      }
      for (const timer of slashCaptureTimersRef.current) {
        clearTimeout(timer);
      }
      slashCaptureTimersRef.current = [];
    };
  }, []);

  // Hydrate cross-agent built-in + user/project custom slash commands & skills
  useEffect(() => {
    const cacheKey = `${session.tool}::${session.ssh_host ? "" : session.project_path}`;
    const cached = slashCatalogCacheRef.current.get(cacheKey);
    if (cached) {
      setSlashCatalog(cached);
      return;
    }
    const fallback = getFallbackSlashCommands(session.tool);
    setSlashCatalog(fallback);

    if (typeof gatoIpc.listAgentSlashCommands !== "function") return;
    let cancelled = false;
    try {
      void Promise.resolve(
        gatoIpc.listAgentSlashCommands(
          session.tool,
          session.ssh_host ? undefined : session.project_path,
        ),
      )
        .then((cmds) => {
          if (cancelled || !mountedRef.current) return;
          if (Array.isArray(cmds) && cmds.length > 0) {
            slashCatalogCacheRef.current.set(cacheKey, cmds);
            setSlashCatalog(cmds);
          }
        })
        .catch(() => {
          // Keep instant synchronous fallback catalog silently.
        });
    } catch {
      // Keep instant synchronous fallback catalog silently (e.g. non-Tauri browser/test env).
    }
    return () => {
      cancelled = true;
    };
  }, [session.tool, session.project_path, session.ssh_host]);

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
          savedAtMs: res.savedAtMs ?? null,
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

  const subscribeBookmark = useCallback(
    (listener: () => void) => subscribeSessionBookmark(session.id, listener),
    [session.id],
  );
  const getBookmarkSnap = useCallback(
    () => getSessionBookmarkSnapshot(session.id),
    [session.id],
  );
  const sessionBookmark = useSyncExternalStore(
    subscribeBookmark,
    getBookmarkSnap,
    getBookmarkSnap,
  );

  const handleOpenSearch = useCallback(() => {
    setSearchOpen(true);
    updateSessionViewState(sessionIdRef.current, { chatSearchOpen: true });
    window.requestAnimationFrame(() => searchInputRef.current?.focus());
  }, []);

  const handleSearchQueryChange = useCallback((next: string) => {
    setSearchQuery(next);
    updateSessionViewState(sessionIdRef.current, { chatSearchQuery: next });
  }, []);

  const handleClearSearch = useCallback((close = true) => {
    setSearchQuery("");
    if (close) {
      setSearchOpen(false);
    }
    updateSessionViewState(
      sessionIdRef.current,
      close ? { chatSearchOpen: false, chatSearchQuery: "" } : { chatSearchQuery: "" },
    );
  }, []);

  // Reset timeline cleanly & restore per-session scroll/search/draft when session changes
  useEffect(() => {
    clearPollTimer();
    if (followUpTimerRef.current) {
      clearTimeout(followUpTimerRef.current);
      followUpTimerRef.current = null;
    }
    clearOptimisticThinking();
    clearSlashCaptureTimers();
    preSendAssistantSigRef.current = "";
    lastAssistantSigRef.current = "";
    lastFingerprintRef.current = undefined;
    pendingRefetchRef.current = false;
    historyCursorRef.current = -1;
    prevTailSigRef.current = "";
    const savedView = getSessionViewState(session.id);
    stickToBottomRef.current = savedView.chatScroll.atBottom;
    distFromBottomRef.current = savedView.chatScroll.atBottom
      ? 0
      : savedView.chatScroll.offsetFromBottom;
    needsInitialScrollRestoreRef.current = true;
    lastViewportDimsRef.current = { clientWidth: 0, clientHeight: 0, scrollHeight: 0 };

    setTimelineMeta(null);
    setItems([]);
    setOptimisticItems([]);
    setLoadError(null);
    setLoadingInitial(true);
    setHasUnreadBelow(false);
    setSearchOpen(savedView.chatSearchOpen);
    setSearchQuery(savedView.chatSearchQuery);
    setMentionQuery(null);
    setSlashQuery(null);
    setSlashActiveIdx(0);
    setSlashOutputCards([]);
    setRicoTriggerId(0);
    workspaceMediaLoadedSessionRef.current = null;
    workspaceMediaReqSeqRef.current += 1;
    setMediaDrawerOpen(false);
    setWorkspaceMedia([]);
    setLoadingWorkspaceMedia(false);
    setWorkspaceMediaError(null);
    setLightboxState(null);
    const savedDraft = loadSessionChatDraft(session.id);
    const pendingFromModal = consumePendingSessionAttachments(session.id);
    const mergedAttachments =
      pendingFromModal.length > 0
        ? [...savedDraft.attachedImages, ...pendingFromModal]
        : savedDraft.attachedImages;
    if (pendingFromModal.length > 0) {
      saveSessionChatDraft(session.id, savedDraft.text, mergedAttachments, {
        quotes: savedDraft.quotes,
      });
    }
    draftRef.current = savedDraft.text;
    attachedImagesRef.current = mergedAttachments;
    quotedRefsRef.current = savedDraft.quotes;
    setDraftState(savedDraft.text);
    setAttachedImagesState(mergedAttachments);
    setQuotedRefsState(savedDraft.quotes);
    setPromptQueue([]);
    setEditingQueueId(null);
    setEditingQueueText("");
    setUsageSummary(null);
    setCheckpoints([]);
    setCheckpointsOpen(false);
    setConfirmRestoreId(null);
    setSelectionAnchor(null);
    setSideCommand(null);
    setSideMsgCount(loadSideSessionState(session.id).messages.length);
    if (
      savedDraft.text.trim().length > 0 &&
      (!savedView.hasChatDraft || savedView.chatDraft !== savedDraft.text)
    ) {
      updateSessionViewState(session.id, { chatDraft: savedDraft.text });
    }

    if (isActiveRef.current) {
      void fetchTimeline({ resetFingerprint: true });
    }
  }, [
    session.id,
    clearPollTimer,
    clearOptimisticThinking,
    clearSlashCaptureTimers,
    fetchTimeline,
  ]);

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
      handleOpenSearch();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isActive, handleOpenSearch]);

  // Press `Cmd/Ctrl+Shift+M` to toggle SessionMediaDrawer (guarded against open modals)
  useEffect(() => {
    if (!isActive) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      const hasMod = e.metaKey !== e.ctrlKey && !e.altKey;
      if (!hasMod || !e.shiftKey || e.key.toLowerCase() !== "m") return;
      if (
        typeof document !== "undefined" &&
        document.querySelector('[aria-modal="true"]')
      ) {
        return;
      }
      e.preventDefault();
      setMediaDrawerOpen((prev) => {
        const next = !prev;
        if (next) setSidePanelOpen(false);
        return next;
      });
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isActive]);

  // Quote & Side Question handlers (stable callbacks so memoized TimelineTurn never re-renders)
  const clearDomSelection = useCallback(() => {
    setSelectionAnchor(null);
    try {
      window.getSelection?.()?.removeAllRanges();
    } catch {
      // ignore
    }
  }, []);

  const handleQuoteText = useCallback(
    (rawText: string, sourceRole: QuoteSourceRole, turnId?: string) => {
      const ref = createChatQuoteRef(rawText, sourceRole, turnId);
      if (!ref) return;
      setQuotedRefs((prev) => addOrDedupeQuote(prev, ref));
      clearDomSelection();
      window.requestAnimationFrame(() => {
        textareaRef.current?.focus();
      });
    },
    [clearDomSelection, setQuotedRefs],
  );

  const handleQuoteRefToMain = useCallback(
    (quoteRef: ChatQuoteRef) => {
      setQuotedRefs((prev) => addOrDedupeQuote(prev, quoteRef));
      onNotify("Quoted into main composer", "success", sessionToolRef.current);
      window.requestAnimationFrame(() => {
        textareaRef.current?.focus();
      });
    },
    [onNotify, setQuotedRefs],
  );

  const handleOpenSideQuestion = useCallback(
    (opts?: {
      quote?: ChatQuoteRef | null;
      initialQuestion?: string | null;
      autoSubmit?: boolean;
    }) => {
      clearDomSelection();
      setMediaDrawerOpen(false);
      setSidePanelOpen(true);
      if (opts && (opts.quote !== undefined || opts.initialQuestion !== undefined)) {
        sideCommandSeqRef.current += 1;
        setSideCommand({
          id: sideCommandSeqRef.current,
          sessionId: sessionIdRef.current,
          quote: opts.quote,
          initialQuestion: opts.initialQuestion,
          autoSubmit: opts.autoSubmit,
        });
      }
    },
    [clearDomSelection],
  );

  const handleAskSideQuestionAboutText = useCallback(
    (rawText: string, sourceRole: QuoteSourceRole, turnId?: string) => {
      const ref = createChatQuoteRef(rawText, sourceRole, turnId);
      handleOpenSideQuestion({ quote: ref });
    },
    [handleOpenSideQuestion],
  );

  const handleSelectionPopoverQuote = useCallback(
    (anchor: ChatSelectionAnchor) => {
      handleQuoteText(anchor.text, anchor.sourceRole, anchor.turnId ?? undefined);
    },
    [handleQuoteText],
  );

  const handleSelectionPopoverSideQuestion = useCallback(
    (anchor: ChatSelectionAnchor) => {
      handleAskSideQuestionAboutText(
        anchor.text,
        anchor.sourceRole,
        anchor.turnId ?? undefined,
      );
    },
    [handleAskSideQuestionAboutText],
  );

  const handleCloseSidePanel = useCallback(() => {
    setSidePanelOpen(false);
  }, []);

  const handleSideMessageCountChange = useCallback(
    (sid: string, count: number) => {
      if (sid === sessionIdRef.current) {
        setSideMsgCount(count);
      }
    },
    [],
  );

  // Jitter-free text-selection tracker for floating Quote / Side Question popover:
  // - Suppresses mid-drag popups until pointer release (`mouseup`)
  // - Auto-dismisses cleanly on outside click, container scroll, window/pane resize,
  //   collapsed selection, or `Escape` keydown
  useEffect(() => {
    if (!isActive) {
      selectionAnchorRef.current = null;
      setSelectionAnchor(null);
      return;
    }
    let rafId: number | null = null;
    let pointerSelecting = false;

    const dismissPopover = () => {
      if (rafId !== null && typeof window !== "undefined" && typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (selectionAnchorRef.current !== null) {
        selectionAnchorRef.current = null;
        setSelectionAnchor(null);
      }
    };

    const isInsidePopoverTarget = (target: EventTarget | null): boolean => {
      if (!target || typeof Element === "undefined" || !(target instanceof Element)) {
        return false;
      }
      return Boolean(target.closest('[data-testid="selection-quote-popover"]'));
    };

    const syncSelection = () => {
      rafId = null;
      const anchor = extractDomSelectionInContainer(scrollViewportRef.current);
      setSelectionAnchor((prev) => {
        if (!prev && !anchor) return prev;
        if (
          prev &&
          anchor &&
          prev.text === anchor.text &&
          prev.x === anchor.x &&
          prev.y === anchor.y &&
          prev.placement === anchor.placement &&
          prev.boundsLeft === anchor.boundsLeft &&
          prev.boundsRight === anchor.boundsRight
        ) {
          return prev;
        }
        selectionAnchorRef.current = anchor;
        return anchor;
      });
    };

    const scheduleSync = () => {
      if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
        if (rafId !== null) window.cancelAnimationFrame(rafId);
        rafId = window.requestAnimationFrame(syncSelection);
      } else {
        syncSelection();
      }
    };

    const onMouseDown = (e: globalThis.MouseEvent) => {
      if (isInsidePopoverTarget(e.target)) {
        // Clicking Quote/Ask inside the popover keeps selection intact until onClick
        return;
      }
      const viewport = scrollViewportRef.current;
      if (viewport && e.target instanceof Node && viewport.contains(e.target)) {
        pointerSelecting = true;
        dismissPopover();
        return;
      }
      pointerSelecting = false;
      dismissPopover();
    };

    const onSelectionChange = () => {
      // Zero-cost fast path while typing or moving caret inside inputs/composer:
      // never schedule rAF or layout reads when selection is collapsed.
      const sel = window.getSelection?.();
      if (!sel || sel.isCollapsed) {
        dismissPopover();
        return;
      }
      // Wait for pointer release so dragging across lines never jitters or teleports
      if (pointerSelecting) return;
      scheduleSync();
    };

    const onMouseUp = (e: globalThis.MouseEvent) => {
      const wasDragging = pointerSelecting;
      pointerSelecting = false;
      if (isInsidePopoverTarget(e.target)) return;
      const viewport = scrollViewportRef.current;
      const insideViewport = Boolean(
        viewport && e.target instanceof Node && viewport.contains(e.target),
      );
      if (wasDragging || insideViewport) {
        scheduleSync();
      }
    };

    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape" && selectionAnchorRef.current !== null) {
        e.preventDefault();
        clearDomSelection();
      }
    };

    const onKeyUp = (e: globalThis.KeyboardEvent) => {
      if (e.shiftKey) {
        scheduleSync();
      }
    };

    const onWindowResize = () => {
      dismissPopover();
    };

    document.addEventListener("mousedown", onMouseDown);
    document.addEventListener("selectionchange", onSelectionChange);
    document.addEventListener("mouseup", onMouseUp);
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("keyup", onKeyUp);
    window.addEventListener("resize", onWindowResize);
    return () => {
      document.removeEventListener("mousedown", onMouseDown);
      document.removeEventListener("selectionchange", onSelectionChange);
      document.removeEventListener("mouseup", onMouseUp);
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("resize", onWindowResize);
      if (
        rafId !== null &&
        typeof window !== "undefined" &&
        typeof window.cancelAnimationFrame === "function"
      ) {
        window.cancelAnimationFrame(rafId);
      }
    };
  }, [clearDomSelection, isActive]);

  // Antigravity shortcuts: `⌘L` / `Ctrl+L` / `Ctrl+Shift+L` (Quote) & `⌘E` / `Ctrl+E` (Side Question)
  useEffect(() => {
    if (!isActive) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (
        typeof document !== "undefined" &&
        document.querySelector('[aria-modal="true"]')
      ) {
        return;
      }
      const liveSel = extractDomSelectionInContainer(scrollViewportRef.current);
      const action = classifyChatQuoteShortcut(e, isMacPlatform, Boolean(liveSel));
      if (!action) return;

      e.preventDefault();
      e.stopPropagation();

      if (action === "quote") {
        if (liveSel) {
          handleQuoteText(liveSel.text, liveSel.sourceRole, liveSel.turnId ?? undefined);
          return;
        }
        // If user highlighted text inside the Side Question panel, quote that into main chat!
        const sidePanelEl = document.querySelector<HTMLElement>(
          '[data-testid="side-question-panel"]',
        );
        const sideSel =
          sidePanelEl && sidePanelOpenRef.current
            ? (() => {
                const sel = window.getSelection?.();
                if (!sel || sel.isCollapsed || sel.rangeCount === 0) return "";
                const range = sel.getRangeAt(0);
                const startEl =
                  range.startContainer.nodeType === 1
                    ? (range.startContainer as Element)
                    : range.startContainer.parentElement;
                if (!startEl || !sidePanelEl.contains(startEl)) return "";
                if (startEl.closest("input, textarea, [contenteditable='true']")) {
                  return "";
                }
                return sel.toString().trim();
              })()
            : "";
        if (sideSel) {
          handleQuoteText(sideSel, "side");
          return;
        }
        // Fallback when no selection is highlighted: quote the most recent message
        const list = coalescedItemsRef.current;
        for (let i = list.length - 1; i >= 0; i -= 1) {
          const turn = list[i];
          if (
            turn &&
            (turn.role === "assistant" || turn.role === "user") &&
            turn.markdown.trim()
          ) {
            handleQuoteText(
              turn.markdown,
              turn.role === "user" ? "user" : "assistant",
              turn.id,
            );
            return;
          }
        }
        onNotify("Highlight text in chat to quote it", "info", sessionToolRef.current);
        return;
      }

      if (action === "side_question") {
        if (liveSel) {
          handleAskSideQuestionAboutText(
            liveSel.text,
            liveSel.sourceRole,
            liveSel.turnId ?? undefined,
          );
          return;
        }
        if (sidePanelOpenRef.current) {
          setSidePanelOpen(false);
        } else {
          handleOpenSideQuestion();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    handleAskSideQuestionAboutText,
    handleOpenSideQuestion,
    handleQuoteText,
    isActive,
    isMacPlatform,
    onNotify,
  ]);

  // Lazy-fetch workspace + artifact media on first drawer open (or manual refresh)
  const loadWorkspaceMedia = useCallback(async () => {
    if (session.ssh_host || !session.project_path) return;
    const targetId = session.id;
    const reqSeq = ++workspaceMediaReqSeqRef.current;
    setLoadingWorkspaceMedia(true);
    setWorkspaceMediaError(null);
    try {
      const entries = await gatoIpc.listSessionMedia(
        session.project_path,
        effectiveArtifactDir,
        WORKSPACE_MEDIA_LIMIT,
      );
      if (
        !mountedRef.current ||
        sessionIdRef.current !== targetId ||
        reqSeq !== workspaceMediaReqSeqRef.current
      ) {
        return;
      }
      workspaceMediaLoadedSessionRef.current = targetId;
      setWorkspaceMedia(Array.isArray(entries) ? entries : []);
    } catch (err) {
      if (
        !mountedRef.current ||
        sessionIdRef.current !== targetId ||
        reqSeq !== workspaceMediaReqSeqRef.current
      ) {
        return;
      }
      setWorkspaceMediaError(err instanceof Error ? err.message : String(err));
    } finally {
      if (
        mountedRef.current &&
        sessionIdRef.current === targetId &&
        reqSeq === workspaceMediaReqSeqRef.current
      ) {
        setLoadingWorkspaceMedia(false);
      }
    }
  }, [session.id, session.project_path, session.ssh_host, effectiveArtifactDir]);

  useEffect(() => {
    if (!mediaDrawerOpen || session.ssh_host) return;
    if (workspaceMediaLoadedSessionRef.current === session.id) return;
    void loadWorkspaceMedia();
  }, [mediaDrawerOpen, session.id, session.ssh_host, loadWorkspaceMedia]);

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

  // Live thinking/working state synthesis across session status, live hooks,
  // in-progress JSONL/ACP steps, active swarm workers, and immediate post-send state.
  const trailingAssistant = useMemo(() => {
    if (coalescedItems.length === 0) return null;
    const last = coalescedItems[coalescedItems.length - 1]!;
    return last.role === "assistant" ? last : null;
  }, [coalescedItems]);

  const activeRunningTool = useMemo(() => {
    if (!trailingAssistant) return null;
    for (let i = trailingAssistant.toolCalls.length - 1; i >= 0; i -= 1) {
      if (trailingAssistant.toolCalls[i]?.status === "running") {
        return trailingAssistant.toolCalls[i]!;
      }
    }
    return null;
  }, [trailingAssistant]);

  const lastAssistantSig = useMemo(() => {
    for (let i = coalescedItems.length - 1; i >= 0; i -= 1) {
      const it = coalescedItems[i]!;
      if (it.role === "assistant") {
        return `${it.id}:${it.markdown.length}:${it.toolCalls.length}:${it.thinking?.length ?? 0}:${it.streaming ? 1 : 0}`;
      }
    }
    return "";
  }, [coalescedItems]);
  lastAssistantSigRef.current = lastAssistantSig;

  const hasActiveTimelineStep =
    !sessionIsBlockedOrStopped &&
    Boolean(trailingAssistant?.streaming || activeRunningTool);

  const isSwarmWorking =
    Boolean(session.swarm_active) && !sessionIsBlockedOrStopped;

  const isLiveRunning =
    sessionIsActiveStatus ||
    (!sessionIsBlockedOrStopped && Boolean(timelineMeta?.agentRunning)) ||
    hasActiveTimelineStep ||
    isSwarmWorking;

  const isThinking =
    sending ||
    (!sessionIsBlockedOrStopped && optimisticThinkingSince !== null) ||
    isLiveRunning;

  // Keep polling at RUNNING_POLL_MS (1.5s) whenever thinking/working is active
  isRunningRef.current = isThinking;

  const thinkingSinceMs = isThinking
    ? getOrSetSessionThinkingStart(
        session.id,
        optimisticThinkingSince ?? undefined,
      )
    : null;

  useEffect(() => {
    if (!isThinking) {
      clearSessionThinkingStart(session.id);
    }
  }, [isThinking, session.id]);

  // Adjust poll cadence cleanly without firing a redundant immediate fetch
  useEffect(() => {
    if (!isActive || inFlightRef.current || !pollTimerRef.current) return;
    scheduleNextPoll();
  }, [isThinking, isActive, scheduleNextPoll]);

  // Hand off / clear optimistic post-send thinking once real running state or reply lands
  useEffect(() => {
    if (optimisticThinkingSince === null) return;
    if (isLiveRunning || sessionIsBlockedOrStopped) {
      clearOptimisticThinking();
      return;
    }
    if (
      trailingAssistant &&
      !trailingAssistant.streaming &&
      !activeRunningTool &&
      lastAssistantSig !== preSendAssistantSigRef.current
    ) {
      clearOptimisticThinking();
    }
  }, [
    optimisticThinkingSince,
    isLiveRunning,
    sessionIsBlockedOrStopped,
    trailingAssistant,
    activeRunningTool,
    lastAssistantSig,
    clearOptimisticThinking,
  ]);

  // React immediately when session.status flips Running <-> Idle/Waiting/Stopped
  useEffect(() => {
    const prev = prevStatusStateRef.current;
    prevStatusStateRef.current = {
      id: session.id,
      status: normalizedSessionStatus,
    };
    if (prev.id !== session.id || prev.status === normalizedSessionStatus) {
      return;
    }
    const wasActive =
      prev.status === "running" ||
      prev.status === "starting" ||
      prev.status === "creating";
    const nowActive =
      normalizedSessionStatus === "running" ||
      normalizedSessionStatus === "starting" ||
      normalizedSessionStatus === "creating";

    if (wasActive && !nowActive) {
      clearOptimisticThinking();
      setTimelineMeta((cur) =>
        cur && cur.agentRunning ? { ...cur, agentRunning: false } : cur,
      );
      if (isActiveRef.current) {
        void fetchTimeline();
      }
    } else if (!wasActive && nowActive) {
      if (isActiveRef.current && !inFlightRef.current) {
        void fetchTimeline();
      }
    }
  }, [
    session.id,
    normalizedSessionStatus,
    clearOptimisticThinking,
    fetchTimeline,
  ]);

  const activeActionLabel = activeRunningTool
    ? formatRunningToolAction(activeRunningTool)
    : isSwarmWorking && !sessionIsActiveStatus && !hasActiveTimelineStep
      ? "Swarm active"
      : null;

  const liveThinkingText =
    trailingAssistant &&
    (trailingAssistant.streaming || activeRunningTool !== null) &&
    trailingAssistant.thinking &&
    trailingAssistant.thinking.trim().length > 0
      ? trailingAssistant.thinking
      : null;

  const thinkingPrimaryLabel =
    sessionIsStarting && !activeActionLabel && !liveThinkingText
      ? "Starting"
      : "Thinking";

  const sshHost = session.ssh_host ?? undefined;

  // Deduplicated media mentioned in chat messages & tool calls (memoized cleanly
  // on timeline items so typing in the composer never re-scans turns)
  const inChatMedia = useMemo(
    () =>
      extractSessionChatMedia(
        coalescedItems,
        session.project_path,
        effectiveArtifactDir,
      ),
    [coalescedItems, session.project_path, effectiveArtifactDir],
  );

  // Unified session gallery (`inChatMedia` enriched with workspace cache-bust +
  // deduplicated `workspaceMedia` once loaded)
  const galleryItems = useMemo<MediaGalleryItem[]>(() => {
    const wsByCanonical = new Map<string, WorkspaceMediaEntry>();
    for (const entry of workspaceMedia) {
      const key = canonicalizeMediaPath(entry.path, session.project_path);
      if (key && !wsByCanonical.has(key)) {
        wsByCanonical.set(key, entry);
      }
    }

    const normArtifact = effectiveArtifactDir?.trim().replace(/\/+$/, "") ?? "";
    const seenKeys = new Set<string>();
    const out: MediaGalleryItem[] = [];

    for (const item of inChatMedia) {
      let matched = wsByCanonical.get(item.canonicalKey);
      if (!matched && normArtifact && !isRemoteMediaUrl(item.src)) {
        const { path: withoutFrag } = splitMediaFragment(item.src);
        const clean = stripFileScheme(withoutFrag).trim().replace(/^\.\//, "");
        if (clean && !clean.startsWith("/") && !clean.startsWith("~/")) {
          const artKey = canonicalizeMediaPath(
            `${normArtifact}/${clean}`,
            session.project_path,
          );
          matched = wsByCanonical.get(artKey);
        }
      }

      seenKeys.add(item.canonicalKey);
      if (matched) {
        seenKeys.add(canonicalizeMediaPath(matched.path, session.project_path));
      }

      const { fragment } = splitMediaFragment(item.src);
      out.push({
        src: matched ? `${matched.path}${fragment}` : item.src,
        kind: item.kind,
        title: matched?.filename || item.filename,
        sessionRoot: session.project_path,
        artifactDir: effectiveArtifactDir,
        cacheBust: matched?.modifiedMs,
      });
    }

    if (!sshHost) {
      for (const entry of workspaceMedia) {
        const canonical = canonicalizeMediaPath(entry.path, session.project_path);
        if (seenKeys.has(canonical)) continue;
        seenKeys.add(canonical);
        const kind: MediaKind =
          entry.kind === "image" || entry.kind === "pdf" || entry.kind === "video"
            ? entry.kind
            : (detectMediaKind(entry.path) ?? "image");
        out.push({
          src: entry.path,
          kind,
          title: entry.filename || extractMediaFilename(entry.path),
          sessionRoot: session.project_path,
          artifactDir: effectiveArtifactDir,
          cacheBust: entry.modifiedMs,
        });
      }
    }

    return out;
  }, [
    inChatMedia,
    workspaceMedia,
    session.project_path,
    effectiveArtifactDir,
    sshHost,
  ]);

  const galleryItemsRef = useRef<MediaGalleryItem[]>(galleryItems);
  galleryItemsRef.current = galleryItems;

  const handleInspectGallery = useCallback(
    (clickedSrc: string) => {
      const itemsList = galleryItemsRef.current;
      const exactIdx = itemsList.findIndex((it) => it.src === clickedSrc);
      if (exactIdx >= 0) {
        setLightboxState({ initialIndex: exactIdx });
        return;
      }
      const targetKey = canonicalizeMediaPath(clickedSrc, session.project_path);
      let artifactKey = "";
      if (effectiveArtifactDir && !isRemoteMediaUrl(clickedSrc)) {
        const { path: withoutFrag } = splitMediaFragment(clickedSrc);
        const clean = stripFileScheme(withoutFrag).trim().replace(/^\.\//, "");
        if (
          clean &&
          !clean.startsWith("/") &&
          !clean.startsWith("~/") &&
          !/^[A-Za-z]:[\\/]/.test(clean)
        ) {
          artifactKey = canonicalizeMediaPath(
            `${effectiveArtifactDir.trim().replace(/\/+$/, "")}/${clean}`,
            session.project_path,
          );
        }
      }
      const normIdx = itemsList.findIndex((it) => {
        const itemKey = canonicalizeMediaPath(it.src, session.project_path);
        return itemKey === targetKey || (artifactKey !== "" && itemKey === artifactKey);
      });
      if (normIdx >= 0) {
        setLightboxState({ initialIndex: normIdx });
        return;
      }
      const adHocItem: MediaGalleryItem = {
        src: clickedSrc,
        kind: detectMediaKind(clickedSrc) ?? "image",
        title: extractMediaFilename(clickedSrc),
        sessionRoot: session.project_path,
        artifactDir: effectiveArtifactDir,
      };
      setLightboxState({ initialIndex: 0, extraItem: adHocItem });
    },
    [session.project_path, effectiveArtifactDir],
  );

  const lightboxItems = useMemo<MediaGalleryItem[]>(() => {
    if (!lightboxState) return [];
    return lightboxState.extraItem
      ? [lightboxState.extraItem, ...galleryItems]
      : galleryItems;
  }, [lightboxState, galleryItems]);

  const lightboxItemsRef = useRef<MediaGalleryItem[]>(lightboxItems);
  lightboxItemsRef.current = lightboxItems;
  const lightboxInitialIdxRef = useRef<number>(0);
  lightboxInitialIdxRef.current = lightboxState?.initialIndex ?? 0;

  const handleLightboxOpenExternal = useCallback(
    (targetPath?: string) => {
      const fallback =
        lightboxItemsRef.current[lightboxInitialIdxRef.current]?.src ?? "";
      const raw = targetPath ?? fallback;
      if (!raw) return;
      if (isRemoteMediaUrl(raw)) {
        void gatoIpc.openExternal(raw, "browser").catch((err) => {
          onNotify(
            `Could not open URL: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            sessionToolRef.current,
          );
        });
        return;
      }
      const resolved = resolveExternalOpenPath(raw, session.project_path);
      if (!resolved) return;
      void gatoIpc.openExternal(resolved, "default").catch((err) => {
        onNotify(
          `Could not open media externally: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          sessionToolRef.current,
        );
      });
    },
    [onNotify, session.project_path],
  );

  const handleLightboxRevealInFinder = useCallback(
    (targetPath?: string) => {
      const fallback =
        lightboxItemsRef.current[lightboxInitialIdxRef.current]?.src ?? "";
      const raw = targetPath ?? fallback;
      if (!raw || isRemoteMediaUrl(raw)) return;
      const resolved = resolveExternalOpenPath(raw, session.project_path);
      if (!resolved) return;
      void gatoIpc.openExternal(resolved, "finder").catch((err) => {
        onNotify(
          `Could not reveal file in Finder: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          sessionToolRef.current,
        );
      });
    },
    [onNotify, session.project_path],
  );

  const handleCloseMediaDrawer = useCallback(() => {
    setMediaDrawerOpen(false);
  }, []);

  const handleRefreshWorkspaceMedia = useCallback(() => {
    void loadWorkspaceMedia();
  }, [loadWorkspaceMedia]);

  const handleCloseLightbox = useCallback(() => {
    setLightboxState(null);
  }, []);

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
    const slashSig =
      slashOutputCards.length > 0
        ? `:slash:${slashOutputCards.length}:${slashOutputCards[slashOutputCards.length - 1]?.loading ? 1 : 0}:${slashOutputCards[slashOutputCards.length - 1]?.output.length ?? 0}`
        : "";
    if (coalescedItems.length === 0) return slashSig;
    const last = coalescedItems[coalescedItems.length - 1];
    return `${coalescedItems.length}:${last.id}:${last.markdown.length}:${last.toolCalls.length}:${last.thinking?.length ?? 0}:${last.streaming ? 1 : 0}${slashSig}`;
  }, [coalescedItems, slashOutputCards]);

  const showLiveThinkingRow = isThinking && !normalizedSearch;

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

  // Keep the live Thinking row smoothly in view whenever pinned to bottom
  useLayoutEffect(() => {
    if (showLiveThinkingRow && stickToBottomRef.current) {
      pinViewportToBottom();
    }
  }, [
    showLiveThinkingRow,
    activeActionLabel,
    liveThinkingText?.length,
    pinViewportToBottom,
  ]);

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
      if (viewportResized && selectionAnchorRef.current !== null) {
        selectionAnchorRef.current = null;
        setSelectionAnchor(null);
      }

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
    showLiveThinkingRow,
    applyProgrammaticScroll,
  ]);

  const handleViewportScroll = useCallback(() => {
    setSelectionAnchor((prev) => (prev ? null : prev));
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
    if (isBlockedRemoteSshSession(session)) return;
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
  }, [session.id, session.ssh_host, session.remote_machine_host]);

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

  const slashMatches = useMemo(() => {
    if (!slashQuery) return [];
    return rankSlashCommands(slashCatalog, slashQuery.query);
  }, [slashQuery, slashCatalog]);

  const handleDismissSlashOutput = useCallback((cardId: string) => {
    setSlashOutputCards((prev) => prev.filter((c) => c.id !== cardId));
  }, []);

  const handleDraftChange = useCallback(
    (value: string, caretPos?: number) => {
      setDraft(value);
      historyCursorRef.current = -1;
      const caret = caretPos ?? value.length;
      const detectedSlash = detectSlashQuery(value, caret);
      if (detectedSlash) {
        setSlashQuery(detectedSlash);
        setSlashActiveIdx(0);
        setMentionQuery(null);
        return;
      }
      setSlashQuery(null);
      const detected = detectMentionQuery(value, caret);
      setMentionQuery(detected);
      setMentionActiveIdx(0);
      if (detected) {
        void ensureWorkspaceFilesLoaded();
      }
    },
    [ensureWorkspaceFilesLoaded, setDraft],
  );

  const handleTriggerMentionButton = useCallback(() => {
    if (isBlockedRemoteSshSession(session)) {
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
  }, [
    draft,
    handleDraftChange,
    onNotify,
    session.remote_machine_host,
    session.ssh_host,
    session.tool,
  ]);

  // Unified image & arbitrary file attachments (clipboard paste, drag-drop, file input, native picker)
  const attachFiles = useCallback(
    async (files: File[]) => {
      if (files.length === 0) return;
      if (isBlockedRemoteSshSession(session) && !timelineMeta?.canSendAcp) {
        onNotify(
          "File attachment is not available for Remote SSH terminal sessions",
          "error",
          session.tool,
        );
        return;
      }
      const nextItems: AttachedFileItem[] = [];
      for (const file of files) {
        try {
          const name = file.name || "attachment";
          const mimeType = file.type || inferMimeFromFilename(name);
          const image = isImageFile(name, mimeType);
          const { dataBase64, previewUrl } = await readFileAsBase64Payload(file);
          const withPath = file as File & { path?: string };
          const localPath =
            typeof withPath.path === "string" && withPath.path.trim().length > 0
              ? withPath.path.trim()
              : undefined;
          nextItems.push({
            id: `att-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
            name,
            mimeType,
            size: typeof file.size === "number" ? file.size : 0,
            isImage: image,
            dataBase64,
            previewUrl: image ? previewUrl : undefined,
            localPath,
          });
        } catch (err) {
          onNotify(
            `Could not attach file: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool,
          );
        }
      }
      if (nextItems.length > 0) {
        setAttachedImages((prev) => [...prev, ...nextItems]);
      }
    },
    [
      onNotify,
      session.remote_machine_host,
      session.ssh_host,
      session.tool,
      setAttachedImages,
      timelineMeta?.canSendAcp,
    ],
  );

  // Stage local OS file paths (from Tauri native picker or `gato:stage-dropped-files`) into composer chips
  const stagePathsIntoComposer = useCallback(
    async (paths: string[]) => {
      const cleanPaths = paths.map((p) => p.trim()).filter((p) => p.length > 0);
      if (cleanPaths.length === 0) return;
      if (isBlockedRemoteSshSession(session) && !timelineMeta?.canSendAcp) {
        onNotify(
          "File attachment is not available for Remote SSH terminal sessions",
          "error",
          session.tool,
        );
        return;
      }
      const targetId = session.id;
      try {
        if (typeof gatoIpc.stageLocalFiles === "function") {
          const staged = await gatoIpc.stageLocalFiles(targetId, cleanPaths);
          if (!mountedRef.current || sessionIdRef.current !== targetId) return;
          const items = (Array.isArray(staged) ? staged : []).map((res, idx) => {
            const previewUrl = res.is_image
              ? buildGatoMediaUrl(
                  res.path,
                  session.project_path,
                  effectiveArtifactDir,
                )
              : undefined;
            return stagedResultToAttachedItem(res, {
              previewUrl,
              localPath: cleanPaths[idx],
            });
          });
          if (items.length > 0) {
            setAttachedImages((prev) => [...prev, ...items]);
            textareaRef.current?.focus();
          }
          return;
        }
      } catch (err) {
        onNotify(
          `Could not stage dropped files: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      }
    },
    [
      effectiveArtifactDir,
      onNotify,
      session.id,
      session.project_path,
      session.remote_machine_host,
      session.ssh_host,
      session.tool,
      setAttachedImages,
      timelineMeta?.canSendAcp,
    ],
  );

  // `+` Attach button: prefer native OS file picker in Tauri (`pick_upload_files` -> `stage_local_files`),
  // with seamless web `<input type="file">` fallback (no restrictive `accept` filter!).
  const handlePickUploadFiles = useCallback(async () => {
    if (isBlockedRemoteSshSession(session) && !timelineMeta?.canSendAcp) {
      onNotify(
        "File attachment is not available for Remote SSH terminal sessions",
        "error",
        session.tool,
      );
      return;
    }
    if (
      isTauriDesktopRuntime() &&
      typeof gatoIpc.pickUploadFiles === "function"
    ) {
      try {
        const picked = await gatoIpc.pickUploadFiles();
        if (Array.isArray(picked) && picked.length > 0) {
          await stagePathsIntoComposer(picked);
        }
        return;
      } catch {
        // Fall back to standard web file input if native dialog isn't available
      }
    }
    fileInputRef.current?.click();
  }, [
    onNotify,
    session.remote_machine_host,
    session.ssh_host,
    session.tool,
    stagePathsIntoComposer,
    timelineMeta?.canSendAcp,
  ]);

  const handleComposerPaste = useCallback(
    (e: ClipboardEvent<HTMLTextAreaElement>) => {
      const itemsList = e.clipboardData?.items;
      if (!itemsList) return;
      const pastedFiles: File[] = [];
      for (let i = 0; i < itemsList.length; i += 1) {
        const entry = itemsList[i];
        if (
          entry &&
          (entry.kind === "file" || entry.type.startsWith("image/"))
        ) {
          const file = entry.getAsFile();
          if (file) pastedFiles.push(file);
        }
      }
      if (pastedFiles.length > 0) {
        e.preventDefault();
        void attachFiles(pastedFiles);
      }
    },
    [attachFiles],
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
      void attachFiles(dropped);
    },
    [attachFiles],
  );

  const handleFileInputChange = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => {
      const files = Array.from(e.target.files ?? []);
      e.target.value = "";
      if (files.length === 0) return;
      void attachFiles(files);
    },
    [attachFiles],
  );

  // Prompt Queue, Usage Ring & Workspace Checkpoints loaders
  const refreshPromptQueue = useCallback(async (targetId: string) => {
    if (typeof gatoIpc.listPromptQueue !== "function") return;
    try {
      const resp = await gatoIpc.listPromptQueue(targetId);
      if (
        mountedRef.current &&
        sessionIdRef.current === targetId &&
        resp &&
        Array.isArray(resp.items)
      ) {
        setPromptQueue(resp.items);
      }
    } catch {
      // Quietly ignore when daemon doesn't expose queue yet
    }
  }, []);

  const refreshSessionUsage = useCallback(async (targetId: string) => {
    if (typeof gatoIpc.getSessionUsage !== "function") return;
    try {
      const usage = await gatoIpc.getSessionUsage(targetId);
      if (
        mountedRef.current &&
        sessionIdRef.current === targetId &&
        usage &&
        typeof usage === "object"
      ) {
        setUsageSummary(usage);
      }
    } catch {
      // Quietly ignore when usage metrics aren't available
    }
  }, []);

  const refreshCheckpoints = useCallback(async (targetId: string) => {
    if (typeof gatoIpc.listWorkspaceCheckpoints !== "function") return;
    try {
      const resp = await gatoIpc.listWorkspaceCheckpoints(targetId);
      if (
        mountedRef.current &&
        sessionIdRef.current === targetId &&
        resp &&
        Array.isArray(resp.checkpoints)
      ) {
        setCheckpoints(resp.checkpoints);
      }
    } catch {
      // Quietly ignore when checkpoints backend isn't running
    }
  }, []);

  useEffect(() => {
    if (!isActive) return;
    const targetId = session.id;
    void refreshPromptQueue(targetId);
    void refreshSessionUsage(targetId);
    if (!isBlockedRemoteSshSession(session)) {
      void refreshCheckpoints(targetId);
    }
  }, [
    isActive,
    refreshCheckpoints,
    refreshPromptQueue,
    refreshSessionUsage,
    session.id,
    session.remote_machine_host,
    session.ssh_host,
  ]);

  // Refresh token/context usage lightly whenever turn count changes
  useEffect(() => {
    if (!isActive || items.length === 0) return;
    void refreshSessionUsage(session.id);
  }, [isActive, items.length, refreshSessionUsage, session.id]);

  // Listen to native Tauri drop routing (`gato:stage-dropped-files`)
  useEffect(() => {
    const onStageDropped = (ev: Event) => {
      const detail = (ev as CustomEvent<StageDroppedFilesDetail>).detail;
      if (
        !detail ||
        detail.target !== "chat" ||
        detail.sessionId !== sessionIdRef.current ||
        !Array.isArray(detail.paths) ||
        detail.paths.length === 0
      ) {
        return;
      }
      void stagePathsIntoComposer(detail.paths);
    };
    window.addEventListener(GATO_STAGE_DROPPED_FILES_EVENT, onStageDropped);
    return () => {
      window.removeEventListener(GATO_STAGE_DROPPED_FILES_EVENT, onStageDropped);
    };
  }, [stagePathsIntoComposer]);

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

  // Helper: safely snapshot ANSI-stripped terminal text for slash output deltas
  const safeGetSessionOutput = useCallback(async (targetId: string): Promise<string> => {
    try {
      if (typeof gatoIpc.getSessionOutput !== "function") return "";
      const snap = await gatoIpc.getSessionOutput(targetId, 240, "text");
      return typeof snap?.content === "string" ? snap.content : "";
    } catch {
      return "";
    }
  }, []);

  // Helper: deliver a slash command cleanly to PTY without bracketed paste mangling
  const deliverPtySlashCommand = useCallback(
    async (targetId: string, commandText: string): Promise<void> => {
      if (typeof gatoIpc.sendSlashCommand === "function") {
        await gatoIpc.sendSlashCommand(targetId, commandText, true);
      } else {
        await gatoIpc.sendSessionInput(targetId, commandText, true);
      }
    },
    [],
  );

  // Dual Send Path: Local Slash Actions (`/btw`, `/gato`, `/fork`), Interactive TUI Slash
  // Commands (`/resume`, `/model`), Terminal-Output Slash Commands (`/status`,
  // `/cost`, `/context`, `/help`), ACP Structured (`sendAcpPrompt`), and PTY
  const handleSend = useCallback(
    async (overridePrompt?: string) => {
      const text = (overridePrompt ?? draft).trim();
      const imagesToSend = overridePrompt !== undefined ? [] : attachedImages;
      const quotesToSend = overridePrompt !== undefined ? [] : quotedRefs;
      if ((!text && imagesToSend.length === 0 && quotesToSend.length === 0) || sending) {
        return;
      }

      const targetId = session.id;
      const useAcp = Boolean(timelineMeta?.canSendAcp);
      const slash =
        text && imagesToSend.length === 0
          ? classifySlashInput(text, slashCatalog)
          : null;

      const clearComposerNow = () => {
        if (overridePrompt === undefined) {
          saveSessionChatDraft(targetId, "", [], { immediate: true, quotes: [] });
          draftRef.current = "";
          attachedImagesRef.current = [];
          quotedRefsRef.current = [];
          setDraftState("");
          setAttachedImagesState([]);
          setQuotedRefsState([]);
        }
        setMentionQuery(null);
        setSlashQuery(null);
        setSlashActiveIdx(0);
        historyCursorRef.current = -1;
      };

      const recordPromptHistory = () => {
        if (!text) return;
        const hist = promptHistoryRef.current.get(targetId) ?? [];
        if (hist[hist.length - 1] !== text) {
          hist.push(text);
          if (hist.length > 50) hist.shift();
          promptHistoryRef.current.set(targetId, hist);
        }
      };

      // 0. Local Antigravity-style Side Question (`/btw [question]`) — never interrupts main chat!
      if (slash?.isSlash && slash.localAction === "side_question") {
        const carriedQuote =
          quotesToSend.length === 1
            ? quotesToSend[0]!
            : quotesToSend.length > 1
              ? createChatQuoteRef(
                  quotesToSend.map((q) => q.text).join("\n\n"),
                  quotesToSend[0]!.sourceRole,
                )
              : null;
        clearComposerNow();
        recordPromptHistory();
        handleOpenSideQuestion({
          quote: carriedQuote,
          initialQuestion: slash.args,
          autoSubmit: slash.args.length > 0,
        });
        return;
      }

      // 1. Built-in local Easter Eggs: `/gato`, `/gato-forever`, `/gato-home` (NEVER sent to agent!)
      if (slash?.isSlash && slash.localAction === "gato_rico") {
        clearComposerNow();
        recordPromptHistory();
        setRicoTriggerId((prev) => prev + 1);
        return;
      }

      if (slash?.isSlash && slash.localAction === "gato_forever") {
        clearComposerNow();
        recordPromptHistory();
        if (onRicoForever) {
          onRicoForever();
        } else {
          setLocalRicoForever(true);
          setLocalRicoForeverPulse((prev) => prev + 1);
        }
        return;
      }

      if (slash?.isSlash && slash.localAction === "gato_home") {
        clearComposerNow();
        recordPromptHistory();
        if (onRicoHome) {
          onRicoHome();
        } else {
          setLocalRicoForever(false);
        }
        return;
      }

      // 2. Local native Gato session fork (`/fork [title]`), with PTY fallback
      if (slash?.isSlash && slash.localAction === "fork_session") {
        clearComposerNow();
        recordPromptHistory();
        if (!slash.args && onForkSession) {
          onForkSession(targetId);
          return;
        }
        if (typeof gatoIpc.forkSession === "function") {
          setSending(true);
          try {
            const forked = await gatoIpc.forkSession(
              targetId,
              slash.args || undefined,
            );
            onRefreshSessions?.();
            onNotify(
              `Forked session as "${forked.title}"`,
              "success",
              session.tool,
            );
            return;
          } catch {
            // Fall through and forward `/fork` directly to the agent below.
          } finally {
            if (mountedRef.current) {
              setSending(false);
            }
          }
        }
      }

      // 3. Interactive TUI slash command (`/resume`, `/model`, `/permissions`, `/swarm board`)
      if (slash?.isSlash && slash.behavior === "interactive" && !useAcp) {
        setSending(true);
        clearComposerNow();
        recordPromptHistory();
        try {
          await deliverPtySlashCommand(targetId, text);
          if (onOpenTerminalForSlash) {
            onOpenTerminalForSlash(slash.command);
          } else {
            onSwitchToTerminal?.();
            onNotify(
              `Opened Live Terminal for ${slash.command} — use ↑↓ and Enter, then return to Chat`,
              "info",
              session.tool,
            );
          }
          if (followUpTimerRef.current) clearTimeout(followUpTimerRef.current);
          followUpTimerRef.current = setTimeout(() => {
            followUpTimerRef.current = null;
            if (mountedRef.current && sessionIdRef.current === targetId) {
              void fetchTimeline();
            }
          }, 900);
        } catch (err) {
          if (overridePrompt === undefined) {
            saveSessionChatDraft(targetId, text, imagesToSend);
          }
          if (mountedRef.current) {
            if (overridePrompt === undefined && sessionIdRef.current === targetId) {
              draftRef.current = text;
              setDraftState(text);
            }
            onNotify(
              `Failed to run ${slash.command}: ${err instanceof Error ? err.message : String(err)}`,
              "error",
              session.tool,
            );
          }
        } finally {
          if (mountedRef.current) {
            setSending(false);
          }
        }
        return;
      }

      // 4. Terminal-output info command (`/status`, `/cost`, `/context`, `/help`, `/doctor`, `/model <id>`)
      if (slash?.isSlash && slash.behavior === "terminal_output" && !useAcp) {
        setSending(true);
        clearComposerNow();
        recordPromptHistory();
        const cardId = `slash-out-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
        stickToBottomRef.current = true;
        distFromBottomRef.current = 0;
        saveSessionChatScrollMemory(sessionIdRef.current, {
          atBottom: true,
          distFromBottom: 0,
        });
        setSlashOutputCards((prev) => [
          ...prev.slice(-7),
          {
            id: cardId,
            command: text,
            output: "",
            loading: true,
            timestamp: new Date().toISOString(),
          },
        ]);

        try {
          const beforeText = await safeGetSessionOutput(targetId);
          await deliverPtySlashCommand(targetId, text);

          const capturePass = async (isFinal: boolean) => {
            if (!mountedRef.current || sessionIdRef.current !== targetId) return;
            const afterText = await safeGetSessionOutput(targetId);
            if (!mountedRef.current || sessionIdRef.current !== targetId) return;
            const delta = extractTerminalCommandDelta(
              beforeText,
              afterText,
              slash.command,
            );
            setSlashOutputCards((prev) =>
              prev.map((card) => {
                if (card.id !== cardId) return card;
                if (delta.hasMeaningfulOutput) {
                  return {
                    ...card,
                    output: delta.text,
                    loading: false,
                  };
                }
                return isFinal ? { ...card, loading: false } : card;
              }),
            );
          };

          const t1 = setTimeout(() => {
            void capturePass(false);
          }, 450);
          const t2 = setTimeout(() => {
            void capturePass(true);
            if (mountedRef.current && sessionIdRef.current === targetId) {
              void fetchTimeline();
            }
          }, 1150);
          slashCaptureTimersRef.current.push(t1, t2);
        } catch (err) {
          if (mountedRef.current) {
            setSlashOutputCards((prev) => prev.filter((c) => c.id !== cardId));
            if (overridePrompt === undefined && sessionIdRef.current === targetId) {
              saveSessionChatDraft(targetId, text, imagesToSend);
              draftRef.current = text;
              setDraftState(text);
            }
            onNotify(
              `Failed to run ${slash.command}: ${err instanceof Error ? err.message : String(err)}`,
              "error",
              session.tool,
            );
          }
        } finally {
          if (mountedRef.current) {
            setSending(false);
          }
        }
        return;
      }

      // 5. Standard prompt OR workflow/session slash command (`/swarm <task>`, `/plan`, `/compact`, `/clear`, etc.)
      const finalPromptText =
        !slash?.isSlash && quotesToSend.length > 0
          ? formatQuotedPrompt(quotesToSend, text)
          : text;
      setSending(true);
      clearComposerNow();
      recordPromptHistory();

      // Immediate optimistic user turn
      const optimisticId = `optimistic-${Date.now()}`;
      const optimisticMarkdown =
        finalPromptText ||
        imagesToSend
          .map((att) =>
            att.isImage
              ? `Attached image: \`${att.name}\``
              : `Attached file: \`${att.name}\``,
          )
          .join(" ");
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

      // Fire-and-forget workspace checkpoint auto-snapshot before sending a prompt (#14)
      if (
        !slash?.isSlash &&
        !isBlockedRemoteSshSession(session) &&
        typeof gatoIpc.createWorkspaceCheckpoint === "function"
      ) {
        const autoLabel = finalPromptText
          ? `Before: ${finalPromptText.replace(/\s+/g, " ").slice(0, 44)}`
          : `Before attachment (${imagesToSend.length})`;
        void gatoIpc
          .createWorkspaceCheckpoint(targetId, autoLabel)
          .then((res) => {
            if (
              mountedRef.current &&
              sessionIdRef.current === targetId &&
              res?.checkpoint
            ) {
              setCheckpoints((prev) => [
                res.checkpoint,
                ...prev.filter((c) => c.id !== res.checkpoint.id),
              ]);
            }
          })
          .catch(() => {
            // Never block sending if git checkpoints are unavailable
          });
      }

      // Immediately show live Thinking indicator right after sending (bridges
      // the gap before hooks / daemon status / JSONL flush catches up).
      const sendStartedAt = Date.now();
      preSendAssistantSigRef.current = lastAssistantSigRef.current;
      getOrSetSessionThinkingStart(targetId, sendStartedAt);
      setOptimisticThinkingSince(sendStartedAt);
      if (optimisticThinkingTimerRef.current) {
        clearTimeout(optimisticThinkingTimerRef.current);
      }
      optimisticThinkingTimerRef.current = setTimeout(() => {
        optimisticThinkingTimerRef.current = null;
        if (mountedRef.current && sessionIdRef.current === targetId) {
          setOptimisticThinkingSince(null);
        }
      }, 12_000);

      const shouldCaptureConfirmation = Boolean(
        slash?.isSlash && !useAcp && slash.captureTerminalConfirmation,
      );
      const beforeConfirmationOutput = shouldCaptureConfirmation
        ? await safeGetSessionOutput(targetId)
        : "";

      try {
        if (useAcp) {
          const acpAttachments: AcpPromptImage[] = [];
          const extraStagedPaths: string[] = [];
          for (const att of imagesToSend) {
            if (att.dataBase64) {
              acpAttachments.push({
                dataBase64: att.dataBase64,
                mimeType: att.mimeType,
                name: att.name,
                kind: att.isImage ? "image" : "resource",
                path: att.stagedPath,
              });
            } else if (att.stagedPath) {
              extraStagedPaths.push(att.stagedPath);
            } else if (
              att.localPath &&
              typeof gatoIpc.stageLocalFiles === "function"
            ) {
              const staged = await gatoIpc.stageLocalFiles(targetId, [
                att.localPath,
              ]);
              for (const s of staged ?? []) {
                if (s?.path) extraStagedPaths.push(s.path);
              }
            }
          }
          const acpPromptText =
            extraStagedPaths.length > 0
              ? buildPtyAttachmentInput(extraStagedPaths, finalPromptText)
              : finalPromptText;
          await gatoIpc.sendAcpPrompt(
            targetId,
            acpPromptText,
            acpAttachments.length > 0 ? acpAttachments : undefined,
          );
          if (slash?.isSlash && slash.behavior === "interactive") {
            onNotify(
              `Sent ${slash.command} to ACP session — switch to Terminal mode if an interactive menu is needed`,
              "info",
              session.tool,
            );
          }
        } else {
          // Stage/upload every attached image & arbitrary file, capturing EVERY returned path
          // and injecting them into PTY input EVEN WHEN `finalPromptText` is empty!
          const stagedPaths: string[] = [];
          for (const att of imagesToSend) {
            if (att.stagedPath) {
              stagedPaths.push(att.stagedPath);
              continue;
            }
            if (
              att.localPath &&
              !att.dataBase64 &&
              typeof gatoIpc.stageLocalFiles === "function"
            ) {
              const staged = await gatoIpc.stageLocalFiles(targetId, [
                att.localPath,
              ]);
              for (const s of staged ?? []) {
                if (s?.path) stagedPaths.push(s.path);
              }
              continue;
            }
            if (att.isImage && att.dataBase64) {
              const pasted = await gatoIpc.pasteSessionImage(
                targetId,
                att.dataBase64,
                att.mimeType || "image/png",
              );
              const pathFromPaste = extractStagedPathFromPasteResult(pasted);
              if (pathFromPaste) {
                stagedPaths.push(pathFromPaste);
              } else if (typeof gatoIpc.uploadSessionFile === "function") {
                const uploaded = await gatoIpc.uploadSessionFile(
                  targetId,
                  att.name,
                  att.dataBase64,
                  att.mimeType,
                );
                if (uploaded?.path) stagedPaths.push(uploaded.path);
              }
              continue;
            }
            if (
              att.dataBase64 &&
              typeof gatoIpc.uploadSessionFile === "function"
            ) {
              const uploaded = await gatoIpc.uploadSessionFile(
                targetId,
                att.name,
                att.dataBase64,
                att.mimeType,
              );
              if (uploaded?.path) stagedPaths.push(uploaded.path);
            }
          }

          const combinedInput = buildPtyAttachmentInput(
            stagedPaths,
            finalPromptText,
          );
          if (combinedInput) {
            if (slash?.isSlash && stagedPaths.length === 0) {
              await deliverPtySlashCommand(targetId, combinedInput);
            } else {
              await gatoIpc.sendSessionInput(targetId, combinedInput, true);
            }
          }
        }

        if (slash?.isSlash && slash.clearsConversation) {
          lastFingerprintRef.current = undefined;
          setOptimisticItems([]);
          clearOptimisticThinking();
          void fetchTimeline({ resetFingerprint: true });
        } else {
          void fetchTimeline();
        }
        void refreshSessionUsage(targetId);

        if (followUpTimerRef.current) clearTimeout(followUpTimerRef.current);
        followUpTimerRef.current = setTimeout(() => {
          followUpTimerRef.current = null;
          if (mountedRef.current && sessionIdRef.current === targetId) {
            void fetchTimeline(
              slash?.isSlash && slash.clearsConversation
                ? { resetFingerprint: true }
                : undefined,
            );
          }
        }, 650);

        if (shouldCaptureConfirmation && slash) {
          const confirmTimer = setTimeout(() => {
            void (async () => {
              if (!mountedRef.current || sessionIdRef.current !== targetId) return;
              // Skip if the agent already emitted a normal assistant response in JSONL.
              if (lastAssistantSigRef.current !== preSendAssistantSigRef.current) {
                return;
              }
              const afterOutput = await safeGetSessionOutput(targetId);
              if (!mountedRef.current || sessionIdRef.current !== targetId) return;
              const delta = extractTerminalCommandDelta(
                beforeConfirmationOutput,
                afterOutput,
                slash.command,
              );
              if (delta.hasMeaningfulOutput) {
                clearOptimisticThinking();
                setSlashOutputCards((prev) => [
                  ...prev.slice(-7),
                  {
                    id: `slash-confirm-${Date.now()}`,
                    command: text,
                    output: delta.text,
                    loading: false,
                    timestamp: new Date().toISOString(),
                  },
                ]);
              }
            })();
          }, 950);
          slashCaptureTimersRef.current.push(confirmTimer);
        }
      } catch (err) {
        if (overridePrompt === undefined) {
          saveSessionChatDraft(targetId, text, imagesToSend, {
            quotes: quotesToSend,
          });
        }
        if (mountedRef.current) {
          clearOptimisticThinking();
          setOptimisticItems((prev) =>
            prev.filter((it) => it.id !== optimisticId),
          );
          if (overridePrompt === undefined && sessionIdRef.current === targetId) {
            draftRef.current = text;
            attachedImagesRef.current = imagesToSend;
            quotedRefsRef.current = quotesToSend;
            setDraftState(text);
            setAttachedImagesState(imagesToSend);
            setQuotedRefsState(quotesToSend);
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
      clearOptimisticThinking,
      deliverPtySlashCommand,
      draft,
      fetchTimeline,
      handleOpenSideQuestion,
      onForkSession,
      onNotify,
      onOpenTerminalForSlash,
      onRefreshSessions,
      onRicoForever,
      onRicoHome,
      onSwitchToTerminal,
      quotedRefs,
      refreshSessionUsage,
      safeGetSessionOutput,
      sending,
      session.id,
      session.remote_machine_host,
      session.ssh_host,
      session.tool,
      slashCatalog,
      timelineMeta?.canSendAcp,
    ],
  );

  // Listen to cross-pane `gato:inject-chat-prompt` (#13 Section C: DiffReview / LocalhostPreview -> Chat)
  useEffect(() => {
    const onInjectPrompt = (ev: Event) => {
      const detail = (ev as CustomEvent<InjectChatPromptDetail>).detail;
      if (
        !detail ||
        detail.sessionId !== sessionIdRef.current ||
        typeof detail.prompt !== "string" ||
        !detail.prompt.trim()
      ) {
        return;
      }
      if (detail.autoSend) {
        void handleSend(detail.prompt);
        return;
      }
      setDraft((prev) => {
        const existing = prev.trim();
        return existing ? `${prev}\n\n${detail.prompt}` : detail.prompt;
      });
      window.requestAnimationFrame(() => {
        textareaRef.current?.focus();
      });
    };
    window.addEventListener(GATO_INJECT_CHAT_PROMPT_EVENT, onInjectPrompt);
    return () => {
      window.removeEventListener(GATO_INJECT_CHAT_PROMPT_EVENT, onInjectPrompt);
    };
  }, [handleSend, setDraft]);

  // Prompt Queue Mutations (#3)
  const handleEnqueueDraft = useCallback(async () => {
    if (queueBusy || typeof gatoIpc.enqueuePrompt !== "function") return;
    const rawText = draftRef.current.trim();
    const quoted = quotedRefsRef.current;
    const attachments = attachedImagesRef.current;
    const promptBody =
      quoted.length > 0 ? formatQuotedPrompt(quoted, rawText) : rawText;
    if (!promptBody && attachments.length === 0) return;

    const targetId = session.id;
    setQueueBusy(true);
    try {
      const stagedPaths: string[] = [];
      for (const att of attachments) {
        if (att.stagedPath) {
          stagedPaths.push(att.stagedPath);
        } else if (att.isImage && att.dataBase64) {
          const pasted = await gatoIpc.pasteSessionImage(
            targetId,
            att.dataBase64,
            att.mimeType || "image/png",
          );
          const p = extractStagedPathFromPasteResult(pasted);
          if (p) stagedPaths.push(p);
        } else if (
          att.dataBase64 &&
          typeof gatoIpc.uploadSessionFile === "function"
        ) {
          const uploaded = await gatoIpc.uploadSessionFile(
            targetId,
            att.name,
            att.dataBase64,
            att.mimeType,
          );
          if (uploaded?.path) stagedPaths.push(uploaded.path);
        }
      }
      const combined = buildPtyAttachmentInput(stagedPaths, promptBody);
      if (!combined) return;
      const res = await gatoIpc.enqueuePrompt(targetId, combined);
      saveSessionChatDraft(targetId, "", [], { immediate: true, quotes: [] });
      draftRef.current = "";
      attachedImagesRef.current = [];
      quotedRefsRef.current = [];
      setDraftState("");
      setAttachedImagesState([]);
      setQuotedRefsState([]);
      if (mountedRef.current && sessionIdRef.current === targetId) {
        if (res?.item) {
          setPromptQueue((prev) => [...prev, res.item]);
        } else {
          void refreshPromptQueue(targetId);
        }
      }
      onNotify("Added prompt to queue", "info", session.tool);
    } catch (err) {
      onNotify(
        `Failed to queue prompt: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) setQueueBusy(false);
    }
  }, [onNotify, queueBusy, refreshPromptQueue, session.id, session.tool]);

  const handleSaveQueuedPrompt = useCallback(
    async (itemId: string) => {
      const trimmed = editingQueueText.trim();
      if (!trimmed || typeof gatoIpc.updateQueuedPrompt !== "function") return;
      const targetId = session.id;
      setQueueBusy(true);
      try {
        await gatoIpc.updateQueuedPrompt(targetId, itemId, trimmed);
        if (mountedRef.current && sessionIdRef.current === targetId) {
          setPromptQueue((prev) =>
            prev.map((it) =>
              it.id === itemId ? { ...it, prompt: trimmed } : it,
            ),
          );
          setEditingQueueId(null);
          setEditingQueueText("");
        }
      } catch (err) {
        onNotify(
          `Failed to update queued prompt: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setQueueBusy(false);
      }
    },
    [editingQueueText, onNotify, session.id, session.tool],
  );

  const handleDeleteQueuedPrompt = useCallback(
    async (itemId: string) => {
      if (typeof gatoIpc.deleteQueuedPrompt !== "function") return;
      const targetId = session.id;
      setQueueBusy(true);
      try {
        await gatoIpc.deleteQueuedPrompt(targetId, itemId);
        if (mountedRef.current && sessionIdRef.current === targetId) {
          setPromptQueue((prev) => prev.filter((it) => it.id !== itemId));
          if (editingQueueId === itemId) {
            setEditingQueueId(null);
            setEditingQueueText("");
          }
        }
      } catch (err) {
        onNotify(
          `Failed to delete queued prompt: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setQueueBusy(false);
      }
    },
    [editingQueueId, onNotify, session.id, session.tool],
  );

  const handleMergeSendQueue = useCallback(async () => {
    if (queueBusy || typeof gatoIpc.mergeSendPromptQueue !== "function") return;
    const targetId = session.id;
    setQueueBusy(true);
    try {
      await gatoIpc.mergeSendPromptQueue(targetId);
      if (mountedRef.current && sessionIdRef.current === targetId) {
        setPromptQueue([]);
        setEditingQueueId(null);
        setEditingQueueText("");
      }
      onNotify("Merged and sent queued prompts", "success", session.tool);
      void fetchTimeline();
    } catch (err) {
      onNotify(
        `Failed to send queued prompts: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) setQueueBusy(false);
    }
  }, [fetchTimeline, onNotify, queueBusy, session.id, session.tool]);

  // Workspace Checkpoint Actions (#14)
  const handleCreateManualCheckpoint = useCallback(async () => {
    if (
      checkpointBusy ||
      typeof gatoIpc.createWorkspaceCheckpoint !== "function"
    ) {
      return;
    }
    const targetId = session.id;
    setCheckpointBusy(true);
    try {
      const label = checkpointLabel.trim() || "Manual checkpoint";
      const res = await gatoIpc.createWorkspaceCheckpoint(targetId, label);
      if (mountedRef.current && sessionIdRef.current === targetId) {
        if (res?.checkpoint) {
          setCheckpoints((prev) => [
            res.checkpoint,
            ...prev.filter((c) => c.id !== res.checkpoint.id),
          ]);
        } else {
          void refreshCheckpoints(targetId);
        }
        setCheckpointLabel("");
      }
      onNotify(`Saved workspace checkpoint "${label}"`, "success", session.tool);
    } catch (err) {
      onNotify(
        `Failed to create checkpoint: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) setCheckpointBusy(false);
    }
  }, [
    checkpointBusy,
    checkpointLabel,
    onNotify,
    refreshCheckpoints,
    session.id,
    session.tool,
  ]);

  const handleRestoreCheckpoint = useCallback(
    async (checkpointId: string) => {
      if (
        checkpointBusy ||
        typeof gatoIpc.restoreWorkspaceCheckpoint !== "function"
      ) {
        return;
      }
      const targetId = session.id;
      setCheckpointBusy(true);
      try {
        const res = await gatoIpc.restoreWorkspaceCheckpoint(
          targetId,
          checkpointId,
        );
        if (mountedRef.current && sessionIdRef.current === targetId) {
          setConfirmRestoreId(null);
          setCheckpointsOpen(false);
        }
        const restoredCount = res?.restored_files ?? 0;
        onNotify(
          `Rewound workspace (${restoredCount} ${restoredCount === 1 ? "file" : "files"} restored)`,
          "success",
          session.tool,
        );
        onRefreshSessions?.();
      } catch (err) {
        onNotify(
          `Failed to restore checkpoint: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setCheckpointBusy(false);
      }
    },
    [checkpointBusy, onNotify, onRefreshSessions, session.id, session.tool],
  );

  const handleSelectSlashCommand = useCallback(
    (cmd: AgentSlashCommand, mode: "execute" | "complete" = "execute") => {
      if (!slashQuery) return;
      const result = applySlashSelection(draft, slashQuery, cmd, mode);
      setSlashQuery(null);
      setSlashActiveIdx(0);
      if (result.submitImmediately) {
        saveSessionChatDraft(sessionIdRef.current, "", attachedImagesRef.current, {
          immediate: true,
        });
        draftRef.current = "";
        setDraftState("");
        void handleSend(result.text);
        return;
      }
      setDraft(result.text);
      window.requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(result.caret, result.caret);
        }
      });
    },
    [draft, handleSend, setDraft, slashQuery],
  );

  // Dual Stop / Cancel Path: ACP (`cancelAcpTurn`) vs Terminal (`Ctrl+C`)
  const handleStop = useCallback(async () => {
    if (cancelling) return;
    setCancelling(true);
    clearOptimisticThinking();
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
    clearOptimisticThinking,
    fetchTimeline,
    onNotify,
    session.id,
    session.title,
    session.tool,
    timelineMeta?.canCancel,
  ]);

  // Composer keybindings: `/` & `@` menu nav, Enter sends, Shift+Enter newline, Up recalls prompt
  const handleComposerKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>) => {
      if (e.nativeEvent.isComposing) return;

      if (slashQuery && slashMatches.length > 0) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          setSlashActiveIdx((i) =>
            stepSlashActiveIndex(i, 1, slashMatches.length),
          );
          return;
        }
        if (e.key === "ArrowUp") {
          e.preventDefault();
          setSlashActiveIdx((i) =>
            stepSlashActiveIndex(i, -1, slashMatches.length),
          );
          return;
        }
        if (e.key === "Tab") {
          e.preventDefault();
          const chosen =
            slashMatches[Math.min(slashActiveIdx, slashMatches.length - 1)];
          if (chosen) handleSelectSlashCommand(chosen, "complete");
          return;
        }
        if (e.key === "Enter" && !e.shiftKey) {
          e.preventDefault();
          const chosen =
            slashMatches[Math.min(slashActiveIdx, slashMatches.length - 1)];
          if (chosen) handleSelectSlashCommand(chosen, "execute");
          return;
        }
        if (e.key === "Escape") {
          e.preventDefault();
          setSlashQuery(null);
          return;
        }
      }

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

      if (
        e.key === "Backspace" &&
        draft.length === 0 &&
        quotedRefsRef.current.length > 0
      ) {
        e.preventDefault();
        setQuotedRefs((prev) => prev.slice(0, -1));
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
      handleSelectSlashCommand,
      handleSend,
      mentionActiveIdx,
      mentionMatches,
      mentionQuery,
      session.id,
      setDraft,
      setQuotedRefs,
      slashActiveIdx,
      slashMatches,
      slashQuery,
    ],
  );

  const toolIconPath = getToolIconPath(session.tool);
  const showStopButton = Boolean(timelineMeta?.canCancel) || isLiveRunning;
  const canSubmit =
    (draft.trim().length > 0 ||
      attachedImages.length > 0 ||
      quotedRefs.length > 0) &&
    !sending;

  coalescedItemsRef.current = coalescedItems;

  const renderedThreadItems = useMemo(() => {
    if (!showLiveThinkingRow || visibleItems.length === 0) return visibleItems;
    const last = visibleItems[visibleItems.length - 1]!;
    const isEmptyStreamingAssistant =
      last.role === "assistant" &&
      last.streaming &&
      last.markdown.trim().length === 0 &&
      !(last.thinking && last.thinking.trim().length > 0) &&
      last.toolCalls.length === 0;
    return isEmptyStreamingAssistant ? visibleItems.slice(0, -1) : visibleItems;
  }, [showLiveThinkingRow, visibleItems]);

  const isRenderingThread =
    !loadingInitial &&
    !isTerminalMirror &&
    ((coalescedItems.length > 0 && visibleItems.length > 0) ||
      slashOutputCards.length > 0);

  const isCachedHistory = timelineMeta?.source === "cached_history";
  const isSavedSnapshot = timelineMeta?.source === "saved_snapshot";
  const isRestoredHistory = isCachedHistory || isSavedSnapshot;

  const savedSnapshotText = useMemo(() => {
    if (!isSavedSnapshot) return "";
    return visibleItems
      .filter((it) => it.role !== "user")
      .map((it) => it.markdown)
      .filter((md) => md.trim().length > 0)
      .join("\n\n");
  }, [isSavedSnapshot, visibleItems]);

  const savedSnapshotUserTurns = useMemo(() => {
    if (!isSavedSnapshot) return [];
    return visibleItems.filter((it) => it.role === "user");
  }, [isSavedSnapshot, visibleItems]);

  const savedAgeLabel = isRestoredHistory
    ? formatRelativeSavedAge(timelineMeta?.savedAtMs)
    : "";
  const lastLeftLabel =
    isRestoredHistory && sessionBookmark && sessionBookmark.lastLeftAt > 0
      ? formatRelativeLeftAge(sessionBookmark.lastLeftAt)
      : "";
  const sessionStateTag = session.archived_at
    ? "Archived"
    : normalizedSessionStatus === "stopped"
      ? "Stopped"
      : "";

  const savedHistoryTooltip = useMemo(() => {
    if (!isRestoredHistory) return "";
    const parts: string[] = [
      isSavedSnapshot ? "Saved terminal snapshot" : "Saved chat history",
    ];
    if (timelineMeta?.savedAtMs && timelineMeta.savedAtMs > 0) {
      try {
        parts.push(`Saved ${OTHER_DAY_FMT.format(new Date(timelineMeta.savedAtMs))}`);
      } catch {
        // ignore invalid timestamp
      }
    }
    if (sessionBookmark && sessionBookmark.lastLeftAt > 0) {
      try {
        parts.push(
          `Last left ${OTHER_DAY_FMT.format(new Date(sessionBookmark.lastLeftAt))}`,
        );
      } catch {
        // ignore invalid timestamp
      }
    }
    return parts.join(" · ");
  }, [isRestoredHistory, isSavedSnapshot, timelineMeta?.savedAtMs, sessionBookmark]);

  const savedHistoryBanner = isRestoredHistory ? (
    <div
      data-testid="chat-saved-history-banner"
      data-history-source={timelineMeta?.source}
      title={savedHistoryTooltip || undefined}
      className="flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[var(--gato-surface)] px-3.5 py-2 text-[11.5px] text-[var(--gato-dimmed)]"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <History className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
        <span className="font-medium text-[var(--gato-text)]/90">
          {isSavedSnapshot ? "Saved terminal snapshot" : "Saved history"}
        </span>
        {savedAgeLabel && (
          <>
            <span aria-hidden="true" className="opacity-50">
              ·
            </span>
            <span>{savedAgeLabel}</span>
          </>
        )}
        {lastLeftLabel && (
          <>
            <span aria-hidden="true" className="opacity-50">
              ·
            </span>
            <span>{lastLeftLabel}</span>
          </>
        )}
        {sessionStateTag && (
          <>
            <span aria-hidden="true" className="opacity-50">
              ·
            </span>
            <span className="rounded-full bg-[var(--gato-surface)] px-1.5 py-0 text-[10.5px] font-medium text-[var(--gato-hint)]">
              {sessionStateTag}
            </span>
          </>
        )}
      </div>
      {isSavedSnapshot && onSwitchToTerminal && (
        <button
          type="button"
          onClick={onSwitchToTerminal}
          className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-bg)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--gato-text)]/90 transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
        >
          <TerminalIcon className="h-3 w-3 text-[var(--gato-accent)]" />
          <span>Raw Terminal</span>
        </button>
      )}
    </div>
  ) : null;

  const usageDisplay = useMemo(() => {
    if (!usageSummary) return null;
    const totalTokens =
      (usageSummary.input_tokens || 0) + (usageSummary.output_tokens || 0);
    const computedPct =
      typeof usageSummary.context_pct === "number" &&
      Number.isFinite(usageSummary.context_pct)
        ? Math.max(0, Math.min(100, Math.round(usageSummary.context_pct)))
        : typeof usageSummary.context_used === "number" &&
            typeof usageSummary.context_limit === "number" &&
            usageSummary.context_limit > 0
          ? Math.max(
              0,
              Math.min(
                100,
                Math.round(
                  (usageSummary.context_used / usageSummary.context_limit) * 100,
                ),
              ),
            )
          : null;
    const hasCost =
      typeof usageSummary.cost_usd === "number" &&
      Number.isFinite(usageSummary.cost_usd) &&
      usageSummary.cost_usd > 0;
    if (totalTokens <= 0 && computedPct === null && !hasCost) {
      return null;
    }
    const ringPct = computedPct ?? 0;
    const ringColor =
      ringPct >= 90
        ? "var(--gato-error)"
        : ringPct >= 70
          ? "var(--gato-waiting)"
          : "var(--gato-accent)";
    const tooltipParts: string[] = [];
    if (usageSummary.model) tooltipParts.push(`Model: ${usageSummary.model}`);
    if (computedPct !== null) {
      const usedLabel =
        usageSummary.context_used != null && usageSummary.context_limit != null
          ? `${formatCompactTokens(usageSummary.context_used)} / ${formatCompactTokens(usageSummary.context_limit)}`
          : `${computedPct}%`;
      tooltipParts.push(`Context: ${usedLabel} (${computedPct}%)`);
    }
    if (totalTokens > 0) {
      tooltipParts.push(
        `Tokens: ${formatCompactTokens(usageSummary.input_tokens)} in / ${formatCompactTokens(usageSummary.output_tokens)} out`,
      );
    }
    if (usageSummary.cache_read_tokens) {
      tooltipParts.push(
        `Cache read: ${formatCompactTokens(usageSummary.cache_read_tokens)}`,
      );
    }
    if (hasCost) {
      tooltipParts.push(`Cost: $${usageSummary.cost_usd!.toFixed(2)}`);
    }
    return {
      totalTokens,
      pct: computedPct,
      ringPct,
      ringColor,
      costLabel: hasCost ? `$${usageSummary.cost_usd!.toFixed(2)}` : null,
      tooltip: tooltipParts.join(" · "),
    };
  }, [usageSummary]);

  const showChatDropOverlay = dragActive || isNativeChatDropActive;
  const isAgentBusyForQueue = isLiveRunning || isThinking;

  return (
    <div
      data-testid="session-chat-pane"
      data-chat-source={timelineMeta?.source ?? "loading"}
      data-drop-target="chat"
      data-drop-session-id={session.id}
      data-drop-active={isActive ? "true" : "false"}
      onDragEnter={handleComposerDragEnter}
      onDragOver={handleComposerDragOver}
      onDragLeave={handleComposerDragLeave}
      onDrop={handleComposerDrop}
      className="relative flex flex-1 min-w-0 min-h-0 flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Solid-Opaque Native/HTML5 File Drop Overlay */}
      {showChatDropOverlay && (
        <div
          data-testid="chat-drop-overlay"
          className="pointer-events-none absolute inset-3 z-40 flex items-center justify-center rounded-2xl border-2 border-dashed border-[var(--gato-accent)] bg-[var(--gato-surface)]"
          style={{ opacity: 0.94 }}
        >
          <div className="liquid-glass-pill flex items-center gap-2.5 rounded-full px-4 py-2 text-xs font-medium text-[var(--gato-text)]">
            <Upload className="h-4 w-4 text-[var(--gato-accent)]" />
            <span>Drop files to attach to chat</span>
          </div>
        </div>
      )}
      {/* ================================================================== */}
      {/* Low-Profile Floating Chat Utility Pill                             */}
      {/* ================================================================== */}
      <div
        data-testid="chat-floating-utilities"
        data-no-quote-popover="true"
        className={`pointer-events-none absolute z-20 flex items-center gap-1.5 select-none ${
          compact ? "top-2 right-2.5" : "top-2 right-3"
        }`}
      >
        <div className="pointer-events-auto inline-flex h-[28px] items-center gap-0.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-1 shadow-[0_6px_18px_-8px_rgba(0,0,0,0.42)]">
          {searchOpen ? (
            <div className="flex items-center gap-1.5 pl-1.5 pr-1">
              <Search className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
              <input
                ref={searchInputRef}
                type="text"
                value={searchQuery}
                onChange={(e) => handleSearchQueryChange(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    handleClearSearch(true);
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
                onClick={() => handleClearSearch(true)}
                className="inline-flex h-5 w-5 items-center justify-center rounded-full text-[var(--gato-hint)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3 w-3" />
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={handleOpenSearch}
              aria-label="Search chat"
              title="Search messages (/)"
              className="inline-flex h-[22px] w-[22px] items-center justify-center rounded-full text-[var(--gato-hint)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <Search className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            data-testid="chat-media-toggle"
            onClick={() => {
              setMediaDrawerOpen((v) => {
                const next = !v;
                if (next) setSidePanelOpen(false);
                return next;
              });
            }}
            aria-label={
              galleryItems.length > 0
                ? `Session media (${galleryItems.length})`
                : "Session media"
            }
            aria-pressed={mediaDrawerOpen}
            title={
              isMacPlatform
                ? "Session media (⌘⇧M)"
                : "Session media (Ctrl+Shift+M)"
            }
            className={`inline-flex h-[22px] items-center justify-center gap-1 rounded-full transition-colors duration-100 cursor-pointer ${
              galleryItems.length > 0 ? "px-1.5" : "w-[22px]"
            } ${
              mediaDrawerOpen
                ? "bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
                : "text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
            }`}
          >
            <Images className="h-3.5 w-3.5 shrink-0" />
            {galleryItems.length > 0 && (
              <span
                data-testid="chat-media-count"
                className="font-mono text-[10px] font-semibold tabular-nums text-[var(--gato-accent)]"
              >
                {galleryItems.length}
              </span>
            )}
          </button>

          {!isBlockedRemoteSshSession(session) && (
            <button
              type="button"
              data-testid="workspace-checkpoints-btn"
              onClick={() => {
                setCheckpointsOpen((prev) => {
                  const next = !prev;
                  if (next) {
                    setConfirmRestoreId(null);
                    void refreshCheckpoints(session.id);
                  }
                  return next;
                });
              }}
              aria-label="Workspace checkpoints"
              aria-pressed={checkpointsOpen}
              title="Workspace checkpoints & Rewind + Restore Workspace Files"
              className={`inline-flex h-[22px] items-center justify-center gap-1 rounded-full transition-colors duration-100 cursor-pointer ${
                checkpoints.length > 0 ? "px-1.5" : "w-[22px]"
              } ${
                checkpointsOpen
                  ? "bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
                  : "text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
              }`}
            >
              <RotateCcw className="h-3.5 w-3.5 shrink-0" />
              {checkpoints.length > 0 && (
                <span
                  data-testid="workspace-checkpoints-count"
                  className="font-mono text-[10px] font-semibold tabular-nums text-[var(--gato-accent)]"
                >
                  {checkpoints.length}
                </span>
              )}
            </button>
          )}

          {onSwitchToTerminal && (
            <button
              type="button"
              onClick={onSwitchToTerminal}
              aria-label="Switch to Raw Terminal"
              title="Switch to Raw Terminal"
              className="inline-flex h-[22px] w-[22px] items-center justify-center rounded-full text-[var(--gato-hint)] transition-colors duration-100 hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <TerminalIcon className="h-3.5 w-3.5 shrink-0" />
            </button>
          )}

          <span
            aria-hidden="true"
            className="mx-0.5 h-3.5 w-px bg-[var(--glass-edge)]"
          />

          <button
            type="button"
            data-testid="chat-side-question-toggle"
            onClick={() => {
              setSidePanelOpen((prev) => {
                const next = !prev;
                if (next) setMediaDrawerOpen(false);
                return next;
              });
            }}
            aria-label="Toggle side question panel"
            aria-pressed={sidePanelOpen}
            title={
              isMacPlatform
                ? "Side Question — ask without interrupting main chat (⌘E or /btw)"
                : "Side Question — ask without interrupting main chat (Ctrl+E or /btw)"
            }
            className={`inline-flex h-[22px] items-center gap-1 rounded-full px-2 text-[11px] font-medium transition-colors duration-100 cursor-pointer ${
              sidePanelOpen
                ? "bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
                : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
            }`}
          >
            <MessageSquarePlus
              className={`h-3.5 w-3.5 shrink-0 ${
                sidePanelOpen
                  ? "text-[var(--gato-accent)]"
                  : "text-[var(--gato-fresh-idle)]"
              }`}
            />
            {!searchOpen && (
              <span className={compact ? "hidden sm:inline" : ""}>Side Q</span>
            )}
            {sideMsgCount > 0 && (
              <span
                data-testid="chat-side-question-count"
                className="font-mono text-[10px] font-semibold tabular-nums text-[var(--gato-accent)]"
              >
                {sideMsgCount}
              </span>
            )}
          </button>
        </div>

        {/* Workspace Checkpoints & Rewind Popover (#14) */}
        {checkpointsOpen && (
          <div
            data-testid="workspace-checkpoints-popover"
            className="liquid-glass-menu pointer-events-auto absolute top-full right-0 mt-1.5 w-80 max-w-[90vw] rounded-2xl p-3 text-xs"
          >
            <div className="mb-2 flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 font-mono text-[10.5px] font-semibold uppercase tracking-wider text-[var(--gato-text)]">
                <RotateCcw className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                <span>Workspace Checkpoints</span>
              </div>
              <button
                type="button"
                aria-label="Close checkpoints"
                onClick={() => {
                  setCheckpointsOpen(false);
                  setConfirmRestoreId(null);
                }}
                className="rounded-md p-0.5 text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="mb-2.5 flex items-center gap-1.5">
              <input
                type="text"
                value={checkpointLabel}
                onChange={(e) => setCheckpointLabel(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handleCreateManualCheckpoint();
                  }
                }}
                disabled={checkpointBusy}
                placeholder="Snapshot label (optional)…"
                aria-label="Checkpoint label"
                className="min-w-0 flex-1 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1 text-[11.5px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
              />
              <button
                type="button"
                data-testid="create-checkpoint-btn"
                disabled={checkpointBusy}
                onClick={() => void handleCreateManualCheckpoint()}
                className="inline-flex shrink-0 items-center gap-1 rounded-xl bg-[var(--gato-accent)] px-2.5 py-1 text-[11px] font-semibold text-[var(--gato-bg)] transition-opacity hover:opacity-90 cursor-pointer disabled:opacity-50"
              >
                <Save className="h-3 w-3" />
                <span>Save</span>
              </button>
            </div>

            {checkpoints.length === 0 ? (
              <p className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 py-2.5 text-[11px] text-[var(--gato-dimmed)]">
                No checkpoints saved yet. Snapshots are captured automatically before sending prompts or on demand.
              </p>
            ) : (
              <div className="max-h-60 space-y-1.5 overflow-y-auto pr-0.5">
                {checkpoints.map((cp) => {
                  const confirming = confirmRestoreId === cp.id;
                  return (
                    <div
                      key={cp.id}
                      data-testid="workspace-checkpoint-item"
                      className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2"
                    >
                      <div className="flex items-start justify-between gap-2">
                        <div className="min-w-0 flex-1">
                          <div className="truncate font-medium text-[var(--gato-text)]">
                            {cp.label || "Workspace snapshot"}
                          </div>
                          <div className="mt-0.5 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-[var(--gato-hint)]">
                            <span>{cp.tree_sha.slice(0, 7)}</span>
                            <span>·</span>
                            <span>
                              {cp.dirty_files}{" "}
                              {cp.dirty_files === 1 ? "file" : "files"}
                            </span>
                            {cp.created_at && (
                              <>
                                <span>·</span>
                                <span>{formatTurnTime(cp.created_at)}</span>
                              </>
                            )}
                          </div>
                        </div>
                      </div>

                      <div className="mt-2 flex items-center justify-end gap-1.5">
                        {confirming ? (
                          <>
                            <button
                              type="button"
                              onClick={() => setConfirmRestoreId(null)}
                              disabled={checkpointBusy}
                              className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 py-0.5 text-[10.5px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              data-testid="confirm-restore-checkpoint-btn"
                              disabled={checkpointBusy}
                              onClick={() => void handleRestoreCheckpoint(cp.id)}
                              className="inline-flex items-center gap-1 rounded-lg bg-[var(--gato-waiting)] px-2 py-0.5 text-[10.5px] font-semibold text-[var(--gato-bg)] cursor-pointer disabled:opacity-50"
                            >
                              <RotateCcw className="h-3 w-3" />
                              <span>Confirm Restore</span>
                            </button>
                          </>
                        ) : (
                          <button
                            type="button"
                            data-testid="restore-checkpoint-btn"
                            disabled={checkpointBusy}
                            onClick={() => setConfirmRestoreId(cp.id)}
                            className="inline-flex items-center gap-1 rounded-lg border border-[rgb(var(--gato-accent-rgb)/0.38)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-2 py-0.5 text-[10.5px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.22)] cursor-pointer disabled:opacity-50"
                          >
                            <RotateCcw className="h-3 w-3" />
                            <span>Rewind + Restore Workspace Files</span>
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>

      {/* ================================================================== */}
      {/* Editorial Scroll Viewport (Flows directly beneath MainStage)       */}
      {/* ================================================================== */}
      <div
        ref={scrollViewportRef}
        data-gato-chat-thread="true"
        data-has-selection={selectionAnchor ? "true" : undefined}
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
        className="group/viewport gato-chat-scroll relative flex-1 min-h-0 overflow-y-auto overflow-x-auto"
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
                      sshHost={sshHost}
                      compact={compact}
                      onInspectGallery={handleInspectGallery}
                      onOpenFile={onOpenFile}
                      onChildNotify={handleChildNotify}
                      resolveMedia={resolveMedia}
                    />
                  ))}
                </div>
              )}
              {slashOutputCards.length > 0 && (
                <div className="space-y-3">
                  {slashOutputCards.map((entry) => (
                    <SlashTerminalOutputCard
                      key={entry.id}
                      entry={entry}
                      onOpenTerminal={
                        onOpenTerminalForSlash
                          ? () => onOpenTerminalForSlash(entry.command)
                          : onSwitchToTerminal
                      }
                      onDismiss={handleDismissSlashOutput}
                      onChildNotify={handleChildNotify}
                    />
                  ))}
                </div>
              )}
              {showLiveThinkingRow && thinkingSinceMs !== null && (
                <LiveThinkingRow
                  toolName={session.tool}
                  toolIconPath={toolIconPath}
                  sinceMs={thinkingSinceMs}
                  compact={compact}
                  primaryLabel={thinkingPrimaryLabel}
                  activeActionLabel={activeActionLabel}
                  liveThinkingText={liveThinkingText}
                />
              )}
            </div>
          ) : coalescedItems.length === 0 && slashOutputCards.length === 0 ? (
            /* Calm Editorial Empty State */
            <div
              data-testid="session-chat-empty"
              className="flex flex-col items-center justify-center py-12 text-center"
            >
              <div className="mb-4 flex h-11 w-11 items-center justify-center rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-surface)]">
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

              {showLiveThinkingRow && thinkingSinceMs !== null ? (
                <div ref={threadContentRef} className="mt-6 w-full text-left">
                  <LiveThinkingRow
                    toolName={session.tool}
                    toolIconPath={toolIconPath}
                    sinceMs={thinkingSinceMs}
                    compact={compact}
                    primaryLabel={thinkingPrimaryLabel}
                    activeActionLabel={activeActionLabel}
                    liveThinkingText={liveThinkingText}
                  />
                </div>
              ) : (
                <div className="mt-6 flex max-w-lg flex-wrap items-center justify-center gap-2">
                  {QUICK_PROMPTS.map((chip) => (
                    <button
                      key={chip.label}
                      type="button"
                      onClick={() => {
                        setDraft(chip.prompt);
                        textareaRef.current?.focus();
                      }}
                      className="rounded-full border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-surface)] px-3.5 py-1.5 text-[12px] font-medium text-[var(--gato-text)]/90 transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.36)] hover:bg-[var(--gato-hover)] cursor-pointer"
                    >
                      {chip.label}
                    </button>
                  ))}
                </div>
              )}
            </div>
          ) : visibleItems.length === 0 && slashOutputCards.length === 0 ? (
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
                onClick={() => handleClearSearch(false)}
                className="mt-2.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] px-3 py-1 text-[11.5px] text-[var(--gato-accent)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
              >
                Clear filter
              </button>
            </div>
          ) : isSavedSnapshot ? (
            /* Restored Terminal Snapshot History for Stopped / Archived Sessions */
            <div ref={threadContentRef} className="space-y-5">
              {savedHistoryBanner}
              {savedSnapshotText.trim().length > 0 && (
                <pre
                  data-testid="saved-snapshot-transcript"
                  className="overflow-x-auto rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[var(--gato-surface)] px-4 py-3.5 font-mono text-[12px] leading-[1.6] whitespace-pre-wrap break-words text-[var(--gato-text)]/90"
                >
                  {savedSnapshotText.trim()}
                </pre>
              )}
              {savedSnapshotUserTurns.length > 0 && (
                <div className="space-y-6">
                  {savedSnapshotUserTurns.map((item) => (
                    <TimelineTurn
                      key={item.id}
                      item={item}
                      toolName={session.tool}
                      toolIconPath={toolIconPath}
                      sessionRoot={session.project_path}
                      artifactDir={effectiveArtifactDir}
                      sshHost={sshHost}
                      compact={compact}
                      onInspectGallery={handleInspectGallery}
                      onOpenFile={onOpenFile}
                      onQuoteText={handleQuoteText}
                      onAskSideQuestion={handleAskSideQuestionAboutText}
                      onChildNotify={handleChildNotify}
                      resolveMedia={resolveMedia}
                    />
                  ))}
                </div>
              )}
              {slashOutputCards.length > 0 && (
                <div className="space-y-3">
                  {slashOutputCards.map((entry) => (
                    <SlashTerminalOutputCard
                      key={entry.id}
                      entry={entry}
                      onOpenTerminal={
                        onOpenTerminalForSlash
                          ? () => onOpenTerminalForSlash(entry.command)
                          : onSwitchToTerminal
                      }
                      onDismiss={handleDismissSlashOutput}
                      onChildNotify={handleChildNotify}
                    />
                  ))}
                </div>
              )}
              {showLiveThinkingRow && thinkingSinceMs !== null && (
                <LiveThinkingRow
                  toolName={session.tool}
                  toolIconPath={toolIconPath}
                  sinceMs={thinkingSinceMs}
                  compact={compact}
                  primaryLabel={thinkingPrimaryLabel}
                  activeActionLabel={activeActionLabel}
                  liveThinkingText={liveThinkingText}
                />
              )}
            </div>
          ) : (
            /* Editorial Conversation Thread */
            <div ref={threadContentRef} className="space-y-7">
              {savedHistoryBanner}
              {renderedThreadItems.map((item) => (
                <TimelineTurn
                  key={item.id}
                  item={item}
                  toolName={session.tool}
                  toolIconPath={toolIconPath}
                  sessionRoot={session.project_path}
                  artifactDir={effectiveArtifactDir}
                  sshHost={sshHost}
                  compact={compact}
                  suppressEmptyStreamingPlaceholder={showLiveThinkingRow}
                  onInspectGallery={handleInspectGallery}
                  onOpenFile={onOpenFile}
                  onQuoteText={handleQuoteText}
                  onAskSideQuestion={handleAskSideQuestionAboutText}
                  onChildNotify={handleChildNotify}
                  resolveMedia={resolveMedia}
                />
              ))}
              {slashOutputCards.length > 0 && (
                <div className="space-y-3">
                  {slashOutputCards.map((entry) => (
                    <SlashTerminalOutputCard
                      key={entry.id}
                      entry={entry}
                      onOpenTerminal={
                        onOpenTerminalForSlash
                          ? () => onOpenTerminalForSlash(entry.command)
                          : onSwitchToTerminal
                      }
                      onDismiss={handleDismissSlashOutput}
                      onChildNotify={handleChildNotify}
                    />
                  ))}
                </div>
              )}
              {showLiveThinkingRow && thinkingSinceMs !== null && (
                <LiveThinkingRow
                  toolName={session.tool}
                  toolIconPath={toolIconPath}
                  sinceMs={thinkingSinceMs}
                  compact={compact}
                  primaryLabel={thinkingPrimaryLabel}
                  activeActionLabel={activeActionLabel}
                  liveThinkingText={liveThinkingText}
                />
              )}
            </div>
          )}
        </div>
      </div>

      {/* ================================================================== */}
      {/* Bottom Solid Composer Dock                                         */}
      {/* ================================================================== */}
      <div
        data-testid="chat-composer-dock"
        className="relative z-20 shrink-0 bg-[var(--gato-bg)] pt-2"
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
                    className="inline-flex h-7 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[var(--gato-surface)] px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
                  >
                    <TerminalIcon className="h-3 w-3 text-[var(--gato-dimmed)]" />
                    <span>Raw Terminal</span>
                  </button>
                )}
              </div>
            </div>
          )}

          {/* Inline Editable Prompt Queue Drawer (#3) */}
          {promptQueue.length > 0 && (
            <div
              data-testid="prompt-queue-drawer"
              className="pointer-events-auto mb-2.5 rounded-2xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-2.5"
            >
              <div className="mb-2 flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 font-mono text-[10.5px] font-semibold uppercase tracking-wider text-[var(--gato-text)]">
                  <ListOrdered className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                  <span>Queued Prompts ({promptQueue.length})</span>
                </div>
                <button
                  type="button"
                  data-testid="prompt-queue-merge-send"
                  disabled={queueBusy}
                  onClick={() => void handleMergeSendQueue()}
                  className="inline-flex items-center gap-1 rounded-full bg-[var(--gato-accent)] px-2.5 py-1 text-[11px] font-semibold text-[var(--gato-bg)] transition-opacity hover:opacity-90 cursor-pointer disabled:opacity-50"
                >
                  <Send className="h-3 w-3" />
                  <span>Send all</span>
                </button>
              </div>
              <div className="space-y-1.5">
                {promptQueue.map((item, idx) => {
                  const isEditing = editingQueueId === item.id;
                  return (
                    <div
                      key={item.id}
                      data-testid="prompt-queue-item"
                      className="flex items-start gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5 text-xs"
                    >
                      <span className="mt-0.5 shrink-0 font-mono text-[10px] font-semibold text-[var(--gato-hint)]">
                        #{idx + 1}
                      </span>
                      {isEditing ? (
                        <div className="flex min-w-0 flex-1 items-center gap-1.5">
                          <input
                            type="text"
                            aria-label="Edit queued prompt"
                            value={editingQueueText}
                            onChange={(e) => setEditingQueueText(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                e.preventDefault();
                                void handleSaveQueuedPrompt(item.id);
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                setEditingQueueId(null);
                                setEditingQueueText("");
                              }
                            }}
                            className="min-w-0 flex-1 rounded-lg border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-2 py-0.5 text-xs text-[var(--gato-text)] outline-none"
                          />
                          <button
                            type="button"
                            aria-label="Save queued prompt"
                            disabled={queueBusy || !editingQueueText.trim()}
                            onClick={() => void handleSaveQueuedPrompt(item.id)}
                            className="rounded-md bg-[var(--gato-accent)] px-2 py-0.5 text-[10.5px] font-semibold text-[var(--gato-bg)] cursor-pointer disabled:opacity-50"
                          >
                            Save
                          </button>
                          <button
                            type="button"
                            aria-label="Cancel edit"
                            onClick={() => {
                              setEditingQueueId(null);
                              setEditingQueueText("");
                            }}
                            className="rounded-md p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                          >
                            <X className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      ) : (
                        <>
                          <p className="min-w-0 flex-1 break-words text-[12px] leading-snug text-[var(--gato-text)]">
                            {item.prompt}
                          </p>
                          <div className="flex shrink-0 items-center gap-0.5">
                            <button
                              type="button"
                              aria-label="Edit queued prompt"
                              disabled={queueBusy}
                              onClick={() => {
                                setEditingQueueId(item.id);
                                setEditingQueueText(item.prompt);
                              }}
                              className="rounded-md p-1 text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
                            >
                              <Pencil className="h-3 w-3" />
                            </button>
                            <button
                              type="button"
                              aria-label="Delete queued prompt"
                              disabled={queueBusy}
                              onClick={() => void handleDeleteQueuedPrompt(item.id)}
                              className="rounded-md p-1 text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-error)] cursor-pointer disabled:opacity-50"
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        </>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}

          {/* Solid Elevated Composer */}
          <div
            data-thinking={isThinking && !isWaitingForInput ? "true" : undefined}
            className={`liquid-glass-composer pointer-events-auto relative rounded-[22px] ${
              showChatDropOverlay
                ? "!border-[var(--gato-accent)] ring-2 ring-[rgb(var(--gato-accent-rgb)/0.3)]"
                : ""
            }`}
          >
            {/* `/` Cross-Agent Slash Command Popover */}
            {slashQuery && slashMatches.length > 0 && (
              <div
                role="listbox"
                aria-label="Slash commands"
                data-testid="slash-command-popover"
                className="liquid-glass-menu absolute bottom-full left-0 right-0 z-30 mb-2 max-h-64 overflow-y-auto rounded-2xl p-1.5"
              >
                <div className="flex items-center justify-between px-2.5 py-1 font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                  <span>
                    Slash Commands · {formatToolDisplayName(session.tool)}
                  </span>
                  <span>↑↓ · ↵ · Tab · Esc</span>
                </div>
                {slashMatches.map((cmd, idx) => {
                  const active =
                    idx === Math.min(slashActiveIdx, slashMatches.length - 1);
                  const isInteractive = cmd.behavior === "interactive";
                  const isTerminalOutput = cmd.behavior === "terminal_output";
                  const isSideQuestion = cmd.command === "/btw";
                  const isRico =
                    cmd.command === "/gato" ||
                    cmd.command === "/gato-forever" ||
                    cmd.command === "/gato-home";
                  const isCustom =
                    cmd.source === "project" ||
                    cmd.source === "user" ||
                    cmd.source === "skill";

                  return (
                    <button
                      key={cmd.command}
                      type="button"
                      role="option"
                      aria-selected={active}
                      data-testid="slash-command-option"
                      data-slash-command={cmd.command}
                      onMouseEnter={() => setSlashActiveIdx(idx)}
                      onMouseDown={(e) => {
                        e.preventDefault();
                        handleSelectSlashCommand(cmd, "execute");
                      }}
                      className={`flex w-full items-center justify-between gap-2.5 rounded-xl px-2.5 py-1.5 text-left transition-colors cursor-pointer ${
                        active
                          ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)]"
                          : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)]"
                      }`}
                    >
                      <div className="flex min-w-0 flex-1 items-baseline gap-2">
                        <span
                          className={`shrink-0 font-mono text-[12px] font-semibold ${
                            active
                              ? "text-[var(--gato-accent)]"
                              : "text-[var(--gato-text)]"
                          }`}
                        >
                          {cmd.command}
                        </span>
                        {cmd.argHint && (
                          <span className="shrink-0 font-mono text-[10.5px] text-[var(--gato-hint)]">
                            {cmd.argHint}
                          </span>
                        )}
                        <span className="min-w-0 truncate text-[11.5px] text-[var(--gato-dimmed)]">
                          {cmd.description}
                        </span>
                      </div>

                      <div className="flex shrink-0 items-center gap-1">
                        {isInteractive && (
                          <span
                            data-testid="slash-badge-terminal"
                            className="inline-flex items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[var(--gato-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-dimmed)]"
                          >
                            <TerminalIcon className="h-2.5 w-2.5" />
                            <span>Terminal</span>
                          </span>
                        )}
                        {isTerminalOutput && (
                          <span className="rounded-full border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[var(--gato-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-hint)]">
                            Output
                          </span>
                        )}
                        {isSideQuestion && (
                          <span className="inline-flex items-center gap-0.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-fresh-idle)]">
                            <MessageSquarePlus className="h-2.5 w-2.5" />
                            <span>Side Q</span>
                          </span>
                        )}
                        {isRico && (
                          <span className="inline-flex items-center gap-0.5 rounded-full border border-[rgb(var(--gato-waiting-rgb)/0.34)] bg-[rgb(var(--gato-waiting-rgb)/0.12)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-waiting)]">
                            <Sparkles className="h-2.5 w-2.5" />
                            <span>Rico</span>
                          </span>
                        )}
                        {isCustom && cmd.source && (
                          <span className="rounded-full bg-[var(--gato-surface)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-hint)]">
                            {cmd.source}
                          </span>
                        )}
                      </div>
                    </button>
                  );
                })}
              </div>
            )}

            {/* `@` Workspace File Mention Popover */}
            {mentionQuery && !slashQuery && (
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

            {/* Quoted Snippets (Antigravity-style `⌘L` / Quote chips) */}
            {quotedRefs.length > 0 && (
              <div
                data-testid="composer-quotes-bar"
                className="space-y-1.5 border-b border-[var(--glass-edge)] px-4 pt-3 pb-2.5"
              >
                {quotedRefs.map((quote) => (
                  <div
                    key={quote.id}
                    data-testid="composer-quote-chip"
                    className="flex items-start gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5"
                  >
                    <div className="mt-0.5 w-0.5 shrink-0 self-stretch rounded-full bg-[var(--gato-accent)]" />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5 text-[10px] font-semibold uppercase tracking-wide text-[var(--gato-accent)]">
                        <Quote className="h-2.5 w-2.5 shrink-0" />
                        <span>{formatQuoteSourceLabel(quote.sourceRole)}</span>
                      </div>
                      <p className="mt-0.5 line-clamp-2 text-[12px] leading-snug text-[var(--gato-dimmed)]">
                        {quote.preview}
                      </p>
                    </div>
                    <button
                      type="button"
                      aria-label="Remove quote"
                      onClick={() =>
                        setQuotedRefs((prev) =>
                          prev.filter((item) => item.id !== quote.id),
                        )
                      }
                      className="shrink-0 rounded-md p-0.5 text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                ))}
                {quotedRefs.length > 1 && (
                  <div className="flex justify-end">
                    <button
                      type="button"
                      onClick={() => setQuotedRefs([])}
                      className="text-[10.5px] font-medium text-[var(--gato-hint)] transition-colors hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      Clear all quotes
                    </button>
                  </div>
                )}
              </div>
            )}

            {/* Attached Image & Arbitrary File Chips */}
            {attachedImages.length > 0 && (
              <div
                data-testid="composer-attachments-bar"
                className="flex flex-wrap items-center gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.18)] px-4 pt-3 pb-2"
              >
                {attachedImages.map((att) => {
                  const sizeLabel = formatFileSize(att.size);
                  const showThumb = Boolean(att.isImage && att.previewUrl);
                  return (
                    <div
                      key={att.id}
                      data-testid={
                        att.isImage
                          ? "composer-image-chip"
                          : "composer-file-chip"
                      }
                      data-attachment-kind={att.isImage ? "image" : "file"}
                      title={att.relativePath || att.stagedPath || att.name}
                      className="inline-flex max-w-[240px] items-center gap-1.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[var(--gato-bg)] p-1 pr-2 text-[11px] text-[var(--gato-text)]"
                    >
                      {showThumb ? (
                        <img
                          src={att.previewUrl}
                          alt={att.name}
                          className="h-5 w-5 shrink-0 rounded-full object-cover"
                        />
                      ) : (
                        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-[var(--gato-surface)]">
                          {renderAttachmentIcon(att)}
                        </span>
                      )}
                      <span className="truncate font-mono text-[10.5px]">
                        {att.name}
                      </span>
                      {sizeLabel && (
                        <span className="shrink-0 font-mono text-[9.5px] text-[var(--gato-hint)]">
                          {sizeLabel}
                        </span>
                      )}
                      <button
                        type="button"
                        aria-label={`Remove ${att.name}`}
                        onClick={() =>
                          setAttachedImages((prev) =>
                            prev.filter((item) => item.id !== att.id),
                          )
                        }
                        className="shrink-0 rounded-full p-0.5 text-[var(--gato-hint)] hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </div>
                  );
                })}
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
                  showChatDropOverlay
                    ? "Drop files to attach to chat…"
                    : `Message ${session.title}…`
                }
                aria-label="Message agent"
                className="w-full resize-none bg-transparent text-[14px] leading-[1.55] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
                style={{ maxHeight: MAX_COMPOSER_HEIGHT_PX }}
              />
            </div>

            {/* Quiet Bottom Action Row */}
            <div className="flex items-center justify-between gap-2 px-3 pb-2.5 pt-1">
              <div className="flex min-w-0 items-center gap-1">
                <button
                  type="button"
                  onClick={() => void handlePickUploadFiles()}
                  aria-label="Attach image or file"
                  title="Attach any file (images, PDFs, code, CSV, JSON, docs…)"
                  className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                >
                  <Plus className="h-4 w-4" />
                </button>

                <button
                  type="button"
                  onClick={handleTriggerMentionButton}
                  aria-label="Mention workspace file"
                  title="Mention workspace file (@)"
                  className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                >
                  <AtSign className="h-3.5 w-3.5" />
                </button>

                {/* Live Context Window Ring + Token/Cost Pill (#3) */}
                {usageDisplay && (
                  <span
                    data-testid="session-usage-pill"
                    title={usageDisplay.tooltip}
                    className="ml-1 inline-flex shrink-0 items-center gap-1.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2 py-0.5 font-mono text-[10.5px] tabular-nums text-[var(--gato-dimmed)] select-none"
                  >
                    <svg
                      width="13"
                      height="13"
                      viewBox="0 0 16 16"
                      aria-hidden="true"
                      className="shrink-0 -rotate-90"
                    >
                      <circle
                        cx="8"
                        cy="8"
                        r="6"
                        fill="none"
                        stroke="var(--gato-border-subtle)"
                        strokeWidth="2.2"
                      />
                      <circle
                        cx="8"
                        cy="8"
                        r="6"
                        fill="none"
                        stroke={usageDisplay.ringColor}
                        strokeWidth="2.2"
                        strokeLinecap="round"
                        strokeDasharray={37.7}
                        strokeDashoffset={
                          37.7 - (37.7 * usageDisplay.ringPct) / 100
                        }
                      />
                    </svg>
                    {usageDisplay.pct !== null && (
                      <span className="font-semibold text-[var(--gato-text)]">
                        {usageDisplay.pct}%
                      </span>
                    )}
                    {usageDisplay.totalTokens > 0 && (
                      <span>{formatCompactTokens(usageDisplay.totalTokens)}</span>
                    )}
                    {usageDisplay.costLabel && (
                      <span className="text-[var(--gato-hint)]">
                        {usageDisplay.costLabel}
                      </span>
                    )}
                  </span>
                )}

                {isThinking && !isWaitingForInput && (
                  <span
                    data-testid="composer-thinking-hint"
                    className="ml-1 inline-flex min-w-0 items-center gap-1.5 rounded-full bg-[rgb(var(--gato-running-rgb)/0.1)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--gato-running)] select-none"
                  >
                    <Loader2
                      className="gato-thinking-spinner h-3 w-3 shrink-0"
                      aria-hidden="true"
                    />
                    <span className="truncate">
                      {activeActionLabel
                        ? activeActionLabel
                        : `${thinkingPrimaryLabel}…`}
                    </span>
                  </span>
                )}

                <input
                  ref={fileInputRef}
                  data-testid="composer-file-input"
                  type="file"
                  multiple
                  onChange={handleFileInputChange}
                  className="hidden"
                  aria-hidden="true"
                  tabIndex={-1}
                />
              </div>

              <div className="flex items-center gap-2">
                {isAgentBusyForQueue && canSubmit && (
                  <button
                    type="button"
                    data-testid="composer-queue-btn"
                    disabled={queueBusy}
                    onClick={() => void handleEnqueueDraft()}
                    aria-label="Queue prompt"
                    title="Queue this prompt to edit or merge-send while the agent finishes"
                    className="inline-flex h-[30px] items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-2.5 text-[11.5px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer disabled:opacity-50"
                  >
                    <ListOrdered className="h-3.5 w-3.5" />
                    <span>Queue</span>
                  </button>
                )}

                {showStopButton && (
                  <button
                    type="button"
                    disabled={cancelling}
                    onClick={() => void handleStop()}
                    aria-label="Stop agent"
                    title={
                      timelineMeta?.canCancel
                        ? "Cancel active turn"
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
                      : "var(--gato-elevated)",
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

      {/* `/gato` Golden Shell NY12 Rico Easter Egg Overlay */}
      <RicoWalkOverlay triggerId={ricoTriggerId} />
      {/* Standalone fallback when SessionChatPane is mounted without App-level companion */}
      {!onRicoForever && !onRicoHome && (
        <RicoCompanionOverlay
          active={localRicoForever}
          summonPulse={localRicoForeverPulse}
        />
      )}

      {/* Floating Text Selection Popover (`⌘L` Quote / `⌘E` Side Question) */}
      <SelectionQuotePopover
        anchor={selectionAnchor}
        isMac={isMacPlatform}
        onQuote={handleSelectionPopoverQuote}
        onSideQuestion={handleSelectionPopoverSideQuestion}
      />

      {/* Out-of-band Side Question Drawer (`⌘E` / `Ctrl+E` / `/btw`) */}
      <SideQuestionPanel
        open={sidePanelOpen}
        session={session}
        contextItems={sidePanelOpen ? coalescedItems : EMPTY_TIMELINE_ITEMS}
        artifactDir={effectiveArtifactDir}
        sshHost={sshHost}
        compact={compact}
        isMac={isMacPlatform}
        pendingCommand={sideCommand}
        onClose={handleCloseSidePanel}
        onQuoteToMain={handleQuoteRefToMain}
        onOpenFile={onOpenFile}
        onNotify={handleChildNotify}
        resolveMedia={resolveMedia}
        onMessageCountChange={handleSideMessageCountChange}
      />

      {/* Slide-over Session Media Drawer (Cmd/Ctrl+Shift+M) */}
      <SessionMediaDrawer
        open={mediaDrawerOpen}
        onClose={handleCloseMediaDrawer}
        sessionRoot={session.project_path}
        artifactDir={effectiveArtifactDir}
        sshHost={sshHost}
        inChatMedia={inChatMedia}
        workspaceMedia={workspaceMedia}
        loadingWorkspace={loadingWorkspaceMedia}
        workspaceError={workspaceMediaError}
        onRefreshWorkspace={handleRefreshWorkspaceMedia}
        onInspectGallery={handleInspectGallery}
        lightboxOpen={lightboxState !== null}
        onNotify={handleChildNotify}
        compact={compact}
      />

      {/* Shared Session-Wide Gallery Lightbox (Images / PDFs / Videos) */}
      {lightboxState && lightboxItems.length > 0 && (() => {
        const initialItem =
          lightboxItems[
            Math.max(
              0,
              Math.min(lightboxState.initialIndex, lightboxItems.length - 1),
            )
          ] ?? lightboxItems[0]!;
        const { path: cleanPath, fragment } = splitMediaFragment(initialItem.src);
        const fallbackUrl = buildGatoMediaUrl(
          cleanPath,
          session.project_path,
          effectiveArtifactDir,
          {
            cacheBust: initialItem.cacheBust,
            fragment: fragment || undefined,
          },
        );
        return (
          <MediaLightboxModal
            open
            kind={initialItem.kind}
            mediaUrl={fallbackUrl}
            filename={
              initialItem.title || extractMediaFilename(initialItem.src)
            }
            displayPath={initialItem.src}
            items={lightboxItems}
            initialIndex={lightboxState.initialIndex}
            onClose={handleCloseLightbox}
            onOpenExternal={handleLightboxOpenExternal}
            onRevealInFinder={handleLightboxRevealInFinder}
          />
        );
      })()}
    </div>
  );
});

export default SessionChatPane;
