/**
 * Shared file-upload, attachment, Tauri v2 native drag-and-drop routing,
 * cross-pane custom window events, and OSC/terminal helper utilities for
 * Gato Desktop.
 *
 * Follows the canonical shared contract (`#13` Sections B & C):
 * - Window events:
 *   - `gato:inject-chat-prompt` (`{ sessionId, prompt, autoSend? }`)
 *   - `gato:stage-dropped-files` (`{ sessionId, paths, target: 'chat' | 'terminal' }`)
 *   - `gato:new-session-with-files` (`{ paths }`)
 *   - `gato:reset-terminal` (`{ sessionId }`)
 * - Tauri v2 `getCurrentWebview().onDragDropEvent` singleton bridge (safely
 *   guarded when running in jsdom/browser tests).
 */

import type { GatoSession, StagedFileResult } from "./ipc";

// ============================================================================
// Canonical Cross-Pane Window Event Constants & Payloads (#13 Section C)
// ============================================================================

export const GATO_INJECT_CHAT_PROMPT_EVENT = "gato:inject-chat-prompt";
export const GATO_STAGE_DROPPED_FILES_EVENT = "gato:stage-dropped-files";
export const GATO_NEW_SESSION_WITH_FILES_EVENT = "gato:new-session-with-files";
export const GATO_RESET_TERMINAL_EVENT = "gato:reset-terminal";

/** Escape sequence to unwind wedged TUI mouse/bracketed-paste/alt-screen/Kitty modes. */
export const RESET_TERMINAL_SEQUENCE =
  "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[>0u";

export interface InjectChatPromptDetail {
  sessionId: string;
  prompt: string;
  autoSend?: boolean;
}

export interface StageDroppedFilesDetail {
  sessionId: string;
  paths: string[];
  target: "chat" | "terminal";
}

export interface NewSessionWithFilesDetail {
  paths: string[];
}

export interface ResetTerminalDetail {
  sessionId: string;
}

export type DropTargetKind =
  | "chat"
  | "terminal"
  | "empty-stage"
  | "new-session-modal";

export interface NativeDragHoverState {
  active: boolean;
  target: DropTargetKind | null;
  sessionId: string | null;
  paths: string[];
}

export type NativeDragDropPayload =
  | {
      type: "enter";
      paths: string[];
      position?: { x: number; y: number };
    }
  | {
      type: "over";
      position?: { x: number; y: number };
    }
  | {
      type: "drop";
      paths: string[];
      position?: { x: number; y: number };
    }
  | {
      type: "leave";
    };

// ============================================================================
// Unified Composer Attachment Model (Images + Arbitrary Files)
// ============================================================================

export type AttachmentIconKind =
  | "image"
  | "pdf"
  | "code"
  | "data"
  | "video"
  | "doc"
  | "file";

export interface AttachedFileItem {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  isImage: boolean;
  /** Absolute or workspace-accessible path returned by backend staging / paste. */
  stagedPath?: string;
  /** Workspace-relative path (e.g. `.aoe-uploads/123-spec.pdf`) if staged. */
  relativePath?: string;
  /** Base64 content for HTML5/clipboard uploads & ACP prompts. */
  dataBase64?: string;
  /** Data URL or local media URL preview for image chips. */
  previewUrl?: string;
  /** Original OS file path before staging (if known). */
  localPath?: string;
}

// ============================================================================
// Remote SSH Capability Guard (#11 Root Cause #6)
// ============================================================================

/**
 * Synced remote machines (`remote_machine_host` set) proxy HTTP APIs cleanly
 * over the SSH daemon tunnel and MUST NOT be blocked from file upload, paste,
 * or `@` workspace mentions. Only legacy raw SSH sessions without a synced
 * remote machine host are restricted.
 */
export function isBlockedRemoteSshSession(
  session: Pick<GatoSession, "ssh_host" | "remote_machine_host"> | null | undefined,
): boolean {
  if (!session) return false;
  return Boolean(session.ssh_host && !session.remote_machine_host);
}

// ============================================================================
// File Metadata, Formatting & Path Injection Helpers
// ============================================================================

const IMAGE_EXTENSIONS = new Set([
  "png",
  "jpg",
  "jpeg",
  "gif",
  "webp",
  "bmp",
  "svg",
  "ico",
  "avif",
  "heic",
  "heif",
  "tif",
  "tiff",
]);

