/**
 * Versioned workspace & per-session resume continuity store for Gato Desktop.
 *
 * Persists full workspace state in `localStorage["gato.desktop.workspace-state.v1"]`
 * and mirrors debounced snapshots to `<app_dir>/desktop-state/resume-state.json`
 * (via `registerWorkspaceDiskSaver`):
 * - Active `selectedSessionId` and `selectedProfile`
 * - Bounded LRU (max 120 records) of per-session resume/view state:
 *   - Stage layout: `primaryTab`, `secondaryTab`, `splitOpen`, `splitRatio`,
 *     `previewFilePath`, `localhostUrl`
 *   - Visit/leave timestamps: `lastVisitedAt`, `lastLeftAt`, `updatedAt`
 *   - Files pane: `fileScrollTop`, `fileTreeScrollTop`, `fileFilter`, `fileShowTree`
 *   - Diff pane: `diffFilePath`, `diffRepoName`, `diffScrollTop`, `diffShowFileList`,
 *     unsent queued `diffComments` (cap 50, 4 KiB/body), `diffComposerDraft`
 *   - Preview pane: `previewViewportMode`, `previewUrlDraft`
 *   - Chat pane: `chatScroll`, `chatSearchOpen`, `chatSearchQuery`, `hasChatDraft`,
 *     `chatDraft` (cap 8 KiB)
 *   - Terminal pane: `terminalScrollByKind` (`agent`, `terminal`, `container_terminal`, `lazygit`)
 *   - Peer chat drawer: `peerChatSelectedPeerId`, `peerChatTarget`, `peerChatKind`,
 *     `peerChatDraft` (cap 8 KiB), `peerChatScroll`
 *   - Derived sidebar cue: `lastSummary` & `summaryKind`
 * - Global layout: `sidebarWidth`, `sidebarCollapsed`, `chatDrawerOpen`, `chatDrawerWide`
 *
 * Performance & reactivity invariants:
 * - In-memory singleton cache avoids repeated `localStorage.getItem` / `JSON.parse`.
 * - High-frequency scroll/draft patches update RAM in O(1) and debounce `localStorage`
 *   writes (350ms) and Rust disk mirror writes (1200ms); structural transitions,
 *   tab/file/comment changes, `visibilitychange:hidden`, and `beforeunload`/`pagehide`
 *   flush immediately via `flushWorkspaceState()`.
 * - Per-session `subscribeSessionBookmark` (`useSyncExternalStore`) emits ONLY when
 *   sidebar-visible bookmark metadata (`lastLeftAt`, `lastSummary`, `summaryKind`,
 *   `hasDraft`, `diffCommentCount`, etc.) changes — noisy scroll updates cause
 *   ZERO sidebar re-renders.
 */

import type { PtyPaneKind } from "./ipc";
import type { SplitRightTab, StageTab } from "./uiTypes";

export const WORKSPACE_STATE_STORAGE_KEY = "gato.desktop.workspace-state.v1";
export const WORKSPACE_STATE_VERSION = 1 as const;
export const MAX_SAVED_SESSION_VIEWS = 120;

// Bounded field & payload caps
export const MAX_DIFF_COMMENTS = 50;
export const MAX_DIFF_COMMENT_BODY_CHARS = 4096;
export const MAX_DIFF_SNIPPET_CHARS = 256;
export const MAX_CHAT_DRAFT_CHARS = 8192;
export const MAX_PEER_CHAT_DRAFT_CHARS = 8192;
export const MAX_FILTER_QUERY_CHARS = 256;
export const MAX_DISK_RESUME_STATE_BYTES = 1024 * 1024; // 1 MiB

// Debounce intervals
export const LOCAL_STORAGE_DEBOUNCE_MS = 350;
export const DISK_MIRROR_DEBOUNCE_MS = 1200;

// Legacy localStorage keys migrated & kept in sync for seamless upgrades
export const LEGACY_SELECTED_SESSION_KEY = "gato.desktop.selectedSessionId";
export const LEGACY_SELECTED_PROFILE_KEY = "gato.desktop.selectedProfile";
export const LEGACY_SIDEBAR_WIDTH_KEY = "gato.desktop.sidebarWidth";
export const LEGACY_SIDEBAR_COLLAPSED_KEY = "gato.desktop.sidebarCollapsed";
export const LEGACY_SPLIT_OPEN_KEY = "gato.desktop.splitOpen";
export const LEGACY_SPLIT_RATIO_KEY = "gato-desktop:split-ratio";

// Layout bounds (matching App.tsx & MainStage.tsx)
export const MIN_SIDEBAR_WIDTH = 224;
export const MAX_SIDEBAR_WIDTH = 440;
export const DEFAULT_SIDEBAR_WIDTH = 276;

export const MIN_SPLIT_RATIO = 0.28;
export const MAX_SPLIT_RATIO = 0.76;
export const DEFAULT_SPLIT_RATIO = 0.56;

export const MIN_BOTTOM_RATIO = 0.3;
export const MAX_BOTTOM_RATIO = 0.8;
export const DEFAULT_BOTTOM_RATIO = 0.66;

export const MAX_TERMINAL_TABS = 8;

const MAX_STRING_FIELD_LEN = 2048;

const STAGE_TAB_SET: ReadonlySet<StageTab> = new Set([
  "chat",
  "agent",
  "terminal",
  "lazygit",
  "diff",
  "files",
  "preview",
]);

const SPLIT_RIGHT_TAB_SET: ReadonlySet<SplitRightTab> = new Set([
  "agent",
  "chat",
  "terminal",
  "lazygit",
  "diff",
  "files",
  "preview",
]);

const PTY_PANE_KIND_SET: ReadonlySet<PtyPaneKind> = new Set([
  "agent",
  "terminal",
  "container_terminal",
  "lazygit",
]);

const TAB_ALIASES: Record<string, StageTab> = {
  raw: "agent",
  shell: "terminal",
  file: "files",
  localhost: "preview",
};

const HIGH_FREQUENCY_PATCH_KEYS: ReadonlySet<string> = new Set([
  "fileScrollTop",
  "fileTreeScrollTop",
  "fileFilter",
  "diffScrollTop",
  "diffComposerDraft",
  "previewUrlDraft",
  "chatScroll",
  "chatSearchQuery",
  "chatDraft",
  "terminalScrollByKind",
  "peerChatDraft",
  "peerChatScroll",
]);

// ============================================================================
// Data Model Contracts
// ============================================================================

export interface ScrollBookmark {
  atBottom: boolean;
  /** Pixels from bottom (chat / peer drawer) or lines from bottom (terminal). */
  offsetFromBottom: number;
}

export interface PersistedDiffComment {
  id: string;
  filePath: string;
  line: number;
  side: "new" | "old";
  codeSnippet: string;
  body: string;
}

export interface PersistedDiffComposerDraft {
  lineKey: string;
  filePath: string;
  line: number;
  side: "new" | "old";
  codeSnippet: string;
  text: string;
}

export type SessionResumeSummaryKind = StageTab;

export interface SessionResumeSummary {
  summary: string;
  kind: SessionResumeSummaryKind;
}

export interface SessionBookmarkSnapshot {
  sessionId: string;
  lastLeftAt: number;
  lastVisitedAt: number;
  lastSummary: string;
  summaryKind: SessionResumeSummaryKind;
  hasDraft: boolean;
  diffCommentCount: number;
  primaryTab: StageTab;
  secondaryTab: SplitRightTab;
  splitOpen: boolean;
  previewFilePath: string | null;
  diffFilePath: string | null;
  localhostUrl: string | null;
}

export interface SessionViewState {
  // Stage tabs & split layout
  primaryTab: StageTab;
  secondaryTab: SplitRightTab;
  splitOpen: boolean;
  splitRatio: number;
  /** Optional bottom dock (3-pane / vertical split layout). */
  bottomOpen: boolean;
  bottomTab: SplitRightTab;
  /** Fraction of vertical height allocated to the top stage above the bottom dock. */
  bottomRatio: number;
  /** Open auxiliary shell terminal indices (`terminal:0`, `terminal:1`, ...). */
  terminalTabs: number[];
  /** Currently focused auxiliary shell terminal index. */
  activeTerminalIndex: number;
  previewFilePath: string | null;
  localhostUrl: string | null;
  updatedAt: number;

  // Visit & leave timestamps (Unix epoch ms; 0 when unrecorded)
  lastVisitedAt: number;
  lastLeftAt: number;

  // FilePreviewPane state
  fileScrollTop: number;
  fileTreeScrollTop: number;
  fileFilter: string;
  fileShowTree: boolean | null;

  // DiffReviewPane state (including unsent review comments & inline composer draft)
  diffFilePath: string | null;
  diffRepoName: string | null;
  diffScrollTop: number;
  diffShowFileList: boolean | null;
  diffComments: PersistedDiffComment[];
  diffComposerDraft: PersistedDiffComposerDraft | null;

  // LocalhostPreviewPane state
  previewViewportMode: "desktop" | "mobile";
  previewUrlDraft: string | null;

  // SessionChatPane state
  chatScroll: ScrollBookmark;
  chatSearchOpen: boolean;
  chatSearchQuery: string;
  hasChatDraft: boolean;
  chatDraft: string;

  // TerminalPane scroll position per pane kind
  terminalScrollByKind: Partial<Record<PtyPaneKind, ScrollBookmark>>;

  // AgentChatDrawer per-session state
  peerChatSelectedPeerId: string | null;
  peerChatTarget: string | null;
  peerChatKind: "message" | "ask";
  peerChatDraft: string;
  peerChatScroll: ScrollBookmark;

  // Derived concise resume summary
  lastSummary: string;
  summaryKind: SessionResumeSummaryKind;
}

export interface GlobalLayoutState {
  sidebarWidth: number;
  sidebarCollapsed: boolean;
  chatDrawerOpen: boolean;
  chatDrawerWide?: boolean;
  /** User-defined drag order of session IDs in the left sidebar (never auto-reordered). */
  sidebarSessionOrder?: string[];
  /** User-defined drag order of workspace group headers keyed by SidebarGroupMode. */
  sidebarGroupOrder?: Record<string, string[]>;
  /** Session IDs muted from AoE completion/waiting notification sounds & native alerts. */
  mutedSessions?: string[];
  /** Highest peer-chat message seq read by the human per channel (`"all"`, `"dm:<id>"`, `"group:<name>"`). */
  peerChatReadSeqByChannel?: Record<string, number>;
}

export interface SidebarOrderSnapshot {
  sessionOrder: string[];
  groupOrder: Record<string, string[]>;
}

export interface WorkspaceState {
  version: typeof WORKSPACE_STATE_VERSION;
  /**
   * One-time upgrade marker: older v1 persisted states that defaulted to
   * `primaryTab: "agent"` are migrated once to `"chat"` on first load, while
   * any subsequent explicit switch back to `"agent"` (Raw PTY) is preserved.
   */
  chatDefaultMigrated?: boolean;
  selectedSessionId: string | null;
  selectedProfile: string;
  layout: GlobalLayoutState;
  defaultSplitOpen: boolean;
  defaultSplitRatio: number;
  sessions: Record<string, SessionViewState>;
}

export type SessionViewPatch = Partial<
  Omit<SessionViewState, "updatedAt" | "lastSummary" | "summaryKind">
>;
export type GlobalLayoutPatch = Partial<GlobalLayoutState>;

export interface UpdateSessionViewOptions {
  /** Force immediate synchronous localStorage flush (true) or debounced flush (false). */
  immediate?: boolean;
  /** Optional custom Storage (mostly for isolated unit tests). */
  storage?: Storage | null;
  /** Optional timestamp override for deterministic tests. */
  nowMs?: number;
}

export const DEFAULT_SCROLL_BOOKMARK: ScrollBookmark = {
  atBottom: true,
  offsetFromBottom: 0,
};

export const DEFAULT_GLOBAL_LAYOUT: GlobalLayoutState = {
  sidebarWidth: DEFAULT_SIDEBAR_WIDTH,
  sidebarCollapsed: false,
  chatDrawerOpen: false,
  chatDrawerWide: false,
};

