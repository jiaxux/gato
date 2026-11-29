/**
 * GPU-accelerated WebGL `xterm.js` terminal pane with a DOM-preserved warm LRU
 * pool (capacity 8) for 0ms session/pane switching, live theme synchronization,
 * font zoom (`Cmd/Ctrl +`, `-`, `0`), zero-overhead localhost dev-server port
 * detection, and Orca-style drag-and-drop image/file injection.
 */

import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import type { WebglAddon } from "@xterm/addon-webgl";
import {
  AlertCircle,
  Image as ImageIcon,
  Play,
  RefreshCw,
  Terminal as TerminalIcon,
  Upload,
} from "lucide-react";
import {
  gatoIpc,
  type GatoSession,
  type PtyEvent,
  type PtyPaneKind,
  type ThemePalette,
} from "../lib/ipc";
import { themeToXterm } from "../lib/theme";
import type { ToastTone } from "../lib/uiTypes";

const MAX_WARM_SLOTS = 8;
const MAX_DETECTED_PORTS_PER_SLOT = 6;
const HIDDEN_WRITE_FLUSH_MS = 100;
const WRITE_BURST_FLUSH_BYTES = 256 * 1024;
const DEFAULT_FONT_SIZE = 13.5;
const MIN_FONT_SIZE = 10;
const MAX_FONT_SIZE = 24;
const FONT_STORAGE_KEY = "gato-desktop:terminal-font-size";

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

export interface PendingTerminalCommand {
  id: number;
  text: string;
}

export interface TerminalPaneProps {
  session: GatoSession;
  paneKind: PtyPaneKind;
  theme: ThemePalette;
  /** Platform flag so macOS Ctrl+* terminal control keys never collide with Cmd+* app shortcuts. */
  isMac?: boolean;
  /** Whether this pane is the currently active/visible focus target. */
  isActive?: boolean;
  /** Fires once per newly detected localhost port emitted in terminal output. */
  onPortDetected?: (sessionId: string, port: number) => void;
  /** Toast notification callback. */
  onNotify?: (message: string, tone?: ToastTone) => void;
  /** Notify parent when a stopped session was started from the pane overlay. */
  onRefreshSessions?: () => void;
  /** Optional command queued by `▶ Run` or `@path` insert to write once attached. */
  pendingCommand?: PendingTerminalCommand | null;
  onPendingCommandConsumed?: (id: number) => void;
}

type SlotConnectionState = "connecting" | "connected" | "exited" | "error";

interface WarmSlotMeta {
  slotKey: string;
  sessionId: string;
  paneKind: PtyPaneKind;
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
  slotKey: string;
  sessionId: string;
  paneKind: PtyPaneKind;
  ptyKey: string | null;
  term: Terminal;
  fitAddon: FitAddon;
  webglAddon: WebglAddon | null;
  webglLoading: boolean;
  webglDesired: boolean;
  container: HTMLDivElement;
  resizeObserver: ResizeObserver;
  resizeTimer: number | null;
  pendingChunks: Uint8Array[];
  pendingBytes: number;
  flushRafId: number | null;
  flushTimerId: number | null;
  decoder: TextDecoder;
  detectedPorts: Set<number>;
  connected: boolean;
  attaching: boolean;
  stale: boolean;
  lastCols: number;
  lastRows: number;
  disposed: boolean;
}