const VIDEO_EXTENSIONS = new Set([
  "mp4",
  "mov",
  "webm",
  "mkv",
  "avi",
  "m4v",
]);

const CODE_EXTENSIONS = new Set([
  "ts",
  "tsx",
  "js",
  "jsx",
  "mjs",
  "cjs",
  "rs",
  "py",
  "go",
  "java",
  "kt",
  "swift",
  "c",
  "cc",
  "cpp",
  "h",
  "hpp",
  "cs",
  "rb",
  "php",
  "sh",
  "zsh",
  "bash",
  "fish",
  "sql",
  "html",
  "css",
  "scss",
  "vue",
  "svelte",
  "lua",
  "zig",
  "nix",
  "dockerfile",
]);

const DATA_EXTENSIONS = new Set([
  "json",
  "jsonl",
  "csv",
  "tsv",
  "yaml",
  "yml",
  "toml",
  "xml",
  "ini",
  "env",
  "parquet",
]);

const DOC_EXTENSIONS = new Set([
  "md",
  "mdx",
  "txt",
  "rtf",
  "doc",
  "docx",
  "odt",
  "tex",
  "org",
  "rst",
  "log",
]);

const EXTENSION_MIME_MAP: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  svg: "image/svg+xml",
  bmp: "image/bmp",
  avif: "image/avif",
  pdf: "application/pdf",
  json: "application/json",
  csv: "text/csv",
  tsv: "text/tab-separated-values",
  md: "text/markdown",
  txt: "text/plain",
  log: "text/plain",
  html: "text/html",
  css: "text/css",
  js: "text/javascript",
  ts: "text/typescript",
  tsx: "text/typescript",
  jsx: "text/javascript",
  rs: "text/x-rust",
  py: "text/x-python",
  yaml: "application/yaml",
  yml: "application/yaml",
  toml: "application/toml",
  xml: "application/xml",
  mp4: "video/mp4",
  mov: "video/quicktime",
  webm: "video/webm",
  zip: "application/zip",
};

export function basenameFromPath(filePath: string): string {
  const clean = filePath.trim().replace(/[\\/]+$/, "");
  if (!clean) return "file";
  const idx = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  return idx >= 0 ? clean.slice(idx + 1) || "file" : clean;
}

export function fileExtension(filename: string): string {
  const base = basenameFromPath(filename);
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return "";
  return base.slice(dot + 1).toLowerCase();
}

export function inferMimeFromFilename(filename: string): string {
  const ext = fileExtension(filename);
  return (ext && EXTENSION_MIME_MAP[ext]) || "application/octet-stream";
}

export function isImageFile(name: string, mime?: string | null): boolean {
  if (mime && mime.trim().toLowerCase().startsWith("image/")) return true;
  const ext = fileExtension(name);
  return Boolean(ext && IMAGE_EXTENSIONS.has(ext));
}

export function classifyFileIconKind(
  name: string,
  mime?: string | null,
): AttachmentIconKind {
  const normalizedMime = (mime ?? "").trim().toLowerCase();
  const ext = fileExtension(name);
  if (normalizedMime.startsWith("image/") || IMAGE_EXTENSIONS.has(ext)) {
    return "image";
  }
  if (normalizedMime === "application/pdf" || ext === "pdf") {
    return "pdf";
  }
  if (normalizedMime.startsWith("video/") || VIDEO_EXTENSIONS.has(ext)) {
    return "video";
  }
  if (DATA_EXTENSIONS.has(ext) || normalizedMime.includes("json") || normalizedMime.includes("csv")) {
    return "data";
  }
  if (CODE_EXTENSIONS.has(ext)) {
    return "code";
  }
  if (DOC_EXTENSIONS.has(ext) || normalizedMime.startsWith("text/")) {
    return "doc";
  }
  return "file";
}

export function formatFileSize(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) {
    const kb = bytes / 1024;
    return kb < 10 ? `${kb.toFixed(1)} KB` : `${Math.round(kb)} KB`;
  }
  if (bytes < 1024 * 1024 * 1024) {
    const mb = bytes / (1024 * 1024);
    return mb < 10 ? `${mb.toFixed(1)} MB` : `${Math.round(mb)} MB`;
  }
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