export const DEFAULT_SESSION_VIEW_STATE: SessionViewState = {
  primaryTab: "chat",
  secondaryTab: "terminal",
  splitOpen: false,
  splitRatio: DEFAULT_SPLIT_RATIO,
  bottomOpen: false,
  bottomTab: "terminal",
  bottomRatio: DEFAULT_BOTTOM_RATIO,
  terminalTabs: [0],
  activeTerminalIndex: 0,
  previewFilePath: null,
  localhostUrl: null,
  updatedAt: 0,
  lastVisitedAt: 0,
  lastLeftAt: 0,
  fileScrollTop: 0,
  fileTreeScrollTop: 0,
  fileFilter: "",
  fileShowTree: null,
  diffFilePath: null,
  diffRepoName: null,
  diffScrollTop: 0,
  diffShowFileList: null,
  diffComments: [],
  diffComposerDraft: null,
  previewViewportMode: "desktop",
  previewUrlDraft: null,
  chatScroll: { atBottom: true, offsetFromBottom: 0 },
  chatSearchOpen: false,
  chatSearchQuery: "",
  hasChatDraft: false,
  chatDraft: "",
  terminalScrollByKind: {},
  peerChatSelectedPeerId: null,
  peerChatTarget: null,
  peerChatKind: "message",
  peerChatDraft: "",
  peerChatScroll: { atBottom: true, offsetFromBottom: 0 },
  lastSummary: "Chat",
  summaryKind: "chat",
};

export function createDefaultSessionViewState(
  overrides?: Partial<SessionViewState>
): SessionViewState {
  const base: SessionViewState = {
    ...DEFAULT_SESSION_VIEW_STATE,
    terminalTabs: [0],
    diffComments: [],
    chatScroll: { ...DEFAULT_SCROLL_BOOKMARK },
    terminalScrollByKind: {},
    peerChatScroll: { ...DEFAULT_SCROLL_BOOKMARK },
    ...overrides,
  };
  base.terminalTabs = normalizeTerminalTabs(base.terminalTabs);
  base.activeTerminalIndex = normalizeActiveTerminalIndex(
    base.activeTerminalIndex,
    base.terminalTabs
  );
  const derived = deriveSessionResumeSummary(base);
  base.lastSummary = derived.summary;
  base.summaryKind = derived.kind;
  return base;
}

export function createDefaultWorkspaceState(): WorkspaceState {
  return {
    version: WORKSPACE_STATE_VERSION,
    chatDefaultMigrated: true,
    selectedSessionId: null,
    selectedProfile: "all",
    layout: { ...DEFAULT_GLOBAL_LAYOUT },
    defaultSplitOpen: false,
    defaultSplitRatio: DEFAULT_SPLIT_RATIO,
    sessions: {},
  };
}

// ============================================================================
// Storage Resolution & Sanitization Helpers
// ============================================================================

function getDefaultStorage(): Storage | null {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    // Restricted WebView or SSR environment
  }
  return null;
}

function resolveStorage(storage?: Storage | null): Storage | null {
  if (storage !== undefined) return storage;
  return getDefaultStorage();
}

export function clampSidebarWidth(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(num) || num <= 0) {
    return DEFAULT_SIDEBAR_WIDTH;
  }
  return Math.round(Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, num)));
}

export function clampSplitRatio(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number.parseFloat(String(raw ?? ""));
  if (!Number.isFinite(num)) {
    return DEFAULT_SPLIT_RATIO;
  }
  const clamped = Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, num));
  return Math.round(clamped * 10000) / 10000;
}

export function clampBottomRatio(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number.parseFloat(String(raw ?? ""));
  if (!Number.isFinite(num)) {
    return DEFAULT_BOTTOM_RATIO;
  }
  const clamped = Math.max(MIN_BOTTOM_RATIO, Math.min(MAX_BOTTOM_RATIO, num));
  return Math.round(clamped * 10000) / 10000;
}

export function normalizeTerminalTabs(raw: unknown): number[] {
  if (!Array.isArray(raw)) return [0];
  const out: number[] = [];
  const seen = new Set<number>();
  for (const item of raw) {
    const n = typeof item === "number" ? item : Number(item);
    if (!Number.isInteger(n) || n < 0 || n > 99 || seen.has(n)) continue;
    seen.add(n);
    out.push(n);
    if (out.length >= MAX_TERMINAL_TABS) break;
  }
  return out.length > 0 ? out : [0];
}

export function normalizeActiveTerminalIndex(
  raw: unknown,
  tabs: readonly number[]
): number {
  const n = typeof raw === "number" ? raw : Number(raw);
  if (Number.isInteger(n) && tabs.includes(n)) {
    return n;
  }
  return tabs[0] ?? 0;
}

export function normalizeStageTab(raw: unknown, fallback: StageTab = "chat"): StageTab {
  if (typeof raw !== "string") return fallback;
  const cleaned = raw.trim().toLowerCase();
  if (cleaned in TAB_ALIASES) {
    return TAB_ALIASES[cleaned]!;
  }
  if (STAGE_TAB_SET.has(cleaned as StageTab)) {
    return cleaned as StageTab;
  }
  return fallback;
}

export function normalizeSplitRightTab(
  raw: unknown,
  fallback: SplitRightTab = "terminal"
): SplitRightTab {
  if (typeof raw !== "string") return fallback;
  const cleaned = raw.trim().toLowerCase();
  const mapped = cleaned in TAB_ALIASES ? TAB_ALIASES[cleaned]! : cleaned;
  if (SPLIT_RIGHT_TAB_SET.has(mapped as SplitRightTab)) {
    return mapped as SplitRightTab;
  }
  return fallback;
}

export function sanitizeSessionId(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 256 || trimmed.includes("\0")) {
    return null;
  }
  return trimmed;
}

export function sanitizeProfile(raw: unknown): string {
  if (typeof raw !== "string") return "all";
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 128 || trimmed.includes("\0")) {
    return "all";
  }
  return trimmed;
}

export function sanitizePreviewFilePath(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_STRING_FIELD_LEN || trimmed.includes("\0")) {
    return null;
  }
  return trimmed;
}

export function sanitizeLocalhostUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_STRING_FIELD_LEN || trimmed.includes("\0")) {
    return null;
  }
  if (!/^https?:\/\//i.test(trimmed)) {
    return null;
  }
  return trimmed;
}

function sanitizeOptionalString(
  raw: unknown,
  maxLen: number = MAX_STRING_FIELD_LEN
): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.includes("\0")) return null;
  return trimmed.length > maxLen ? trimmed.slice(0, maxLen) : trimmed;
}

function sanitizeBoundedText(raw: unknown, maxLen: number): string {
  if (typeof raw !== "string") return "";
  if (raw.length === 0) return "";
  const cleaned = raw.includes("\0") ? raw.replace(/\0/g, "") : raw;
  return cleaned.length > maxLen ? cleaned.slice(0, maxLen) : cleaned;
}

function normalizeTimestamp(raw: unknown): number {
  if (typeof raw === "number" && Number.isFinite(raw) && raw >= 0) {
    return Math.floor(raw);
  }
  return 0;
}

function normalizeNonNegInt(raw: unknown): number {
  if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) {
    return Math.round(raw);
  }
  return 0;
}

function normalizeNullableBool(raw: unknown): boolean | null {
  return typeof raw === "boolean" ? raw : null;
}

export function normalizeScrollBookmark(raw: unknown): ScrollBookmark {
  if (!raw || typeof raw !== "object") {
    return { atBottom: true, offsetFromBottom: 0 };
  }
  const obj = raw as Record<string, unknown>;
  const atBottom = typeof obj.atBottom === "boolean" ? obj.atBottom : true;
  if (atBottom) {
    return { atBottom: true, offsetFromBottom: 0 };
  }
  const offset = normalizeNonNegInt(obj.offsetFromBottom);
  return { atBottom: false, offsetFromBottom: offset };
}

function normalizeDiffComments(raw: unknown): PersistedDiffComment[] {
  if (!Array.isArray(raw)) return [];
  const out: PersistedDiffComment[] = [];
  for (let i = 0; i < raw.length && out.length < MAX_DIFF_COMMENTS; i += 1) {
    const item = raw[i];
    if (!item || typeof item !== "object") continue;
    const obj = item as Record<string, unknown>;
    const id = sanitizeOptionalString(obj.id, 128);
    const filePath = sanitizePreviewFilePath(obj.filePath);
    const body = sanitizeBoundedText(obj.body, MAX_DIFF_COMMENT_BODY_CHARS).trim();
    const line =
      typeof obj.line === "number" && Number.isFinite(obj.line) && obj.line >= 1
        ? Math.floor(obj.line)
        : 0;
    if (!id || !filePath || !body || line <= 0) continue;
    const side: "new" | "old" = obj.side === "old" ? "old" : "new";
    const codeSnippet = sanitizeBoundedText(obj.codeSnippet, MAX_DIFF_SNIPPET_CHARS);
    out.push({ id, filePath, line, side, codeSnippet, body });
  }
  return out;
}

function normalizeDiffComposerDraft(raw: unknown): PersistedDiffComposerDraft | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const lineKey = sanitizeOptionalString(obj.lineKey, 128);
  const filePath = sanitizePreviewFilePath(obj.filePath);
  const text = sanitizeBoundedText(obj.text, MAX_DIFF_COMMENT_BODY_CHARS);
  const line =
    typeof obj.line === "number" && Number.isFinite(obj.line) && obj.line >= 1
      ? Math.floor(obj.line)
      : 0;
  if (!lineKey || !filePath || line <= 0 || text.length === 0) {
    return null;
  }
  const side: "new" | "old" = obj.side === "old" ? "old" : "new";
  const codeSnippet = sanitizeBoundedText(obj.codeSnippet, MAX_DIFF_SNIPPET_CHARS);
  return { lineKey, filePath, line, side, codeSnippet, text };
}

function normalizeTerminalScrollMap(
  raw: unknown
): Partial<Record<PtyPaneKind, ScrollBookmark>> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return {};
  }
  const out: Partial<Record<PtyPaneKind, ScrollBookmark>> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (!PTY_PANE_KIND_SET.has(k as PtyPaneKind)) continue;
    const norm = normalizeScrollBookmark(v);
    out[k as PtyPaneKind] = norm;
  }
  return out;
}

// ============================================================================
// Resume Summary & Formatting Helpers
// ============================================================================

function basenameOfPath(rawPath: string | null | undefined): string {
  if (!rawPath) return "";
  const cleaned = rawPath.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const idx = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"));
  return idx >= 0 ? cleaned.slice(idx + 1) : cleaned;
}

function extractPreviewPortLabel(url: string | null | undefined): string {
  if (!url) return "";
  try {
    const parsed = new URL(url);
    if (parsed.port) return `:${parsed.port}`;
    if (
      parsed.hostname &&
      parsed.hostname !== "localhost" &&
      parsed.hostname !== "127.0.0.1"
    ) {
      return parsed.hostname;
    }
  } catch {
    const m = /:(\d{2,5})\b/.exec(url);
    if (m) return `:${m[1]}`;
  }
  return "";
}

function describeSingleTab(
  tab: StageTab,
  state: Pick<SessionViewState, "previewFilePath" | "diffFilePath" | "localhostUrl">
): SessionResumeSummary {
  switch (tab) {
    case "files": {
      const name = basenameOfPath(state.previewFilePath);
      return { summary: name ? `Files · ${name}` : "Files", kind: "files" };
    }
    case "diff": {
      const name = basenameOfPath(state.diffFilePath);
      return { summary: name ? `Diff · ${name}` : "Diff", kind: "diff" };
    }
    case "preview": {
      const port = extractPreviewPortLabel(state.localhostUrl);
      return { summary: port ? `Preview · ${port}` : "Preview", kind: "preview" };
    }
    case "terminal":
      return { summary: "Shell", kind: "terminal" };
    case "lazygit":
      return { summary: "Lazygit", kind: "lazygit" };
    case "agent":
      return { summary: "Raw PTY", kind: "agent" };
    case "chat":
    default:
      return { summary: "Chat", kind: "chat" };
  }
}

/**
 * Derive a concise, sidebar-ready "where left off" summary & icon kind from a
 * session's view state (e.g. `"Files · App.tsx"`, `"Diff · chat.rs"`,
 * `"Chat + Shell"`, `"Preview · :5173"`, `"Raw PTY"`, `"Chat"`).
 */