interface SlotStatusInfo {
  state: SlotConnectionState;
  detail?: string;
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
 * Match App.tsx's exact platform modifier guard so macOS `Ctrl+P/N/K/B/Y/\` and
 * `Ctrl+-` reach the terminal/readline/tmux cleanly while `Cmd+*` (macOS) /
 * `Ctrl+*` (Linux) handle zoom & app-level shortcuts.
 */
export function classifyTerminalShortcut(
  ev: {
    type: string;
    key: string;
    metaKey: boolean;
    ctrlKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
  },
  isMac: boolean
): TerminalShortcutAction {
  if (ev.type !== "keydown") return null;
  const mod = isMac
    ? ev.metaKey && !ev.ctrlKey && !ev.altKey
    : ev.ctrlKey && !ev.metaKey && !ev.altKey;
  if (!mod) return null;

  const k = ev.key.toLowerCase();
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
    (!ev.shiftKey && k === "g") ||
    (ev.shiftKey && k === "u")
  ) {
    return "passthrough";
  }
  return null;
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

function loadSavedFontSize(): number {
  try {
    const raw = window.localStorage.getItem(FONT_STORAGE_KEY);
    if (!raw) return DEFAULT_FONT_SIZE;
    const parsed = Number.parseFloat(raw);
    if (Number.isFinite(parsed)) {
      return Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, parsed));
    }
  } catch {
    // Ignore storage access errors in private contexts
  }
  return DEFAULT_FONT_SIZE;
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
  isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform),
  isActive = true,
  onPortDetected,
  onNotify,
  onRefreshSessions,
  pendingCommand,
  onPendingCommandConsumed,
}) => {
  const ownerIdRef = useRef<symbol>(Symbol("terminal-pane"));
  const activeSlotKey = `${session.id}:${paneKind}`;

  const [warmSlots, setWarmSlots] = useState<WarmSlotMeta[]>(() => [
    {
      slotKey: activeSlotKey,
      sessionId: session.id,
      paneKind,
      title: session.title,
      workingDir: session.project_path,
      tool: session.tool,
      yoloMode: session.yolo_mode,
      sshHost: session.ssh_host,
      sshRemoteTmux: session.ssh_remote_tmux,
      profile: session.profile,
      lastUsed: Date.now(),
    },
  ]);

  const [slotStatuses, setSlotStatuses] = useState<Record<string, SlotStatusInfo>>({});
  const [fontSize, setFontSize] = useState<number>(loadSavedFontSize);
  const [zoomToast, setZoomToast] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);

  const runtimesRef = useRef<Map<string, LiveSlotRuntime>>(new Map());
  const containerNodesRef = useRef<Map<string, HTMLDivElement>>(new Map());
  const themeRef = useRef<ThemePalette>(theme);
  const fontSizeRef = useRef<number>(fontSize);
  const activeSlotKeyRef = useRef<string>(activeSlotKey);
  const isMacRef = useRef<boolean>(isMac);
  const isActiveRef = useRef<boolean>(isActive);
  const onPortDetectedRef = useRef(onPortDetected);
  const onNotifyRef = useRef(onNotify);
  const zoomTimerRef = useRef<number | null>(null);
  const dragDepthRef = useRef(0);

  themeRef.current = theme;
  fontSizeRef.current = fontSize;
  activeSlotKeyRef.current = activeSlotKey;
  isMacRef.current = isMac;
  isActiveRef.current = isActive;
  onPortDetectedRef.current = onPortDetected;
  onNotifyRef.current = onNotify;

  const setSlotStatus = useCallback((slotKey: string, info: SlotStatusInfo) => {
    setSlotStatuses((prev) => {
      const existing = prev[slotKey];
      if (existing && existing.state === info.state && existing.detail === info.detail) {
        return prev;
      }
      return { ...prev, [slotKey]: info };
    });
  }, []);

  const flashZoomPill = useCallback((size: number) => {
    const pct = Math.round((size / DEFAULT_FONT_SIZE) * 100);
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
      setFontSize((prev) => {
        const next = Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, updater(prev)));
        if (next !== prev) {
          try {
            window.localStorage.setItem(FONT_STORAGE_KEY, String(next));
          } catch {
            // ignore
          }
        }
        flashZoomPill(next);
        return next;
      });
    },
    [flashZoomPill]
  );

  // Maintain warm LRU list up to MAX_WARM_SLOTS (8)
  useEffect(() => {
    setWarmSlots((prev) => {
      const now = Date.now();
      const idx = prev.findIndex((s) => s.slotKey === activeSlotKey);
      const updatedMeta: WarmSlotMeta = {
        slotKey: activeSlotKey,
        sessionId: session.id,
        paneKind,
        title: session.title,
        workingDir: session.project_path,
        tool: session.tool,
        yoloMode: session.yolo_mode,
        sshHost: session.ssh_host,
        sshRemoteTmux: session.ssh_remote_tmux,
        profile: session.profile,
        lastUsed: now,
      };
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
          cur.lastUsed = now;
          return prev;
        }
        const copy = [...prev];
        copy[idx] = updatedMeta;
        return copy;
      }
      const next = [...prev, updatedMeta];
      if (next.length > MAX_WARM_SLOTS) {
        // Evict least-recently used non-active slot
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
    });
  }, [
    activeSlotKey,
    session.id,
    session.title,
    session.project_path,
    session.tool,
    session.yolo_mode,
    session.ssh_host,
    session.ssh_remote_tmux,
    session.profile,
    paneKind,
  ]);

  const detachSlotWebgl = useCallback((rt: LiveSlotRuntime) => {
    rt.webglDesired = false;
    if (rt.webglAddon) {
      try {
        rt.webglAddon.dispose();
      } catch {
        // ignore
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
      } catch {
        rt.webglAddon = null;
      }
    });
  }, []);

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

    const merged = concatUint8Arrays(chunks, totalBytes);
    rt.term.write(merged);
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
    rt.disposed = true;
    clearPendingWrites(rt);
    if (rt.resizeTimer !== null) {
      window.clearTimeout(rt.resizeTimer);
      rt.resizeTimer = null;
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
    if (activeSlotOwners.get(rt.slotKey) === ownerIdRef.current) {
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

      rt.attaching = true;
      rt.stale = false;
      activeSlotOwners.set(rt.slotKey, ownerIdRef.current);
      setSlotStatus(rt.slotKey, { state: "connecting" });

      try {
        try {
          rt.fitAddon.fit();
        } catch {
          // container might still be settling
        }
        const cols = Math.max(20, rt.term.cols || 100);
        const rows = Math.max(5, rt.term.rows || 30);
        rt.lastCols = cols;
        rt.lastRows = rows;

        const handleEvent = (ev: PtyEvent) => {
          if (rt.disposed) return;
          if (ev.event === "data") {
            if (!ev.data) return;
            try {
              const bytes = decodeBase64ToBytes(ev.data);
              enqueueSlotWrite(rt, bytes);
            } catch {
              // ignore malformed frame
            }
          } else if (ev.event === "exited") {
            flushPendingWrites(rt);
            rt.connected = false;
            setSlotStatus(rt.slotKey, {
              state: "exited",
              detail: ev.reason || "Terminal session disconnected",
            });
          }
        };

        const runAttach = () => {
          const attachParams = {
            sessionId: meta.sessionId,
            title: meta.title,
            workingDir: meta.workingDir,
            paneKind: meta.paneKind,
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
            await gatoIpc.openTerminal(meta.sessionId, 0);
          }
        }

        let res;
        try {
          res = await runAttach();
        } catch (firstErr) {
          const msg = firstErr instanceof Error ? firstErr.message : String(firstErr);
          const isMissingPane =
            msg.includes("No live") || msg.toLowerCase().includes("not found");
          if (isMissingPane && (meta.paneKind === "agent" || meta.paneKind === "terminal")) {
            if (meta.paneKind === "agent") {
              await gatoIpc.ensureSession(meta.sessionId);
            } else {
              await gatoIpc.openTerminal(meta.sessionId, 0);
            }
            res = await runAttach();
          } else {
            throw firstErr;
          }
        }

        if (rt.disposed) {
          const currentOwner = activeSlotOwners.get(rt.slotKey);
          if (currentOwner === undefined || currentOwner === ownerIdRef.current) {
            if (currentOwner === ownerIdRef.current) {
              activeSlotOwners.delete(rt.slotKey);
            }
            void gatoIpc.ptyDetach(res.key).catch(() => {});
          }
          return;
        }
        rt.ptyKey = res.key;
        rt.connected = true;
        setSlotStatus(rt.slotKey, { state: "connected" });

        // Fit once more after attach to align exact viewport geometry
        requestAnimationFrame(() => {
          if (rt.disposed || activeSlotKeyRef.current !== rt.slotKey) return;
          try {
            rt.fitAddon.fit();
            if (rt.ptyKey && (rt.term.cols !== rt.lastCols || rt.term.rows !== rt.lastRows)) {
              rt.lastCols = rt.term.cols;
              rt.lastRows = rt.term.rows;
              void gatoIpc.ptyResize(rt.ptyKey, rt.term.cols, rt.term.rows);
            }
            rt.term.focus();
          } catch {
            // ignore
          }
        });
      } catch (err) {
        if (rt.disposed) return;
        rt.connected = false;
        const msg = err instanceof Error ? err.message : String(err);
        setSlotStatus(rt.slotKey, { state: "error", detail: msg });
      } finally {
        rt.attaching = false;
      }
    },
    [enqueueSlotWrite, flushPendingWrites, setSlotStatus]
  );

  // Ensure active slot has a mounted xterm instance and is attached
  useEffect(() => {
    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    if (!meta) return;
    const container = containerNodesRef.current.get(activeSlotKey);
    if (!container) return;

    let rt = runtimesRef.current.get(activeSlotKey);
    if (!rt) {
      const term = new Terminal({
        fontFamily:
          '"SF Mono", "JetBrains Mono", "Fira Code", Menlo, Monaco, Consolas, monospace',
        fontSize: fontSizeRef.current,
        lineHeight: 1.32,
        fontWeight: "400",
        fontWeightBold: "600",
        letterSpacing: 0,
        cursorBlink: isActiveRef.current,
        cursorStyle: "block",
        cursorInactiveStyle: "outline",
        allowProposedApi: true,
        allowTransparency: false,
        scrollback: 10000,
        macOptionIsMeta: true,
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
          adjustFontSize(() => DEFAULT_FONT_SIZE);
          return false;
        }
        if (action === "passthrough") {
          return false;
        }
        return true;
      });

      const resizeObserver = new ResizeObserver(() => {
        const current = runtimesRef.current.get(activeSlotKey);
        if (!current || current.disposed || activeSlotKeyRef.current !== current.slotKey) {
          return;
        }
        if (current.resizeTimer !== null) {
          window.clearTimeout(current.resizeTimer);
        }
        current.resizeTimer = window.setTimeout(() => {
          current.resizeTimer = null;
          if (current.disposed || activeSlotKeyRef.current !== current.slotKey) return;
          if (current.container.clientWidth < 40 || current.container.clientHeight < 40) {
            return;
          }
          try {
            current.fitAddon.fit();
            const cols = current.term.cols;
            const rows = current.term.rows;
            if (
              current.ptyKey &&
              current.connected &&
              (cols !== current.lastCols || rows !== current.lastRows)
            ) {
              current.lastCols = cols;
              current.lastRows = rows;
              void gatoIpc.ptyResize(current.ptyKey, cols, rows);
            }
          } catch {
            // ignore
          }
        }, 45);
      });

      resizeObserver.observe(container);

      const newRuntime: LiveSlotRuntime = {
        slotKey: activeSlotKey,
        sessionId: meta.sessionId,
        paneKind: meta.paneKind,
        ptyKey: null,
        term,
        fitAddon,
        webglAddon: null,
        webglLoading: false,
        webglDesired: false,
        container,
        resizeObserver,
        resizeTimer: null,
        pendingChunks: [],
        pendingBytes: 0,
        flushRafId: null,
        flushTimerId: null,
        decoder: new TextDecoder("utf-8", { fatal: false }),
        detectedPorts: new Set<number>(),
        connected: false,
        attaching: false,
        stale: false,
        lastCols: 100,
        lastRows: 30,
        disposed: false,
      };

      term.onData((data) => {
        if (newRuntime.ptyKey && newRuntime.connected) {
          void gatoIpc.ptyWrite(newRuntime.ptyKey, data).catch(() => {
            // handled via exited event if disconnected
          });
        }
      });

      runtimesRef.current.set(activeSlotKey, newRuntime);
      rt = newRuntime;
      void attachSlotPty(newRuntime, meta, false);
    } else {
      // Warm 0ms switch! Re-attach if another split pane stole or released ownership, or it exited.
      const lostOwnership =
        isTauriRuntime() &&
        activeSlotOwners.get(activeSlotKey) !== ownerIdRef.current;

      if (!rt.connected || rt.stale || lostOwnership) {
        // Clear pending chunks & reset buffer before warm replay from Rust ring so content never duplicates
        if (lostOwnership) {
          clearPendingWrites(rt);
          rt.term.reset();
        }
        void attachSlotPty(rt, meta, false);
      } else {
        // Flush any output throttled while this warm slot was hidden immediately on switch-in
        flushPendingWrites(rt);
        requestAnimationFrame(() => {
          if (!rt || rt.disposed || activeSlotKeyRef.current !== rt.slotKey) return;
          try {
            rt.fitAddon.fit();
            if (rt.ptyKey && (rt.term.cols !== rt.lastCols || rt.term.rows !== rt.lastRows)) {
              rt.lastCols = rt.term.cols;
              rt.lastRows = rt.term.rows;
              void gatoIpc.ptyResize(rt.ptyKey, rt.term.cols, rt.term.rows);
            }
            if (isActive) {
              rt.term.focus();
            }
          } catch {
            // ignore
          }
        });
      }
    }
  }, [activeSlotKey, warmSlots, isActive, adjustFontSize, attachSlotPty, clearPendingWrites, flushPendingWrites]);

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

  // Live theme propagation across all warm xterm instances
  useEffect(() => {
    const xtermTheme = themeToXterm(theme);
    for (const rt of runtimesRef.current.values()) {
      if (!rt.disposed) {
        rt.term.options.theme = xtermTheme;
      }
    }
  }, [theme]);

  // Live font size propagation across all warm xterm instances
  useEffect(() => {
    for (const rt of runtimesRef.current.values()) {
      if (!rt.disposed) {
        rt.term.options.fontSize = fontSize;
      }
    }
    const active = runtimesRef.current.get(activeSlotKeyRef.current);
    if (active && !active.disposed) {
      requestAnimationFrame(() => {
        if (active.disposed) return;
        try {
          active.fitAddon.fit();
          if (active.ptyKey && active.connected) {
            active.lastCols = active.term.cols;
            active.lastRows = active.term.rows;
            void gatoIpc.ptyResize(active.ptyKey, active.term.cols, active.term.rows);
          }
        } catch {
          // ignore
        }
      });
    }
  }, [fontSize]);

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
                "error"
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
      for (const rt of runtimes.values()) {
        disposeSlotRuntime(rt);
      }
      runtimes.clear();
    };
  }, [disposeSlotRuntime]);

  const handleReconnect = useCallback(async () => {
    const meta = warmSlots.find((s) => s.slotKey === activeSlotKey);
    const rt = runtimesRef.current.get(activeSlotKey);
    if (!meta || !rt) return;

    try {
      if (meta.paneKind === "agent" && session.status === "Stopped") {
        await gatoIpc.startSession(session.id);
        onRefreshSessions?.();
      }
      clearPendingWrites(rt);
      rt.term.reset();
      await attachSlotPty(rt, meta, true);
    } catch (err) {
      onNotifyRef.current?.(
        `Could not start terminal: ${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  }, [activeSlotKey, warmSlots, session.id, session.status, attachSlotPty, clearPendingWrites, onRefreshSessions]);

  // Orca-style drag-and-drop images (pasteSessionImage) & files (shell-quoted path)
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

      const rt = runtimesRef.current.get(activeSlotKey);
      let imageCount = 0;
      const injectedPaths: string[] = [];

      for (const file of files) {
        if (file.type.startsWith("image/")) {
          if (session.ssh_host) {
            onNotifyRef.current?.(
              "Image attachment is not available for Remote SSH sessions",
              "error"
            );
            continue;
          }
          try {
            const b64 = await readFileAsBase64(file);
            await gatoIpc.pasteSessionImage(session.id, b64, file.type || "image/png");
            imageCount += 1;
          } catch (err) {
            onNotifyRef.current?.(
              `Image attach failed: ${err instanceof Error ? err.message : String(err)}`,
              "error"
            );
          }
        } else {
          const pathStr = extractDroppedFilePath(file);
          if (pathStr) {
            injectedPaths.push(shellQuote(pathStr));
          }
        }
      }

      if (imageCount > 0) {
        onNotifyRef.current?.(
          `Attached ${imageCount} ${imageCount === 1 ? "image" : "images"} to ${session.title}`,
          "success"
        );
      }

      if (injectedPaths.length > 0 && rt?.ptyKey && rt.connected) {
        const text = `${injectedPaths.join(" ")} `;
        try {
          await gatoIpc.ptyWrite(rt.ptyKey, text);
          rt.term.focus();
          onNotifyRef.current?.(
            `Inserted ${injectedPaths.length} file ${injectedPaths.length === 1 ? "path" : "paths"}`,
            "info"
          );
        } catch (err) {
          onNotifyRef.current?.(
            `Failed to insert path: ${err instanceof Error ? err.message : String(err)}`,
            "error"
          );
        }
      }
    },
    [activeSlotKey, session.id, session.ssh_host, session.title]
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
      if (session.ssh_host) {
        onNotifyRef.current?.(
          "Clipboard image paste is not available for Remote SSH sessions",
          "error"
        );
        return;
      }
      try {
        const b64 = await readFileAsBase64(file);
        await gatoIpc.pasteSessionImage(session.id, b64, file.type || "image/png");
        onNotifyRef.current?.(`Pasted screenshot to ${session.title}`, "success");
      } catch (err) {
        onNotifyRef.current?.(
          `Screenshot paste failed: ${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      }
    },
    [session.id, session.ssh_host, session.title]
  );

  const currentStatus: SlotStatusInfo = useMemo(
    () => slotStatuses[activeSlotKey] ?? { state: "connecting" },
    [slotStatuses, activeSlotKey]
  );

  return (
    <div
      className="relative w-full h-full flex-1 min-w-0 min-h-0 overflow-hidden select-text"
      style={{ backgroundColor: "var(--gato-bg)" }}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onPaste={handlePaste}
      onClick={() => {
        const rt = runtimesRef.current.get(activeSlotKey);
        if (rt && !rt.disposed && rt.connected) {
          rt.term.focus();
        }
      }}
    >
      {/* DOM-preserved warm pool of up to 8 live xterm instances */}
      {warmSlots.map((slot) => {
        const visible = slot.slotKey === activeSlotKey;
        return (
          <div
            key={slot.slotKey}
            className="w-full h-full box-border flex px-[14px] py-[10px]"
            style={
              visible
                ? {
                    position: "relative",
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

      {/* Cold attach connecting overlay (never shown on warm 0ms switches) */}
      {currentStatus.state === "connecting" && (
        <div
          className="absolute inset-0 z-10 flex items-center justify-center pointer-events-none"
          style={{ backgroundColor: "rgb(var(--gato-bg-rgb) / 0.55)" }}
        >
          <div className="liquid-glass-pill flex items-center gap-2 rounded-full px-3.5 py-1.5 text-xs font-medium">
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

      {/* Disconnected / error overlay with 1-click start & reconnect */}
      {(currentStatus.state === "exited" || currentStatus.state === "error") && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center p-6"
          style={{ backgroundColor: "rgb(var(--gato-bg-rgb) / 0.72)" }}
        >
          <div className="liquid-glass-menu max-w-md w-full rounded-2xl p-5 flex flex-col items-center text-center gap-3">
            <div
              className="w-10 h-10 rounded-xl flex items-center justify-center"
              style={{
                backgroundColor:
                  currentStatus.state === "error"
                    ? "rgb(var(--gato-error-rgb) / 0.16)"
                    : "rgb(var(--gato-accent-rgb) / 0.14)",
              }}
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
            <button
              type="button"
              onClick={handleReconnect}
              className="liquid-glass-pill inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-medium cursor-pointer transition-opacity hover:opacity-90"
              style={{
                backgroundColor: "rgb(var(--gato-accent-rgb) / 0.22)",
                borderColor: "rgb(var(--gato-accent-rgb) / 0.45)",
                color: "var(--gato-text)",
              }}
            >
              <Play className="w-3.5 h-3.5" />
              <span>{session.status === "Stopped" ? "Start & Attach" : "Reconnect"}</span>
            </button>
          </div>
        </div>
      )}

      {/* Drag-and-drop overlay */}
      {dragActive && (
        <div
          className="absolute inset-2 z-30 rounded-xl border-2 border-dashed flex items-center justify-center pointer-events-none"
          style={{
            borderColor: "var(--gato-accent)",
            backgroundColor: "rgb(var(--gato-bg-rgb) / 0.78)",
          }}
        >
          <div className="liquid-glass-pill flex items-center gap-2.5 rounded-full px-4 py-2 text-xs font-medium">
            <Upload className="w-4 h-4" style={{ color: "var(--gato-accent)" }} />
            <span style={{ color: "var(--gato-text)" }}>
              Drop image to attach or file to insert path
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