export function shellQuotePath(value: string): string {
  if (!value) return "''";
  if (/^[a-zA-Z0-9_./:@%+=,-]+$/.test(value)) return value;
  return `'${value.replace(/'/g, "'\\''")}'`;
}

/**
 * Combine staged file paths and optional prompt text for PTY/session input.
 * Always yields a non-empty string when at least one staged path is present,
 * ensuring uploading or dropping files with ZERO text sends them cleanly.
 */
export function buildPtyAttachmentInput(
  stagedPaths: readonly string[],
  promptText: string,
): string {
  const cleanPaths = stagedPaths
    .map((p) => p.trim())
    .filter((p) => p.length > 0)
    .map(shellQuotePath);
  const trimmedPrompt = promptText.trim();
  if (cleanPaths.length === 0) return trimmedPrompt;
  const pathPrefix = cleanPaths.join(" ");
  if (!trimmedPrompt) return pathPrefix;
  return `${pathPrefix} ${trimmedPrompt}`;
}

/** Extract `{ path }` from `paste_session_image` IPC result safely. */
export function extractStagedPathFromPasteResult(result: unknown): string | null {
  if (!result) return null;
  if (typeof result === "string" && result.trim().length > 0) {
    return result.trim();
  }
  if (typeof result === "object") {
    const rec = result as Record<string, unknown>;
    if (typeof rec.path === "string" && rec.path.trim().length > 0) {
      return rec.path.trim();
    }
    if (
      typeof rec.relative_path === "string" &&
      rec.relative_path.trim().length > 0
    ) {
      return rec.relative_path.trim();
    }
  }
  return null;
}

export function readFileAsBase64Payload(
  file: File,
): Promise<{ dataBase64: string; previewUrl: string }> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () =>
      reject(new Error(`Failed to read ${file.name || "file"}`));
    reader.onload = () => {
      const dataUrl = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = dataUrl.indexOf(",");
      const dataBase64 = commaIdx >= 0 ? dataUrl.slice(commaIdx + 1) : dataUrl;
      const previewUrl = isImageFile(file.name, file.type) ? dataUrl : "";
      resolve({ dataBase64, previewUrl });
    };
    reader.readAsDataURL(file);
  });
}