export function deriveSessionResumeSummary(
  state: Pick<
    SessionViewState,
    | "primaryTab"
    | "secondaryTab"
    | "splitOpen"
    | "previewFilePath"
    | "diffFilePath"
    | "localhostUrl"
  >
): SessionResumeSummary {
  if (!state.splitOpen) {
    return describeSingleTab(state.primaryTab, state);
  }

  const leftTab: StageTab = state.primaryTab === "agent" ? "agent" : "chat";
  const rightTab: SplitRightTab =
    state.secondaryTab === leftTab
      ? leftTab === "chat"
        ? "agent"
        : "chat"
      : state.secondaryTab;

  const leftLabel = leftTab === "agent" ? "Raw PTY" : "Chat";
  switch (rightTab) {
    case "files": {
      const name = basenameOfPath(state.previewFilePath);
      return {
        summary: name ? `Files · ${name}` : `${leftLabel} + Files`,
        kind: "files",
      };
    }
    case "diff": {
      const name = basenameOfPath(state.diffFilePath);
      return {
        summary: name ? `Diff · ${name}` : `${leftLabel} + Diff`,
        kind: "diff",
      };
    }
    case "preview": {
      const port = extractPreviewPortLabel(state.localhostUrl);
      return {
        summary: port ? `Preview · ${port}` : `${leftLabel} + Preview`,
        kind: "preview",
      };
    }
    case "terminal":
      return { summary: `${leftLabel} + Shell`, kind: "terminal" };
    case "lazygit":
      return { summary: `${leftLabel} + Lazygit`, kind: "lazygit" };
    case "agent":
      return { summary: "Chat + Raw PTY", kind: "agent" };
    case "chat":
      return { summary: "Raw PTY + Chat", kind: "chat" };
  }
}

const BOOKMARK_MONTH_DAY_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
});

const BOOKMARK_FULL_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

/** Format a `lastLeftAt` epoch ms into a crisp relative sidebar label (`Left just now`, `Left 5m`, `Left 2h`, `Left 3d`). */
export function formatRelativeLeftAge(
  timestampMs: number,
  nowMs: number = Date.now()
): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "";
  const diffSec = Math.max(0, Math.floor((nowMs - timestampMs) / 1000));
  if (diffSec < 45) return "Left just now";
  if (diffSec < 3600) return `Left ${Math.max(1, Math.floor(diffSec / 60))}m`;
  if (diffSec < 86_400) return `Left ${Math.floor(diffSec / 3600)}h`;
  if (diffSec < 86_400 * 14) return `Left ${Math.floor(diffSec / 86_400)}d`;
  try {
    return `Left ${BOOKMARK_MONTH_DAY_FMT.format(new Date(timestampMs))}`;
  } catch {
    return "";
  }
}

/** Build a rich native hover tooltip describing exact local leave time, full path, and draft state. */
export function formatSessionBookmarkTooltip(
  bookmark: SessionBookmarkSnapshot
): string {
  const parts: string[] = [];
  if (bookmark.lastLeftAt > 0) {
    try {
      parts.push(`Last left ${BOOKMARK_FULL_TIME_FMT.format(new Date(bookmark.lastLeftAt))}`);
    } catch {
      parts.push("Last left recently");
    }
  }
  if (bookmark.splitOpen) {
    parts.push(`Split · ${bookmark.lastSummary}`);
  } else {
    parts.push(bookmark.lastSummary);
  }
  if (bookmark.summaryKind === "files" && bookmark.previewFilePath) {
    parts.push(bookmark.previewFilePath);
  } else if (bookmark.summaryKind === "diff" && bookmark.diffFilePath) {
    parts.push(bookmark.diffFilePath);
  } else if (bookmark.summaryKind === "preview" && bookmark.localhostUrl) {
    parts.push(bookmark.localhostUrl);
  }
  if (bookmark.diffCommentCount > 0) {
    parts.push(
      `${bookmark.diffCommentCount} unsent review ${
        bookmark.diffCommentCount === 1 ? "note" : "notes"
      }`
    );
  }
  if (bookmark.hasDraft) {
    parts.push("Unsent draft");
  }
  return parts.join(" · ");
}

// ============================================================================
// Normalization & LRU Pruning
// ============================================================================

export function normalizeSessionViewState(
  raw: unknown,
  fallbackSplitRatio: number = DEFAULT_SPLIT_RATIO
): SessionViewState {
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const splitOpen = typeof obj.splitOpen === "boolean" ? obj.splitOpen : false;
  const primaryTab = normalizeStageTab(obj.primaryTab, "chat");
  const secondaryTab = normalizeSplitRightTab(obj.secondaryTab, "terminal");
  const bottomOpen = typeof obj.bottomOpen === "boolean" ? obj.bottomOpen : false;
  const bottomTab = normalizeSplitRightTab(obj.bottomTab, "terminal");
  const bottomRatio = clampBottomRatio(obj.bottomRatio);
  const terminalTabs = normalizeTerminalTabs(obj.terminalTabs);
  const activeTerminalIndex = normalizeActiveTerminalIndex(
    obj.activeTerminalIndex,
    terminalTabs
  );
  const previewFilePath = sanitizePreviewFilePath(obj.previewFilePath);
  const localhostUrl = sanitizeLocalhostUrl(obj.localhostUrl);
  const diffFilePath = sanitizePreviewFilePath(obj.diffFilePath);
  const chatDraft = sanitizeBoundedText(obj.chatDraft, MAX_CHAT_DRAFT_CHARS);
  const hasChatDraft = Boolean(obj.hasChatDraft) || chatDraft.trim().length > 0;
  const peerChatDraft = sanitizeBoundedText(obj.peerChatDraft, MAX_PEER_CHAT_DRAFT_CHARS);
  const previewViewportMode: "desktop" | "mobile" =
    obj.previewViewportMode === "mobile" ? "mobile" : "desktop";
  const peerChatKind: "message" | "ask" =
    obj.peerChatKind === "ask" ? "ask" : "message";

  const derived = deriveSessionResumeSummary({
    primaryTab,
    secondaryTab,
    splitOpen,
    previewFilePath,
    diffFilePath,
    localhostUrl,
  });

  return {
    primaryTab,
    secondaryTab,
    splitOpen,
    splitRatio:
      obj.splitRatio !== undefined
        ? clampSplitRatio(obj.splitRatio)
        : clampSplitRatio(fallbackSplitRatio),
    bottomOpen,
    bottomTab,
    bottomRatio,
    terminalTabs,
    activeTerminalIndex,
    previewFilePath,
    localhostUrl,
    updatedAt: normalizeTimestamp(obj.updatedAt),
    lastVisitedAt: normalizeTimestamp(obj.lastVisitedAt),
    lastLeftAt: normalizeTimestamp(obj.lastLeftAt),
    fileScrollTop: normalizeNonNegInt(obj.fileScrollTop),
    fileTreeScrollTop: normalizeNonNegInt(obj.fileTreeScrollTop),
    fileFilter: sanitizeBoundedText(obj.fileFilter, MAX_FILTER_QUERY_CHARS),
    fileShowTree: normalizeNullableBool(obj.fileShowTree),
    diffFilePath,
    diffRepoName: sanitizeOptionalString(obj.diffRepoName, 256),
    diffScrollTop: normalizeNonNegInt(obj.diffScrollTop),
    diffShowFileList: normalizeNullableBool(obj.diffShowFileList),
    diffComments: normalizeDiffComments(obj.diffComments),
    diffComposerDraft: normalizeDiffComposerDraft(obj.diffComposerDraft),
    previewViewportMode,
    previewUrlDraft: sanitizeOptionalString(obj.previewUrlDraft, MAX_STRING_FIELD_LEN),
    chatScroll: normalizeScrollBookmark(obj.chatScroll),
    chatSearchOpen: typeof obj.chatSearchOpen === "boolean" ? obj.chatSearchOpen : false,
    chatSearchQuery: sanitizeBoundedText(obj.chatSearchQuery, MAX_FILTER_QUERY_CHARS),
    hasChatDraft,
    chatDraft,
    terminalScrollByKind: normalizeTerminalScrollMap(obj.terminalScrollByKind),
    peerChatSelectedPeerId: sanitizeSessionId(obj.peerChatSelectedPeerId),
    peerChatTarget: sanitizeOptionalString(obj.peerChatTarget, 256),
    peerChatKind,
    peerChatDraft,
    peerChatScroll: normalizeScrollBookmark(obj.peerChatScroll),
    lastSummary: derived.summary,
    summaryKind: derived.kind,
  };
}

function sessionRecencyScore(view: SessionViewState | undefined): number {
  if (!view) return 0;
  return Math.max(view.updatedAt, view.lastLeftAt, view.lastVisitedAt);
}

/**
 * Enforce bounded LRU retention (default 120 sessions), ordering newest activity
 * (`max(updatedAt, lastLeftAt, lastVisitedAt)`) first and always preserving
 * pinned session IDs if present.
 */
export function pruneSessionViews(
  sessions: Record<string, SessionViewState>,
  maxEntries: number = MAX_SAVED_SESSION_VIEWS,
  pinnedSessionIds: string | null | ReadonlyArray<string | null | undefined> = null
): Record<string, SessionViewState> {
  const keys = Object.keys(sessions);
  if (keys.length <= maxEntries) {
    return sessions;
  }
  const cap = Math.max(0, maxEntries);
  if (cap === 0) return {};

  const pinnedSet = new Set<string>();
  if (typeof pinnedSessionIds === "string") {
    if (pinnedSessionIds) pinnedSet.add(pinnedSessionIds);
  } else if (Array.isArray(pinnedSessionIds)) {
    for (const id of pinnedSessionIds) {
      if (id) pinnedSet.add(id);
    }
  }

  const sorted = keys.sort((a, b) => {
    const aPinned = pinnedSet.has(a);
    const bPinned = pinnedSet.has(b);
    if (aPinned && !bPinned) return -1;
    if (bPinned && !aPinned) return 1;
    const diff = sessionRecencyScore(sessions[b]) - sessionRecencyScore(sessions[a]);
    if (diff !== 0) return diff;
    return a.localeCompare(b);
  });

  const kept: Record<string, SessionViewState> = {};
  for (let i = 0; i < Math.min(cap, sorted.length); i += 1) {
    const id = sorted[i]!;
    kept[id] = sessions[id]!;
  }
  return kept;
}

const MAX_SIDEBAR_SESSION_ORDER = 500;
const MAX_SIDEBAR_GROUP_ORDER_PER_MODE = 200;
const MAX_PEER_CHAT_READ_CHANNELS = 256;
const ALLOWED_GROUP_ORDER_MODES = new Set(["project", "manual", "org"]);

function sanitizePeerChatChannelKey(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 256 || trimmed.includes("\0")) return null;
  return trimmed;
}

function sanitizePeerChatReadSeqMap(raw: unknown): Record<string, number> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, number> = {};
  let count = 0;
  for (const [rawKey, rawVal] of Object.entries(raw as Record<string, unknown>)) {
    if (count >= MAX_PEER_CHAT_READ_CHANNELS) break;
    const key = sanitizePeerChatChannelKey(rawKey);
    if (!key) continue;
    const seq =
      typeof rawVal === "number" && Number.isFinite(rawVal)
        ? Math.floor(rawVal)
        : 0;
    if (seq > 0) {
      out[key] = seq;
      count += 1;
    }
  }
  return out;
}

function sanitizeOrderList(raw: unknown, maxLen: number): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (!trimmed || trimmed.length > 256 || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
    if (out.length >= maxLen) break;
  }
  return out;
}

function sanitizeSidebarGroupOrderMap(raw: unknown): Record<string, string[]> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, string[]> = {};
  for (const [mode, list] of Object.entries(raw as Record<string, unknown>)) {
    if (!ALLOWED_GROUP_ORDER_MODES.has(mode)) continue;
    const clean = sanitizeOrderList(list, MAX_SIDEBAR_GROUP_ORDER_PER_MODE);
    if (clean.length > 0) {
      out[mode] = clean;
    }
  }
  return out;
}

