/**
 * GPU-accelerated WebGL `xterm.js` terminal pane with a DOM-preserved warm LRU
 * pool (capacity 8) for 0ms session/pane switching, live theme synchronization,
 * font zoom (`Cmd/Ctrl +`, `-`, `0`), zero-overhead localhost dev-server port
 * detection, and Orca-style drag-and-drop image/file injection.
 */

import React, {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import type { WebglAddon } from "@xterm/addon-webgl";
import {
  AlertCircle,
  Check,
  Copy,
  FileDiff,
  Folder,
  GitBranch,
  Image as ImageIcon,
  Play,
  Radio,
  RefreshCw,
  RotateCcw,
  Terminal as TerminalIcon,
  Upload,
} from "lucide-react";
import {
  gatoIpc,
  type GatoSession,
  type PtyEvent,
  type PtyPaneKind,
  type SyncLazygitThemePayload,
  type ThemePalette,
} from "../lib/ipc";
import {
  GATO_RESET_TERMINAL_EVENT,
  GATO_STAGE_DROPPED_FILES_EVENT,
  RESET_TERMINAL_SEQUENCE,
  extractStagedPathFromPasteResult,
  formatCompactCwd,
  getNativeDragHoverSnapshot,
  isBlockedRemoteSshSession,
  parseOsc133Event,
  parseOsc7501Status,
  parseOsc7Cwd,
  parseOsc9Progress,
  subscribeNativeDragHover,
  type Osc7501Status,
  type Osc9ProgressState,
  type ResetTerminalDetail,
  type StageDroppedFilesDetail,
} from "../lib/chatAttachments";
import {
  buildTerminalFontStack,
  clampTerminalFontSize,
  DEFAULT_TERMINAL_FONT_SIZE,
  FONT_FACE_LOADED_EVENT,
  type DesktopFontSettings,
} from "../lib/fonts";
import { classifyVimNavShortcut } from "../lib/vimNavigation";
import { useFontSettings } from "../hooks/useFontSettings";
import { themeToXterm } from "../lib/theme";
import type { NotifyFn } from "../lib/uiTypes";
import { getSessionViewState, updateSessionViewState } from "../lib/workspaceState";

const MAX_WARM_SLOTS = 8;
const MAX_DETECTED_PORTS_PER_SLOT = 6;
const HIDDEN_WRITE_FLUSH_MS = 100;
const WRITE_BURST_FLUSH_BYTES = 256 * 1024;
const CONNECTING_SPINNER_DELAY_MS = 180;

/** Resolve a Retina-crisp, Light-weight-capable monospace stack for the current platform. */
export function resolveTerminalFontFamily(
  isMac: boolean,
  customFontFamily = ""
): string {
  return buildTerminalFontStack(customFontFamily, isMac);
}

// eslint-disable-next-line no-control-regex
const ANSI_ESCAPE_RE = /\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])/g;
const LOCALHOST_URL_RE = /https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})/gi;

/** Tracks which TerminalPane mount currently owns a live backend channel for a slotKey. */
const activeSlotOwners = new Map<string, symbol>();

let webglAddonCtorPromise: Promise<typeof WebglAddon | null> | null = null;
function loadWebglAddonCtor(): Promise<typeof WebglAddon | null> {
  if (!webglAddonCtorPromise) {
    webglAddonCtorPromise = import("@xterm/addon-webgl")
      .then((mod) => mod.WebglAddon)
      .catch(() => null);
  }
  return webglAddonCtorPromise;
}

export const LAZYGIT_NOT_INSTALLED_SENTINEL = "GATO_LG_NOT_INSTALLED";
export const LAZYGIT_NOT_GIT_REPO_SENTINEL = "GATO_LG_NOT_GIT_REPO";

export type LazygitExitKind = "not-installed" | "not-git-repo" | "closed";

/** Normalize a terminal tab index to a non-negative integer (defaults to 0). */
export function normalizeTerminalIndex(terminalIndex?: number): number {
  if (
    typeof terminalIndex === "number" &&
    Number.isFinite(terminalIndex) &&
    terminalIndex > 0
  ) {
    return Math.floor(terminalIndex);
  }
  return 0;
}

/** Build the canonical warm-slot key for `(sessionId, paneKind, terminalIndex)`. */
export function buildTerminalSlotKey(
  sessionId: string,
  paneKind: PtyPaneKind,
  terminalIndex = 0
): string {
  return `${sessionId}:${paneKind}:${normalizeTerminalIndex(terminalIndex)}`;
}

/** Build the `sync_lazygit_theme` IPC payload from Gato's active `ThemePalette`. */
export function buildLazygitThemePayload(
  theme: ThemePalette,
  fontFamily?: string
): SyncLazygitThemePayload {
  const nerdFont =
    !fontFamily ||
    /nerd|symbols|jetbrains|fira|hack|meslo|caskaydia|iosevka|maple|victor|mono/i.test(
      fontFamily
    );
  return {
    accent: theme.accent,
    border: theme.border,
    waiting: theme.waiting,
    selection: theme.selection,
    sessionSelection: theme.session_selection,
    diffDelete: theme.diff_delete,
    isLight: theme.appearance === "light",
    nerdFont,
  };
}

/** Classify Lazygit exit output/reason into missing binary, non-git repo, or clean close. */
export function classifyLazygitExit(
  outputTail: string,
  reason?: string | null
): LazygitExitKind {
  const combined = `${outputTail}\n${reason ?? ""}`;
  if (
    combined.includes(LAZYGIT_NOT_INSTALLED_SENTINEL) ||
    /lazygit.*(?:not found|not installed|no such file)|cannot find.*lazygit/i.test(
      combined
    )
  ) {
    return "not-installed";
  }
  if (
    combined.includes(LAZYGIT_NOT_GIT_REPO_SENTINEL) ||
    /not a git repository/i.test(combined)
  ) {
    return "not-git-repo";
  }
  return "closed";
}

function hasBlockingModalOpen(): boolean {
  if (typeof document === "undefined") return false;
  return Boolean(
    document.querySelector('[role="dialog"], [aria-modal="true"]')
  );
}

export interface PendingTerminalCommand {
  id: number;
  text: string;
}

export interface TerminalPaneProps {
  session: GatoSession;
  paneKind: PtyPaneKind;
  theme: ThemePalette;
  /** Optional multi-terminal tab index (0-based; defaults to 0). */
  terminalIndex?: number;
  /** Optional callback to switch Diff stage to Patch view from Lazygit overlays. */
  lazygitFallbackToPatch?: () => void;
  /** Optional nonce that cleanly restarts the active slot when incremented. */
  restartNonce?: number;
  /** Optional callback invoked when the terminal canvas receives focus/click. */
  onFocus?: () => void;
  /** Platform flag so macOS Ctrl+* terminal control keys never collide with Cmd+* app shortcuts. */
  isMac?: boolean;
  /** Whether this pane is the currently active/visible focus target. */
  isActive?: boolean;
  /** Fires once per newly detected localhost port emitted in terminal output. */
  onPortDetected?: (sessionId: string, port: number) => void;
  /** Toast notification callback. */
  onNotify?: NotifyFn;
  /** Notify parent when a stopped session was started from the pane overlay. */
  onRefreshSessions?: () => void;
  /** Optional command queued by `▶ Run` or `@path` insert to write once attached. */
  pendingCommand?: PendingTerminalCommand | null;
  onPendingCommandConsumed?: (id: number) => void;
  /** Optional override to force displaying the Local Echo toggle pill. */
  showLocalEchoToggle?: boolean;
}

interface SlotOscState {
  cwd: string | null;
  lastExitCode: number | null;
  progress: Osc9ProgressState | null;
  agentStatus: Osc7501Status | null;
}

type SlotConnectionState = "connecting" | "connected" | "paused" | "exited" | "error";

interface WarmSlotMeta {
  slotKey: string;
  sessionId: string;
  paneKind: PtyPaneKind;
  terminalIndex: number;
  title: string;
  workingDir: string;
  tool: string;
  yoloMode: boolean;
  sshHost: string | null;
  sshRemoteTmux: boolean;
  profile: string;
  lastUsed: number;
}

interface LiveSlotRuntime {
  runtimeId: symbol;
  slotKey: string;
  sessionId: string;
  paneKind: PtyPaneKind;
  terminalIndex: number;
  ptyKey: string | null;
  term: Terminal;
  fitAddon: FitAddon;
  webglAddon: WebglAddon | null;
  webglLoading: boolean;
  webglDesired: boolean;
  container: HTMLDivElement;
  resizeObserver: ResizeObserver;
  resizeTimer: number | null;
  resizeBurstScroll: TerminalScrollSnapshot | null;
  resizeBurstResetTimer: number | null;
  postResizePinUntilMs: number;
  scrollAtBottom: boolean;
  scrollLinesFromBottom: number;
  hasPendingRestoredScroll: boolean;
  isRestoringScroll: boolean;
  needsFitOnShow: boolean;
  pendingFocusAfterFit: boolean;
  scrollSyncRafId: number | null;
  scrollReleaseRafId: number | null;
  cleanupListeners: () => void;
  pendingChunks: Uint8Array[];
  pendingBytes: number;
  flushRafId: number | null;
  flushTimerId: number | null;
  decoder: TextDecoder;
  detectedPorts: Set<number>;
  connected: boolean;
  attaching: boolean;
  resuming: boolean;
  hasRenderedFirstChunk: boolean;
  hasTerminalOutput: boolean;
  pausedSnapshotLoaded: boolean;
  stale: boolean;
  lastCols: number;
  lastRows: number;
  localEchoCount: number;
  writeInFlight: boolean;
  writeQueue: string[];
  lazygitTailText: string;
  disposed: boolean;
}

function upsertWarmSlot(
  prev: WarmSlotMeta[],
  updatedMeta: WarmSlotMeta,
  activeSlotKey: string
): WarmSlotMeta[] {
  const idx = prev.findIndex((s) => s.slotKey === activeSlotKey);
  if (idx >= 0) {
    const cur = prev[idx];
    if (
      cur.title === updatedMeta.title &&
      cur.workingDir === updatedMeta.workingDir &&
      cur.tool === updatedMeta.tool &&
      cur.yoloMode === updatedMeta.yoloMode &&
      cur.sshHost === updatedMeta.sshHost &&
      cur.sshRemoteTmux === updatedMeta.sshRemoteTmux &&
      cur.profile === updatedMeta.profile
    ) {
      cur.lastUsed = updatedMeta.lastUsed;
      return prev;
    }
    const copy = [...prev];
    copy[idx] = updatedMeta;
    return copy;
  }
  const next = [...prev, updatedMeta];
  if (next.length > MAX_WARM_SLOTS) {
    let evictIdx = -1;
    let oldest = Number.POSITIVE_INFINITY;
    for (let i = 0; i < next.length; i += 1) {
      if (next[i].slotKey === activeSlotKey) continue;
      if (next[i].lastUsed < oldest) {
        oldest = next[i].lastUsed;
        evictIdx = i;
      }
    }
    if (evictIdx >= 0) {
      next.splice(evictIdx, 1);
    }
  }
  return next;
}

interface SlotStatusInfo {
  state: SlotConnectionState;
  detail?: string;
  savedAtMs?: number | null;
  hasSnapshot?: boolean;
  lazygitExitKind?: LazygitExitKind;
}

/** Format a snapshot's `saved_at_ms` epoch timestamp into a calm relative label. */
export function formatRelativeSavedTime(
  savedAtMs: number | null | undefined,
  nowMs: number = Date.now()
): string {
  if (!savedAtMs || !Number.isFinite(savedAtMs) || savedAtMs <= 0) {
    return "";
  }
  const diffSec = Math.max(0, Math.floor((nowMs - savedAtMs) / 1000));
  if (diffSec < 45) return "just now";
  if (diffSec < 3600) return `${Math.max(1, Math.round(diffSec / 60))}m ago`;
  if (diffSec < 86_400) return `${Math.round(diffSec / 3600)}h ago`;
  if (diffSec < 86_400 * 7) return `${Math.round(diffSec / 86_400)}d ago`;
  try {
    return new Date(savedAtMs).toLocaleDateString(undefined, {
      month: "short",
      day: "numeric",
    });
  } catch {
    return "";
  }
}

/**
 * Guard the `Enter`-to-resume shortcut so typing in search inputs, modals, or
 * clicking buttons never accidentally triggers a resume, while pressing `Enter`
 * anywhere on the stage or inside xterm's helper textarea resumes cleanly.
 */
export function isResumeEnterShortcutTarget(target: EventTarget | null): boolean {
  if (!target || typeof HTMLElement === "undefined") return true;
  if (!(target instanceof HTMLElement)) return true;
  if (target.closest('[role="dialog"]')) return false;
  if (target.classList.contains("xterm-helper-textarea")) return true;
  const tag = target.tagName.toLowerCase();
  if (
    tag === "input" ||
    tag === "textarea" ||
    tag === "select" ||
    tag === "button" ||
    tag === "a" ||
    target.isContentEditable
  ) {
    return false;
  }
  return true;
}

/** Format any Tauri IPC / JS rejection into a readable single-line message. */
export function formatAttachError(err: unknown): string {
  if (typeof err === "string") {
    const trimmed = err.trim();
    return trimmed || "Unexpected terminal attach error";
  }
  if (err instanceof Error) {
    return err.message.trim() || "Unexpected terminal attach error";
  }
  if (err && typeof err === "object") {
    const obj = err as Record<string, unknown>;
    if (typeof obj.message === "string" && obj.message.trim()) {
      return obj.message.trim();
    }
    if (typeof obj.error === "string" && obj.error.trim()) {
      return obj.error.trim();
    }
    try {
      const serialized = JSON.stringify(err);
      if (serialized && serialized !== "{}") return serialized;
    } catch {
      // fall through
    }
  }
  const fallback = String(err ?? "").trim();
  return fallback && fallback !== "[object Object]"
    ? fallback
    : "Unexpected terminal attach error";
}

function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    ("__TAURI_INTERNALS__" in window || "__TAURI__" in window)
  );
}

const uint8FromBase64 = (
  Uint8Array as unknown as { fromBase64?: (b64: string) => Uint8Array }
).fromBase64;