export function stagedResultToAttachedItem(
  res: StagedFileResult,
  extras?: {
    dataBase64?: string;
    previewUrl?: string;
    localPath?: string;
  },
): AttachedFileItem {
  return {
    id: `att-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    name: res.name || basenameFromPath(res.path),
    mimeType: res.mime || inferMimeFromFilename(res.name || res.path),
    size: typeof res.size === "number" ? res.size : 0,
    isImage: Boolean(res.is_image || isImageFile(res.name || res.path, res.mime)),
    stagedPath: res.path,
    relativePath: res.relative_path,
    dataBase64: extras?.dataBase64,
    previewUrl: extras?.previewUrl,
    localPath: extras?.localPath,
  };
}

// ============================================================================
// Pending Pre-Staged Attachments Hand-off (NewSessionModal -> SessionChatPane)
// ============================================================================

const pendingSessionAttachments = new Map<string, AttachedFileItem[]>();

export function setPendingSessionAttachments(
  sessionId: string,
  items: AttachedFileItem[],
): void {
  if (!sessionId || items.length === 0) return;
  const existing = pendingSessionAttachments.get(sessionId) ?? [];
  pendingSessionAttachments.set(sessionId, [...existing, ...items]);
}

export function consumePendingSessionAttachments(
  sessionId: string,
): AttachedFileItem[] {
  if (!sessionId) return [];
  const items = pendingSessionAttachments.get(sessionId);
  if (!items || items.length === 0) return [];
  pendingSessionAttachments.delete(sessionId);
  return items;
}

// ============================================================================
// Pending Dropped Files Buffer for Lazy-Mounted NewSessionModal
// ============================================================================

let pendingNewSessionFiles: string[] = [];

export function queuePendingNewSessionFiles(paths: readonly string[]): void {
  const clean = paths.map((p) => p.trim()).filter((p) => p.length > 0);
  if (clean.length === 0) return;
  const merged = new Set(pendingNewSessionFiles);
  for (const p of clean) merged.add(p);
  pendingNewSessionFiles = Array.from(merged);
}

export function consumePendingNewSessionFiles(): string[] {
  if (pendingNewSessionFiles.length === 0) return [];
  const copy = [...pendingNewSessionFiles];
  pendingNewSessionFiles = [];
  return copy;
}

export function peekPendingNewSessionFiles(): readonly string[] {
  return pendingNewSessionFiles;
}

// ============================================================================
// Window Event Dispatch Helpers
// ============================================================================

export function dispatchInjectChatPrompt(detail: InjectChatPromptDetail): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<InjectChatPromptDetail>(GATO_INJECT_CHAT_PROMPT_EVENT, {
      detail,
    }),
  );
}

export function dispatchStageDroppedFiles(detail: StageDroppedFilesDetail): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<StageDroppedFilesDetail>(GATO_STAGE_DROPPED_FILES_EVENT, {
      detail,
    }),
  );
}

export function dispatchNewSessionWithFiles(paths: readonly string[]): void {
  const clean = paths.map((p) => p.trim()).filter((p) => p.length > 0);
  if (clean.length === 0) return;
  queuePendingNewSessionFiles(clean);
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<NewSessionWithFilesDetail>(GATO_NEW_SESSION_WITH_FILES_EVENT, {
      detail: { paths: clean },
    }),
  );
}

export function dispatchResetTerminal(sessionId: string): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<ResetTerminalDetail>(GATO_RESET_TERMINAL_EVENT, {
      detail: { sessionId },
    }),
  );
}

// ============================================================================
// Tauri v2 Native Drag-and-Drop Singleton Bridge & Hit-Test Router
// ============================================================================

const INITIAL_HOVER_STATE: NativeDragHoverState = {
  active: false,
  target: null,
  sessionId: null,
  paths: [],
};

let nativeDragHoverState: NativeDragHoverState = INITIAL_HOVER_STATE;
const nativeDragHoverListeners = new Set<() => void>();

function notifyHoverListeners(): void {
  for (const listener of nativeDragHoverListeners) {
    try {
      listener();
    } catch {
      // ignore subscriber errors
    }
  }
}

function setNativeDragHoverState(next: NativeDragHoverState): void {
  if (
    nativeDragHoverState.active === next.active &&
    nativeDragHoverState.target === next.target &&
    nativeDragHoverState.sessionId === next.sessionId &&
    nativeDragHoverState.paths.length === next.paths.length
  ) {
    return;
  }
  nativeDragHoverState = next;
  notifyHoverListeners();
}

export function getNativeDragHoverSnapshot(): NativeDragHoverState {
  return nativeDragHoverState;
}

export function subscribeNativeDragHover(listener: () => void): () => void {
  nativeDragHoverListeners.add(listener);
  return () => {
    nativeDragHoverListeners.delete(listener);
  };
}

function isValidDropTarget(value: string | null): value is DropTargetKind {
  return (
    value === "chat" ||
    value === "terminal" ||
    value === "empty-stage" ||
    value === "new-session-modal"
  );
}

function extractDropTargetInfo(
  el: Element | null,
): { target: DropTargetKind; sessionId: string | null } | null {
  if (!el) return null;
  const matched = el.closest("[data-drop-target]");
  if (!matched) return null;
  const attr = matched.getAttribute("data-drop-target");
  if (!isValidDropTarget(attr)) return null;
  const sessionId = matched.getAttribute("data-drop-session-id") || null;
  return { target: attr, sessionId };
}

/**
 * Resolve which Gato drop zone (`chat`, `terminal`, `new-session-modal`, or
 * `empty-stage`) sits beneath the Tauri v2 drag-drop cursor position.
 *
 * Tauri v2 reports `PhysicalPosition` (physical pixels relative to webview
 * top-left), whereas DOM hit-testing expects CSS logical pixels (`pos / dpr`).
 */
export function resolveDropTargetAtPosition(
  position?: { x: number; y: number } | null,
): { target: DropTargetKind; sessionId: string | null } | null {
  if (typeof document === "undefined") return null;

  // If NewSessionModal is open, prioritize drops landing inside or over it.
  const modalTarget = document.querySelector('[data-drop-target="new-session-modal"]');
  if (position && typeof document.elementFromPoint === "function") {
    const dpr =
      typeof window !== "undefined" && Number.isFinite(window.devicePixelRatio) && window.devicePixelRatio > 0
        ? window.devicePixelRatio
        : 1;
    const lx = position.x / dpr;
    const ly = position.y / dpr;
    const hitLogical = extractDropTargetInfo(document.elementFromPoint(lx, ly));
    if (hitLogical) return hitLogical;
    if (dpr !== 1) {
      const hitRaw = extractDropTargetInfo(
        document.elementFromPoint(position.x, position.y),
      );
      if (hitRaw) return hitRaw;
    }
  }

  // Fallback bounding-rect scan (helpful in jsdom where elementFromPoint is absent/stubbed)
  if (position) {
    const dpr =
      typeof window !== "undefined" && Number.isFinite(window.devicePixelRatio) && window.devicePixelRatio > 0
        ? window.devicePixelRatio
        : 1;
    const lx = position.x / dpr;
    const ly = position.y / dpr;
    const candidates = Array.from(document.querySelectorAll("[data-drop-target]"));
    for (const candidate of candidates) {
      const rect = candidate.getBoundingClientRect();
      if (
        rect.width > 0 &&
        rect.height > 0 &&
        lx >= rect.left &&
        lx <= rect.right &&
        ly >= rect.top &&
        ly <= rect.bottom
      ) {
        const info = extractDropTargetInfo(candidate);
        if (info) return info;
      }
    }
  }

  // Final deterministic fallback when dropping near chrome/edges
  if (modalTarget) {
    return { target: "new-session-modal", sessionId: null };
  }
  const emptyStage = document.querySelector('[data-drop-target="empty-stage"]');
  if (emptyStage) {
    return { target: "empty-stage", sessionId: null };
  }
  const activePane =
    document.querySelector('[data-drop-target="chat"][data-drop-active="true"]') ??
    document.querySelector('[data-drop-target="terminal"][data-drop-active="true"]') ??
    document.querySelector('[data-drop-target="chat"]') ??
    document.querySelector('[data-drop-target="terminal"]');
  return extractDropTargetInfo(activePane);
}

/**
 * Route a Tauri v2 `onDragDropEvent` payload to the appropriate hover overlay
 * or cross-pane CustomEvent (`gato:stage-dropped-files` / `gato:new-session-with-files`).
 */
export function handleNativeDragDropPayload(
  payload: NativeDragDropPayload,
): void {
  if (payload.type === "leave") {
    setNativeDragHoverState(INITIAL_HOVER_STATE);
    return;
  }

  if (payload.type === "enter") {
    const resolved = resolveDropTargetAtPosition(payload.position);
    setNativeDragHoverState({
      active: true,
      target: resolved?.target ?? null,
      sessionId: resolved?.sessionId ?? null,
      paths: Array.isArray(payload.paths) ? [...payload.paths] : [],
    });
    return;
  }

  if (payload.type === "over") {
    const resolved = resolveDropTargetAtPosition(payload.position);
    setNativeDragHoverState({
      active: true,
      target: resolved?.target ?? nativeDragHoverState.target,
      sessionId: resolved?.sessionId ?? nativeDragHoverState.sessionId,
      paths: nativeDragHoverState.paths,
    });
    return;
  }

  if (payload.type === "drop") {
    const resolved =
      resolveDropTargetAtPosition(payload.position) ??
      (nativeDragHoverState.target
        ? {
            target: nativeDragHoverState.target,
            sessionId: nativeDragHoverState.sessionId,
          }
        : null);
    const paths = (Array.isArray(payload.paths) ? payload.paths : [])
      .map((p) => p.trim())
      .filter((p) => p.length > 0);
    setNativeDragHoverState(INITIAL_HOVER_STATE);
    if (paths.length === 0) return;

    if (resolved?.target === "chat" && resolved.sessionId) {
      dispatchStageDroppedFiles({
        sessionId: resolved.sessionId,
        paths,
        target: "chat",
      });
      return;
    }
    if (resolved?.target === "terminal" && resolved.sessionId) {
      dispatchStageDroppedFiles({
        sessionId: resolved.sessionId,
        paths,
        target: "terminal",
      });
      return;
    }
    // `empty-stage`, `new-session-modal`, or no active session -> open/populate NewSessionModal
    dispatchNewSessionWithFiles(paths);
  }
}

let bridgeInitialized = false;
let bridgeUnlisten: (() => void) | null = null;
let newSessionWindowListenerBound = false;

function handleExternalNewSessionEvent(ev: Event): void {
  const custom = ev as CustomEvent<NewSessionWithFilesDetail>;
  const paths = custom.detail?.paths;
  if (Array.isArray(paths) && paths.length > 0) {
    queuePendingNewSessionFiles(paths);
  }
}

export function isTauriDesktopRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    ("__TAURI_INTERNALS__" in window || "__TAURI__" in window)
  );
}

/**
 * Initialize the singleton Tauri v2 `getCurrentWebview().onDragDropEvent`
 * bridge once per window lifecycle. Completely safe in jsdom / plain browser
 * environments (graceful no-op when Tauri runtime is absent).
 */
export function ensureNativeDragDropBridge(): void {
  if (typeof window === "undefined") return;

  if (!newSessionWindowListenerBound) {
    newSessionWindowListenerBound = true;
    window.addEventListener(
      GATO_NEW_SESSION_WITH_FILES_EVENT,
      handleExternalNewSessionEvent,
    );
  }

  if (bridgeInitialized || !isTauriDesktopRuntime()) {
    return;
  }
  bridgeInitialized = true;

  void import("@tauri-apps/api/webview")
    .then(async (mod) => {
      if (typeof mod.getCurrentWebview !== "function") return;
      const webview = mod.getCurrentWebview();
      if (!webview || typeof webview.onDragDropEvent !== "function") return;
      const unlisten = await webview.onDragDropEvent((event) => {
        if (event && event.payload) {
          handleNativeDragDropPayload(
            event.payload as unknown as NativeDragDropPayload,
          );
        }
      });
      if (bridgeInitialized) {
        bridgeUnlisten = unlisten;
      } else {
        unlisten();
      }
    })
    .catch(() => {
      bridgeInitialized = false;
    });
}

/** Test-only reset helper so Vitest cases start from a clean slate. */
export function resetNativeDragDropForTests(): void {
  if (bridgeUnlisten) {
    try {
      bridgeUnlisten();
    } catch {
      // ignore
    }
    bridgeUnlisten = null;
  }
  bridgeInitialized = false;
  if (newSessionWindowListenerBound && typeof window !== "undefined") {
    window.removeEventListener(
      GATO_NEW_SESSION_WITH_FILES_EVENT,
      handleExternalNewSessionEvent,
    );
    newSessionWindowListenerBound = false;
  }
  pendingNewSessionFiles = [];
  pendingSessionAttachments.clear();
  nativeDragHoverState = INITIAL_HOVER_STATE;
  notifyHoverListeners();
}

// ============================================================================
// Terminal OSC Protocol Parsers (OSC 7, 9;4, 133, 7501)
// ============================================================================

export interface Osc133Event {
  kind: "A" | "B" | "C" | "D";
  exitCode?: number;
}

export interface Osc9ProgressState {
  /** 0 = hidden, 1 = normal, 2 = error, 3 = indeterminate, 4 = paused */
  state: 0 | 1 | 2 | 3 | 4;
  percent: number;
}

export interface Osc7501Status {
  state: string;
  blocked?: string;
  msg?: string;
}

/** Parse `OSC 7` live working directory (`file://host/path/to/dir`). */
export function parseOsc7Cwd(data: string): string | null {
  const trimmed = data.trim();
  if (!trimmed) return null;
  let rawPath = trimmed;
  if (trimmed.toLowerCase().startsWith("file://")) {
    const withoutScheme = trimmed.slice("file://".length);
    const firstSlash = withoutScheme.indexOf("/");
    if (firstSlash < 0) return null;
    rawPath = withoutScheme.slice(firstSlash);
  }
  try {
    const decoded = decodeURIComponent(rawPath);
    return decoded.trim() || null;
  } catch {
    return rawPath.trim() || null;
  }
}

/** Shorten a live CWD path for a compact terminal header badge. */
export function formatCompactCwd(cwd: string): string {
  const clean = cwd.trim().replace(/\/+$/, "") || "/";
  const homeMatch = /^\/(?:Users|home)\/[^/]+(\/.*)?$/.exec(clean);
  const display = homeMatch ? `~${homeMatch[1] ?? ""}` : clean;
  if (display.length <= 34) return display;
  const parts = display.split("/").filter(Boolean);
  if (parts.length <= 2) return display;
  const prefix = display.startsWith("~") ? "~" : "";
  return `${prefix}/…/${parts.slice(-2).join("/")}`;
}

/** Parse `OSC 133` shell integration markers (`A`, `B`, `C`, `D[;exitCode]`). */
export function parseOsc133Event(data: string): Osc133Event | null {
  const trimmed = data.trim();
  if (!trimmed) return null;
  const parts = trimmed.split(";");
  const marker = parts[0]?.trim().toUpperCase();
  if (marker !== "A" && marker !== "B" && marker !== "C" && marker !== "D") {
    return null;
  }
  if (marker === "D" && parts.length > 1) {
    const rawCode = parts[1]?.trim();
    if (rawCode && /^-?\d+$/.test(rawCode)) {
      return { kind: "D", exitCode: Number.parseInt(rawCode, 10) };
    }
  }
  return { kind: marker };
}

/** Parse `OSC 9;4;<state>[;<percent>]` ConEmu/Ghostty progress bar sequence. */
export function parseOsc9Progress(data: string): Osc9ProgressState | null {
  const trimmed = data.trim();
  if (!trimmed.startsWith("4;")) return null;
  const parts = trimmed.split(";");
  const stateNum = Number.parseInt(parts[1] ?? "", 10);
  if (
    stateNum !== 0 &&
    stateNum !== 1 &&
    stateNum !== 2 &&
    stateNum !== 3 &&
    stateNum !== 4
  ) {
    return null;
  }
  const rawPct = parts[2] !== undefined ? Number.parseInt(parts[2], 10) : 0;
  const percent = Number.isFinite(rawPct)
    ? Math.max(0, Math.min(100, rawPct))
    : 0;
  return { state: stateNum, percent };
}

/**
 * Parse `OSC 7501` Orca Program Status Protocol payloads.
 * Supports:
 * - Capability query `?` (returns `null`, not a visual badge)
 * - JSON object: `{"state":"waiting","blocked":"permission","msg":"Approve bash"}`
 * - Semicolon key=value: `state=running;msg=Building;blocked=question`
 * - Bare state token: `running`, `waiting`, `idle`, `done`, `clear`
 */
export function parseOsc7501Status(data: string): Osc7501Status | null {
  const trimmed = data.trim();
  if (!trimmed || trimmed === "?") return null;

  if (trimmed.startsWith("{")) {
    try {
      const parsed = JSON.parse(trimmed) as Record<string, unknown>;
      const state =
        typeof parsed.state === "string"
          ? parsed.state.trim()
          : typeof parsed.status === "string"
            ? parsed.status.trim()
            : "";
      if (!state || state.toLowerCase() === "clear" || state.toLowerCase() === "none") {
        return { state: "clear" };
      }
      return {
        state,
        blocked: typeof parsed.blocked === "string" ? parsed.blocked.trim() || undefined : undefined,
        msg:
          typeof parsed.msg === "string"
            ? parsed.msg.trim() || undefined
            : typeof parsed.message === "string"
              ? parsed.message.trim() || undefined
              : undefined,
      };
    } catch {
      return null;
    }
  }

  if (trimmed.includes("=")) {
    const map: Record<string, string> = {};
    for (const part of trimmed.split(";")) {
      const eq = part.indexOf("=");
      if (eq <= 0) continue;
      const key = part.slice(0, eq).trim().toLowerCase();
      const val = part.slice(eq + 1).trim();
      if (key) map[key] = val;
    }
    const state = (map.state || map.status || "").trim();
    if (!state || state.toLowerCase() === "clear" || state.toLowerCase() === "none") {
      return { state: "clear" };
    }
    return {
      state,
      blocked: map.blocked || undefined,
      msg: map.msg || map.message || undefined,
    };
  }

  const lower = trimmed.toLowerCase();
  if (lower === "clear" || lower === "none") {
    return { state: "clear" };
  }
  return { state: trimmed };
}

/** Format token count compactly (e.g. `12.4k`, `1.2M`). */
export function formatCompactTokens(tokens: number | null | undefined): string {
  if (tokens == null || !Number.isFinite(tokens) || tokens <= 0) return "0";
  if (tokens < 1000) return `${Math.round(tokens)}`;
  if (tokens < 1_000_000) {
    const k = tokens / 1000;
    return k < 10 ? `${k.toFixed(1)}k` : `${Math.round(k)}k`;
  }
  return `${(tokens / 1_000_000).toFixed(2)}M`;
}