export function normalizeWorkspaceState(raw: unknown): WorkspaceState {
  if (!raw || typeof raw !== "object") {
    return createDefaultWorkspaceState();
  }
  const obj = raw as Record<string, unknown>;
  const rawLayout =
    obj.layout && typeof obj.layout === "object"
      ? (obj.layout as Record<string, unknown>)
      : {};

  const selectedSessionId = sanitizeSessionId(obj.selectedSessionId);
  const selectedProfile = sanitizeProfile(obj.selectedProfile);
  const defaultSplitOpen =
    typeof obj.defaultSplitOpen === "boolean" ? obj.defaultSplitOpen : false;
  const defaultSplitRatio = clampSplitRatio(obj.defaultSplitRatio);
  const needsChatDefaultMigration = obj.chatDefaultMigrated !== true;

  const cleanSessionOrder = sanitizeOrderList(
    rawLayout.sidebarSessionOrder,
    MAX_SIDEBAR_SESSION_ORDER
  );
  const cleanGroupOrder = sanitizeSidebarGroupOrderMap(rawLayout.sidebarGroupOrder);
  const cleanMutedSessions = sanitizeOrderList(
    rawLayout.mutedSessions,
    MAX_SIDEBAR_SESSION_ORDER
  );
  const cleanPeerChatReadSeq = sanitizePeerChatReadSeqMap(
    rawLayout.peerChatReadSeqByChannel
  );

  const layout: GlobalLayoutState = {
    sidebarWidth: clampSidebarWidth(rawLayout.sidebarWidth),
    sidebarCollapsed:
      typeof rawLayout.sidebarCollapsed === "boolean"
        ? rawLayout.sidebarCollapsed
        : false,
    chatDrawerOpen:
      typeof rawLayout.chatDrawerOpen === "boolean" ? rawLayout.chatDrawerOpen : false,
    chatDrawerWide:
      typeof rawLayout.chatDrawerWide === "boolean" ? rawLayout.chatDrawerWide : false,
    ...(cleanSessionOrder.length > 0 ? { sidebarSessionOrder: cleanSessionOrder } : {}),
    ...(Object.keys(cleanGroupOrder).length > 0
      ? { sidebarGroupOrder: cleanGroupOrder }
      : {}),
    ...(cleanMutedSessions.length > 0 ? { mutedSessions: cleanMutedSessions } : {}),
    ...(Object.keys(cleanPeerChatReadSeq).length > 0
      ? { peerChatReadSeqByChannel: cleanPeerChatReadSeq }
      : {}),
  };

  const sessions: Record<string, SessionViewState> = {};
  if (obj.sessions && typeof obj.sessions === "object" && !Array.isArray(obj.sessions)) {
    for (const [rawId, view] of Object.entries(obj.sessions as Record<string, unknown>)) {
      const id = sanitizeSessionId(rawId);
      if (!id) continue;
      const normalizedView = normalizeSessionViewState(view, defaultSplitRatio);
      if (needsChatDefaultMigration && normalizedView.primaryTab === "agent") {
        // One-time upgrade: migrate legacy `"agent"` default to modern `"chat"`.
        // If the user previously had `Agent | Chat` split, flip secondary to `"agent"` (`Chat | Raw PTY`).
        const nextSecondary: SplitRightTab =
          normalizedView.secondaryTab === "chat"
            ? "agent"
            : normalizedView.secondaryTab;
        const derived = deriveSessionResumeSummary({
          primaryTab: "chat",
          secondaryTab: nextSecondary,
          splitOpen: normalizedView.splitOpen,
          previewFilePath: normalizedView.previewFilePath,
          diffFilePath: normalizedView.diffFilePath,
          localhostUrl: normalizedView.localhostUrl,
        });
        sessions[id] = {
          ...normalizedView,
          primaryTab: "chat",
          secondaryTab: nextSecondary,
          lastSummary: derived.summary,
          summaryKind: derived.kind,
        };
      } else {
        sessions[id] = normalizedView;
      }
    }
  }

  return {
    version: WORKSPACE_STATE_VERSION,
    chatDefaultMigrated: true,
    selectedSessionId,
    selectedProfile,
    layout,
    defaultSplitOpen,
    defaultSplitRatio,
    sessions: pruneSessionViews(sessions, MAX_SAVED_SESSION_VIEWS, selectedSessionId),
  };
}

// ============================================================================
// In-Memory Singleton Cache, Debounced Persistence & Leaf Subscriptions
// ============================================================================

type DiskMirrorSaver = (stateJson: string) => Promise<void> | void;

let cachedState: WorkspaceState | null = null;
let cachedStorageRef: Storage | null = null;
let lastWrittenRaw: string | null = null;
let hadPersistedLocalOnBoot = false;

let localDirty = false;
let diskDirty = false;
let localFlushTimer: ReturnType<typeof setTimeout> | null = null;
let diskFlushTimer: ReturnType<typeof setTimeout> | null = null;
let diskMirrorSaver: DiskMirrorSaver | null = null;
let lastMirroredDiskJson: string | null = null;

const bookmarkSnapshotCache = new Map<string, SessionBookmarkSnapshot>();
const bookmarkListeners = new Map<string, Set<() => void>>();

const EMPTY_SIDEBAR_ORDER: SidebarOrderSnapshot = {
  sessionOrder: [],
  groupOrder: {},
};
let sidebarOrderSnapshotCache: SidebarOrderSnapshot = EMPTY_SIDEBAR_ORDER;
const sidebarOrderListeners = new Set<() => void>();

const EMPTY_MUTED_SESSIONS: ReadonlySet<string> = new Set();
let mutedSessionsSnapshotCache: ReadonlySet<string> = EMPTY_MUTED_SESSIONS;
const mutedSessionsListeners = new Set<() => void>();

const EMPTY_PEER_CHAT_READ_SEQ: Readonly<Record<string, number>> = Object.freeze({});
let peerChatReadSeqSnapshotCache: Readonly<Record<string, number>> =
  EMPTY_PEER_CHAT_READ_SEQ;
const peerChatReadSeqListeners = new Set<() => void>();

function syncPeerChatReadSeqCache(state: WorkspaceState): void {
  const next = state.layout.peerChatReadSeqByChannel ?? {};
  const nextKeys = Object.keys(next);
  const prevKeys = Object.keys(peerChatReadSeqSnapshotCache);
  if (
    nextKeys.length === prevKeys.length &&
    nextKeys.every((k) => peerChatReadSeqSnapshotCache[k] === next[k])
  ) {
    return;
  }
  peerChatReadSeqSnapshotCache =
    nextKeys.length > 0 ? { ...next } : EMPTY_PEER_CHAT_READ_SEQ;
  for (const cb of peerChatReadSeqListeners) {
    try {
      cb();
    } catch {
      // isolate subscriber errors
    }
  }
}

function syncMutedSessionsCache(state: WorkspaceState): void {
  const list = state.layout.mutedSessions ?? [];
  if (
    list.length === mutedSessionsSnapshotCache.size &&
    list.every((id) => mutedSessionsSnapshotCache.has(id))
  ) {
    return;
  }
  mutedSessionsSnapshotCache =
    list.length > 0 ? new Set(list) : EMPTY_MUTED_SESSIONS;
  for (const cb of mutedSessionsListeners) {
    try {
      cb();
    } catch {
      // isolate subscriber errors
    }
  }
}

function sidebarOrderSnapshotsEqual(
  a: SidebarOrderSnapshot,
  b: SidebarOrderSnapshot
): boolean {
  if (a.sessionOrder.length !== b.sessionOrder.length) return false;
  for (let i = 0; i < a.sessionOrder.length; i += 1) {
    if (a.sessionOrder[i] !== b.sessionOrder[i]) return false;
  }
  const aKeys = Object.keys(a.groupOrder);
  const bKeys = Object.keys(b.groupOrder);
  if (aKeys.length !== bKeys.length) return false;
  for (const k of aKeys) {
    const la = a.groupOrder[k];
    const lb = b.groupOrder[k];
    if (!lb || !la || la.length !== lb.length) return false;
    for (let i = 0; i < la.length; i += 1) {
      if (la[i] !== lb[i]) return false;
    }
  }
  return true;
}

function syncSidebarOrderCache(state: WorkspaceState): void {
  const next: SidebarOrderSnapshot = {
    sessionOrder: state.layout.sidebarSessionOrder ?? [],
    groupOrder: state.layout.sidebarGroupOrder ?? {},
  };
  if (sidebarOrderSnapshotsEqual(sidebarOrderSnapshotCache, next)) {
    return;
  }
  sidebarOrderSnapshotCache = {
    sessionOrder: [...next.sessionOrder],
    groupOrder: Object.fromEntries(
      Object.entries(next.groupOrder).map(([k, v]) => [k, [...v]])
    ),
  };
  for (const cb of sidebarOrderListeners) {
    try {
      cb();
    } catch {
      // isolate subscriber errors
    }
  }
}

function buildBookmarkSnapshot(
  sessionId: string,
  view: SessionViewState
): SessionBookmarkSnapshot {
  const hasDraft =
    view.hasChatDraft ||
    view.chatDraft.trim().length > 0 ||
    view.peerChatDraft.trim().length > 0 ||
    Boolean(view.diffComposerDraft && view.diffComposerDraft.text.trim().length > 0);
  return {
    sessionId,
    lastLeftAt: view.lastLeftAt,
    lastVisitedAt: view.lastVisitedAt,
    lastSummary: view.lastSummary,
    summaryKind: view.summaryKind,
    hasDraft,
    diffCommentCount: view.diffComments.length,
    primaryTab: view.primaryTab,
    secondaryTab: view.secondaryTab,
    splitOpen: view.splitOpen,
    previewFilePath: view.previewFilePath,
    diffFilePath: view.diffFilePath,
    localhostUrl: view.localhostUrl,
  };
}

function bookmarkSnapshotsEqual(
  a: SessionBookmarkSnapshot | undefined,
  b: SessionBookmarkSnapshot
): boolean {
  if (!a) return false;
  return (
    a.sessionId === b.sessionId &&
    a.lastLeftAt === b.lastLeftAt &&
    a.lastVisitedAt === b.lastVisitedAt &&
    a.lastSummary === b.lastSummary &&
    a.summaryKind === b.summaryKind &&
    a.hasDraft === b.hasDraft &&
    a.diffCommentCount === b.diffCommentCount &&
    a.primaryTab === b.primaryTab &&
    a.secondaryTab === b.secondaryTab &&
    a.splitOpen === b.splitOpen &&
    a.previewFilePath === b.previewFilePath &&
    a.diffFilePath === b.diffFilePath &&
    a.localhostUrl === b.localhostUrl
  );
}

function notifySessionBookmarkListeners(sessionId: string): void {
  const set = bookmarkListeners.get(sessionId);
  if (!set || set.size === 0) return;
  for (const cb of set) {
    try {
      cb();
    } catch {
      // isolate subscriber errors
    }
  }
}

function syncBookmarkCacheForSession(
  sessionId: string,
  view: SessionViewState | undefined
): void {
  if (!view) {
    if (bookmarkSnapshotCache.delete(sessionId)) {
      notifySessionBookmarkListeners(sessionId);
    }
    return;
  }
  const next = buildBookmarkSnapshot(sessionId, view);
  const prev = bookmarkSnapshotCache.get(sessionId);
  if (!bookmarkSnapshotsEqual(prev, next)) {
    bookmarkSnapshotCache.set(sessionId, next);
    notifySessionBookmarkListeners(sessionId);
  }
}

function syncAllBookmarkCaches(state: WorkspaceState): void {
  const present = new Set<string>();
  for (const [id, view] of Object.entries(state.sessions)) {
    present.add(id);
    syncBookmarkCacheForSession(id, view);
  }
  for (const id of Array.from(bookmarkSnapshotCache.keys())) {
    if (!present.has(id)) {
      bookmarkSnapshotCache.delete(id);
      notifySessionBookmarkListeners(id);
    }
  }
  syncSidebarOrderCache(state);
  syncMutedSessionsCache(state);
  syncPeerChatReadSeqCache(state);
}

function resetCacheIfStorageSwapped(store: Storage | null): void {
  if (store !== cachedStorageRef) {
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    if (diskFlushTimer !== null) {
      clearTimeout(diskFlushTimer);
      diskFlushTimer = null;
    }
    cachedState = null;
    cachedStorageRef = store;
    lastWrittenRaw = null;
    hadPersistedLocalOnBoot = false;
    localDirty = false;
    diskDirty = false;
    lastMirroredDiskJson = null;
    bookmarkSnapshotCache.clear();
    sidebarOrderSnapshotCache = EMPTY_SIDEBAR_ORDER;
    mutedSessionsSnapshotCache = EMPTY_MUTED_SESSIONS;
    peerChatReadSeqSnapshotCache = EMPTY_PEER_CHAT_READ_SEQ;
  }
}

function clearFlushTimers(): void {
  if (localFlushTimer !== null) {
    clearTimeout(localFlushTimer);
    localFlushTimer = null;
  }
  if (diskFlushTimer !== null) {
    clearTimeout(diskFlushTimer);
    diskFlushTimer = null;
  }
}

/** Test utility to reset in-memory cache, pending timers, listeners, and disk saver. */
export function resetWorkspaceStateCacheForTests(): void {
  clearFlushTimers();
  cachedState = null;
  cachedStorageRef = null;
  lastWrittenRaw = null;
  hadPersistedLocalOnBoot = false;
  localDirty = false;
  diskDirty = false;
  diskMirrorSaver = null;
  lastMirroredDiskJson = null;
  bookmarkSnapshotCache.clear();
  bookmarkListeners.clear();
  sidebarOrderSnapshotCache = EMPTY_SIDEBAR_ORDER;
  sidebarOrderListeners.clear();
  mutedSessionsSnapshotCache = EMPTY_MUTED_SESSIONS;
  mutedSessionsListeners.clear();
  peerChatReadSeqSnapshotCache = EMPTY_PEER_CHAT_READ_SEQ;
  peerChatReadSeqListeners.clear();
}