function decodeBase64ToBytes(b64: string): Uint8Array {
  if (typeof uint8FromBase64 === "function") {
    return uint8FromBase64(b64);
  }
  const binary = window.atob(b64);
  const len = binary.length;
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

export type TerminalShortcutAction =
  | "zoom-in"
  | "zoom-out"
  | "zoom-reset"
  | "passthrough"
  | null;

/**
 * Match App.tsx's exact platform modifier guard so macOS `Ctrl+P/N/B/Y/\` and
 * `Ctrl+-` reach the terminal/readline/tmux cleanly while `Cmd+*` (macOS) /
 * `Ctrl+*` (Linux) handle zoom & app-level shortcuts and Vim `Ctrl+H/J/K/L`
 * navigation bubbles out to switch panes and sessions cleanly.
 */
export function classifyTerminalShortcut(
  ev: {
    type: string;
    key: string;
    code?: string;
    metaKey: boolean;
    ctrlKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
    isComposing?: boolean;
  },
  isMac: boolean
): TerminalShortcutAction {
  if (ev.type !== "keydown") return null;
  if (classifyVimNavShortcut(ev, isMac) !== null) {
    return "passthrough";
  }
  const k = ev.key.toLowerCase();
  // Global Ctrl+G toggles Lazygit on both macOS and Linux/Windows (including inside Lazygit/Raw PTY).
  if (ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey && k === "g") {
    return "passthrough";
  }
  const mod = isMac
    ? ev.metaKey && !ev.ctrlKey && !ev.altKey
    : ev.ctrlKey && !ev.metaKey && !ev.altKey;
  if (!mod) return null;

  if (k === "=" || k === "+") return "zoom-in";
  if (k === "-") return "zoom-out";
  if (k === "0") return "zoom-reset";

  if (
    k === "k" ||
    k === "p" ||
    ev.key === "\\" ||
    k === "n" ||
    k === "y" ||
    (!ev.shiftKey && k === "b") ||
    (!ev.shiftKey && k === ",") ||
    (ev.shiftKey && k === "u")
  ) {
    return "passthrough";
  }
  return null;
}

export interface TerminalScrollSnapshot {
  atBottom: boolean;
  linesFromBottom: number;
}

/**
 * Snapshot whether an xterm.js instance is pinned at the bottom of scrollback
 * or scrolled up `linesFromBottom` lines above `baseY`.
 */
export function captureTerminalScrollState(
  term: { buffer?: { active?: { baseY?: number; viewportY?: number } } } | null | undefined
): TerminalScrollSnapshot {
  const buf = term?.buffer?.active;
  if (!buf) {
    return { atBottom: true, linesFromBottom: 0 };
  }
  const baseY = Math.max(0, buf.baseY ?? 0);
  const viewportY = Math.max(0, buf.viewportY ?? 0);
  if (baseY === 0 || viewportY >= baseY - 1) {
    return { atBottom: true, linesFromBottom: 0 };
  }
  return {
    atBottom: false,
    linesFromBottom: Math.max(0, baseY - viewportY),
  };
}

/**
 * Restore an xterm.js instance's scroll position after `fit()`, renderer swap,
 * or WebKit visibility restore (`Chat -> Agent`), also syncing `.xterm-viewport`
 * if WebKit reset DOM `scrollTop` to `0` while hidden or reflowing.
 */
export function applyTerminalScrollState(
  term: {
    buffer?: { active?: { baseY?: number; viewportY?: number } };
    scrollToBottom?: () => void;
    scrollToLine?: (line: number) => void;
  },
  container: HTMLElement | null | undefined,
  state: TerminalScrollSnapshot
): void {
  const buf = term.buffer?.active;
  const baseY = Math.max(0, buf?.baseY ?? 0);
  const vp = container?.querySelector(".xterm-viewport") as HTMLElement | null;

  if (state.atBottom || baseY === 0) {
    if (typeof term.scrollToBottom === "function") {
      term.scrollToBottom();
    }
    if (vp && vp.scrollHeight > vp.clientHeight) {
      const maxTop = vp.scrollHeight - vp.clientHeight;
      if (vp.scrollTop < maxTop - 2) {
        vp.scrollTop = vp.scrollHeight;
      }
    }
    return;
  }

  const targetLine = Math.max(0, Math.min(baseY, baseY - Math.max(0, state.linesFromBottom)));
  if (typeof term.scrollToLine === "function") {
    term.scrollToLine(targetLine);
  }
  if (vp && vp.scrollHeight > vp.clientHeight && baseY > 0) {
    const maxTop = Math.max(0, vp.scrollHeight - vp.clientHeight);
    const expectedTop = Math.round((targetLine / baseY) * maxTop);
    if (Math.abs(vp.scrollTop - expectedTop) > 8) {
      vp.scrollTop = expectedTop;
    }
  }
}

/** Coalesce queued PTY output byte chunks into a single contiguous Uint8Array. */
export function concatUint8Arrays(
  chunks: readonly Uint8Array[],
  totalBytes?: number
): Uint8Array {
  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0]!;
  let len = totalBytes;
  if (len === undefined) {
    len = 0;
    for (let i = 0; i < chunks.length; i += 1) {
      len += chunks[i]!.length;
    }
  }
  const merged = new Uint8Array(len);
  let offset = 0;
  for (let i = 0; i < chunks.length; i += 1) {
    const chunk = chunks[i]!;
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return merged;
}

function shellQuote(value: string): string {
  if (/^[a-zA-Z0-9._/@:+-]+$/.test(value)) {
    return value;
  }
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function scanChunkForLocalhostPorts(
  bytes: Uint8Array,
  decoder: TextDecoder,
  seen: Set<number>,
  onDetected: (port: number) => void
): void {
  if (seen.size >= MAX_DETECTED_PORTS_PER_SLOT || bytes.length < 12) return;

  // Fast byte-level pre-filter: URL must contain literal `://` (0x3a, 0x2f, 0x2f)
  let hasSchemeSep = false;
  for (let i = 0; i + 2 < bytes.length; i += 1) {
    if (bytes[i] === 0x3a && bytes[i + 1] === 0x2f && bytes[i + 2] === 0x2f) {
      hasSchemeSep = true;
      break;
    }
  }
  if (!hasSchemeSep) return;

  // Stateless decode (no `{ stream: true }`) so skipped chunks never corrupt UTF-8 state
  const decoded = decoder.decode(bytes);
  const lower = decoded.toLowerCase();
  if (
    !lower.includes("localhost") &&
    !lower.includes("127.0.0.1") &&
    !lower.includes("0.0.0.0")
  ) {
    return;
  }

  const clean = decoded.replace(ANSI_ESCAPE_RE, "");
  LOCALHOST_URL_RE.lastIndex = 0;
  let match: RegExpExecArray | null = LOCALHOST_URL_RE.exec(clean);
  while (match !== null) {
    const port = Number.parseInt(match[1], 10);
    if (
      Number.isFinite(port) &&
      ((port >= 1024 && port <= 65535) || port === 80 || port === 443) &&
      !seen.has(port)
    ) {
      seen.add(port);
      onDetected(port);
      if (seen.size >= MAX_DETECTED_PORTS_PER_SLOT) break;
    }
    match = LOCALHOST_URL_RE.exec(clean);
  }
}

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("Failed to read dropped image"));
    reader.onload = () => {
      const res = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = res.indexOf(",");
      resolve(commaIdx >= 0 ? res.slice(commaIdx + 1) : res);
    };
    reader.readAsDataURL(file);
  });
}

function extractDroppedFilePath(file: File): string {
  const withPath = file as File & { path?: string };
  if (typeof withPath.path === "string" && withPath.path.trim().length > 0) {
    return withPath.path;
  }
  return file.name;
}