function serializeCappedForDisk(state: WorkspaceState): string {
  let candidate = state;
  let json = JSON.stringify(candidate);
  // Fast path: 99.9% of states are well under 1 MiB.
  if (json.length <= MAX_DISK_RESUME_STATE_BYTES / 2) {
    return json;
  }
  const encoder = typeof TextEncoder !== "undefined" ? new TextEncoder() : null;
  const byteLen = (s: string) => (encoder ? encoder.encode(s).length : s.length * 2);
  let limit = Object.keys(candidate.sessions).length;
  while (byteLen(json) > MAX_DISK_RESUME_STATE_BYTES && limit > 1) {
    limit = Math.max(1, Math.floor(limit * 0.75));
    candidate = {
      ...candidate,
      sessions: pruneSessionViews(candidate.sessions, limit, candidate.selectedSessionId),
    };
    json = JSON.stringify(candidate);
  }
  return json;
}

function writeStateToStorage(state: WorkspaceState, store: Storage | null): void {
  if (!store) return;
  const json = JSON.stringify(state);
  try {
    store.setItem(WORKSPACE_STATE_STORAGE_KEY, json);
    if (store === cachedStorageRef) {
      lastWrittenRaw = json;
      hadPersistedLocalOnBoot = true;
    }
  } catch {
    // Ignore quota / private-browsing errors
  }
  syncLegacyKeys(state, store);
}

function flushDiskNow(): void {
  if (diskFlushTimer !== null) {
    clearTimeout(diskFlushTimer);
    diskFlushTimer = null;
  }
  if (!diskDirty || !diskMirrorSaver || !cachedState) return;
  diskDirty = false;
  const json = serializeCappedForDisk(cachedState);
  if (json === lastMirroredDiskJson) return;
  lastMirroredDiskJson = json;
  try {
    const res = diskMirrorSaver(json);
    if (res && typeof (res as Promise<void>).catch === "function") {
      void (res as Promise<void>).catch(() => {
        // Allow retry on next mutation if IPC failed transiently
        if (lastMirroredDiskJson === json) {
          lastMirroredDiskJson = null;
        }
      });
    }
  } catch {
    if (lastMirroredDiskJson === json) {
      lastMirroredDiskJson = null;
    }
  }
}

function scheduleDiskFlush(): void {
  diskDirty = true;
  if (!diskMirrorSaver) return;
  if (diskFlushTimer !== null) {
    clearTimeout(diskFlushTimer);
  }
  diskFlushTimer = setTimeout(() => {
    diskFlushTimer = null;
    flushDiskNow();
  }, DISK_MIRROR_DEBOUNCE_MS);
}

function flushLocalNow(storeOverride?: Storage | null): void {
  if (localFlushTimer !== null) {
    clearTimeout(localFlushTimer);
    localFlushTimer = null;
  }
  if (!localDirty || !cachedState) return;
  localDirty = false;
  const store = storeOverride !== undefined ? storeOverride : resolveStorage();
  writeStateToStorage(cachedState, store);
}

function scheduleLocalFlush(): void {
  localDirty = true;
  if (localFlushTimer !== null) {
    clearTimeout(localFlushTimer);
  }
  localFlushTimer = setTimeout(() => {
    localFlushTimer = null;
    flushLocalNow();
  }, LOCAL_STORAGE_DEBOUNCE_MS);
  scheduleDiskFlush();
}

/**
 * Register (or unregister with `null`) the Tauri disk mirror callback
 * (`(json) => gatoIpc.saveDesktopResumeState(json)`).
 */
export function registerWorkspaceDiskSaver(saver: DiskMirrorSaver | null): void {
  diskMirrorSaver = saver;
  if (saver && diskDirty && cachedState) {
    scheduleDiskFlush();
  } else if (!saver && diskFlushTimer !== null) {
    clearTimeout(diskFlushTimer);
    diskFlushTimer = null;
  }
}

/**
 * Immediately flush any pending debounced writes to `localStorage` and
 * (by default) to the registered Rust disk mirror. Call on session switch,
 * `visibilitychange:hidden`, and `beforeunload`/`pagehide`.
 */
export function flushWorkspaceState(opts?: {
  includeDisk?: boolean;
  storage?: Storage | null;
}): void {
  flushLocalNow(opts?.storage);
  if (opts?.includeDisk !== false) {
    flushDiskNow();
  }
}

function readLegacyWorkspaceState(storage: Storage): {
  state: WorkspaceState;
  hadLegacyData: boolean;
} {
  let hadLegacyData = false;
  const safeGet = (key: string): string | null => {
    try {
      const val = storage.getItem(key);
      if (val !== null) hadLegacyData = true;
      return val;
    } catch {
      return null;
    }
  };

  const selectedSessionId = sanitizeSessionId(safeGet(LEGACY_SELECTED_SESSION_KEY));
  const rawProfile = safeGet(LEGACY_SELECTED_PROFILE_KEY);
  const selectedProfile = rawProfile !== null ? sanitizeProfile(rawProfile) : "all";

  const rawWidth = safeGet(LEGACY_SIDEBAR_WIDTH_KEY);
  const sidebarWidth =
    rawWidth !== null ? clampSidebarWidth(Number(rawWidth)) : DEFAULT_SIDEBAR_WIDTH;
  const sidebarCollapsed = safeGet(LEGACY_SIDEBAR_COLLAPSED_KEY) === "true";

  const splitOpen = safeGet(LEGACY_SPLIT_OPEN_KEY) === "true";
  const rawRatio = safeGet(LEGACY_SPLIT_RATIO_KEY);
  const splitRatio = rawRatio !== null ? clampSplitRatio(rawRatio) : DEFAULT_SPLIT_RATIO;

  const sessions: Record<string, SessionViewState> = {};
  if (selectedSessionId && (splitOpen || splitRatio !== DEFAULT_SPLIT_RATIO)) {
    sessions[selectedSessionId] = createDefaultSessionViewState({
      splitOpen,
      splitRatio,
      updatedAt: Date.now(),
    });
  }

  return {
    hadLegacyData,
    state: {
      version: WORKSPACE_STATE_VERSION,
      chatDefaultMigrated: true,
      selectedSessionId,
      selectedProfile,
      layout: {
        sidebarWidth,
        sidebarCollapsed,
        chatDrawerOpen: false,
        chatDrawerWide: false,
      },
      defaultSplitOpen: splitOpen,
      defaultSplitRatio: splitRatio,
      sessions,
    },
  };
}

function syncLegacyKeys(state: WorkspaceState, storage: Storage): void {
  try {
    if (state.selectedSessionId) {
      storage.setItem(LEGACY_SELECTED_SESSION_KEY, state.selectedSessionId);
    } else {
      storage.removeItem(LEGACY_SELECTED_SESSION_KEY);
    }
    storage.setItem(LEGACY_SELECTED_PROFILE_KEY, state.selectedProfile);
    storage.setItem(LEGACY_SIDEBAR_WIDTH_KEY, String(state.layout.sidebarWidth));
    storage.setItem(LEGACY_SIDEBAR_COLLAPSED_KEY, String(state.layout.sidebarCollapsed));

    const activeView = state.selectedSessionId
      ? state.sessions[state.selectedSessionId]
      : undefined;
    const effectiveSplitOpen = activeView?.splitOpen ?? state.defaultSplitOpen;
    const effectiveSplitRatio = activeView?.splitRatio ?? state.defaultSplitRatio;

    storage.setItem(LEGACY_SPLIT_OPEN_KEY, String(effectiveSplitOpen));
    storage.setItem(LEGACY_SPLIT_RATIO_KEY, effectiveSplitRatio.toFixed(4));
  } catch {
    // Ignore storage quota or sandbox errors
  }
}

function loadUncachedFromStorage(store: Storage): {
  state: WorkspaceState;
  hadPersisted: boolean;
} {
  try {
    const raw = store.getItem(WORKSPACE_STATE_STORAGE_KEY);
    if (raw !== null) {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === "object") {
        const needsMigrationPersist =
          (parsed as Record<string, unknown>).chatDefaultMigrated !== true;
        const normalized = normalizeWorkspaceState(parsed);
        if (needsMigrationPersist) {
          writeStateToStorage(normalized, store);
        }
        return { state: normalized, hadPersisted: true };
      }
    }
  } catch {
    // Corrupt JSON in v1 key — recover from legacy keys if present, else defaults.
  }

  const { state, hadLegacyData } = readLegacyWorkspaceState(store);
  if (hadLegacyData) {
    writeStateToStorage(state, store);
  }
  return { state, hadPersisted: hadLegacyData };
}

function ensureCachedState(): WorkspaceState {
  const store = getDefaultStorage();
  resetCacheIfStorageSwapped(store);
  if (cachedState !== null) {
    return cachedState;
  }
  if (!store) {
    cachedState = createDefaultWorkspaceState();
    return cachedState;
  }
  const { state, hadPersisted } = loadUncachedFromStorage(store);
  cachedState = state;
  hadPersistedLocalOnBoot = hadPersisted;
  try {
    lastWrittenRaw = store.getItem(WORKSPACE_STATE_STORAGE_KEY);
  } catch {
    lastWrittenRaw = null;
  }
  syncAllBookmarkCaches(state);
  return state;
}

/**
 * Load persisted workspace state from `localStorage["gato.desktop.workspace-state.v1"]`,
 * migrating legacy keys and one-time Chat-default upgrades transparently on first load
 * and falling back safely on corrupt JSON.
 *
 * Uses the in-memory singleton cache when default storage hasn't been externally mutated.
 */
export function loadWorkspaceState(storage?: Storage | null): WorkspaceState {
  if (storage !== undefined) {
    if (!storage) return createDefaultWorkspaceState();
    const defaultStore = getDefaultStorage();
    if (storage === defaultStore) {
      resetCacheIfStorageSwapped(storage);
      let currentRaw: string | null = null;
      try {
        currentRaw = storage.getItem(WORKSPACE_STATE_STORAGE_KEY);
      } catch {
        currentRaw = null;
      }
      if (cachedState !== null && !localDirty && currentRaw === lastWrittenRaw) {
        return cachedState;
      }
      if (cachedState !== null && localDirty) {
        return cachedState;
      }
      const { state, hadPersisted } = loadUncachedFromStorage(storage);
      cachedState = state;
      hadPersistedLocalOnBoot = hadPersisted;
      try {
        lastWrittenRaw = storage.getItem(WORKSPACE_STATE_STORAGE_KEY);
      } catch {
        lastWrittenRaw = null;
      }
      syncAllBookmarkCaches(state);
      return state;
    }
    return loadUncachedFromStorage(storage).state;
  }

  const store = getDefaultStorage();
  if (!store) {
    return ensureCachedState();
  }
  resetCacheIfStorageSwapped(store);

  if (cachedState !== null) {
    if (localDirty) {
      return cachedState;
    }
    let currentRaw: string | null = null;
    try {
      currentRaw = store.getItem(WORKSPACE_STATE_STORAGE_KEY);
    } catch {
      currentRaw = null;
    }
    if (currentRaw === lastWrittenRaw) {
      return cachedState;
    }
  }

  const { state, hadPersisted } = loadUncachedFromStorage(store);
  cachedState = state;
  hadPersistedLocalOnBoot = hadPersisted;
  try {
    lastWrittenRaw = store.getItem(WORKSPACE_STATE_STORAGE_KEY);
  } catch {
    lastWrittenRaw = null;
  }
  syncAllBookmarkCaches(state);
  return state;
}

/** Return the in-memory workspace state snapshot without triggering storage reads. */
export function getWorkspaceStateSnapshot(): WorkspaceState {
  return ensureCachedState();
}

/**
 * Normalize, prune (LRU max 120), and persist `state` to v1 storage while
 * syncing legacy keys. Always stamps `chatDefaultMigrated: true` so explicit
 * user choices (including switching to Raw PTY `"agent"`) are preserved.
 */
export function saveWorkspaceState(
  state: WorkspaceState,
  storage?: Storage | null
): WorkspaceState {
  const normalized = normalizeWorkspaceState({
    ...state,
    chatDefaultMigrated: true,
  });
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const store = resolveStorage(storage);

  if (useSingleton) {
    resetCacheIfStorageSwapped(store);
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    localDirty = false;
    cachedState = normalized;
    syncAllBookmarkCaches(normalized);
  }

  writeStateToStorage(normalized, store);

  if (useSingleton) {
    scheduleDiskFlush();
  }
  return normalized;
}

// ============================================================================
// Pure + Cached Per-Session View Accessors & Mutators
// ============================================================================

function getSessionViewFromState(
  state: WorkspaceState,
  sessionId: string | null | undefined
): SessionViewState {
  const id = sanitizeSessionId(sessionId);
  if (id && state.sessions[id]) {
    return state.sessions[id]!;
  }
  return createDefaultSessionViewState({
    splitOpen: state.defaultSplitOpen,
    splitRatio: state.defaultSplitRatio,
  });
}

/**
 * Return the persisted view state for `sessionId`, or clean defaults when the
 * session has not yet been visited.
 *
 * Supports both `getSessionViewState(sessionId)` (reads in-memory singleton cache)
 * and `getSessionViewState(state, sessionId)` (pure lookup on an explicit state).
 */
export function getSessionViewState(
  sessionId: string | null | undefined
): SessionViewState;
export function getSessionViewState(
  state: WorkspaceState,
  sessionId: string | null | undefined
): SessionViewState;
export function getSessionViewState(
  stateOrSessionId: WorkspaceState | string | null | undefined,
  maybeSessionId?: string | null | undefined
): SessionViewState {
  if (
    arguments.length >= 2 ||
    (stateOrSessionId !== null && typeof stateOrSessionId === "object")
  ) {
    return getSessionViewFromState(
      stateOrSessionId as WorkspaceState,
      maybeSessionId
    );
  }
  return getSessionViewFromState(
    ensureCachedState(),
    stateOrSessionId as string | null | undefined
  );
}

function applySessionViewPatch(
  state: WorkspaceState,
  sessionId: string,
  patch: SessionViewPatch,
  nowMs: number = Date.now()
): WorkspaceState {
  const id = sanitizeSessionId(sessionId);
  if (!id) return state;

  const existing = getSessionViewFromState(state, id);

  // Merge `terminalScrollByKind` per pane kind instead of wiping sibling kinds.
  const mergedTerminalScroll =
    patch.terminalScrollByKind !== undefined
      ? {
          ...existing.terminalScrollByKind,
          ...patch.terminalScrollByKind,
        }
      : existing.terminalScrollByKind;

  // Keep `chatDraft` and `hasChatDraft` consistent when only one is supplied.
  let nextChatDraft =
    patch.chatDraft !== undefined ? patch.chatDraft : existing.chatDraft;
  let nextHasChatDraft =
    patch.hasChatDraft !== undefined
      ? patch.hasChatDraft
      : patch.chatDraft !== undefined
        ? patch.chatDraft.trim().length > 0
        : existing.hasChatDraft;
  if (patch.hasChatDraft === false && patch.chatDraft === undefined) {
    nextChatDraft = "";
  }
  if (nextChatDraft.trim().length > 0) {
    nextHasChatDraft = true;
  }

  const nextView: SessionViewState = normalizeSessionViewState(
    {
      ...existing,
      ...patch,
      terminalScrollByKind: mergedTerminalScroll,
      chatDraft: nextChatDraft,
      hasChatDraft: nextHasChatDraft,
      updatedAt: Math.max(nowMs, existing.updatedAt + 1),
    },
    state.defaultSplitRatio
  );

  const nextSessions = pruneSessionViews(
    {
      ...state.sessions,
      [id]: nextView,
    },
    MAX_SAVED_SESSION_VIEWS,
    [state.selectedSessionId, id]
  );

  return {
    ...state,
    defaultSplitOpen:
      patch.splitOpen !== undefined ? nextView.splitOpen : state.defaultSplitOpen,
    defaultSplitRatio:
      patch.splitRatio !== undefined ? nextView.splitRatio : state.defaultSplitRatio,
    sessions: nextSessions,
  };
}

function isHighFrequencyOnlyPatch(patch: SessionViewPatch): boolean {
  const keys = Object.keys(patch).filter(
    (k) => (patch as Record<string, unknown>)[k] !== undefined
  );
  if (keys.length === 0) return true;
  return keys.every((k) => HIGH_FREQUENCY_PATCH_KEYS.has(k));
}

function commitCachedSessionPatch(
  sessionId: string,
  patch: SessionViewPatch,
  opts?: UpdateSessionViewOptions
): { state: WorkspaceState; view: SessionViewState } {
  const nowMs = opts?.nowMs ?? Date.now();
  const explicitStorage = opts?.storage;
  const defaultStore = getDefaultStorage();
  const useSingleton =
    explicitStorage === undefined || explicitStorage === defaultStore;

  if (!useSingleton) {
    const current = loadWorkspaceState(explicitStorage);
    const next = applySessionViewPatch(current, sessionId, patch, nowMs);
    const saved = saveWorkspaceState(next, explicitStorage);
    return { state: saved, view: getSessionViewFromState(saved, sessionId) };
  }

  const current = ensureCachedState();
  const next = applySessionViewPatch(current, sessionId, patch, nowMs);
  cachedState = next;

  const cleanId = sanitizeSessionId(sessionId);
  if (cleanId) {
    syncBookmarkCacheForSession(cleanId, next.sessions[cleanId]);
  }
  // If LRU evicted an older entry, notify its listeners too.
  if (Object.keys(current.sessions).length >= MAX_SAVED_SESSION_VIEWS) {
    syncAllBookmarkCaches(next);
  }

  const shouldFlushImmediate =
    opts?.immediate !== undefined
      ? opts.immediate
      : !isHighFrequencyOnlyPatch(patch);

  if (shouldFlushImmediate) {
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    localDirty = false;
    writeStateToStorage(next, defaultStore);
    scheduleDiskFlush();
  } else {
    scheduleLocalFlush();
  }

  return { state: next, view: getSessionViewFromState(next, sessionId) };
}

/**
 * Update a session's view/resume state.
 *
 * Supports TWO overloads:
 * 1. Store mutator (for Wave 2 panes):
 *    `updateSessionViewState(sessionId, patch, opts?: { immediate?: boolean }) -> SessionViewState`
 *    Updates the in-memory singleton cache in O(1), debounces scroll/draft writes
 *    (350ms local / 1200ms disk) unless `immediate: true` or structural fields changed,
 *    and notifies sidebar bookmark subscribers ONLY if sidebar-visible fields changed.
 * 2. Pure immutable reducer (legacy/tests):
 *    `updateSessionViewState(state, sessionId, patch, nowMs?) -> WorkspaceState`
 */
export function updateSessionViewState(
  sessionId: string,
  patch: SessionViewPatch,
  opts?: UpdateSessionViewOptions
): SessionViewState;
export function updateSessionViewState(
  state: WorkspaceState,
  sessionId: string,
  patch: SessionViewPatch,
  nowMs?: number
): WorkspaceState;
export function updateSessionViewState(
  stateOrSessionId: WorkspaceState | string,
  sessionIdOrPatch: string | SessionViewPatch,
  patchOrOpts?: SessionViewPatch | UpdateSessionViewOptions,
  nowMs?: number
): SessionViewState | WorkspaceState {
  if (typeof stateOrSessionId === "string") {
    return commitCachedSessionPatch(
      stateOrSessionId,
      sessionIdOrPatch as SessionViewPatch,
      patchOrOpts as UpdateSessionViewOptions | undefined
    ).view;
  }
  return applySessionViewPatch(
    stateOrSessionId,
    sessionIdOrPatch as string,
    patchOrOpts as SessionViewPatch,
    nowMs
  );
}

/** Load/cache -> patch one session's view state -> save (supports legacy `(id, patch, storage, nowMs)` and options object). */
export function patchSessionViewState(
  sessionId: string,
  patch: SessionViewPatch,
  storageOrOpts?: Storage | null | UpdateSessionViewOptions,
  nowMs?: number
): WorkspaceState {
  if (
    storageOrOpts &&
    typeof storageOrOpts === "object" &&
    !("getItem" in storageOrOpts)
  ) {
    const opts = storageOrOpts as UpdateSessionViewOptions;
    return commitCachedSessionPatch(sessionId, patch, {
      ...opts,
      nowMs: nowMs ?? opts.nowMs,
    }).state;
  }

  return commitCachedSessionPatch(sessionId, patch, {
    storage: storageOrOpts as Storage | null | undefined,
    nowMs,
  }).state;
}

// ============================================================================
// Session Visit/Leave Stamping, Disk Reconciliation & Stale Pruning
// ============================================================================

/**
 * Record an active session switch `prevSessionId -> nextSessionId`:
 * - Stamps `lastLeftAt = now` on `prevSessionId` (when distinct from `nextSessionId`)
 * - Stamps `lastVisitedAt = now` on `nextSessionId` and updates `selectedSessionId`
 * - Flushes synchronously to `localStorage` and schedules Rust disk mirror.
 */
export function markSessionTransition(
  prevSessionId: string | null,
  nextSessionId: string | null,
  nowMs: number = Date.now(),
  storage?: Storage | null
): WorkspaceState {
  const prevId = sanitizeSessionId(prevSessionId);
  const nextId = sanitizeSessionId(nextSessionId);
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;

  let state = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  let mutated = false;

  if (prevId && prevId !== nextId) {
    const existingPrev = getSessionViewFromState(state, prevId);
    const updatedPrev = normalizeSessionViewState(
      {
        ...existingPrev,
        lastLeftAt: Math.max(nowMs, existingPrev.lastLeftAt),
        updatedAt: Math.max(nowMs, existingPrev.updatedAt + 1),
      },
      state.defaultSplitRatio
    );
    state = {
      ...state,
      sessions: {
        ...state.sessions,
        [prevId]: updatedPrev,
      },
    };
    mutated = true;
  }

  if (nextId) {
    const existingNext = getSessionViewFromState(state, nextId);
    const updatedNext = normalizeSessionViewState(
      {
        ...existingNext,
        lastVisitedAt: Math.max(nowMs, existingNext.lastVisitedAt),
        updatedAt: Math.max(nowMs, existingNext.updatedAt + 1),
      },
      state.defaultSplitRatio
    );
    state = {
      ...state,
      selectedSessionId: nextId,
      sessions: {
        ...state.sessions,
        [nextId]: updatedNext,
      },
    };
    mutated = true;
  }

  if (!mutated) {
    return state;
  }

  state = {
    ...state,
    sessions: pruneSessionViews(state.sessions, MAX_SAVED_SESSION_VIEWS, [
      prevId,
      nextId,
      state.selectedSessionId,
    ]),
  };

  if (useSingleton) {
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    localDirty = false;
    cachedState = state;
    if (prevId) syncBookmarkCacheForSession(prevId, state.sessions[prevId]);
    if (nextId) syncBookmarkCacheForSession(nextId, state.sessions[nextId]);
    if (Object.keys(state.sessions).length >= MAX_SAVED_SESSION_VIEWS) {
      syncAllBookmarkCaches(state);
    }
    writeStateToStorage(state, defaultStore);
    scheduleDiskFlush();
    return state;
  }

  return saveWorkspaceState(state, storage);
}

/**
 * Stamp `lastLeftAt = now` on the currently active session and immediately flush
 * BOTH `localStorage` and the Rust disk mirror (used on `visibilitychange:hidden`,
 * `beforeunload`, and `pagehide`).
 */
export function markSessionLeft(
  sessionId: string | null,
  nowMs: number = Date.now(),
  storage?: Storage | null
): WorkspaceState {
  const cleanId = sanitizeSessionId(sessionId);
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;

  let state = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  if (cleanId) {
    const existing = getSessionViewFromState(state, cleanId);
    const updated = normalizeSessionViewState(
      {
        ...existing,
        lastLeftAt: Math.max(nowMs, existing.lastLeftAt),
        updatedAt: Math.max(nowMs, existing.updatedAt + 1),
      },
      state.defaultSplitRatio
    );
    state = {
      ...state,
      sessions: pruneSessionViews(
        {
          ...state.sessions,
          [cleanId]: updated,
        },
        MAX_SAVED_SESSION_VIEWS,
        [state.selectedSessionId, cleanId]
      ),
    };
    if (useSingleton) {
      cachedState = state;
      localDirty = true;
      diskDirty = true;
      syncBookmarkCacheForSession(cleanId, updated);
    }
  }

  if (useSingleton) {
    flushWorkspaceState({ includeDisk: true, storage: defaultStore });
    return cachedState ?? state;
  }

  return saveWorkspaceState(state, storage);
}