export const TerminalPane: React.FC<TerminalPaneProps> = memo(({
  session,
  paneKind,
  theme,
  terminalIndex = 0,
  lazygitFallbackToPatch,
  restartNonce,
  onFocus,
  isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform),
  isActive = true,
  onPortDetected,
  onNotify,
  onRefreshSessions,
  pendingCommand,
  onPendingCommandConsumed,
  showLocalEchoToggle,
}) => {
  const normalizedTerminalIndex = normalizeTerminalIndex(terminalIndex);
  const activeSlotKey = buildTerminalSlotKey(
    session.id,
    paneKind,
    normalizedTerminalIndex
  );
  const prevSessionStatusRef = useRef<{ slotKey: string; status: string }>({
    slotKey: activeSlotKey,
    status: session.status,
  });

  const currentSlotMeta: WarmSlotMeta = useMemo(
    () => ({
      slotKey: activeSlotKey,
      sessionId: session.id,
      paneKind,
      terminalIndex: normalizedTerminalIndex,
      title: session.title,
      workingDir: session.project_path,
      tool: session.tool,
      yoloMode: session.yolo_mode,
      sshHost: session.ssh_host,
      sshRemoteTmux: session.ssh_remote_tmux,
      profile: session.profile,
      lastUsed: Date.now(),
    }),
    [
      activeSlotKey,
      session.id,
      paneKind,
      normalizedTerminalIndex,
      session.title,
      session.project_path,
      session.tool,
      session.yolo_mode,
      session.ssh_host,
      session.ssh_remote_tmux,
      session.profile,
    ]
  );

  const [warmSlots, setWarmSlots] = useState<WarmSlotMeta[]>(() => [
    currentSlotMeta,
  ]);

  // Adjust warmSlots during render when switching to a cold slot so React mounts
  // its container <div> and fires `ptyAttach` on the VERY FIRST commit (zero extra paint cycle).
  if (!warmSlots.some((s) => s.slotKey === activeSlotKey)) {
    setWarmSlots((prev) => upsertWarmSlot(prev, currentSlotMeta, activeSlotKey));
  }

  const { settings: fontSettings, updateSettings: updateFontSettings } =
    useFontSettings();
  const [slotStatuses, setSlotStatuses] = useState<Record<string, SlotStatusInfo>>({});
  const [slotOscStates, setSlotOscStates] = useState<Record<string, SlotOscState>>({});
  const [localEchoEnabled, setLocalEchoEnabled] = useState(false);
  const [showConnectingOverlay, setShowConnectingOverlay] = useState(false);
  const [zoomToast, setZoomToast] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);
  const [copiedInstallCmd, setCopiedInstallCmd] = useState(false);
  const copiedInstallTimerRef = useRef<number | null>(null);
  const prevRestartNonceRef = useRef<number | undefined>(restartNonce);
  const onFocusRef = useRef(onFocus);
  onFocusRef.current = onFocus;

  const localEchoEnabledRef = useRef(localEchoEnabled);
  localEchoEnabledRef.current = localEchoEnabled;
  const lastExitToastAtRef = useRef<number>(0);

  const nativeDragHover = useSyncExternalStore(
    subscribeNativeDragHover,
    getNativeDragHoverSnapshot,
    getNativeDragHoverSnapshot,
  );
  const isNativeTerminalDropActive =
    nativeDragHover.active &&
    nativeDragHover.target === "terminal" &&
    nativeDragHover.sessionId === session.id;
  const showTerminalDropOverlay = dragActive || isNativeTerminalDropActive;
  const isSshTerminal = Boolean(session.ssh_host || session.remote_machine_host);

  const updateSlotOsc = useCallback(
    (slotKey: string, updater: (prev: SlotOscState) => SlotOscState) => {
      setSlotOscStates((prev) => {
        const cur: SlotOscState = prev[slotKey] ?? {
          cwd: null,
          lastExitCode: null,
          progress: null,
          agentStatus: null,
        };
        const next = updater(cur);
        if (
          next.cwd === cur.cwd &&
          next.lastExitCode === cur.lastExitCode &&
          next.progress?.state === cur.progress?.state &&
          next.progress?.percent === cur.progress?.percent &&
          next.agentStatus?.state === cur.agentStatus?.state &&
          next.agentStatus?.blocked === cur.agentStatus?.blocked &&
          next.agentStatus?.msg === cur.agentStatus?.msg
        ) {
          return prev;
        }
        return { ...prev, [slotKey]: next };
      });
    },
    [],
  );

  const runtimesRef = useRef<Map<string, LiveSlotRuntime>>(new Map());
  const containerNodesRef = useRef<Map<string, HTMLDivElement>>(new Map());
  const themeRef = useRef<ThemePalette>(theme);
  const fontSettingsRef = useRef<DesktopFontSettings>(fontSettings);
  const activeSlotKeyRef = useRef<string>(activeSlotKey);
  const isMacRef = useRef<boolean>(isMac);
  const isActiveRef = useRef<boolean>(isActive);
  const onPortDetectedRef = useRef(onPortDetected);
  const onNotifyRef = useRef(onNotify);
  const sessionToolRef = useRef(session.tool);
  const sessionStatusRef = useRef(session.status);
  const sessionArchivedRef = useRef(Boolean(session.archived_at));
  const slotStatusesRef = useRef(slotStatuses);
  const zoomTimerRef = useRef<number | null>(null);
  const dragDepthRef = useRef(0);

  themeRef.current = theme;
  fontSettingsRef.current = fontSettings;
  activeSlotKeyRef.current = activeSlotKey;
  isMacRef.current = isMac;
  isActiveRef.current = isActive;
  onPortDetectedRef.current = onPortDetected;
  onNotifyRef.current = onNotify;
  sessionToolRef.current = session.tool;
  sessionStatusRef.current = session.status;
  sessionArchivedRef.current = Boolean(session.archived_at);
  slotStatusesRef.current = slotStatuses;

  const setSlotStatus = useCallback((slotKey: string, info: SlotStatusInfo) => {
    setSlotStatuses((prev) => {
      const existing = prev[slotKey];
      if (
        existing &&
        existing.state === info.state &&
        existing.detail === info.detail &&
        existing.savedAtMs === info.savedAtMs &&
        existing.hasSnapshot === info.hasSnapshot &&
        existing.lazygitExitKind === info.lazygitExitKind
      ) {
        return prev;
      }
      return { ...prev, [slotKey]: info };
    });
  }, []);

  /**
   * Zero-latency FIFO PTY input serializer: dispatches immediately when idle
   * (zero microtask delay) and queues + coalesces bursty keystrokes/pastes/SGR
   * mouse events while a write IPC call is already in flight.
   */
  const enqueuePtyInput = useCallback((rt: LiveSlotRuntime, data: string) => {
    if (rt.disposed || !rt.connected || !rt.ptyKey || !data) return;
    if (rt.writeInFlight) {
      rt.writeQueue.push(data);
      return;
    }
    const dispatchNext = (chunk: string) => {
      const ptyKey = rt.ptyKey;
      if (rt.disposed || !rt.connected || !ptyKey) {
        rt.writeInFlight = false;
        rt.writeQueue.length = 0;
        return;
      }
      rt.writeInFlight = true;
      void gatoIpc
        .ptyWrite(ptyKey, chunk)
        .catch(() => {
          // handled via exited event if disconnected
        })
        .finally(() => {
          if (rt.disposed || !rt.connected || rt.ptyKey !== ptyKey) {
            rt.writeInFlight = false;
            rt.writeQueue.length = 0;
            return;
          }
          if (rt.writeQueue.length > 0) {
            const nextChunk = rt.writeQueue.join("");
            rt.writeQueue.length = 0;
            dispatchNext(nextChunk);
          } else {
            rt.writeInFlight = false;
          }
        });
    };
    dispatchNext(data);
  }, []);

  const flashZoomPill = useCallback((size: number) => {
    const pct = Math.round((size / DEFAULT_TERMINAL_FONT_SIZE) * 100);
    setZoomToast(`${pct}% · ${size}px`);
    if (zoomTimerRef.current !== null) {
      window.clearTimeout(zoomTimerRef.current);
    }
    zoomTimerRef.current = window.setTimeout(() => {
      setZoomToast(null);
      zoomTimerRef.current = null;
    }, 1250);
  }, []);

  const adjustFontSize = useCallback(
    (updater: (prev: number) => number) => {
      const next = updateFontSettings((prev) => ({
        terminalFontSize: clampTerminalFontSize(updater(prev.terminalFontSize)),
      }));
      flashZoomPill(next.terminalFontSize);
    },
    [flashZoomPill, updateFontSettings]
  );

  // Pre-warm WebGL addon chunk once on mount so the GPU renderer attaches without import lag
  useEffect(() => {
    void loadWebglAddonCtor();
  }, []);

  // Keep existing warm slot metadata & LRU timestamp synchronized on prop updates
  useEffect(() => {
    setWarmSlots((prev) => upsertWarmSlot(prev, currentSlotMeta, activeSlotKey));
  }, [activeSlotKey, currentSlotMeta]);

  const detachSlotWebgl = useCallback((rt: LiveSlotRuntime) => {
    rt.webglDesired = false;
    if (rt.webglAddon) {
      const prevRestoring = rt.isRestoringScroll;
      rt.isRestoringScroll = true;
      try {
        rt.webglAddon.dispose();
      } catch {
        // ignore
      } finally {
        rt.isRestoringScroll = prevRestoring;
      }
      rt.webglAddon = null;
    }
  }, []);

  const ensureSlotWebgl = useCallback((rt: LiveSlotRuntime) => {
    rt.webglDesired = true;
    if (rt.disposed || rt.webglAddon || rt.webglLoading) return;
    rt.webglLoading = true;
    void loadWebglAddonCtor().then((Ctor) => {
      rt.webglLoading = false;
      if (
        !Ctor ||
        rt.disposed ||
        !rt.webglDesired ||
        rt.webglAddon ||
        !isActiveRef.current ||
        activeSlotKeyRef.current !== rt.slotKey
      ) {
        return;
      }
      const savedScroll: TerminalScrollSnapshot =
        rt.resizeBurstScroll ?? {
          atBottom: rt.scrollAtBottom,
          linesFromBottom: rt.scrollLinesFromBottom,
        };
      const prevRestoring = rt.isRestoringScroll;
      rt.isRestoringScroll = true;
      try {
        const addon = new Ctor();
        addon.onContextLoss(() => {
          try {
            addon.dispose();
          } catch {
            // ignore
          }
          if (rt.webglAddon === addon) {
            rt.webglAddon = null;
          }
        });
        rt.term.loadAddon(addon);
        rt.webglAddon = addon;
        if (rt.term.rows > 0) {
          rt.term.refresh(0, rt.term.rows - 1);
        }
        applyTerminalScrollState(rt.term, rt.container, savedScroll);
        window.requestAnimationFrame(() => {
          if (!rt.disposed && isActiveRef.current && activeSlotKeyRef.current === rt.slotKey) {
            applyTerminalScrollState(rt.term, rt.container, savedScroll);
          }
          if (!rt.disposed && !prevRestoring && rt.scrollSyncRafId === null) {
            rt.isRestoringScroll = false;
          }
        });
      } catch {
        rt.webglAddon = null;
        rt.isRestoringScroll = prevRestoring;
      }
    });
  }, []);

  const fitAndPreserveScroll = useCallback(
    (
      rt: LiveSlotRuntime,
      opts?: {
        sendPtyResize?: boolean;
        focus?: boolean;
        overrideTarget?: TerminalScrollSnapshot;
        clearAtlas?: boolean;
      }
    ) => {
      if (rt.disposed) return;
      if (!isActiveRef.current || activeSlotKeyRef.current !== rt.slotKey) {
        rt.needsFitOnShow = true;
        if (opts?.focus) {
          rt.pendingFocusAfterFit = true;
        }
        return;
      }
      if (rt.container.clientWidth < 40 || rt.container.clientHeight < 40) {
        rt.needsFitOnShow = true;
        if (opts?.focus) {
          rt.pendingFocusAfterFit = true;
        }
        return;
      }
      rt.needsFitOnShow = false;

      const target: TerminalScrollSnapshot =
        opts?.overrideTarget ??
        rt.resizeBurstScroll ?? {
          atBottom: rt.scrollAtBottom,
          linesFromBottom: rt.scrollLinesFromBottom,
        };

      rt.isRestoringScroll = true;
      try {
        rt.fitAddon.fit();
        if (opts?.clearAtlas) {
          try {
            rt.term.clearTextureAtlas();
          } catch {
            // ignore
          }
          rt.webglAddon?.clearTextureAtlas();
        }
        applyTerminalScrollState(rt.term, rt.container, target);

        const cols = rt.term.cols;
        const rows = rt.term.rows;
        if (
          opts?.sendPtyResize &&
          rt.ptyKey &&
          rt.connected &&
          (cols !== rt.lastCols || rows !== rt.lastRows)
        ) {
          rt.lastCols = cols;
          rt.lastRows = rows;
          if (target.atBottom) {
            rt.postResizePinUntilMs = Date.now() + 450;
          }
          void gatoIpc.ptyResize(rt.ptyKey, cols, rows);
        }

        if (opts?.focus && isActiveRef.current) {
          rt.pendingFocusAfterFit = false;
          if (!hasBlockingModalOpen()) {
            rt.term.focus();
            applyTerminalScrollState(rt.term, rt.container, target);
          }
        }
      } catch {
        // ignore transient layout errors
      }

      if (rt.scrollSyncRafId !== null) {
        window.cancelAnimationFrame(rt.scrollSyncRafId);
        rt.scrollSyncRafId = null;
      }
      if (rt.scrollReleaseRafId !== null) {
        window.cancelAnimationFrame(rt.scrollReleaseRafId);
        rt.scrollReleaseRafId = null;
      }

      rt.scrollSyncRafId = window.requestAnimationFrame(() => {
        rt.scrollSyncRafId = null;
        if (rt.disposed) return;
        try {
          if (isActiveRef.current && activeSlotKeyRef.current === rt.slotKey) {
            applyTerminalScrollState(rt.term, rt.container, target);
            rt.scrollAtBottom = target.atBottom;
            rt.scrollLinesFromBottom = target.linesFromBottom;
          }
        } catch {
          // ignore
        } finally {
          rt.scrollReleaseRafId = window.requestAnimationFrame(() => {
            rt.scrollReleaseRafId = null;
            if (!rt.disposed) {
              rt.isRestoringScroll = false;
            }
          });
        }
      });
    },
    []
  );

  const clearPendingWrites = useCallback((rt: LiveSlotRuntime) => {
    if (rt.flushRafId !== null) {
      window.cancelAnimationFrame(rt.flushRafId);
      rt.flushRafId = null;
    }
    if (rt.flushTimerId !== null) {
      window.clearTimeout(rt.flushTimerId);
      rt.flushTimerId = null;
    }
    rt.pendingChunks = [];
    rt.pendingBytes = 0;
  }, []);

  const flushPendingWrites = useCallback((rt: LiveSlotRuntime) => {
    if (rt.flushRafId !== null) {
      window.cancelAnimationFrame(rt.flushRafId);
      rt.flushRafId = null;
    }
    if (rt.flushTimerId !== null) {
      window.clearTimeout(rt.flushTimerId);
      rt.flushTimerId = null;
    }
    if (rt.disposed || rt.pendingChunks.length === 0) {
      rt.pendingChunks = [];
      rt.pendingBytes = 0;
      return;
    }
    const chunks = rt.pendingChunks;
    const totalBytes = rt.pendingBytes;
    rt.pendingChunks = [];
    rt.pendingBytes = 0;

    const rawMerged = concatUint8Arrays(chunks, totalBytes);
    let merged = rawMerged;
    if (rt.localEchoCount > 0 && rawMerged.length > 0) {
      // Reconcile optimistic dim local echo right before painting authoritative PTY bytes
      const eraseSeq = "\b \b".repeat(rt.localEchoCount);
      rt.localEchoCount = 0;
      const eraseBytes = new TextEncoder().encode(eraseSeq);
      merged = concatUint8Arrays(
        [eraseBytes, rawMerged],
        eraseBytes.length + rawMerged.length,
      );
    }
    if (rawMerged.length > 0) {
      rt.hasTerminalOutput = true;
    }
    const shouldPinAfterWrite =
      rt.scrollAtBottom &&
      (rt.isRestoringScroll ||
        rt.resizeBurstScroll?.atBottom === true ||
        Date.now() < rt.postResizePinUntilMs);

    if (rt.hasPendingRestoredScroll && !rt.scrollAtBottom && rt.scrollLinesFromBottom > 0) {
      const targetLines = rt.scrollLinesFromBottom;
      rt.isRestoringScroll = true;
      rt.term.write(merged, () => {
        if (rt.disposed) return;
        const baseY = rt.term.buffer?.active?.baseY ?? 0;
        if (baseY > 0 && !rt.scrollAtBottom) {
          rt.hasPendingRestoredScroll = false;
          if (isActiveRef.current && activeSlotKeyRef.current === rt.slotKey) {
            applyTerminalScrollState(rt.term, rt.container, {
              atBottom: false,
              linesFromBottom: targetLines,
            });
          }
        }
        if (rt.scrollSyncRafId === null && rt.scrollReleaseRafId === null) {
          rt.isRestoringScroll = false;
        }
      });
    } else if (shouldPinAfterWrite) {
      rt.term.write(merged, () => {
        if (
          rt.disposed ||
          !rt.scrollAtBottom ||
          !isActiveRef.current ||
          activeSlotKeyRef.current !== rt.slotKey
        ) {
          return;
        }
        applyTerminalScrollState(rt.term, rt.container, {
          atBottom: true,
          linesFromBottom: 0,
        });
      });
    } else {
      rt.term.write(merged);
    }
    if (onPortDetectedRef.current && rt.paneKind !== "lazygit") {
      scanChunkForLocalhostPorts(merged, rt.decoder, rt.detectedPorts, (port) => {
        onPortDetectedRef.current?.(rt.sessionId, port);
      });
    }
  }, []);

  const enqueueSlotWrite = useCallback(
    (rt: LiveSlotRuntime, bytes: Uint8Array) => {
      if (rt.disposed || bytes.length === 0) return;
      rt.pendingChunks.push(bytes);
      rt.pendingBytes += bytes.length;

      if (rt.pendingBytes >= WRITE_BURST_FLUSH_BYTES) {
        flushPendingWrites(rt);
        return;
      }

      const isVisibleActive =
        isActiveRef.current &&
        activeSlotKeyRef.current === rt.slotKey &&
        (typeof document === "undefined" || document.visibilityState !== "hidden");

      // Paint the initial attach snapshot immediately (zero 16ms rAF wait!)
      // while keeping subsequent streaming chunks rAF-coalesced at 60fps.
      if (isVisibleActive && !rt.hasRenderedFirstChunk) {
        rt.hasRenderedFirstChunk = true;
        flushPendingWrites(rt);
        return;
      }

      if (isVisibleActive) {
        if (rt.flushTimerId !== null) {
          window.clearTimeout(rt.flushTimerId);
          rt.flushTimerId = null;
        }
        if (rt.flushRafId === null) {
          rt.flushRafId = window.requestAnimationFrame(() => {
            rt.flushRafId = null;
            flushPendingWrites(rt);
          });
        }
      } else if (rt.flushRafId === null && rt.flushTimerId === null) {
        rt.flushTimerId = window.setTimeout(() => {
          rt.flushTimerId = null;
          flushPendingWrites(rt);
        }, HIDDEN_WRITE_FLUSH_MS);
      }
    },
    [flushPendingWrites]
  );

  const disposeSlotRuntime = useCallback((rt: LiveSlotRuntime) => {
    if (rt.disposed) return;
    if (rt.hasTerminalOutput || !rt.scrollAtBottom) {
      const saved =
        getSessionViewState(rt.sessionId).terminalScrollByKind[rt.paneKind];
      const nextOffset = rt.scrollAtBottom ? 0 : rt.scrollLinesFromBottom;
      if (
        !saved ||
        saved.atBottom !== rt.scrollAtBottom ||
        saved.offsetFromBottom !== nextOffset
      ) {
        updateSessionViewState(rt.sessionId, {
          terminalScrollByKind: {
            [rt.paneKind]: {
              atBottom: rt.scrollAtBottom,
              offsetFromBottom: nextOffset,
            },
          },
        });
      }
    }
    rt.disposed = true;
    clearPendingWrites(rt);
    if (rt.resizeTimer !== null) {
      window.clearTimeout(rt.resizeTimer);
      rt.resizeTimer = null;
    }
    if (rt.resizeBurstResetTimer !== null) {
      window.clearTimeout(rt.resizeBurstResetTimer);
      rt.resizeBurstResetTimer = null;
    }
    if (rt.scrollSyncRafId !== null) {
      window.cancelAnimationFrame(rt.scrollSyncRafId);
      rt.scrollSyncRafId = null;
    }
    if (rt.scrollReleaseRafId !== null) {
      window.cancelAnimationFrame(rt.scrollReleaseRafId);
      rt.scrollReleaseRafId = null;
    }
    try {
      rt.cleanupListeners();
    } catch {
      // ignore
    }
    try {
      rt.resizeObserver.disconnect();
    } catch {
      // ignore
    }
    detachSlotWebgl(rt);
    try {
      rt.term.dispose();
    } catch {
      // ignore
    }
    if (activeSlotOwners.get(rt.slotKey) === rt.runtimeId) {
      activeSlotOwners.delete(rt.slotKey);
      if (rt.ptyKey && isTauriRuntime()) {
        void gatoIpc.ptyDetach(rt.ptyKey).catch(() => {});
      }
    }
  }, [clearPendingWrites, detachSlotWebgl]);

  // Dispose any xterm runtime whose slot was evicted from the warm LRU list
  useEffect(() => {
    const activeKeys = new Set(warmSlots.map((s) => s.slotKey));
    for (const [key, rt] of runtimesRef.current.entries()) {
      if (!activeKeys.has(key)) {
        disposeSlotRuntime(rt);
        runtimesRef.current.delete(key);
      }
    }
  }, [warmSlots, disposeSlotRuntime]);

  // Load & render a saved VT snapshot directly into xterm when a session is stopped/paused
  const loadPausedSnapshot = useCallback(
    async (rt: LiveSlotRuntime, meta: WarmSlotMeta, detail?: string): Promise<boolean> => {
      if (rt.disposed || !isTauriRuntime()) return false;
      try {
        const snap = await gatoIpc.ptyGetSnapshot(meta.sessionId, meta.paneKind);
        if (rt.disposed || rt.connected || rt.resuming) return false;
        if (snap && snap.data) {
          const bytes = decodeBase64ToBytes(snap.data);
          if (bytes.length > 0) {
            const savedBookmark =
              getSessionViewState(meta.sessionId).terminalScrollByKind[meta.paneKind];
            const targetScroll: TerminalScrollSnapshot = savedBookmark
              ? {
                  atBottom: savedBookmark.atBottom,
                  linesFromBottom: savedBookmark.atBottom
                    ? 0
                    : savedBookmark.offsetFromBottom,
                }
              : { atBottom: true, linesFromBottom: 0 };

            clearPendingWrites(rt);
            rt.scrollAtBottom = targetScroll.atBottom;
            rt.scrollLinesFromBottom = targetScroll.linesFromBottom;
            rt.hasPendingRestoredScroll = false;
            rt.isRestoringScroll = true;
            rt.term.reset();
            rt.term.write(bytes, () => {
              if (rt.disposed) return;
              if (isActiveRef.current && activeSlotKeyRef.current === rt.slotKey) {
                applyTerminalScrollState(rt.term, rt.container, targetScroll);
              }
              if (rt.scrollSyncRafId === null && rt.scrollReleaseRafId === null) {
                rt.isRestoringScroll = false;
              }
            });
            rt.hasTerminalOutput = true;
            rt.pausedSnapshotLoaded = true;
            setSlotStatus(rt.slotKey, {
              state: "paused",
              detail,
              savedAtMs: snap.saved_at_ms > 0 ? snap.saved_at_ms : null,
              hasSnapshot: true,
            });
            requestAnimationFrame(() => {
              if (rt.disposed || activeSlotKeyRef.current !== rt.slotKey || !isActiveRef.current) {
                return;
              }
              fitAndPreserveScroll(rt, {
                overrideTarget: targetScroll,
              });
            });
            return true;
          }
        }
      } catch {
        // Snapshot missing or unreadable — fall through cleanly
      }
      return false;
    },
    [clearPendingWrites, fitAndPreserveScroll, setSlotStatus]
  );

  // Attach (or re-attach) a live slot runtime to the Rust portable-pty bridge
  const attachSlotPty = useCallback(
    async (rt: LiveSlotRuntime, meta: WarmSlotMeta, forceEnsure = false) => {
      if (rt.disposed || rt.attaching) return;
      if (!isTauriRuntime()) {
        setSlotStatus(rt.slotKey, {
          state: "connected",
        });
        if (!rt.connected) {
          rt.connected = true;
          rt.term.writeln(
            `\x1b[38;5;111mGato Desktop\x1b[0m · browser preview mode (\x1b[2m${meta.title} · ${meta.paneKind}\x1b[0m)`
          );
          rt.term.writeln(
            "\x1b[2mLaunch via Tauri (`npm run tauri dev`) to attach live native PTY sessions.\x1b[0m"
          );
        }
        return;
      }

      // Stopped or archived agent session: immediately display saved terminal snapshot +
      // calm "Resume" pill instead of auto-starting or attaching a dead pane!
      // NEVER block raw Shell (`terminal`) or Lazygit (`lazygit`) on agent Stopped/Archived state.
      const isStoppedOrArchived =
        sessionArchivedRef.current ||
        sessionStatusRef.current.toLowerCase() === "stopped";
      const preferSnapshotFirst =
        !forceEnsure &&
        !rt.resuming &&
        meta.paneKind === "agent" &&
        isStoppedOrArchived;
      if (preferSnapshotFirst) {
        rt.attaching = true;
        rt.stale = false;
        try {
          if (rt.pausedSnapshotLoaded && rt.hasTerminalOutput) {
            setSlotStatus(rt.slotKey, {
              state: "paused",
              savedAtMs: slotStatusesRef.current[rt.slotKey]?.savedAtMs ?? null,
              hasSnapshot: true,
            });
            return;
          }
          const loaded = await loadPausedSnapshot(rt, meta);
          if (!rt.disposed && !loaded && !rt.connected && !rt.resuming) {
            rt.pausedSnapshotLoaded = true;
            setSlotStatus(rt.slotKey, {
              state: "paused",
              savedAtMs: null,
              hasSnapshot: rt.hasTerminalOutput,
            });
          }
        } finally {
          rt.attaching = false;
        }
        return;
      }

      rt.attaching = true;
      rt.hasRenderedFirstChunk = false;
      rt.stale = false;
      rt.lazygitTailText = "";
      rt.writeInFlight = false;
      rt.writeQueue.length = 0;
      activeSlotOwners.set(rt.slotKey, rt.runtimeId);
      setSlotStatus(rt.slotKey, { state: "connecting" });

      try {
        try {
          if (rt.container.clientWidth >= 40 && rt.container.clientHeight >= 40) {
            rt.fitAddon.fit();
          }
        } catch {
          // container might still be settling
        }
        const cols = Math.max(20, Math.floor(rt.term.cols || 100));
        const rows = Math.max(5, Math.floor(rt.term.rows || 30));
        rt.lastCols = cols;
        rt.lastRows = rows;

        let exitedDuringAttach = false;
        const handleEvent = (ev: PtyEvent) => {
          if (rt.disposed) return;
          if (ev.event === "data") {
            if (!ev.data) return;
            try {
              const bytes = decodeBase64ToBytes(ev.data);
              if (meta.paneKind === "lazygit") {
                const decodedChunk = rt.decoder
                  .decode(bytes)
                  .replace(ANSI_ESCAPE_RE, "");
                if (decodedChunk) {
                  const combined = rt.lazygitTailText + decodedChunk;
                  rt.lazygitTailText =
                    combined.length > 4096
                      ? combined.slice(combined.length - 4096)
                      : combined;
                }
              }
              enqueueSlotWrite(rt, bytes);
            } catch {
              // ignore malformed frame
            }
          } else if (ev.event === "exited") {
            exitedDuringAttach = true;
            flushPendingWrites(rt);
            rt.connected = false;
            rt.writeInFlight = false;
            rt.writeQueue.length = 0;
            if (meta.paneKind === "terminal") {
              setSlotStatus(rt.slotKey, {
                state: "exited",
                detail: ev.reason || undefined,
                hasSnapshot: rt.hasTerminalOutput,
              });
            } else if (meta.paneKind === "lazygit") {
              const lazygitExitKind = classifyLazygitExit(
                rt.lazygitTailText,
                ev.reason
              );
              setSlotStatus(rt.slotKey, {
                state: "exited",
                detail: ev.reason || undefined,
                lazygitExitKind,
              });
            } else if (rt.hasTerminalOutput) {
              // Keep the visible agent scrollback unobstructed with a calm Resume pill
              rt.pausedSnapshotLoaded = true;
              setSlotStatus(rt.slotKey, {
                state: "paused",
                detail: ev.reason || "Dialogue paused",
                savedAtMs: Date.now(),
                hasSnapshot: true,
              });
            } else {
              void loadPausedSnapshot(rt, meta, ev.reason).then((loaded) => {
                if (!loaded && !rt.disposed && !rt.connected) {
                  setSlotStatus(rt.slotKey, {
                    state: "paused",
                    detail: ev.reason || "Terminal session disconnected",
                    savedAtMs: null,
                    hasSnapshot: false,
                  });
                }
              });
            }
          }
        };

        const runAttach = () => {
          const attachParams = {
            sessionId: meta.sessionId,
            title: meta.title,
            workingDir: meta.workingDir,
            paneKind: meta.paneKind,
            terminalIndex: meta.terminalIndex,
            cols,
            rows,
            tool: meta.tool || undefined,
            yoloMode: meta.yoloMode,
            sshHost: meta.sshHost ?? undefined,
            sshRemoteTmux: meta.sshRemoteTmux,
            profile: meta.profile || undefined,
          };
          return gatoIpc.ptyAttach(attachParams, handleEvent);
        };

        if (forceEnsure) {
          if (meta.paneKind === "agent") {
            await gatoIpc.ensureSession(meta.sessionId);
          } else if (meta.paneKind === "terminal") {
            try {
              await gatoIpc.openTerminal(meta.sessionId, meta.terminalIndex);
            } catch {
              // CLI-only remote host, unmanaged SSH, or offline local daemon:
              // fall through cleanly to direct `ptyAttach` without aborting!
            }
          }
        }

        if (
          meta.paneKind === "lazygit" &&
          typeof gatoIpc.syncLazygitTheme === "function"
        ) {
          try {
            await gatoIpc.syncLazygitTheme(
              buildLazygitThemePayload(
                themeRef.current,
                fontSettingsRef.current.terminalFontFamily
              )
            );
          } catch {
            // Non-fatal: continue launching Lazygit even if theme sync fails
          }
        }

        const res = await runAttach();

        if (rt.disposed) {
          const currentOwner = activeSlotOwners.get(rt.slotKey);
          if (currentOwner === undefined || currentOwner === rt.runtimeId) {
            if (currentOwner === rt.runtimeId) {
              activeSlotOwners.delete(rt.slotKey);
            }
            void gatoIpc.ptyDetach(res.key).catch(() => {});
          }
          return;
        }
        rt.ptyKey = res.key;
        if (!exitedDuringAttach) {
          rt.connected = true;
          rt.pausedSnapshotLoaded = false;
          rt.resuming = false;
          setSlotStatus(rt.slotKey, { state: "connected" });
        }

        // Fit once more after attach to align exact viewport geometry while preserving scroll
        requestAnimationFrame(() => {
          if (rt.disposed || activeSlotKeyRef.current !== rt.slotKey || !isActiveRef.current) {
            rt.needsFitOnShow = true;
            if (isActiveRef.current) {
              rt.pendingFocusAfterFit = true;
            }
            return;
          }
          fitAndPreserveScroll(rt, {
            sendPtyResize: true,
            focus: isActiveRef.current,
          });
        });
      } catch (err) {
        if (rt.disposed) return;
        rt.connected = false;
        const detail = formatAttachError(err);
        if (meta.paneKind === "lazygit") {
          const exitKind = classifyLazygitExit(rt.lazygitTailText, detail);
          if (exitKind === "not-installed" || exitKind === "not-git-repo") {
            setSlotStatus(rt.slotKey, {
              state: "exited",
              detail,
              lazygitExitKind: exitKind,
            });
            return;
          }
          setSlotStatus(rt.slotKey, { state: "error", detail });
          return;
        }
        // Recall saved terminal snapshot when no live agent pane is available
        if (meta.paneKind === "agent" && !forceEnsure) {
          const loaded = await loadPausedSnapshot(rt, meta, detail);
          if (loaded || rt.disposed || rt.connected) return;
        }
        if (
          meta.paneKind === "agent" &&
          (sessionArchivedRef.current ||
            sessionStatusRef.current.toLowerCase() === "stopped")
        ) {
          setSlotStatus(rt.slotKey, {
            state: "paused",
            detail,
            savedAtMs: null,
            hasSnapshot: rt.hasTerminalOutput,
          });
          return;
        }
        setSlotStatus(rt.slotKey, { state: "error", detail });
      } finally {
        rt.attaching = false;
        rt.resuming = false;
      }
    },
    [enqueueSlotWrite, fitAndPreserveScroll, flushPendingWrites, loadPausedSnapshot, setSlotStatus]
  );

  // Ensure active slot has a mounted xterm instance and is attached
  useEffect(() => {
    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    if (!meta) return;
    const container = containerNodesRef.current.get(activeSlotKey);
    if (!container) return;

    let rt = runtimesRef.current.get(activeSlotKey);
    if (!rt) {
      const isCrispRawOrTui =
        meta.paneKind === "terminal" || meta.paneKind === "lazygit";
      const term = new Terminal({
        fontFamily: resolveTerminalFontFamily(
          isMacRef.current,
          fontSettingsRef.current.terminalFontFamily
        ),
        fontSize: fontSettingsRef.current.terminalFontSize,
        lineHeight: fontSettingsRef.current.terminalLineHeight,
        fontWeight: isCrispRawOrTui ? "400" : "300",
        fontWeightBold: isCrispRawOrTui ? "600" : "500",
        letterSpacing: 0,
        customGlyphs: true,
        rescaleOverlappingGlyphs: true,
        cursorBlink: isActiveRef.current,
        cursorStyle: "bar",
        cursorWidth: 2,
        cursorInactiveStyle: "outline",
        allowProposedApi: true,
        allowTransparency: false,
        scrollback: 10000,
        macOptionIsMeta: true,
        macOptionClickForcesSelection: true,
        theme: themeToXterm(themeRef.current),
      });

      const fitAddon = new FitAddon();
      const webLinksAddon = new WebLinksAddon((_event, uri) => {
        if (isTauriRuntime()) {
          void gatoIpc.openExternal(uri, "browser").catch(() => {
            window.open(uri, "_blank", "noopener,noreferrer");
          });
        } else {
          window.open(uri, "_blank", "noopener,noreferrer");
        }
      });
      const unicodeAddon = new Unicode11Addon();

      term.loadAddon(fitAddon);
      term.loadAddon(webLinksAddon);
      term.loadAddon(unicodeAddon);
      term.unicode.activeVersion = "11";

      term.open(container);

      // Let global Gato Desktop shortcuts bubble out of xterm + support font zoom
      term.attachCustomKeyEventHandler((ev: KeyboardEvent) => {
        const curStatus = slotStatusesRef.current[activeSlotKey];
        const canResumeViaEnter =
          curStatus?.state === "paused" ||
          ((meta.paneKind === "terminal" || meta.paneKind === "lazygit") &&
            curStatus?.state === "exited" &&
            curStatus.lazygitExitKind !== "not-installed" &&
            curStatus.lazygitExitKind !== "not-git-repo");
        if (
          ev.type === "keydown" &&
          ev.key === "Enter" &&
          !ev.metaKey &&
          !ev.ctrlKey &&
          !ev.altKey &&
          !ev.shiftKey &&
          canResumeViaEnter
        ) {
          return false;
        }
        const action = classifyTerminalShortcut(ev, isMacRef.current);
        if (action === "zoom-in") {
          ev.preventDefault();
          adjustFontSize((prev) => prev + 1);
          return false;
        }
        if (action === "zoom-out") {
          ev.preventDefault();
          adjustFontSize((prev) => prev - 1);
          return false;
        }
        if (action === "zoom-reset") {
          ev.preventDefault();
          adjustFontSize(() => DEFAULT_TERMINAL_FONT_SIZE);
          return false;
        }
        if (action === "passthrough") {
          return false;
        }
        return true;
      });

      const resizeObserver = new ResizeObserver(() => {
        const current = runtimesRef.current.get(activeSlotKey);
        if (!current || current.disposed) {
          return;
        }
        if (
          !isActiveRef.current ||
          activeSlotKeyRef.current !== current.slotKey ||
          current.container.clientWidth < 40 ||
          current.container.clientHeight < 40
        ) {
          current.needsFitOnShow = true;
          return;
        }
        // Latch pre-resize scroll state on the very first tick of a resize burst
        // so any mid-drag WebKit/xterm reflow jump cannot poison subsequent ticks.
        if (current.resizeBurstScroll === null) {
          current.resizeBurstScroll = {
            atBottom: current.scrollAtBottom,
            linesFromBottom: current.scrollLinesFromBottom,
          };
        }
        if (current.resizeBurstResetTimer !== null) {
          window.clearTimeout(current.resizeBurstResetTimer);
        }
        current.resizeBurstResetTimer = window.setTimeout(() => {
          current.resizeBurstResetTimer = null;
          if (!current.disposed) {
            current.resizeBurstScroll = null;
          }
        }, 450);

        if (current.resizeTimer !== null) {
          window.clearTimeout(current.resizeTimer);
        }
        current.resizeTimer = window.setTimeout(() => {
          current.resizeTimer = null;
          const shouldFocus =
            current.pendingFocusAfterFit &&
            isActiveRef.current &&
            activeSlotKeyRef.current === current.slotKey &&
            !hasBlockingModalOpen();
          fitAndPreserveScroll(current, {
            sendPtyResize: true,
            focus: shouldFocus,
          });
        }, 45);
      });

      resizeObserver.observe(container);

      const savedTerminalScroll =
        getSessionViewState(meta.sessionId).terminalScrollByKind[meta.paneKind];
      const initialAtBottom = savedTerminalScroll ? savedTerminalScroll.atBottom : true;
      const initialLinesFromBottom =
        savedTerminalScroll && !savedTerminalScroll.atBottom
          ? savedTerminalScroll.offsetFromBottom
          : 0;

      const newRuntime: LiveSlotRuntime = {
        runtimeId: Symbol(activeSlotKey),
        slotKey: activeSlotKey,
        sessionId: meta.sessionId,
        paneKind: meta.paneKind,
        terminalIndex: meta.terminalIndex,
        ptyKey: null,
        term,
        fitAddon,
        webglAddon: null,
        webglLoading: false,
        webglDesired: false,
        container,
        resizeObserver,
        resizeTimer: null,
        resizeBurstScroll: null,
        resizeBurstResetTimer: null,
        postResizePinUntilMs: 0,
        scrollAtBottom: initialAtBottom,
        scrollLinesFromBottom: initialLinesFromBottom,
        hasPendingRestoredScroll: !initialAtBottom && initialLinesFromBottom > 0,
        isRestoringScroll: false,
        needsFitOnShow: false,
        pendingFocusAfterFit: isActiveRef.current && meta.paneKind !== "agent",
        scrollSyncRafId: null,
        scrollReleaseRafId: null,
        cleanupListeners: () => {},
        pendingChunks: [],
        pendingBytes: 0,
        flushRafId: null,
        flushTimerId: null,
        decoder: new TextDecoder("utf-8", { fatal: false }),
        detectedPorts: new Set<number>(),
        connected: false,
        attaching: false,
        resuming: false,
        hasRenderedFirstChunk: false,
        hasTerminalOutput: false,
        pausedSnapshotLoaded: false,
        stale: false,
        lastCols: 100,
        lastRows: 30,
        localEchoCount: 0,
        writeInFlight: false,
        writeQueue: [],
        lazygitTailText: "",
        disposed: false,
      };

      const onUserScrollIntent = () => {
        if (newRuntime.disposed) return;
        newRuntime.resizeBurstScroll = null;
        newRuntime.postResizePinUntilMs = 0;
        newRuntime.hasPendingRestoredScroll = false;
        if (newRuntime.resizeBurstResetTimer !== null) {
          window.clearTimeout(newRuntime.resizeBurstResetTimer);
          newRuntime.resizeBurstResetTimer = null;
        }
        if (newRuntime.scrollSyncRafId !== null) {
          window.cancelAnimationFrame(newRuntime.scrollSyncRafId);
          newRuntime.scrollSyncRafId = null;
        }
        if (newRuntime.scrollReleaseRafId !== null) {
          window.cancelAnimationFrame(newRuntime.scrollReleaseRafId);
          newRuntime.scrollReleaseRafId = null;
        }
        newRuntime.isRestoringScroll = false;
      };

      const onKeyDownScrollIntent = (ev: KeyboardEvent) => {
        if (
          ev.shiftKey &&
          (ev.key === "PageUp" || ev.key === "PageDown" || ev.key === "Home" || ev.key === "End")
        ) {
          onUserScrollIntent();
        }
      };

      container.addEventListener("wheel", onUserScrollIntent, { passive: true });
      container.addEventListener("touchmove", onUserScrollIntent, { passive: true });
      container.addEventListener("keydown", onKeyDownScrollIntent);

      const scrollDisposable =
        typeof term.onScroll === "function"
          ? term.onScroll(() => {
              if (newRuntime.disposed) return;
              if (newRuntime.isRestoringScroll || newRuntime.resizeBurstScroll !== null) {
                return;
              }
              if (
                !isActiveRef.current ||
                activeSlotKeyRef.current !== newRuntime.slotKey ||
                newRuntime.container.clientWidth < 40 ||
                newRuntime.container.clientHeight < 40
              ) {
                return;
              }
              const snap = captureTerminalScrollState(newRuntime.term);
              const changed =
                snap.atBottom !== newRuntime.scrollAtBottom ||
                snap.linesFromBottom !== newRuntime.scrollLinesFromBottom;
              newRuntime.scrollAtBottom = snap.atBottom;
              newRuntime.scrollLinesFromBottom = snap.linesFromBottom;
              newRuntime.hasPendingRestoredScroll = false;
              if (changed) {
                updateSessionViewState(newRuntime.sessionId, {
                  terminalScrollByKind: {
                    [newRuntime.paneKind]: {
                      atBottom: snap.atBottom,
                      offsetFromBottom: snap.atBottom ? 0 : snap.linesFromBottom,
                    },
                  },
                });
              }
            })
          : null;

      const oscDisposables: Array<{ dispose: () => void }> = [];
      if (term.parser && typeof term.parser.registerOscHandler === "function") {
        // OSC 7: live working directory (`file://host/path`)
        oscDisposables.push(
          term.parser.registerOscHandler(7, (data: string) => {
            if (newRuntime.disposed) return false;
            const parsedCwd = parseOsc7Cwd(data);
            if (parsedCwd) {
              updateSlotOsc(newRuntime.slotKey, (prev) => ({
                ...prev,
                cwd: parsedCwd,
              }));
            }
            return true;
          }),
        );

        // OSC 133: shell integration prompt/command boundaries & exit code
        oscDisposables.push(
          term.parser.registerOscHandler(133, (data: string) => {
            if (newRuntime.disposed) return false;
            const ev = parseOsc133Event(data);
            if (!ev) return false;
            if (ev.kind === "C") {
              updateSlotOsc(newRuntime.slotKey, (prev) => ({
                ...prev,
                lastExitCode: null,
              }));
            } else if (ev.kind === "D" && ev.exitCode !== undefined) {
              const code = ev.exitCode;
              updateSlotOsc(newRuntime.slotKey, (prev) => ({
                ...prev,
                lastExitCode: code,
              }));
              const now = Date.now();
              if (
                newRuntime.paneKind === "agent" &&
                code !== 0 &&
                now - lastExitToastAtRef.current > 2500
              ) {
                lastExitToastAtRef.current = now;
                onNotifyRef.current?.(
                  `Command exited with status ${code}`,
                  "error",
                  sessionToolRef.current,
                );
              }
            }
            return true;
          }),
        );

        // OSC 9;4: ConEmu/Windows Terminal/Ghostty progress bar
        oscDisposables.push(
          term.parser.registerOscHandler(9, (data: string) => {
            if (newRuntime.disposed) return false;
            const prog = parseOsc9Progress(data);
            if (!prog) return false;
            updateSlotOsc(newRuntime.slotKey, (prev) => ({
              ...prev,
              progress: prog.state === 0 ? null : prog,
            }));
            return true;
          }),
        );

        // OSC 7501: Orca Program Status Protocol (structured agent status)
        oscDisposables.push(
          term.parser.registerOscHandler(7501, (data: string) => {
            if (newRuntime.disposed) return false;
            const parsed = parseOsc7501Status(data);
            if (!parsed) return true;
            updateSlotOsc(newRuntime.slotKey, (prev) => ({
              ...prev,
              agentStatus: parsed.state === "clear" ? null : parsed,
            }));
            return true;
          }),
        );
      }

      newRuntime.cleanupListeners = () => {
        container.removeEventListener("wheel", onUserScrollIntent);
        container.removeEventListener("touchmove", onUserScrollIntent);
        container.removeEventListener("keydown", onKeyDownScrollIntent);
        scrollDisposable?.dispose();
        for (const d of oscDisposables) {
          try {
            d.dispose();
          } catch {
            // ignore
          }
        }
      };

      term.onData((data) => {
        if (newRuntime.ptyKey && newRuntime.connected) {
          enqueuePtyInput(newRuntime, data);
          // Optional lightweight optimistic dim local echo for high-RTT SSH panes
          // (never writes into alternate screen TUIs; reconciled on next PTY output).
          const bufType = (
            newRuntime.term.buffer?.active as { type?: string } | undefined
          )?.type;
          if (localEchoEnabledRef.current && bufType !== "alternate") {
            // eslint-disable-next-line no-control-regex
            if (data.length > 0 && !/[\x00-\x1f\x7f]/.test(data)) {
              const charCount = [...data].length;
              newRuntime.localEchoCount += charCount;
              newRuntime.term.write(`\x1b[2m${data}\x1b[0m`);
            } else if (
              (data === "\x7f" || data === "\b") &&
              newRuntime.localEchoCount > 0
            ) {
              newRuntime.localEchoCount -= 1;
              newRuntime.term.write("\b \b");
            } else if (
              (data === "\r" ||
                data === "\n" ||
                data === "\x03" ||
                data === "\x15") &&
              newRuntime.localEchoCount > 0
            ) {
              const erase = "\b \b".repeat(newRuntime.localEchoCount);
              newRuntime.localEchoCount = 0;
              newRuntime.term.write(erase);
            }
          }
        }
      });

      runtimesRef.current.set(activeSlotKey, newRuntime);
      rt = newRuntime;
      void attachSlotPty(newRuntime, meta, false);
    } else {
      // Warm 0ms switch! Preserve already-rendered paused snapshot for Stopped
      // agent sessions ONLY; otherwise re-attach if another split pane stole ownership or it exited.
      const isWarmStoppedSnapshot =
        meta.paneKind === "agent" &&
        (sessionArchivedRef.current ||
          sessionStatusRef.current.toLowerCase() === "stopped") &&
        rt.pausedSnapshotLoaded &&
        !rt.connected &&
        !rt.stale;

      const lostOwnership =
        isTauriRuntime() &&
        activeSlotOwners.get(activeSlotKey) !== rt.runtimeId;

      if (isWarmStoppedSnapshot) {
        if (isActive) {
          const targetSlot = rt;
          requestAnimationFrame(() => {
            if (targetSlot.disposed || activeSlotKeyRef.current !== targetSlot.slotKey || !isActiveRef.current) {
              return;
            }
            fitAndPreserveScroll(targetSlot);
          });
        }
      } else if (!rt.connected || rt.stale || lostOwnership) {
        // Clear pending chunks & reset buffer before warm replay from Rust ring so content never duplicates
        if (lostOwnership) {
          clearPendingWrites(rt);
          rt.hasPendingRestoredScroll =
            !rt.scrollAtBottom && rt.scrollLinesFromBottom > 0;
          rt.term.reset();
          rt.hasTerminalOutput = false;
          rt.pausedSnapshotLoaded = false;
        }
        void attachSlotPty(rt, meta, false);
      } else if (isActive) {
        // Flush any output throttled while this warm slot was hidden immediately on switch-in
        // and restore exact scroll position (guarding against WebKit hidden-viewport scrollTop=0 reset)
        const targetSlot = rt;
        flushPendingWrites(targetSlot);
        requestAnimationFrame(() => {
          if (targetSlot.disposed || activeSlotKeyRef.current !== targetSlot.slotKey || !isActiveRef.current) {
            return;
          }
          fitAndPreserveScroll(targetSlot, {
            sendPtyResize: true,
            focus: true,
          });
        });
      }
    }
  }, [activeSlotKey, warmSlots, isActive, adjustFontSize, attachSlotPty, clearPendingWrites, enqueuePtyInput, fitAndPreserveScroll, flushPendingWrites, updateSlotOsc]);

  // Attach WebGL strictly to the visible active slot and dispose it on hidden warm slots
  // so WKWebView never hits its WebGL context limit (max 1-2 contexts app-wide!).
  useEffect(() => {
    for (const [key, rt] of runtimesRef.current.entries()) {
      if (rt.disposed) continue;
      if (!isActive || key !== activeSlotKey) {
        detachSlotWebgl(rt);
        if (rt.term.options.cursorBlink) {
          rt.term.options.cursorBlink = false;
        }
      }
    }
    if (isActive) {
      const active = runtimesRef.current.get(activeSlotKey);
      if (active && !active.disposed) {
        if (!active.term.options.cursorBlink) {
          active.term.options.cursorBlink = true;
        }
        ensureSlotWebgl(active);
      }
    }
  }, [activeSlotKey, isActive, warmSlots, detachSlotWebgl, ensureSlotWebgl]);

  // Live theme propagation across all warm xterm instances (with crisp WebGL atlas rebuild)
  // and live Lazygit theme overlay sync when mounted for a Lazygit pane.
  useEffect(() => {
    const xtermTheme = themeToXterm(theme);
    for (const rt of runtimesRef.current.values()) {
      if (!rt.disposed) {
        rt.term.options.theme = xtermTheme;
        rt.webglAddon?.clearTextureAtlas();
      }
    }
    if (
      paneKind === "lazygit" &&
      isTauriRuntime() &&
      typeof gatoIpc.syncLazygitTheme === "function"
    ) {
      void gatoIpc
        .syncLazygitTheme(
          buildLazygitThemePayload(
            theme,
            fontSettingsRef.current.terminalFontFamily
          )
        )
        .catch(() => {});
    }
  }, [theme, paneKind]);

  // Live typography propagation (fontFamily, fontSize, lineHeight) across all warm
  // xterm LRU slots in every mounted TerminalPane (primary + split right)
  useEffect(() => {
    const resolvedFamily = resolveTerminalFontFamily(
      isMac,
      fontSettings.terminalFontFamily
    );
    const activeKey = activeSlotKeyRef.current;
    let anyChanged = false;

    for (const rt of runtimesRef.current.values()) {
      if (rt.disposed) continue;
      const familyChanged = rt.term.options.fontFamily !== resolvedFamily;
      const sizeChanged = rt.term.options.fontSize !== fontSettings.terminalFontSize;
      const lhChanged = rt.term.options.lineHeight !== fontSettings.terminalLineHeight;
      if (!familyChanged && !sizeChanged && !lhChanged) continue;

      anyChanged = true;
      if (familyChanged) rt.term.options.fontFamily = resolvedFamily;
      if (sizeChanged) rt.term.options.fontSize = fontSettings.terminalFontSize;
      if (lhChanged) rt.term.options.lineHeight = fontSettings.terminalLineHeight;
      try {
        rt.term.clearTextureAtlas();
      } catch {
        // ignore if renderer not yet attached
      }
      rt.webglAddon?.clearTextureAtlas();
    }

    if (!anyChanged) return;

    const active = runtimesRef.current.get(activeKey);
    if (active && !active.disposed) {
      requestAnimationFrame(() => {
        if (active.disposed) return;
        fitAndPreserveScroll(active, {
          sendPtyResize: true,
          clearAtlas: true,
        });
      });
    }
  }, [
    isMac,
    fontSettings.terminalFontFamily,
    fontSettings.terminalFontSize,
    fontSettings.terminalLineHeight,
    fitAndPreserveScroll,
  ]);

  // Rebuild WebGL glyph atlas once web/system fonts settle or display DPR changes
  // (e.g. moving window between Retina MacBook display and an external monitor).
  useEffect(() => {
    let cancelled = false;
    const refreshActiveAtlas = () => {
      if (cancelled) return;
      const active = runtimesRef.current.get(activeSlotKeyRef.current);
      if (!active || active.disposed) return;
      fitAndPreserveScroll(active, {
        sendPtyResize: true,
        clearAtlas: true,
      });
    };

    const refreshAllAtlases = () => {
      if (cancelled) return;
      for (const rt of runtimesRef.current.values()) {
        if (rt.disposed) continue;
        try {
          rt.term.clearTextureAtlas();
        } catch {
          // ignore
        }
        try {
          rt.webglAddon?.clearTextureAtlas();
        } catch {
          // ignore
        }
      }
      refreshActiveAtlas();
    };

    const fontSet = typeof document !== "undefined" ? document.fonts : undefined;
    if (fontSet?.ready) {
      void fontSet.ready.then(refreshActiveAtlas).catch(() => {});
    }
    const onFontsLoadingDone = () => {
      refreshAllAtlases();
    };
    if (fontSet && typeof fontSet.addEventListener === "function") {
      fontSet.addEventListener("loadingdone", onFontsLoadingDone);
    }
    if (typeof window !== "undefined") {
      window.addEventListener(FONT_FACE_LOADED_EVENT, onFontsLoadingDone);
    }

    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return () => {
        cancelled = true;
        if (fontSet && typeof fontSet.removeEventListener === "function") {
          fontSet.removeEventListener("loadingdone", onFontsLoadingDone);
        }
        if (typeof window !== "undefined") {
          window.removeEventListener(FONT_FACE_LOADED_EVENT, onFontsLoadingDone);
        }
      };
    }

    let mediaQuery: MediaQueryList | null = null;
    const listenDpr = () => {
      if (cancelled) return;
      const dpr = window.devicePixelRatio || 1;
      mediaQuery = window.matchMedia(`(resolution: ${dpr}dppx)`);
      mediaQuery.addEventListener("change", onDprChange, { once: true });
    };
    const onDprChange = () => {
      refreshActiveAtlas();
      listenDpr();
    };
    listenDpr();

    return () => {
      cancelled = true;
      if (fontSet && typeof fontSet.removeEventListener === "function") {
        fontSet.removeEventListener("loadingdone", onFontsLoadingDone);
      }
      window.removeEventListener(FONT_FACE_LOADED_EVENT, onFontsLoadingDone);
      if (mediaQuery) {
        mediaQuery.removeEventListener("change", onDprChange);
      }
    };
  }, []);

  // Execute pending command queued by MainStage (`▶ Run` or `@path` injection)
  useEffect(() => {
    if (!pendingCommand) return;
    let cancelled = false;
    let attempts = 0;
    let timerId: number | null = null;

    const tryDeliver = () => {
      timerId = null;
      if (cancelled) return;
      const rt = runtimesRef.current.get(activeSlotKey);
      if (rt && rt.connected && rt.ptyKey) {
        void gatoIpc
          .ptyWrite(rt.ptyKey, pendingCommand.text)
          .then(() => {
            if (!cancelled) {
              rt.term.focus();
              onPendingCommandConsumed?.(pendingCommand.id);
            }
          })
          .catch((err) => {
            if (!cancelled) {
              onNotifyRef.current?.(
                `Failed to send command: ${err instanceof Error ? err.message : String(err)}`,
                "error",
                sessionToolRef.current
              );
              onPendingCommandConsumed?.(pendingCommand.id);
            }
          });
        return;
      }
      attempts += 1;
      if (attempts < 40) {
        timerId = window.setTimeout(tryDeliver, 100);
      } else {
        onPendingCommandConsumed?.(pendingCommand.id);
      }
    };

    tryDeliver();
    return () => {
      cancelled = true;
      if (timerId !== null) {
        window.clearTimeout(timerId);
      }
    };
  }, [pendingCommand, activeSlotKey, onPendingCommandConsumed]);

  // Cleanup all warm terminals on unmount (never kills tmux sessions!)
  useEffect(() => {
    const runtimes = runtimesRef.current;
    return () => {
      if (zoomTimerRef.current !== null) {
        window.clearTimeout(zoomTimerRef.current);
      }
      if (copiedInstallTimerRef.current !== null) {
        window.clearTimeout(copiedInstallTimerRef.current);
      }
      for (const rt of runtimes.values()) {
        disposeSlotRuntime(rt);
      }
      runtimes.clear();
    };
  }, [disposeSlotRuntime]);

  // Auto-recover from a paused/error/exited view when the session externally transitions
  // from Stopped/Error/Starting/Creating back to Running/Waiting/Idle (e.g. started in CLI).
  useEffect(() => {
    const prev = prevSessionStatusRef.current;
    prevSessionStatusRef.current = { slotKey: activeSlotKey, status: session.status };
    if (prev.slotKey !== activeSlotKey) return;
    const wasInactive =
      prev.status === "Stopped" ||
      prev.status === "Error" ||
      prev.status === "Starting" ||
      prev.status === "Creating";
    const isNowLive =
      session.status === "Running" ||
      session.status === "Waiting" ||
      session.status === "Idle";
    if (!wasInactive || !isNowLive) return;

    const rt = runtimesRef.current.get(activeSlotKey);
    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    if (rt && meta && !rt.disposed && !rt.connected && !rt.attaching && !rt.resuming) {
      if (rt.pausedSnapshotLoaded) {
        clearPendingWrites(rt);
        rt.scrollAtBottom = true;
        rt.scrollLinesFromBottom = 0;
        rt.term.reset();
        rt.hasTerminalOutput = false;
        rt.pausedSnapshotLoaded = false;
      }
      void attachSlotPty(rt, meta, false);
    }
  }, [activeSlotKey, session.status, warmSlots, attachSlotPty, clearPendingWrites]);

  const handleResume = useCallback(async () => {
    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    const rt = runtimesRef.current.get(activeSlotKey);
    if (!meta || !rt || rt.attaching) return;

    rt.resuming = true;
    try {
      setSlotStatus(rt.slotKey, { state: "connecting" });
      if (
        meta.paneKind === "agent" &&
        (sessionStatusRef.current === "Stopped" ||
          slotStatusesRef.current[rt.slotKey]?.state === "paused")
      ) {
        await gatoIpc.startSession(session.id);
        onRefreshSessions?.();
      }
      clearPendingWrites(rt);
      rt.scrollAtBottom = true;
      rt.scrollLinesFromBottom = 0;
      rt.hasPendingRestoredScroll = false;
      updateSessionViewState(meta.sessionId, {
        terminalScrollByKind: {
          [meta.paneKind]: { atBottom: true, offsetFromBottom: 0 },
        },
      });
      rt.term.reset();
      rt.hasTerminalOutput = false;
      rt.pausedSnapshotLoaded = false;
      await attachSlotPty(rt, meta, true);
    } catch (err) {
      rt.resuming = false;
      const detail = formatAttachError(err);
      setSlotStatus(rt.slotKey, { state: "error", detail });
      onNotifyRef.current?.(
        `Could not resume terminal: ${detail}`,
        "error",
        sessionToolRef.current
      );
    }
  }, [
    activeSlotKey,
    warmSlots,
    session.id,
    attachSlotPty,
    clearPendingWrites,
    onRefreshSessions,
    setSlotStatus,
  ]);

  // Helper: write shell-quoted staged file paths directly into PTY (or fallback to sendSessionInput)
  const writePathsToTerminal = useCallback(
    async (paths: string[]): Promise<boolean> => {
      const quoted = paths
        .map((p) => p.trim())
        .filter((p) => p.length > 0)
        .map(shellQuote);
      if (quoted.length === 0) return false;
      const rt = runtimesRef.current.get(activeSlotKey);
      const payload = `${quoted.join(" ")} `;
      if (rt?.ptyKey && rt.connected) {
        await gatoIpc.ptyWrite(rt.ptyKey, payload);
        rt.term.focus();
        return true;
      }
      if (typeof gatoIpc.sendSessionInput === "function") {
        await gatoIpc.sendSessionInput(session.id, quoted.join(" "), true);
        return true;
      }
      return false;
    },
    [activeSlotKey, session.id],
  );

  // Reset Terminal: unwind wedged local VT mouse/paste/alt-screen/Kitty modes + `term.reset()`
  // (writes host->terminal unwind sequence to xterm's output parser, NEVER PTY stdin!)
  const handleResetTerminal = useCallback(async () => {
    const rt = runtimesRef.current.get(activeSlotKey);
    if (!rt || rt.disposed) return;
    rt.localEchoCount = 0;
    try {
      rt.term.write(RESET_TERMINAL_SEQUENCE);
    } catch {
      // Continue with full terminal reset even if write fails
    }
    rt.term.reset();
    updateSlotOsc(rt.slotKey, (prev) => ({
      ...prev,
      progress: null,
    }));
    if (!hasBlockingModalOpen()) {
      rt.term.focus();
    }
    onNotifyRef.current?.("Terminal reset", "info", sessionToolRef.current);
  }, [activeSlotKey, updateSlotOsc]);

  // Explicit restart trigger (used by DiffStagePane's Restart button for Lazygit)
  useEffect(() => {
    if (restartNonce === undefined) return;
    if (prevRestartNonceRef.current === restartNonce) return;
    prevRestartNonceRef.current = restartNonce;

    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    const rt = runtimesRef.current.get(activeSlotKey);
    if (!meta || !rt || rt.disposed || rt.attaching) return;

    void (async () => {
      const oldPtyKey = rt.ptyKey;
      rt.ptyKey = null;
      rt.connected = false;
      rt.lazygitTailText = "";
      rt.writeInFlight = false;
      rt.writeQueue.length = 0;
      clearPendingWrites(rt);
      rt.term.reset();
      rt.hasTerminalOutput = false;
      rt.pausedSnapshotLoaded = false;
      if (oldPtyKey && isTauriRuntime()) {
        try {
          if (typeof gatoIpc.ptyKill === "function") {
            await gatoIpc.ptyKill(oldPtyKey);
          } else {
            await gatoIpc.ptyDetach(oldPtyKey);
          }
        } catch {
          // ignore kill/detach failures during restart
        }
      }
      await attachSlotPty(rt, meta, true);
    })();
  }, [restartNonce, activeSlotKey, warmSlots, attachSlotPty, clearPendingWrites]);

  // Listen to global `gato:reset-terminal` window event (#13 Section C)
  useEffect(() => {
    const onResetEvent = (ev: Event) => {
      const detail = (ev as CustomEvent<ResetTerminalDetail>).detail;
      if (detail?.sessionId && detail.sessionId !== session.id) return;
      if (!detail?.sessionId && !isActiveRef.current) return;
      void handleResetTerminal();
    };
    window.addEventListener(GATO_RESET_TERMINAL_EVENT, onResetEvent);
    return () => {
      window.removeEventListener(GATO_RESET_TERMINAL_EVENT, onResetEvent);
    };
  }, [handleResetTerminal, session.id]);

  // Listen to native Tauri drop routing (`gato:stage-dropped-files` -> terminal)
  useEffect(() => {
    const onStageDropped = (ev: Event) => {
      const detail = (ev as CustomEvent<StageDroppedFilesDetail>).detail;
      if (
        !detail ||
        detail.target !== "terminal" ||
        detail.sessionId !== session.id ||
        !Array.isArray(detail.paths) ||
        detail.paths.length === 0
      ) {
        return;
      }
      void (async () => {
        if (isBlockedRemoteSshSession(session)) {
          onNotifyRef.current?.(
            "File upload is not available for Remote SSH sessions",
            "error",
            sessionToolRef.current,
          );
          return;
        }
        let pathsToInsert = detail.paths;
        if (typeof gatoIpc.stageLocalFiles === "function") {
          try {
            const staged = await gatoIpc.stageLocalFiles(
              session.id,
              detail.paths,
            );
            const resolved = (Array.isArray(staged) ? staged : [])
              .map((s) => s?.path)
              .filter((p): p is string => Boolean(p));
            if (resolved.length > 0) {
              pathsToInsert = resolved;
            }
          } catch {
            // Fall back to shell-quoting local OS paths directly when daemon/stage unavailable
          }
        }
        try {
          const written = await writePathsToTerminal(pathsToInsert);
          if (written) {
            onNotifyRef.current?.(
              `Inserted ${pathsToInsert.length} file ${pathsToInsert.length === 1 ? "path" : "paths"}`,
              "info",
              sessionToolRef.current,
            );
          }
        } catch (err) {
          onNotifyRef.current?.(
            `Failed to insert path: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            sessionToolRef.current,
          );
        }
      })();
    };
    window.addEventListener(GATO_STAGE_DROPPED_FILES_EVENT, onStageDropped);
    return () => {
      window.removeEventListener(
        GATO_STAGE_DROPPED_FILES_EVENT,
        onStageDropped,
      );
    };
  }, [
    session.id,
    session.remote_machine_host,
    session.ssh_host,
    writePathsToTerminal,
  ]);

  // Orca-style drag-and-drop images (pasteSessionImage) & files (uploadSessionFile / shell-quoted path)
  const handleDragEnter = useCallback((e: React.DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    dragDepthRef.current += 1;
    setDragActive(true);
  }, []);

  const handleDragOver = useCallback((e: React.DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
  }, []);

  const handleDragLeave = useCallback((e: React.DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer?.types?.includes("Files")) return;
    e.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) {
      setDragActive(false);
    }
  }, []);

  const handleDrop = useCallback(
    async (e: React.DragEvent<HTMLDivElement>) => {
      e.preventDefault();
      dragDepthRef.current = 0;
      setDragActive(false);

      const files = Array.from(e.dataTransfer?.files ?? []);
      if (files.length === 0) return;

      let imageCount = 0;
      const injectedPaths: string[] = [];

      for (const file of files) {
        if (file.type.startsWith("image/")) {
          if (isBlockedRemoteSshSession(session)) {
            onNotifyRef.current?.(
              "Image attachment is not available for Remote SSH sessions",
              "error",
              sessionToolRef.current
            );
            continue;
          }
          try {
            const b64 = await readFileAsBase64(file);
            const res = await gatoIpc.pasteSessionImage(
              session.id,
              b64,
              file.type || "image/png"
            );
            const stagedPath = extractStagedPathFromPasteResult(res);
            if (stagedPath) {
              injectedPaths.push(stagedPath);
            }
            imageCount += 1;
          } catch (err) {
            onNotifyRef.current?.(
              `Image attach failed: ${err instanceof Error ? err.message : String(err)}`,
              "error",
              sessionToolRef.current
            );
          }
        } else {
          const withPath = file as File & { path?: string };
          if (
            typeof withPath.path === "string" &&
            withPath.path.trim().length > 0 &&
            !session.remote_machine_host
          ) {
            injectedPaths.push(withPath.path.trim());
          } else if (
            !isBlockedRemoteSshSession(session) &&
            typeof gatoIpc.uploadSessionFile === "function"
          ) {
            try {
              const b64 = await readFileAsBase64(file);
              const uploaded = await gatoIpc.uploadSessionFile(
                session.id,
                file.name || "file",
                b64,
                file.type || undefined
              );
              if (uploaded?.path) {
                injectedPaths.push(uploaded.path);
                continue;
              }
            } catch {
              // Fallback to local file path/name
            }
            const fallbackPath = extractDroppedFilePath(file);
            if (fallbackPath) injectedPaths.push(fallbackPath);
          } else {
            const pathStr = extractDroppedFilePath(file);
            if (pathStr) {
              injectedPaths.push(pathStr);
            }
          }
        }
      }

      if (injectedPaths.length > 0) {
        try {
          const written = await writePathsToTerminal(injectedPaths);
          if (written) {
            onNotifyRef.current?.(
              imageCount > 0 && imageCount === injectedPaths.length
                ? `Attached ${imageCount} ${imageCount === 1 ? "image" : "images"} to ${session.title}`
                : `Inserted ${injectedPaths.length} file ${injectedPaths.length === 1 ? "path" : "paths"}`,
              imageCount > 0 ? "success" : "info",
              sessionToolRef.current
            );
          }
        } catch (err) {
          onNotifyRef.current?.(
            `Failed to insert path: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            sessionToolRef.current
          );
        }
      } else if (imageCount > 0) {
        onNotifyRef.current?.(
          `Attached ${imageCount} ${imageCount === 1 ? "image" : "images"} to ${session.title}`,
          "success",
          sessionToolRef.current
        );
      }
    },
    [
      session.id,
      session.remote_machine_host,
      session.ssh_host,
      session.title,
      writePathsToTerminal,
    ]
  );

  // Clipboard image paste support directly onto the terminal pane
  const handlePaste = useCallback(
    async (e: React.ClipboardEvent<HTMLDivElement>) => {
      const items = Array.from(e.clipboardData?.items ?? []);
      const imageItem = items.find((it) => it.type.startsWith("image/"));
      if (!imageItem) return;
      const file = imageItem.getAsFile();
      if (!file) return;

      e.preventDefault();
      if (isBlockedRemoteSshSession(session)) {
        onNotifyRef.current?.(
          "Clipboard image paste is not available for Remote SSH sessions",
          "error",
          sessionToolRef.current
        );
        return;
      }
      try {
        const b64 = await readFileAsBase64(file);
        const res = await gatoIpc.pasteSessionImage(
          session.id,
          b64,
          file.type || "image/png"
        );
        const stagedPath = extractStagedPathFromPasteResult(res);
        if (stagedPath) {
          await writePathsToTerminal([stagedPath]);
        }
        onNotifyRef.current?.(
          `Pasted screenshot to ${session.title}`,
          "success",
          sessionToolRef.current
        );
      } catch (err) {
        onNotifyRef.current?.(
          `Screenshot paste failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          sessionToolRef.current
        );
      }
    },
    [
      session.id,
      session.remote_machine_host,
      session.ssh_host,
      session.title,
      writePathsToTerminal,
    ]
  );

  const currentStatus: SlotStatusInfo = useMemo(
    () => slotStatuses[activeSlotKey] ?? { state: "connecting" },
    [slotStatuses, activeSlotKey]
  );

  const currentOsc: SlotOscState = useMemo(
    () =>
      slotOscStates[activeSlotKey] ?? {
        cwd: null,
        lastExitCode: null,
        progress: null,
        agentStatus: null,
      },
    [slotOscStates, activeSlotKey]
  );

  // Allow pressing `Enter` when viewing a paused agent, exited shell, or closed Lazygit to resume immediately
  const canEnterResume =
    currentStatus.state === "paused" ||
    ((paneKind === "terminal" || paneKind === "lazygit") &&
      currentStatus.state === "exited" &&
      currentStatus.lazygitExitKind !== "not-installed" &&
      currentStatus.lazygitExitKind !== "not-git-repo");

  useEffect(() => {
    if (!isActive || !canEnterResume) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (
        e.key !== "Enter" ||
        e.metaKey ||
        e.ctrlKey ||
        e.altKey ||
        e.shiftKey ||
        e.isComposing
      ) {
        return;
      }
      if (!isResumeEnterShortcutTarget(e.target)) return;
      e.preventDefault();
      void handleResume();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isActive, canEnterResume, handleResume]);

  const lazygitInstallCommand = useMemo(() => {
    if (isSshTerminal) {
      return "brew install lazygit || go install github.com/jesseduffield/lazygit@latest";
    }
    return isMac
      ? "brew install lazygit"
      : "go install github.com/jesseduffield/lazygit@latest";
  }, [isMac, isSshTerminal]);

  const handleCopyInstallCommand = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(lazygitInstallCommand);
      setCopiedInstallCmd(true);
      if (copiedInstallTimerRef.current !== null) {
        window.clearTimeout(copiedInstallTimerRef.current);
      }
      copiedInstallTimerRef.current = window.setTimeout(() => {
        copiedInstallTimerRef.current = null;
        setCopiedInstallCmd(false);
      }, 1500);
    } catch {
      onNotifyRef.current?.(
        "Could not copy install command",
        "error",
        sessionToolRef.current
      );
    }
  }, [lazygitInstallCommand]);

  const slotContainerPaddingClass =
    paneKind === "lazygit"
      ? "px-1.5 py-1"
      : paneKind === "terminal"
        ? "px-3 py-2"
        : "px-4 py-3";

  const showUtilityBar =
    paneKind === "agent" ||
    paneKind === "container_terminal" ||
    (paneKind === "terminal" &&
      Boolean(
        currentOsc.cwd ||
          currentOsc.agentStatus ||
          isSshTerminal ||
          showLocalEchoToggle
      ));

  const savedAgoLabel = useMemo(
    () => formatRelativeSavedTime(currentStatus.savedAtMs),
    [currentStatus.savedAtMs]
  );

  // Delay the connecting spinner by 180ms so fast (< 2ms) muxd attaches feel
  // genuinely instantaneous with zero dimmed overlay flash.
  useEffect(() => {
    if (currentStatus.state !== "connecting") {
      setShowConnectingOverlay(false);
      return;
    }
    setShowConnectingOverlay(false);
    const timer = window.setTimeout(() => {
      setShowConnectingOverlay(true);
    }, CONNECTING_SPINNER_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [activeSlotKey, currentStatus.state]);

  return (
    <div
      data-testid="terminal-pane"
      data-pane-kind={paneKind}
      data-terminal-index={normalizedTerminalIndex}
      data-drop-target="terminal"
      data-drop-session-id={session.id}
      data-drop-active={isActive ? "true" : "false"}
      className="relative w-full h-full flex-1 min-w-0 min-h-0 overflow-hidden select-text"
      style={{ backgroundColor: "var(--gato-bg)" }}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onPaste={handlePaste}
      onClick={() => {
        const rt = runtimesRef.current.get(activeSlotKey);
        if (rt && !rt.disposed && rt.connected && !hasBlockingModalOpen()) {
          rt.term.focus();
          onFocusRef.current?.();
        }
      }}
    >
      {/* OSC 9;4 Top Progress Bar */}
      {currentOsc.progress && currentOsc.progress.state !== 0 && (
        <div
          data-testid="terminal-osc-progress"
          data-progress-state={currentOsc.progress.state}
          className="pointer-events-none absolute inset-x-0 top-0 z-20 h-[2.5px] overflow-hidden bg-[var(--gato-surface)]"
        >
          <div
            className={`h-full transition-all duration-150 ${
              currentOsc.progress.state === 3 ? "animate-pulse" : ""
            }`}
            style={{
              width:
                currentOsc.progress.state === 3
                  ? "100%"
                  : `${Math.max(4, currentOsc.progress.percent)}%`,
              backgroundColor:
                currentOsc.progress.state === 2
                  ? "var(--gato-error)"
                  : currentOsc.progress.state === 4
                    ? "var(--gato-waiting)"
                    : "var(--gato-accent)",
            }}
          />
        </div>
      )}

      {/* Floating Top-Right Terminal Utility Bar (NEVER shown on Lazygit; unobtrusive & minimal on raw Shell) */}
      {showUtilityBar && (
        <div
          data-testid="terminal-utility-bar"
          onClick={(e) => e.stopPropagation()}
          className="pointer-events-none absolute top-2 right-3 z-20 flex max-w-[90%] flex-wrap items-center justify-end gap-1.5 select-none"
        >
          {currentOsc.cwd && (
            <span
              data-testid="terminal-osc-cwd"
              title={currentOsc.cwd}
              className="pointer-events-auto inline-flex max-w-[200px] items-center gap-1 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--gato-dimmed)]"
            >
              <Folder className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
              <span className="truncate">{formatCompactCwd(currentOsc.cwd)}</span>
            </span>
          )}

          {currentOsc.agentStatus && (
            <span
              data-testid="terminal-osc-status"
              title={
                currentOsc.agentStatus.msg ||
                currentOsc.agentStatus.blocked ||
                currentOsc.agentStatus.state
              }
              className="pointer-events-auto inline-flex max-w-[220px] items-center gap-1 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--gato-text)]"
            >
              <span
                className="h-1.5 w-1.5 shrink-0 rounded-full"
                style={{
                  backgroundColor:
                    currentOsc.agentStatus.blocked ||
                    currentOsc.agentStatus.state.toLowerCase() === "waiting"
                      ? "var(--gato-waiting)"
                      : currentOsc.agentStatus.state.toLowerCase() === "error"
                        ? "var(--gato-error)"
                        : "var(--gato-running)",
                }}
              />
              <span className="truncate">
                {currentOsc.agentStatus.blocked
                  ? `${currentOsc.agentStatus.state} (${currentOsc.agentStatus.blocked})`
                  : currentOsc.agentStatus.state}
                {currentOsc.agentStatus.msg
                  ? ` · ${currentOsc.agentStatus.msg}`
                  : ""}
              </span>
            </span>
          )}

          {paneKind !== "terminal" && currentOsc.lastExitCode !== null && (
            <span
              data-testid="terminal-osc-exit"
              title={`Last command exited with code ${currentOsc.lastExitCode}`}
              className="pointer-events-auto inline-flex items-center gap-1 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 py-0.5 font-mono text-[10.5px] font-semibold tabular-nums"
              style={{
                color:
                  currentOsc.lastExitCode === 0
                    ? "var(--gato-running)"
                    : "var(--gato-error)",
              }}
            >
              <span>{currentOsc.lastExitCode === 0 ? "✓" : "✗"}</span>
              <span>{currentOsc.lastExitCode}</span>
            </span>
          )}

          {(isSshTerminal || showLocalEchoToggle) && (
            <button
              type="button"
              role="switch"
              aria-checked={localEchoEnabled}
              data-testid="terminal-local-echo-toggle"
              onClick={() => setLocalEchoEnabled((v) => !v)}
              title="Optimistic dim local echo for high-RTT SSH terminals (reconciled on next PTY output)"
              className={`pointer-events-auto inline-flex h-6 items-center gap-1 rounded-full border px-2 font-mono text-[10.5px] font-medium transition-colors cursor-pointer ${
                localEchoEnabled
                  ? "border-[rgb(var(--gato-accent-rgb)/0.55)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)]"
                  : "border-[var(--glass-edge)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <Radio className="h-3 w-3 shrink-0" />
              <span>Local Echo</span>
            </button>
          )}

          {paneKind !== "terminal" && (
            <button
              type="button"
              data-testid="terminal-reset-btn"
              aria-label="Reset Terminal"
              title="Reset Terminal (unwedge mouse, bracketed paste, alt-screen & Kitty modes)"
              onClick={() => void handleResetTerminal()}
              className="pointer-events-auto inline-flex h-6 items-center gap-1 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 text-[10.5px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <RotateCcw className="h-3 w-3 shrink-0" />
              <span className="hidden sm:inline">Reset</span>
            </button>
          )}
        </div>
      )}
      {/* DOM-preserved warm pool of up to 8 live xterm instances */}
      {warmSlots.map((slot) => {
        const visible = slot.slotKey === activeSlotKey;
        return (
          <div
            key={slot.slotKey}
            data-slot-key={slot.slotKey}
            className={`w-full h-full box-border flex ${slotContainerPaddingClass}`}
            style={
              visible
                ? {
                    position: "absolute",
                    inset: 0,
                    visibility: "visible",
                    zIndex: 1,
                  }
                : {
                    position: "absolute",
                    inset: 0,
                    visibility: "hidden",
                    pointerEvents: "none",
                    zIndex: -1,
                  }
            }
          >
            <div
              ref={(el) => {
                if (el) {
                  containerNodesRef.current.set(slot.slotKey, el);
                } else {
                  containerNodesRef.current.delete(slot.slotKey);
                }
              }}
              className="w-full h-full flex-1 min-w-0 min-h-0"
            />
          </div>
        );
      })}

      {/* Cold attach connecting overlay (only shown if attach exceeds 180ms; solid opaque pill) */}
      {currentStatus.state === "connecting" && showConnectingOverlay && (
        <div
          className="absolute inset-0 z-10 flex items-center justify-center pointer-events-none"
          style={{ backgroundColor: "var(--gato-bg)" }}
        >
          <div className="flex items-center gap-2 rounded-full border border-[var(--gato-border)] bg-[var(--gato-elevated)] px-3.5 py-1.5 text-xs font-medium shadow-sm">
            <RefreshCw
              className="w-3.5 h-3.5 animate-spin"
              style={{ color: "var(--gato-accent)" }}
            />
            <span style={{ color: "var(--gato-text)" }}>
              Attaching {paneKind === "agent" ? session.title : paneKind}…
            </span>
          </div>
        </div>
      )}

      {/* Calm bottom pill when displaying saved/paused agent dialogue (agent pane ONLY) */}
      {paneKind === "agent" &&
        currentStatus.state === "paused" &&
        currentStatus.hasSnapshot && (
          <div className="pointer-events-none absolute inset-x-0 bottom-4 z-20 flex justify-center px-4">
            <div
              data-testid="terminal-paused-pill"
              className="liquid-glass-composer pointer-events-auto inline-flex max-w-full items-center gap-3 rounded-full py-1.5 pl-3.5 pr-1.5 text-xs"
            >
              <span className="inline-flex min-w-0 items-center gap-2">
                <span
                  className="h-2 w-2 shrink-0 rounded-full"
                  style={{ backgroundColor: "var(--gato-dimmed)" }}
                  aria-hidden="true"
                />
                <span
                  className="truncate font-medium"
                  style={{ color: "var(--gato-text)" }}
                >
                  Dialogue paused
                </span>
                {savedAgoLabel && (
                  <span
                    className="hidden sm:inline shrink-0 text-[11px]"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    · Saved {savedAgoLabel}
                  </span>
                )}
              </span>
              <button
                type="button"
                onClick={() => void handleResume()}
                className="liquid-glass-pill inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full px-3 text-[11.5px] font-medium cursor-pointer transition-opacity hover:opacity-90"
                style={{
                  backgroundColor: "rgb(var(--gato-accent-rgb) / 0.24)",
                  borderColor: "rgb(var(--gato-accent-rgb) / 0.5)",
                  color: "var(--gato-text)",
                }}
              >
                <Play className="w-3 h-3 fill-current" />
                <span>Resume</span>
                <kbd className="gato-kbd ml-0.5 text-[9.5px]">↵</kbd>
              </button>
            </div>
          </div>
        )}

      {/* Calm paused prompt when stopped agent session has no saved snapshot yet */}
      {paneKind === "agent" &&
        currentStatus.state === "paused" &&
        !currentStatus.hasSnapshot && (
          <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center p-6">
            <div
              data-testid="terminal-paused-empty"
              className="liquid-glass-composer pointer-events-auto flex max-w-sm flex-col items-center gap-3 rounded-2xl px-6 py-5 text-center"
            >
              <div className="space-y-1">
                <h3
                  className="text-[13px] font-semibold"
                  style={{ color: "var(--gato-text)" }}
                >
                  Dialogue paused
                </h3>
                <p
                  className="text-xs leading-relaxed"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  Resume to pick up right where this session left off.
                </p>
              </div>
              <button
                type="button"
                onClick={() => void handleResume()}
                className="liquid-glass-pill inline-flex h-8 items-center gap-1.5 rounded-full px-3.5 text-xs font-medium cursor-pointer transition-opacity hover:opacity-90"
                style={{
                  backgroundColor: "rgb(var(--gato-accent-rgb) / 0.24)",
                  borderColor: "rgb(var(--gato-accent-rgb) / 0.5)",
                  color: "var(--gato-text)",
                }}
              >
                <Play className="w-3 h-3 fill-current" />
                <span>Resume</span>
                <kbd className="gato-kbd ml-0.5 text-[9.5px]">↵</kbd>
              </button>
            </div>
          </div>
        )}

      {/* Clean, minimal Raw Shell exit bar (NEVER "Dialogue paused") */}
      {paneKind === "terminal" && currentStatus.state === "exited" && (
        <div className="pointer-events-none absolute inset-x-0 bottom-4 z-20 flex justify-center px-4">
          <div
            data-testid="terminal-shell-exited-bar"
            className="pointer-events-auto inline-flex max-w-full items-center gap-3 rounded-full border border-[var(--gato-border)] bg-[var(--gato-elevated)] py-1.5 pl-3.5 pr-1.5 text-xs shadow-md"
          >
            <span className="inline-flex min-w-0 items-center gap-2">
              <TerminalIcon
                className="h-3.5 w-3.5 shrink-0"
                style={{ color: "var(--gato-dimmed)" }}
              />
              <span
                className="truncate font-medium"
                style={{ color: "var(--gato-text)" }}
              >
                Shell exited
              </span>
            </span>
            <button
              type="button"
              data-testid="terminal-new-shell-btn"
              onClick={() => void handleResume()}
              className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-3 text-[11.5px] font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
              style={{
                backgroundColor: "var(--gato-surface)",
                borderColor: "var(--gato-accent)",
                color: "var(--gato-text)",
              }}
            >
              <Play
                className="w-3 h-3 fill-current"
                style={{ color: "var(--gato-accent)" }}
              />
              <span>New Shell</span>
              <kbd className="gato-kbd ml-0.5 text-[9.5px]">↵</kbd>
            </button>
          </div>
        </div>
      )}

      {/* Lazygit missing binary overlay (solid opaque card + copyable install command + Patch fallback) */}
      {paneKind === "lazygit" &&
        currentStatus.state === "exited" &&
        currentStatus.lazygitExitKind === "not-installed" && (
          <div
            data-testid="lazygit-not-installed-overlay"
            className="absolute inset-0 z-20 flex items-center justify-center p-6"
            style={{ backgroundColor: "var(--gato-bg)" }}
          >
            <div className="max-w-md w-full rounded-2xl border border-[var(--gato-border)] bg-[var(--gato-elevated)] p-5 flex flex-col items-center text-center gap-3.5 shadow-md">
              <div className="w-10 h-10 rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] flex items-center justify-center">
                <GitBranch
                  className="w-5 h-5"
                  style={{ color: "var(--gato-accent)" }}
                />
              </div>
              <div className="space-y-1">
                <h3
                  className="text-sm font-semibold"
                  style={{ color: "var(--gato-text)" }}
                >
                  {isSshTerminal
                    ? `Install lazygit on ${session.remote_machine_host || session.ssh_host}`
                    : "Install lazygit"}
                </h3>
                <p
                  className="text-xs leading-relaxed"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  Lazygit was not found on PATH. Install it for interactive git
                  staging and diffs, or switch to Patch View.
                </p>
              </div>
              <div className="w-full flex items-center justify-between gap-2 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-input-bg)] px-3 py-2 text-left">
                <code
                  data-testid="lazygit-install-command"
                  className="font-mono text-[11px] truncate select-all"
                  style={{ color: "var(--gato-text)" }}
                >
                  {lazygitInstallCommand}
                </code>
                <button
                  type="button"
                  onClick={() => void handleCopyInstallCommand()}
                  title="Copy install command"
                  aria-label="Copy install command"
                  className="shrink-0 inline-flex items-center gap-1 rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2 py-1 text-[10.5px] font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
                  style={{ color: "var(--gato-text)" }}
                >
                  {copiedInstallCmd ? (
                    <>
                      <Check
                        className="w-3 h-3"
                        style={{ color: "var(--gato-running)" }}
                      />
                      <span>Copied</span>
                    </>
                  ) : (
                    <>
                      <Copy className="w-3 h-3" />
                      <span>Copy</span>
                    </>
                  )}
                </button>
              </div>
              <div className="flex flex-wrap items-center justify-center gap-2 pt-0.5">
                {lazygitFallbackToPatch && (
                  <button
                    type="button"
                    data-testid="lazygit-switch-to-patch-btn"
                    onClick={lazygitFallbackToPatch}
                    className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-3.5 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                    style={{ color: "var(--gato-text)" }}
                  >
                    <FileDiff
                      className="w-3.5 h-3.5"
                      style={{ color: "var(--gato-accent)" }}
                    />
                    <span>Switch to Patch View</span>
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void handleResume()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-3 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <RefreshCw className="w-3.5 h-3.5" />
                  <span>Retry</span>
                </button>
              </div>
            </div>
          </div>
        )}

      {/* Lazygit non-git workspace overlay (solid opaque card + Patch fallback) */}
      {paneKind === "lazygit" &&
        currentStatus.state === "exited" &&
        currentStatus.lazygitExitKind === "not-git-repo" && (
          <div
            data-testid="lazygit-not-git-overlay"
            className="absolute inset-0 z-20 flex items-center justify-center p-6"
            style={{ backgroundColor: "var(--gato-bg)" }}
          >
            <div className="max-w-sm w-full rounded-2xl border border-[var(--gato-border)] bg-[var(--gato-elevated)] p-5 flex flex-col items-center text-center gap-3 shadow-md">
              <div className="w-10 h-10 rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] flex items-center justify-center">
                <GitBranch
                  className="w-5 h-5"
                  style={{ color: "var(--gato-dimmed)" }}
                />
              </div>
              <div className="space-y-1">
                <h3
                  className="text-sm font-semibold"
                  style={{ color: "var(--gato-text)" }}
                >
                  Not a Git repository
                </h3>
                <p
                  className="text-xs leading-relaxed"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  Initialize git in this workspace to use Lazygit, or switch to
                  Patch View.
                </p>
              </div>
              <div className="flex flex-wrap items-center justify-center gap-2 pt-0.5">
                {lazygitFallbackToPatch && (
                  <button
                    type="button"
                    data-testid="lazygit-switch-to-patch-btn"
                    onClick={lazygitFallbackToPatch}
                    className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-3.5 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                    style={{ color: "var(--gato-text)" }}
                  >
                    <FileDiff
                      className="w-3.5 h-3.5"
                      style={{ color: "var(--gato-accent)" }}
                    />
                    <span>Switch to Patch View</span>
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void handleResume()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-3 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <RefreshCw className="w-3.5 h-3.5" />
                  <span>Retry</span>
                </button>
              </div>
            </div>
          </div>
        )}

      {/* Lazygit clean exit (`q`) overlay (solid opaque bar; NEVER "Dialogue paused") */}
      {paneKind === "lazygit" &&
        currentStatus.state === "exited" &&
        currentStatus.lazygitExitKind !== "not-installed" &&
        currentStatus.lazygitExitKind !== "not-git-repo" && (
          <div
            data-testid="lazygit-closed-overlay"
            className="absolute inset-0 z-20 flex items-center justify-center p-6"
            style={{ backgroundColor: "var(--gato-bg)" }}
          >
            <div className="inline-flex flex-wrap items-center justify-center gap-2.5 rounded-full border border-[var(--gato-border)] bg-[var(--gato-elevated)] py-1.5 pl-4 pr-2 text-xs shadow-md">
              <span className="inline-flex items-center gap-2">
                <GitBranch
                  className="h-3.5 w-3.5 shrink-0"
                  style={{ color: "var(--gato-dimmed)" }}
                />
                <span
                  className="font-medium"
                  style={{ color: "var(--gato-text)" }}
                >
                  Lazygit closed
                </span>
              </span>
              <button
                type="button"
                data-testid="lazygit-reopen-btn"
                onClick={() => void handleResume()}
                className="inline-flex h-7 items-center gap-1.5 rounded-full border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-3 text-[11.5px] font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                style={{ color: "var(--gato-text)" }}
              >
                <Play
                  className="w-3 h-3 fill-current"
                  style={{ color: "var(--gato-accent)" }}
                />
                <span>Reopen</span>
                <kbd className="gato-kbd ml-0.5 text-[9.5px]">↵</kbd>
              </button>
              {lazygitFallbackToPatch && (
                <button
                  type="button"
                  data-testid="lazygit-switch-to-patch-btn"
                  onClick={lazygitFallbackToPatch}
                  className="inline-flex h-7 items-center gap-1.5 rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-3 text-[11.5px] font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <FileDiff className="w-3 h-3" />
                  <span>Switch to Patch</span>
                </button>
              )}
            </div>
          </div>
        )}

      {/* Disconnected / error overlay with 1-click resume & reconnect (solid opaque) */}
      {(currentStatus.state === "error" ||
        (currentStatus.state === "exited" &&
          paneKind !== "terminal" &&
          paneKind !== "lazygit")) && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center p-6"
          style={{ backgroundColor: "var(--gato-bg)" }}
        >
          <div className="max-w-md w-full rounded-2xl border border-[var(--gato-border)] bg-[var(--gato-elevated)] p-5 flex flex-col items-center text-center gap-3 shadow-md">
            <div
              className="w-10 h-10 rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] flex items-center justify-center"
            >
              {currentStatus.state === "error" ? (
                <AlertCircle className="w-5 h-5" style={{ color: "var(--gato-error)" }} />
              ) : (
                <TerminalIcon className="w-5 h-5" style={{ color: "var(--gato-accent)" }} />
              )}
            </div>
            <div>
              <h3 className="text-sm font-semibold" style={{ color: "var(--gato-text)" }}>
                {currentStatus.state === "error"
                  ? `Could not attach ${paneKind}`
                  : `${paneKind === "agent" ? session.title : paneKind} disconnected`}
              </h3>
              {currentStatus.detail && (
                <p
                  className="mt-1 text-xs leading-relaxed break-words"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  {currentStatus.detail}
                </p>
              )}
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                onClick={() => void handleResume()}
                className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-3.5 py-1.5 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                style={{ color: "var(--gato-text)" }}
              >
                <Play className="w-3.5 h-3.5" style={{ color: "var(--gato-accent)" }} />
                <span>
                  {paneKind === "agent" && session.status === "Stopped"
                    ? "Resume"
                    : "Reconnect"}
                </span>
              </button>
              {paneKind === "lazygit" && lazygitFallbackToPatch && (
                <button
                  type="button"
                  data-testid="lazygit-switch-to-patch-btn"
                  onClick={lazygitFallbackToPatch}
                  className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-3.5 py-1.5 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <FileDiff className="w-3.5 h-3.5" />
                  <span>Switch to Patch View</span>
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* Drag-and-drop overlay */}
      {showTerminalDropOverlay && (
        <div
          data-testid="terminal-drop-overlay"
          className="absolute inset-2 z-30 rounded-xl border-2 border-dashed flex items-center justify-center pointer-events-none"
          style={{
            borderColor: "var(--gato-accent)",
            backgroundColor: "var(--gato-surface)",
            opacity: 0.94,
          }}
        >
          <div className="liquid-glass-pill flex items-center gap-2.5 rounded-full px-4 py-2 text-xs font-medium">
            <Upload className="w-4 h-4" style={{ color: "var(--gato-accent)" }} />
            <span style={{ color: "var(--gato-text)" }}>
              Drop files to insert path into terminal
            </span>
            <ImageIcon className="w-3.5 h-3.5" style={{ color: "var(--gato-dimmed)" }} />
          </div>
        </div>
      )}

      {/* Subtle font-zoom pill */}
      {zoomToast && (
        <div className="absolute bottom-3 right-3 z-20 pointer-events-none">
          <div
            className="liquid-glass-pill rounded-full px-2.5 py-1 text-[11px] font-mono tabular-nums"
            style={{ color: "var(--gato-text)" }}
          >
            {zoomToast}
          </div>
        </div>
      )}
    </div>
  );
});