/**
 * Merge persisted disk mirror (`<app_dir>/desktop-state/resume-state.json`)
 * into local workspace state on cold boot using newest-wins per session
 * (`max(updatedAt, lastLeftAt, lastVisitedAt)`).
 */
export function reconcileWorkspaceStateWithDisk(
  diskJson: string | null | undefined,
  storage?: Storage | null
): WorkspaceState {
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const local = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);

  if (!diskJson || typeof diskJson !== "string") {
    return local;
  }
  const trimmed = diskJson.trim();
  if (!trimmed || trimmed.length > MAX_DISK_RESUME_STATE_BYTES) {
    return local;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return local;
  }
  if (!parsed || typeof parsed !== "object") {
    return local;
  }

  const disk = normalizeWorkspaceState(parsed);
  const mergedSessions: Record<string, SessionViewState> = {};
  const allIds = new Set([
    ...Object.keys(local.sessions),
    ...Object.keys(disk.sessions),
  ]);

  for (const id of allIds) {
    const l = local.sessions[id];
    const d = disk.sessions[id];
    if (l && !d) {
      mergedSessions[id] = l;
    } else if (d && !l) {
      mergedSessions[id] = d;
    } else if (l && d) {
      const lScore = sessionRecencyScore(l);
      const dScore = sessionRecencyScore(d);
      const winner = dScore > lScore ? d : l;
      const other = dScore > lScore ? l : d;
      mergedSessions[id] = {
        ...winner,
        lastLeftAt: Math.max(winner.lastLeftAt, other.lastLeftAt),
        lastVisitedAt: Math.max(winner.lastVisitedAt, other.lastVisitedAt),
      };
    }
  }

  const localIsFreshEmpty =
    !hadPersistedLocalOnBoot &&
    local.selectedSessionId === null &&
    Object.keys(local.sessions).length === 0;

  const selectedSessionId = local.selectedSessionId ?? disk.selectedSessionId;
  const selectedProfile =
    localIsFreshEmpty || (local.selectedProfile === "all" && Object.keys(local.sessions).length === 0)
      ? disk.selectedProfile
      : local.selectedProfile;
  const mergedGroupOrder: Record<string, string[]> = {
    ...(disk.layout.sidebarGroupOrder ?? {}),
    ...(local.layout.sidebarGroupOrder ?? {}),
  };
  const mergedSessionOrder =
    (local.layout.sidebarSessionOrder?.length ?? 0) > 0
      ? local.layout.sidebarSessionOrder
      : (disk.layout.sidebarSessionOrder ?? []);
  const mergedMutedSessions = Array.from(
    new Set([
      ...(disk.layout.mutedSessions ?? []),
      ...(local.layout.mutedSessions ?? []),
    ])
  );
  const mergedPeerChatReadSeq: Record<string, number> = {
    ...(disk.layout.peerChatReadSeqByChannel ?? {}),
  };
  for (const [ch, seq] of Object.entries(
    local.layout.peerChatReadSeqByChannel ?? {}
  )) {
    mergedPeerChatReadSeq[ch] = Math.max(mergedPeerChatReadSeq[ch] ?? 0, seq);
  }
  const layout: GlobalLayoutState = localIsFreshEmpty
    ? { ...disk.layout }
    : {
        ...local.layout,
        chatDrawerWide: local.layout.chatDrawerWide ?? disk.layout.chatDrawerWide ?? false,
        sidebarSessionOrder: mergedSessionOrder,
        sidebarGroupOrder: mergedGroupOrder,
        ...(mergedMutedSessions.length > 0
          ? { mutedSessions: mergedMutedSessions }
          : {}),
        ...(Object.keys(mergedPeerChatReadSeq).length > 0
          ? { peerChatReadSeqByChannel: mergedPeerChatReadSeq }
          : {}),
      };

  const merged = normalizeWorkspaceState({
    version: WORKSPACE_STATE_VERSION,
    chatDefaultMigrated: true,
    selectedSessionId,
    selectedProfile,
    layout,
    defaultSplitOpen: localIsFreshEmpty ? disk.defaultSplitOpen : local.defaultSplitOpen,
    defaultSplitRatio: localIsFreshEmpty ? disk.defaultSplitRatio : local.defaultSplitRatio,
    sessions: pruneSessionViews(
      mergedSessions,
      MAX_SAVED_SESSION_VIEWS,
      selectedSessionId
    ),
  });

  if (useSingleton) {
    cachedState = merged;
    localDirty = false;
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    writeStateToStorage(merged, defaultStore);
    syncAllBookmarkCaches(merged);

    // Avoid echoing back to disk if merged state matches disk JSON identically.
    const mergedJson = serializeCappedForDisk(merged);
    if (mergedJson === JSON.stringify(disk)) {
      lastMirroredDiskJson = mergedJson;
    } else {
      scheduleDiskFlush();
    }
    return merged;
  }

  return saveWorkspaceState(merged, storage);
}

/**
 * Prune saved view entries for sessions permanently removed from the live daemon
 * (`listSessions("all")`). No-op if `liveSessionIds` is empty (guards against
 * transient daemon outages or cold-boot race conditions). Never prunes
 * `activeSessionId` or `state.selectedSessionId`.
 */
export function pruneStaleSessionViews(
  liveSessionIds: ReadonlySet<string>,
  activeSessionId: string | null,
  storage?: Storage | null
): WorkspaceState {
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);

  if (liveSessionIds.size === 0) {
    return current;
  }

  const protectedActive = sanitizeSessionId(activeSessionId);
  let removedAny = false;
  const nextSessions: Record<string, SessionViewState> = {};

  for (const [id, view] of Object.entries(current.sessions)) {
    if (
      liveSessionIds.has(id) ||
      id === protectedActive ||
      id === current.selectedSessionId
    ) {
      nextSessions[id] = view;
    } else {
      removedAny = true;
    }
  }

  const prevOrder = current.layout.sidebarSessionOrder ?? [];
  const nextOrder = prevOrder.filter(
    (id) =>
      liveSessionIds.has(id) ||
      id === protectedActive ||
      id === current.selectedSessionId
  );
  const prunedOrder = nextOrder.length !== prevOrder.length;

  const prevMuted = current.layout.mutedSessions ?? [];
  const nextMuted = prevMuted.filter(
    (id) =>
      liveSessionIds.has(id) ||
      id === protectedActive ||
      id === current.selectedSessionId
  );
  const prunedMuted = nextMuted.length !== prevMuted.length;

  const prevReadSeq = current.layout.peerChatReadSeqByChannel ?? {};
  let prunedReadSeq = false;
  const nextReadSeq: Record<string, number> = {};
  for (const [channelKey, seq] of Object.entries(prevReadSeq)) {
    if (channelKey.startsWith("dm:")) {
      const peerId = channelKey.slice(3);
      if (
        liveSessionIds.has(peerId) ||
        peerId === protectedActive ||
        peerId === current.selectedSessionId
      ) {
        nextReadSeq[channelKey] = seq;
      } else {
        prunedReadSeq = true;
      }
    } else {
      nextReadSeq[channelKey] = seq;
    }
  }

  if (!removedAny && !prunedOrder && !prunedMuted && !prunedReadSeq) {
    return current;
  }

  const nextLayout: GlobalLayoutState = { ...current.layout };
  if (prunedOrder) {
    if (nextOrder.length > 0) nextLayout.sidebarSessionOrder = nextOrder;
    else delete nextLayout.sidebarSessionOrder;
  }
  if (prunedMuted) {
    if (nextMuted.length > 0) nextLayout.mutedSessions = nextMuted;
    else delete nextLayout.mutedSessions;
  }
  if (prunedReadSeq) {
    if (Object.keys(nextReadSeq).length > 0) {
      nextLayout.peerChatReadSeqByChannel = nextReadSeq;
    } else {
      delete nextLayout.peerChatReadSeqByChannel;
    }
  }

  const next: WorkspaceState = {
    ...current,
    layout:
      prunedOrder || prunedMuted || prunedReadSeq ? nextLayout : current.layout,
    sessions: nextSessions,
  };

  if (useSingleton) {
    cachedState = next;
    localDirty = false;
    if (localFlushTimer !== null) {
      clearTimeout(localFlushTimer);
      localFlushTimer = null;
    }
    writeStateToStorage(next, defaultStore);
    syncAllBookmarkCaches(next);
    scheduleDiskFlush();
    return next;
  }

  return saveWorkspaceState(next, storage);
}

// ============================================================================
// Per-Session Bookmark External Store (for 0-lag Sidebar Cards)
// ============================================================================

/**
 * Return a referentially stable `SessionBookmarkSnapshot` for `sessionId`
 * (or `null` if the session has no saved view record yet). Designed for
 * `useSyncExternalStore(cb => subscribeSessionBookmark(id, cb), () => getSessionBookmarkSnapshot(id))`.
 */
export function getSessionBookmarkSnapshot(
  sessionId: string | null | undefined
): SessionBookmarkSnapshot | null {
  const id = sanitizeSessionId(sessionId);
  if (!id) return null;
  const state = ensureCachedState();
  const view = state.sessions[id];
  if (!view) return null;
  const cached = bookmarkSnapshotCache.get(id);
  if (cached) return cached;
  const snap = buildBookmarkSnapshot(id, view);
  bookmarkSnapshotCache.set(id, snap);
  return snap;
}

/**
 * Subscribe to sidebar-visible bookmark changes for ONE `sessionId`.
 * Only fires when `lastLeftAt`, `lastSummary`, `summaryKind`, `hasDraft`,
 * `diffCommentCount`, or primary/split targets actually change — scroll ticks
 * and intermediate typing never trigger notifications.
 */
export function subscribeSessionBookmark(
  sessionId: string | null | undefined,
  listener: () => void
): () => void {
  const id = sanitizeSessionId(sessionId);
  if (!id) return () => {};
  let set = bookmarkListeners.get(id);
  if (!set) {
    set = new Set();
    bookmarkListeners.set(id, set);
  }
  set.add(listener);
  return () => {
    const existing = bookmarkListeners.get(id);
    if (!existing) return;
    existing.delete(listener);
    if (existing.size === 0) {
      bookmarkListeners.delete(id);
    }
  };
}

/** Read current custom sidebar drag order (sessions + groups) for `useSyncExternalStore`. */
export function getSidebarOrderSnapshot(): SidebarOrderSnapshot {
  ensureCachedState();
  return sidebarOrderSnapshotCache;
}

/** Subscribe to sidebar custom drag order changes (fires only when order actually changes). */
export function subscribeSidebarOrder(listener: () => void): () => void {
  sidebarOrderListeners.add(listener);
  return () => {
    sidebarOrderListeners.delete(listener);
  };
}

/** Read current set of muted session IDs for `useSyncExternalStore`. */
export function getMutedSessionsSnapshot(): ReadonlySet<string> {
  ensureCachedState();
  return mutedSessionsSnapshotCache;
}

/** Subscribe to per-session notification mute changes. */
export function subscribeMutedSessions(listener: () => void): () => void {
  mutedSessionsListeners.add(listener);
  return () => {
    mutedSessionsListeners.delete(listener);
  };
}

/** Check whether a session is muted from notification sounds. */
export function isSessionMuted(sessionId: string | null | undefined): boolean {
  const id = sanitizeSessionId(sessionId);
  if (!id) return false;
  return getMutedSessionsSnapshot().has(id);
}

/** Set mute status for a single session and persist immediately. */
export function setSessionMuted(
  sessionId: string,
  muted: boolean,
  storage?: Storage | null
): WorkspaceState {
  const id = sanitizeSessionId(sessionId);
  if (!id) return ensureCachedState();
  const current = ensureCachedState();
  const prev = current.layout.mutedSessions ?? [];
  const has = prev.includes(id);
  if (muted === has) return current;
  const nextMuted = muted ? [...prev, id] : prev.filter((sid) => sid !== id);
  return patchGlobalLayout({ mutedSessions: nextMuted }, storage);
}

/** Toggle mute status for a single session, returning the new muted boolean. */
export function toggleSessionMuted(
  sessionId: string,
  storage?: Storage | null
): boolean {
  const next = !isSessionMuted(sessionId);
  setSessionMuted(sessionId, next, storage);
  return next;
}

/** Read referentially stable peer-chat read cursors map for `useSyncExternalStore`. */
export function getPeerChatReadSeqMap(): Readonly<Record<string, number>> {
  ensureCachedState();
  return peerChatReadSeqSnapshotCache;
}

/** Subscribe to peer-chat human read cursor updates. */
export function subscribePeerChatReadSeq(listener: () => void): () => void {
  peerChatReadSeqListeners.add(listener);
  return () => {
    peerChatReadSeqListeners.delete(listener);
  };
}

/** Return the highest peer-chat message seq read by the human for `channelKey` (0 if unread). */
export function getPeerChatReadSeq(
  channelKey: string,
  storage?: Storage | null
): number {
  const key = sanitizePeerChatChannelKey(channelKey);
  if (!key) return 0;
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const state = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  return state.layout.peerChatReadSeqByChannel?.[key] ?? 0;
}

/**
 * Monotonically advance the human read cursor for a peer-chat channel (`"all"`,
 * `"dm:<peerId>"`, `"group:<name>"`) and persist immediately.
 */
export function markPeerChatChannelRead(
  channelKey: string,
  seq: number,
  storage?: Storage | null
): WorkspaceState {
  const key = sanitizePeerChatChannelKey(channelKey);
  const cleanSeq = Number.isFinite(seq) ? Math.floor(seq) : 0;
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  if (!key || cleanSeq <= 0) return current;
  const prevMap = current.layout.peerChatReadSeqByChannel ?? {};
  const prevSeq = prevMap[key] ?? 0;
  if (cleanSeq <= prevSeq) return current;
  return patchGlobalLayout(
    {
      peerChatReadSeqByChannel: {
        ...prevMap,
        [key]: cleanSeq,
      },
    },
    storage
  );
}

/**
 * Pure helper: reorder `draggedId` relative to `targetId` (`"before"` / `"after"`)
 * inside `visibleIds`, while preserving relative positions of any off-screen /
 * other-group / other-profile IDs already stored in `existingOrder`.
 */
export function reorderStringList(
  visibleIds: readonly string[],
  draggedId: string,
  targetId: string,
  position: "before" | "after",
  existingOrder: readonly string[] = []
): string[] {
  if (!draggedId || !targetId || draggedId === targetId) {
    return existingOrder.length > 0 ? [...existingOrder] : [...visibleIds];
  }
  const visible = visibleIds.filter((id, idx) => Boolean(id) && visibleIds.indexOf(id) === idx);
  if (!visible.includes(draggedId) || !visible.includes(targetId)) {
    return existingOrder.length > 0 ? [...existingOrder] : visible;
  }

  const withoutDragged = visible.filter((id) => id !== draggedId);
  const targetIdx = withoutDragged.indexOf(targetId);
  const insertAt = position === "before" ? targetIdx : targetIdx + 1;
  const nextVisible = [
    ...withoutDragged.slice(0, insertAt),
    draggedId,
    ...withoutDragged.slice(insertAt),
  ];

  const visibleSet = new Set(nextVisible);
  const merged: string[] = [];
  let visibleCursor = 0;
  for (const id of existingOrder) {
    if (visibleSet.has(id)) {
      if (visibleCursor < nextVisible.length) {
        merged.push(nextVisible[visibleCursor]!);
        visibleCursor += 1;
      }
    } else if (!merged.includes(id)) {
      merged.push(id);
    }
  }
  while (visibleCursor < nextVisible.length) {
    const id = nextVisible[visibleCursor]!;
    if (!merged.includes(id)) {
      merged.push(id);
    }
    visibleCursor += 1;
  }
  return merged;
}

/** Persist custom sidebar session drag order immediately (localStorage + Rust disk mirror). */
export function setSidebarSessionOrder(
  order: readonly string[],
  storage?: Storage | null
): WorkspaceState {
  const clean = sanitizeOrderList(order, MAX_SIDEBAR_SESSION_ORDER);
  return patchGlobalLayout({ sidebarSessionOrder: clean }, storage);
}

/** Persist custom sidebar group drag order for one group mode immediately. */
export function setSidebarGroupOrder(
  groupMode: string,
  order: readonly string[],
  storage?: Storage | null
): WorkspaceState {
  if (!ALLOWED_GROUP_ORDER_MODES.has(groupMode)) {
    return ensureCachedState();
  }
  const current = ensureCachedState();
  const clean = sanitizeOrderList(order, MAX_SIDEBAR_GROUP_ORDER_PER_MODE);
  return patchGlobalLayout(
    {
      sidebarGroupOrder: {
        ...(current.layout.sidebarGroupOrder ?? {}),
        [groupMode]: clean,
      },
    },
    storage
  );
}

// ============================================================================
// Global Layout & Selection Persistence
// ============================================================================

/** Read current global layout from the in-memory workspace cache. */
export function getGlobalLayoutState(): GlobalLayoutState {
  return ensureCachedState().layout;
}

/** Immutably patch global layout fields (`sidebarWidth`, `sidebarCollapsed`, `chatDrawerOpen`, `chatDrawerWide`, sidebar orders). */
export function updateGlobalLayout(
  state: WorkspaceState,
  patch: GlobalLayoutPatch
): WorkspaceState {
  const nextSessionOrder =
    patch.sidebarSessionOrder !== undefined
      ? sanitizeOrderList(patch.sidebarSessionOrder, MAX_SIDEBAR_SESSION_ORDER)
      : (state.layout.sidebarSessionOrder ?? []);
  const nextGroupOrder =
    patch.sidebarGroupOrder !== undefined
      ? sanitizeSidebarGroupOrderMap(patch.sidebarGroupOrder)
      : (state.layout.sidebarGroupOrder ?? {});
  const nextMutedSessions =
    patch.mutedSessions !== undefined
      ? sanitizeOrderList(patch.mutedSessions, MAX_SIDEBAR_SESSION_ORDER)
      : (state.layout.mutedSessions ?? []);
  const nextPeerChatReadSeq =
    patch.peerChatReadSeqByChannel !== undefined
      ? sanitizePeerChatReadSeqMap(patch.peerChatReadSeqByChannel)
      : (state.layout.peerChatReadSeqByChannel ?? {});

  return {
    ...state,
    layout: {
      sidebarWidth:
        patch.sidebarWidth !== undefined
          ? clampSidebarWidth(patch.sidebarWidth)
          : state.layout.sidebarWidth,
      sidebarCollapsed:
        patch.sidebarCollapsed !== undefined
          ? Boolean(patch.sidebarCollapsed)
          : state.layout.sidebarCollapsed,
      chatDrawerOpen:
        patch.chatDrawerOpen !== undefined
          ? Boolean(patch.chatDrawerOpen)
          : state.layout.chatDrawerOpen,
      chatDrawerWide:
        patch.chatDrawerWide !== undefined
          ? Boolean(patch.chatDrawerWide)
          : Boolean(state.layout.chatDrawerWide),
      ...(nextSessionOrder.length > 0 ? { sidebarSessionOrder: nextSessionOrder } : {}),
      ...(Object.keys(nextGroupOrder).length > 0
        ? { sidebarGroupOrder: nextGroupOrder }
        : {}),
      ...(nextMutedSessions.length > 0 ? { mutedSessions: nextMutedSessions } : {}),
      ...(Object.keys(nextPeerChatReadSeq).length > 0
        ? { peerChatReadSeqByChannel: nextPeerChatReadSeq }
        : {}),
    },
  };
}

/** Load/cache -> patch global layout -> save. */
export function patchGlobalLayout(
  patch: GlobalLayoutPatch,
  storage?: Storage | null
): WorkspaceState {
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  const next = updateGlobalLayout(current, patch);
  return saveWorkspaceState(next, storage);
}

/**
 * Persist `selectedSessionId` safely.
 *
 * By default (`allowClear: false`), passing `null` is a no-op so initial empty
 * hydration or transient daemon restarts NEVER wipe a previously saved
 * `selectedSessionId`. Pass `{ allowClear: true }` only on explicit deletion of
 * the final remaining session.
 */
export function persistSelectedSessionId(
  sessionId: string | null,
  options?: { allowClear?: boolean },
  storage?: Storage | null
): WorkspaceState {
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  const cleanId = sanitizeSessionId(sessionId);
  if (cleanId === null && !options?.allowClear) {
    return current;
  }
  if (current.selectedSessionId === cleanId) {
    return current;
  }
  return saveWorkspaceState(
    {
      ...current,
      selectedSessionId: cleanId,
    },
    storage
  );
}

/** Persist `selectedProfile` into v1 storage and legacy key. */
export function persistSelectedProfile(
  profile: string,
  storage?: Storage | null
): WorkspaceState {
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  const cleanProfile = sanitizeProfile(profile);
  if (current.selectedProfile === cleanProfile) {
    return current;
  }
  return saveWorkspaceState(
    {
      ...current,
      selectedProfile: cleanProfile,
    },
    storage
  );
}

/**
 * Remove a permanently deleted session's saved view record (and clear
 * `selectedSessionId` only if it pointed to the deleted session).
 */
export function removeSessionViewState(
  sessionId: string,
  storage?: Storage | null
): WorkspaceState {
  const id = sanitizeSessionId(sessionId);
  const defaultStore = getDefaultStorage();
  const useSingleton = storage === undefined || storage === defaultStore;
  const current = useSingleton ? ensureCachedState() : loadWorkspaceState(storage);
  if (!id) return current;

  const hadEntry = id in current.sessions;
  const wasSelected = current.selectedSessionId === id;
  const prevOrder = current.layout.sidebarSessionOrder ?? [];
  const inOrder = prevOrder.includes(id);
  const prevMuted = current.layout.mutedSessions ?? [];
  const inMuted = prevMuted.includes(id);
  const dmKey = `dm:${id}`;
  const prevReadSeq = current.layout.peerChatReadSeqByChannel ?? {};
  const inReadSeq = dmKey in prevReadSeq;
  if (!hadEntry && !wasSelected && !inOrder && !inMuted && !inReadSeq) {
    return current;
  }

  const nextSessions = { ...current.sessions };
  delete nextSessions[id];

  const nextLayout: GlobalLayoutState = { ...current.layout };
  if (inOrder) {
    const nextOrder = prevOrder.filter((sid) => sid !== id);
    if (nextOrder.length > 0) nextLayout.sidebarSessionOrder = nextOrder;
    else delete nextLayout.sidebarSessionOrder;
  }
  if (inMuted) {
    const nextMuted = prevMuted.filter((sid) => sid !== id);
    if (nextMuted.length > 0) nextLayout.mutedSessions = nextMuted;
    else delete nextLayout.mutedSessions;
  }
  if (inReadSeq) {
    const nextReadSeq = { ...prevReadSeq };
    delete nextReadSeq[dmKey];
    if (Object.keys(nextReadSeq).length > 0) {
      nextLayout.peerChatReadSeqByChannel = nextReadSeq;
    } else {
      delete nextLayout.peerChatReadSeqByChannel;
    }
  }

  return saveWorkspaceState(
    {
      ...current,
      selectedSessionId: wasSelected ? null : current.selectedSessionId,
      layout: inOrder || inMuted || inReadSeq ? nextLayout : current.layout,
      sessions: nextSessions,
    },
    storage
  );
}

export interface HydratedSelectionResult {
  nextId: string | null;
  /** True only when `nextId` changed to a real fallback session that should be persisted. */
  shouldPersist: boolean;
}

/**
 * Hydration-safe session selection reconciliation.
 *
 * Guarantees:
 * 1. During initial empty-session hydration (`sessions.length === 0`), NEVER
 *    overwrites `persistedId` (`shouldPersist: false`).
 * 2. When sessions arrive, prefers `currentId` if still present, then
 *    `persistedId` if present (even if Stopped/Idle/Archived), so restarts always
 *    land on the exact previous session.
 * 3. Only falls back to the first live session (or `sessions[0]`) when the
 *    previously selected session genuinely no longer exists in a non-empty list.
 */
export function resolveHydratedSelectedSessionId(params: {
  currentId: string | null;
  persistedId: string | null;
  sessions: ReadonlyArray<{
    id: string;
    trashed_at?: string | null;
    archived_at?: string | null;
  }>;
}): HydratedSelectionResult {
  const { currentId, persistedId, sessions } = params;

  if (sessions.length === 0) {
    return {
      nextId: currentId ?? persistedId,
      shouldPersist: false,
    };
  }

  if (currentId && sessions.some((s) => s.id === currentId)) {
    return { nextId: currentId, shouldPersist: false };
  }

  if (persistedId && sessions.some((s) => s.id === persistedId)) {
    return { nextId: persistedId, shouldPersist: false };
  }

  const firstLive = sessions.find((s) => !s.trashed_at && !s.archived_at);
  const fallbackId = firstLive?.id ?? sessions[0]?.id ?? null;
  return {
    nextId: fallbackId,
    shouldPersist: fallbackId !== null,
  };
}
