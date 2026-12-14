/**
 * Gato Desktop Workspace Sidebar
 * Streamlined "less is more" Apple Liquid Glass sidebar over native macOS vibrancy:
 * compact h-10 traffic-light-aligned header, single-row search + View popover,
 * calm 2-column session cards with tinted squircle agent frames, breathing status
 * pulse rings, leaf-isolated useSyncExternalStore clocks (0 root re-renders/sec),
 * and crisp Lucide bottom shelf.
 *
 * Performance invariant: ZERO `backdrop-filter` / `backdrop-blur` on repeated rows.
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
} from "react";
import { createPortal } from "react-dom";
import {
  Archive,
  ArchiveRestore,
  Bell,
  BellOff,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  ExternalLink,
  Eye,
  EyeOff,
  FileCode2,
  FileText,
  FolderOpen,
  GitBranch,
  GitCompare,
  GitFork,
  Globe,
  GripVertical,
  Layers,
  Loader2,
  MessageSquare,
  Moon,
  PanelLeftClose,
  PauseCircle,
  Pencil,
  Pin,
  PinOff,
  Play,
  Plus,
  RotateCcw,
  Search,
  Server,
  SlidersHorizontal,
  Sparkles,
  Square,
  Tag,
  Terminal,
  Trash2,
  X,
} from "lucide-react";
import type {
  ExternalOpenTarget,
  GatoSession,
  GitQuickStatus,
  ProfileInfo,
  RemoteMachineStatus,
} from "../lib/ipc";
import {
  getSessionMetaOverrideVersion,
  hubIpc,
  resolveSessionMeta,
  setLocalSessionMetaOverride,
  subscribeSessionMetaOverrides,
  WORKSPACE_STATUS_PRESETS,
} from "../lib/ipcHub";
import {
  canForkSession,
  getSessionTitleColor,
  getToolIconPath,
  SESSION_COLORS,
  type SessionColor,
  type SidebarGroupMode,
  type SidebarSortMode,
} from "../lib/uiTypes";
import {
  focusGatoPane,
  getOrderedSidebarSessionIds,
  isEditableElement,
  stepSessionId,
} from "../lib/vimNavigation";
import {
  computeDraggedDestinationTop,
  computeDragTargetIndex,
  computeEdgeScrollVelocity,
  computeRubberBandX,
  computeVariableSiblingOffsets,
  type DragSlotMetric,
} from "../lib/sidebarDragPhysics";
import {
  formatRelativeLeftAge,
  formatSessionBookmarkTooltip,
  getMutedSessionsSnapshot,
  getSessionBookmarkSnapshot,
  getSidebarOrderSnapshot,
  reorderStringList,
  setSidebarGroupOrder,
  setSidebarSessionOrder,
  subscribeMutedSessions,
  subscribeSessionBookmark,
  subscribeSidebarOrder,
  toggleSessionMuted,
  type SessionResumeSummaryKind,
} from "../lib/workspaceState";
import { isSessionSnoozed } from "../state/useGatoStore";

const GROUP_MODE_STORAGE_KEY = "gato.desktop.sidebarGroupMode";
const SORT_MODE_STORAGE_KEY = "gato.desktop.sidebarSortMode.v2";

const DRAG_ACTIVATION_PX = 5;
const DROP_SETTLE_MS = 150;
const EDGE_SCROLL_ZONE_PX = 40;
const EDGE_SCROLL_MAX_PX_PER_FRAME = 12;

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

// ============================================================================
// Leaf-Isolated Shared Clocks (useSyncExternalStore)
// - 1s clock runs ONLY while >= 1 <RunningElapsedBadge> is mounted & visible
// - 30s coarse clock updates relative ages without touching parent/card trees
// - Both pause ticks while `document.visibilityState === "hidden"` and snap
//   immediately upon returning to visible.
// ============================================================================

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

let runningClockNow = Date.now();
let runningClockTimer: number | null = null;
let runningClockVisListener: (() => void) | null = null;
const runningClockListeners = new Set<() => void>();

function notifyRunningClockListeners(): void {
  runningClockNow = Date.now();
  for (const cb of runningClockListeners) cb();
}

function subscribeRunningClock(listener: () => void): () => void {
  runningClockListeners.add(listener);
  if (runningClockListeners.size === 1 && typeof window !== "undefined") {
    runningClockNow = Date.now();
    runningClockTimer = window.setInterval(() => {
      if (isDocumentHidden()) return;
      notifyRunningClockListeners();
    }, 1000);
    if (typeof document !== "undefined") {
      runningClockVisListener = () => {
        if (!isDocumentHidden() && runningClockListeners.size > 0) {
          notifyRunningClockListeners();
        }
      };
      document.addEventListener("visibilitychange", runningClockVisListener);
    }
  }
  return () => {
    runningClockListeners.delete(listener);
    if (runningClockListeners.size === 0) {
      if (runningClockTimer !== null) {
        window.clearInterval(runningClockTimer);
        runningClockTimer = null;
      }
      if (runningClockVisListener && typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", runningClockVisListener);
        runningClockVisListener = null;
      }
    }
  };
}

function getRunningClockSnapshot(): number {
  return runningClockNow;
}

let coarseClockNow = Date.now();
let coarseClockTimer: number | null = null;
let coarseClockVisListener: (() => void) | null = null;
const coarseClockListeners = new Set<() => void>();

function notifyCoarseClockListeners(): void {
  coarseClockNow = Date.now();
  for (const cb of coarseClockListeners) cb();
}

function subscribeCoarseClock(listener: () => void): () => void {
  coarseClockListeners.add(listener);
  if (coarseClockListeners.size === 1 && typeof window !== "undefined") {
    coarseClockNow = Date.now();
    coarseClockTimer = window.setInterval(() => {
      if (isDocumentHidden()) return;
      notifyCoarseClockListeners();
    }, 30_000);
    if (typeof document !== "undefined") {
      coarseClockVisListener = () => {
        if (!isDocumentHidden() && coarseClockListeners.size > 0) {
          notifyCoarseClockListeners();
        }
      };
      document.addEventListener("visibilitychange", coarseClockVisListener);
    }
  }
  return () => {
    coarseClockListeners.delete(listener);
    if (coarseClockListeners.size === 0) {
      if (coarseClockTimer !== null) {
        window.clearInterval(coarseClockTimer);
        coarseClockTimer = null;
      }
      if (coarseClockVisListener && typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", coarseClockVisListener);
        coarseClockVisListener = null;
      }
    }
  };
}

function getCoarseClockSnapshot(): number {
  return coarseClockNow;
}

export interface WorkspaceSidebarProps {
  sessions: GatoSession[];
  workspaceOrdering: string[];
  profiles: ProfileInfo[];
  selectedProfile: string;
  onSelectProfile: (profile: string) => void;
  selectedSessionId: string | null;
  onSelectSession: (id: string) => void;
  runningSinceById: Record<string, number>;
  gitStatusBySessionId: Record<string, GitQuickStatus>;
  isMac: boolean;
  daemonRunning: boolean;
  isTauri: boolean;
  defaultSnoozeMinutes: number;
  deleteToTrash: boolean;
  configLoaded: boolean;
  initialInactiveCollapsed: boolean;
  initialArchivedCollapsed: boolean;
  onToggleSidebar: () => void;
  onFocusPrimaryPane?: () => void;
  // Actions
  onOpenNewSession: (remote?: boolean) => void;
  remoteMachines?: RemoteMachineStatus[];
  onOpenRemoteMachines?: () => void;
  onOpenRename: (session: GatoSession) => void;
  onOpenAskAgent: (session: GatoSession) => void;
  onOpenChatDrawer: () => void;
  onOpenContext: (session: GatoSession) => void;
  onOpenLazygit: (session: GatoSession) => void;
  onStartSession: (id: string) => void;
  onStopSession: (id: string) => void;
  onArchiveSession: (id: string, archived: boolean) => void;
  onSnoozeSession: (id: string, minutes: number | null) => void;
  onToggleUnread: (id: string, unread: boolean) => void;
  onPinSession: (id: string, pinned: boolean) => void;
  onSetSessionColor: (id: string, color: string | null) => void;
  forkingSessionId?: string | null;
  onForkSession: (sourceId: string) => void;
  onTrashSession: (id: string) => void;
  onRestoreSession: (id: string) => void;
  onDeleteSession: (id: string, force?: boolean) => void;
  onOpenExternal: (pathOrUrl: string, target: ExternalOpenTarget) => void;
  onSetCheckpointMeta?: (
    id: string,
    meta: { comment?: string | null; workspaceStatus?: string | null }
  ) => void | Promise<void>;
  onHibernateSession?: (id: string) => void | Promise<void>;
  onToggleMuteSession?: (id: string) => void;
}

type ShelfVariant = "inactive" | "archived" | "trash";

const COLOR_SWATCH_MAP: Record<SessionColor, { dot: string; label: string }> = {
  red: { dot: "#e46876", label: "Red" },
  amber: { dot: "#e6c384", label: "Amber" },
  green: { dot: "#98bb6c", label: "Green" },
};

const OPEN_IN_TARGETS: Array<{ target: ExternalOpenTarget; label: string }> = [
  { target: "cursor", label: "Cursor" },
  { target: "vscode", label: "VS Code" },
  { target: "zed", label: "Zed" },
  { target: "finder", label: "Finder" },
  { target: "terminal", label: "Terminal" },
];

function basename(path: string): string {
  const clean = path.replace(/\/+$/, "");
  const idx = clean.lastIndexOf("/");
  return idx >= 0 ? clean.slice(idx + 1) : clean || path;
}

function parentDirName(path: string): string {
  const clean = path.replace(/\/+$/, "");
  const parts = clean.split("/").filter(Boolean);
  if (parts.length >= 2) return parts[parts.length - 2];
  return parts[0] ?? "Workspace";
}

function formatRelativeAge(iso: string | null, nowMs: number): string {
  if (!iso) return "";
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return "";
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (diffSec < 45) return "now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
  if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d`;
  return `${Math.floor(diffSec / (86400 * 30))}mo`;
}

function formatElapsedTurn(sinceMs: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  if (mins < 60) return `${mins}m${rem.toString().padStart(2, "0")}s`;
  const hrs = Math.floor(mins / 60);
  return `${hrs}h${(mins % 60).toString().padStart(2, "0")}m`;
}

function activityTimestamp(s: GatoSession): number {
  const candidates = [s.last_accessed_at, s.idle_entered_at, s.created_at];
  let best = 0;
  for (const c of candidates) {
    if (!c) continue;
    const t = Date.parse(c);
    if (Number.isFinite(t) && t > best) best = t;
  }
  return best;
}

/** Immutable creation timestamp for stable tie-breaking (never shifts on status or clicks). */
function createdTimestamp(s: GatoSession): number {
  if (!s.created_at) return 0;
  const t = Date.parse(s.created_at);
  return Number.isFinite(t) ? t : 0;
}

function statusAttentionPriority(s: GatoSession): number {
  if (s.pinned_at) return 0;
  if (s.status === "Error") return 1;
  if (s.urgent) return 2;
  if (s.status === "Waiting") return 3;
  if (s.unread) return 4;
  if (s.status === "Running") return 5;
  if (s.status === "Starting" || s.status === "Creating") return 6;
  return 7;
}

function getToolInitials(tool: string): string {
  const clean = tool.trim().toUpperCase();
  if (!clean) return "?";
  if (clean === "SHELL") return "SH";
  return clean.slice(0, 2);
}

/** Leaf component: only this <span> re-renders every 1s while a session is Running. */
const RunningElapsedBadge = memo(function RunningElapsedBadge({
  sinceMs,
}: {
  sinceMs: number;
}) {
  const nowMs = useSyncExternalStore(
    subscribeRunningClock,
    getRunningClockSnapshot,
    getRunningClockSnapshot
  );
  return (
    <span className="font-mono text-[10px] tabular-nums opacity-85">
      {formatElapsedTurn(sinceMs, nowMs)}
    </span>
  );
});

/** Leaf component: updates relative age every 30s without re-rendering SessionCard. */
const RelativeAgeLabel = memo(function RelativeAgeLabel({
  iso,
}: {
  iso: string | null;
}) {
  const nowMs = useSyncExternalStore(
    subscribeCoarseClock,
    getCoarseClockSnapshot,
    getCoarseClockSnapshot
  );
  const text = formatRelativeAge(iso, nowMs);
  if (!text) return null;
  return <span className="text-[var(--gato-hint)]">{text}</span>;
});

/** Inner leaf: updates "Left 5m" on the 30s coarse clock without re-rendering parent rows. */
const RelativeLeftBadge = memo(function RelativeLeftBadge({
  timestampMs,
}: {
  timestampMs: number;
}) {
  const nowMs = useSyncExternalStore(
    subscribeCoarseClock,
    getCoarseClockSnapshot,
    getCoarseClockSnapshot
  );
  const text = formatRelativeLeftAge(timestampMs, nowMs);
  if (!text) return null;
  return (
    <span className="ml-auto shrink-0 font-mono text-[9.5px] tabular-nums opacity-85">
      {text}
    </span>
  );
});

function ResumeSummaryIcon({ kind }: { kind: SessionResumeSummaryKind }) {
  const cls = "h-2.5 w-2.5 shrink-0 opacity-65";
  switch (kind) {
    case "files":
      return <FileCode2 className={cls} />;
    case "diff":
      return <GitCompare className={cls} />;
    case "preview":
      return <Globe className={cls} />;
    case "lazygit":
      return <GitBranch className={cls} />;
    case "terminal":
    case "agent":
      return <Terminal className={cls} />;
    case "chat":
    default:
      return <MessageSquare className={cls} />;
  }
}

/**
 * Quiet leaf-isolated "where & when left off" line for unselected sidebar cards.
 * Subscribes only to this session's bookmark snapshot so noisy scroll updates
 * never re-render this leaf or any sibling card. Zero `backdrop-filter`.
 */
export const SessionResumeLine = memo(function SessionResumeLine({
  sessionId,
  selected,
}: {
  sessionId: string;
  selected: boolean;
}) {
  const subscribe = useCallback(
    (cb: () => void) => subscribeSessionBookmark(sessionId, cb),
    [sessionId]
  );
  const getSnapshot = useCallback(
    () => getSessionBookmarkSnapshot(sessionId),
    [sessionId]
  );
  const bookmark = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);

  if (selected || !bookmark) return null;
  const hasMeaningfulCue =
    bookmark.lastLeftAt > 0 ||
    bookmark.hasDraft ||
    bookmark.diffCommentCount > 0 ||
    bookmark.lastSummary !== "Chat";
  if (!hasMeaningfulCue) return null;

  const tooltip = formatSessionBookmarkTooltip(bookmark);

  return (
    <div
      data-testid={`session-resume-${sessionId}`}
      title={tooltip}
      className="flex min-w-0 items-center gap-1.5 text-[10px] leading-tight text-[var(--gato-hint)]"
    >
      <span className="flex min-w-0 flex-1 items-center gap-1">
        <ResumeSummaryIcon kind={bookmark.summaryKind} />
        <span className="truncate opacity-90">{bookmark.lastSummary}</span>
        {bookmark.diffCommentCount > 0 && (
          <span
            data-testid={`session-resume-notes-${sessionId}`}
            className="shrink-0 rounded-[4px] border border-[var(--glass-rim-subtle)] px-1 py-[0.5px] font-mono text-[9px] leading-none text-[var(--gato-dimmed)]"
          >
            {bookmark.diffCommentCount}{" "}
            {bookmark.diffCommentCount === 1 ? "note" : "notes"}
          </span>
        )}
        {bookmark.hasDraft && (
          <span
            data-testid={`session-resume-draft-${sessionId}`}
            className="shrink-0 rounded-[4px] border border-[var(--glass-rim-subtle)] px-1 py-[0.5px] font-mono text-[9px] leading-none text-[var(--gato-dimmed)]"
          >
            draft
          </span>
        )}
      </span>
      {bookmark.lastLeftAt > 0 && (
        <RelativeLeftBadge timestampMs={bookmark.lastLeftAt} />
      )}
    </div>
  );
});

/** Crisp tool icon with fallback letter badge. */
const ToolBadge = memo(function ToolBadge({
  tool,
  size = 16,
}: {
  tool: string;
  size?: number;
}) {
  const [imgFailed, setImgFailed] = useState(false);
  const iconPath = getToolIconPath(tool);

  useEffect(() => {
    setImgFailed(false);
  }, [iconPath]);

  if (iconPath && !imgFailed) {
    return (
      <img
        src={iconPath}
        alt={tool}
        width={size}
        height={size}
        onError={() => setImgFailed(true)}
        className="shrink-0 rounded-[4px] object-contain"
        style={{ width: size, height: size }}
        draggable={false}
      />
    );
  }

  return (
    <span
      className="inline-flex shrink-0 items-center justify-center font-mono text-[9.5px] font-semibold tracking-tight text-[var(--gato-dimmed)]"
      style={{ width: size, height: size }}
      title={tool}
    >
      {getToolInitials(tool)}
    </span>
  );
});

/** Calm status indicator: breathing pulse ring for Running/Waiting, spinner only for Starting. */
const StatusIndicator = memo(function StatusIndicator({
  session,
  runningSince,
}: {
  session: GatoSession;
  runningSince: number | undefined;
}) {
  if (session.status === "Running") {
    return (
      <span
        className="inline-flex shrink-0 items-center gap-1.5"
        style={{ color: "var(--gato-running)" }}
        title="Running"
      >
        <span
          className="gato-pulse-ring h-[7px] w-[7px] rounded-full"
          style={{ backgroundColor: "var(--gato-running)" }}
        />
        {runningSince !== undefined && (
          <RunningElapsedBadge sinceMs={runningSince} />
        )}
      </span>
    );
  }

  if (session.status === "Starting" || session.status === "Creating") {
    return (
      <span
        className="inline-flex shrink-0 items-center"
        style={{ color: "var(--gato-running)" }}
        title={session.status}
      >
        <Loader2 className="h-3 w-3 animate-spin" />
      </span>
    );
  }

  let dotColor = "var(--gato-idle)";
  let pulseRing = false;
  let label = session.status;

  if (session.status === "Error") {
    dotColor = "var(--gato-error)";
    pulseRing = true;
    label = session.last_error ? `Error: ${session.last_error}` : "Error";
  } else if (session.status === "Waiting") {
    dotColor = "var(--gato-waiting)";
    pulseRing = true;
    label = "Waiting for input";
  } else if (session.dormant) {
    dotColor = "var(--gato-waiting)";
    label = "Dormant (resumable)";
  } else if (session.status === "Idle") {
    dotColor = "var(--gato-fresh-idle)";
    label = "Idle";
  } else if (session.status === "Stopped") {
    dotColor = "var(--gato-hint)";
    label = "Stopped";
  }

  return (
    <span
      className="inline-flex shrink-0 items-center"
      style={{ color: dotColor }}
      title={label}
    >
      <span
        className={`h-[7px] w-[7px] rounded-full ${
          pulseRing ? "gato-pulse-ring" : ""
        }`}
        style={{ backgroundColor: dotColor }}
      />
    </span>
  );
});

function workspaceStatusStyle(status: string): {
  color: string;
  borderColor: string;
  backgroundColor: string;
} {
  const norm = status.trim().toLowerCase();
  if (norm === "ready" || norm === "done" || norm === "approved") {
    return {
      color: "var(--gato-running)",
      borderColor: "rgb(var(--gato-running-rgb) / 0.42)",
      backgroundColor: "rgb(var(--gato-running-rgb) / 0.14)",
    };
  }
  if (norm === "in-review" || norm === "review") {
    return {
      color: "var(--gato-accent)",
      borderColor: "rgb(var(--gato-accent-rgb) / 0.42)",
      backgroundColor: "rgb(var(--gato-accent-rgb) / 0.14)",
    };
  }
  if (norm === "blocked" || norm === "needs-fix") {
    return {
      color: "var(--gato-error)",
      borderColor: "rgb(var(--gato-error-rgb) / 0.42)",
      backgroundColor: "rgb(var(--gato-error-rgb) / 0.14)",
    };
  }
  if (norm === "wip" || norm === "in-progress") {
    return {
      color: "var(--gato-waiting)",
      borderColor: "rgb(var(--gato-waiting-rgb) / 0.42)",
      backgroundColor: "rgb(var(--gato-waiting-rgb) / 0.14)",
    };
  }
  return {
    color: "var(--gato-dimmed)",
    borderColor: "var(--glass-edge)",
    backgroundColor: "var(--gato-pill-bg)",
  };
}

interface SessionCardProps {
  session: GatoSession;
  selected: boolean;
  runningSince: number | undefined;
  gitStatus: GitQuickStatus | undefined;
  snoozed: boolean;
  muted?: boolean;
  comment?: string | null;
  workspaceStatus?: string | null;
  hibernated?: boolean;
  shelfVariant?: ShelfVariant;
  dragGroupKey?: string;
  isDragging?: boolean;
  isDragSibling?: boolean;
  dragOffsetY?: number;
  isGhost?: boolean;
  isEmbeddedInGroupGhost?: boolean;
  onDragPointerDown?: (
    e: React.PointerEvent<HTMLDivElement>,
    sessionId: string,
    groupKey: string
  ) => void;
  onSelect: (id: string) => void;
  onActivate?: (id: string) => void;
  onContextMenu: (e: React.MouseEvent, session: GatoSession) => void;
  onOpenChat: () => void;
  onShelfQuickAction: (session: GatoSession, variant: ShelfVariant) => void;
  onToggleMute?: (id: string) => void;
  onOpenMetaEditor?: (e: React.MouseEvent, session: GatoSession) => void;
}

/**
 * Calm 2-column session card. Strictly NO `backdrop-filter` / `backdrop-blur`
 * on rows so scrolling large workspaces stays locked at 120fps.
 */
const SessionCard = memo(function SessionCard({
  session,
  selected,
  runningSince,
  gitStatus,
  snoozed,
  muted = false,
  comment = null,
  workspaceStatus = null,
  hibernated = false,
  shelfVariant,
  dragGroupKey,
  isDragging = false,
  isDragSibling = false,
  dragOffsetY = 0,
  isGhost = false,
  isEmbeddedInGroupGhost = false,
  onDragPointerDown,
  onSelect,
  onActivate,
  onContextMenu,
  onOpenChat,
  onShelfQuickAction,
  onToggleMute,
  onOpenMetaEditor,
}: SessionCardProps) {
  const colorDot =
    session.color && session.color in COLOR_SWATCH_MAP
      ? COLOR_SWATCH_MAP[session.color as SessionColor].dot
      : null;

  const hasDiffStats =
    !session.ssh_host &&
    gitStatus &&
    gitStatus.is_git_repo &&
    (gitStatus.insertions > 0 || gitStatus.deletions > 0);

  const isMergedWorktree =
    !session.ssh_host &&
    gitStatus?.merged_into_base &&
    (session.has_managed_worktree || session.has_cleanable_worktree);

  const locationLabel = session.branch || basename(session.project_path);
  const activityIso =
    session.last_accessed_at ?? session.idle_entered_at ?? session.created_at;

  const cardStyle = useMemo<React.CSSProperties | undefined>(() => {
    let base: React.CSSProperties | undefined;
    if (selected && !isDragging && !isGhost) {
      base = {
        background:
          "linear-gradient(180deg, rgb(var(--gato-accent-rgb) / 0.16) 0%, rgb(var(--gato-selection-rgb) / 0.3) 100%)",
        boxShadow:
          "inset 0 1px 0 var(--glass-rim-subtle), inset 0 0 0 1px rgb(var(--gato-accent-rgb) / 0.3)",
      };
    } else if (selected && isGhost && !isEmbeddedInGroupGhost) {
      base = {
        background:
          "linear-gradient(180deg, rgb(var(--gato-accent-rgb) / 0.24) 0%, rgb(var(--gato-surface-rgb) / 0.96) 100%)",
      };
    } else if (selected && isEmbeddedInGroupGhost) {
      base = {
        background:
          "linear-gradient(180deg, rgb(var(--gato-accent-rgb) / 0.16) 0%, rgb(var(--gato-selection-rgb) / 0.28) 100%)",
      };
    }

    if (isDragSibling && !isGhost) {
      return {
        ...base,
        transform: `translate3d(0, ${dragOffsetY}px, 0)`,
      };
    }
    return base;
  }, [dragOffsetY, isDragSibling, isDragging, isEmbeddedInGroupGhost, isGhost, selected]);

  return (
    <div
      role={isGhost ? undefined : "button"}
      tabIndex={isGhost ? undefined : 0}
      data-session-id={isGhost ? undefined : session.id}
      data-drag-group={isGhost ? undefined : dragGroupKey}
      onPointerDown={
        !isGhost && dragGroupKey && onDragPointerDown
          ? (e) => onDragPointerDown(e, session.id, dragGroupKey)
          : undefined
      }
      onClick={isGhost ? undefined : () => onSelect(session.id)}
      onKeyDown={
        isGhost
          ? undefined
          : (e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                if (onActivate) {
                  onActivate(session.id);
                } else {
                  onSelect(session.id);
                }
              } else if (e.key === " ") {
                e.preventDefault();
                onSelect(session.id);
              }
            }
      }
      onContextMenu={isGhost ? undefined : (e) => onContextMenu(e, session)}
      className={`group relative flex items-center gap-2.5 rounded-[11px] px-2.5 py-[7px] text-left outline-none ${
        isGhost
          ? isEmbeddedInGroupGhost
            ? ""
            : "gato-sidebar-drag-ghost-surface"
          : `mx-1.5 my-[2px] cursor-pointer transition-[background-color,opacity] duration-100 focus:ring-1 focus:ring-inset focus:ring-[rgb(var(--gato-accent-rgb)/0.65)] ${
              selected || isDragging ? "" : "hover:bg-[var(--glass-hover)]"
            } ${shelfVariant && !isDragging ? "opacity-75 hover:opacity-100" : ""} ${
              isDragSibling ? "gato-sidebar-drag-sibling" : ""
            }`
      }`}
      style={cardStyle}
    >
      {/* Calm recessed drop slot gliding to exact landing position */}
      {isDragging && !isGhost && (
        <span
          aria-hidden
          data-testid="sidebar-drop-slot"
          className="gato-sidebar-drag-slot pointer-events-none absolute inset-0 z-10 rounded-[11px]"
        />
      )}
      {/* Inset luminous left selection bar */}
      {selected && !isDragging && (
        <span
          aria-hidden
          className="pointer-events-none absolute top-[7px] bottom-[7px] left-[3px] w-[3px] rounded-full"
          style={{
            backgroundColor: "var(--gato-accent)",
            boxShadow: "0 0 10px rgb(var(--gato-accent-rgb) / 0.72)",
          }}
        />
      )}

      {/* Left Column: 26x26 tinted glass squircle icon well */}
      <div
        className={`relative flex h-[26px] w-[26px] shrink-0 items-center justify-center rounded-[8px] border transition-colors ${
          isDragging ? "pointer-events-none opacity-35" : ""
        }`}
        style={{
          backgroundColor: selected
            ? "rgb(var(--gato-accent-rgb) / 0.14)"
            : "var(--glass-icon-well)",
          borderColor: selected
            ? "rgb(var(--gato-accent-rgb) / 0.34)"
            : "var(--glass-rim-subtle)",
          boxShadow: "inset 0 1px 0 var(--glass-rim-subtle)",
        }}
      >
        <ToolBadge tool={session.tool} size={16} />
        {colorDot && (
          <span
            className="absolute -right-[2px] -bottom-[2px] h-2 w-2 rounded-full ring-[1.5px] ring-[var(--gato-bg)]"
            style={{ backgroundColor: colorDot }}
            title={`Color: ${session.color}`}
          />
        )}
      </div>

      {/* Right Column: 2-line hierarchy (Title + Status / Quiet Metadata + Diff + Age) */}
      <div
        className={`flex min-w-0 flex-1 flex-col gap-[3px] ${
          isDragging ? "pointer-events-none opacity-35" : ""
        }`}
      >
        {/* Line 1: Title + Pin/Unread/Chat + Status */}
        <div className="flex min-w-0 items-center gap-1.5">
          <span
            data-testid={isGhost ? undefined : `session-title-${session.id}`}
            className={`min-w-0 flex-1 truncate text-[12.5px] leading-tight ${
              selected || session.unread ? "font-semibold" : "font-medium"
            }`}
            style={{ color: getSessionTitleColor(session, { selected }) }}
          >
            {session.title}
          </span>

          {session.pinned_at && (
            <Pin
              className="h-2.5 w-2.5 shrink-0 opacity-60"
              style={{ color: "var(--gato-accent)" }}
            />
          )}

          {session.unread && (
            <span
              className="h-1.5 w-1.5 shrink-0 rounded-full"
              style={{ backgroundColor: "var(--gato-unread)" }}
              title="Unread"
            />
          )}

          {(session.chat_unread > 0 || session.chat_active) && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onSelect(session.id);
                onOpenChat();
              }}
              className="inline-flex shrink-0 items-center gap-0.5 rounded-full px-1.5 py-[2px] font-mono text-[9.5px] font-medium leading-none transition-opacity hover:opacity-90"
              style={{
                backgroundColor:
                  session.chat_unread > 0
                    ? "rgb(var(--gato-accent-rgb) / 0.22)"
                    : "rgb(var(--gato-surface-rgb) / 0.65)",
                color:
                  session.chat_unread > 0
                    ? "var(--gato-accent)"
                    : "var(--gato-dimmed)",
              }}
              title={
                session.chat_unread > 0
                  ? `${session.chat_unread} unread agent chat messages`
                  : "Active in agent chat"
              }
            >
              <span>✦</span>
              {session.chat_unread > 0 && <span>{session.chat_unread}</span>}
            </button>
          )}

          {shelfVariant ? (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onShelfQuickAction(session, shelfVariant);
              }}
              className="hidden shrink-0 items-center gap-1 rounded-md border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--gato-text)] hover:border-[var(--gato-accent)] group-hover:inline-flex"
              title={
                shelfVariant === "inactive"
                  ? "Start session"
                  : shelfVariant === "archived"
                    ? snoozed
                      ? "Unsnooze"
                      : "Unarchive"
                    : "Restore from Trash"
              }
            >
              {shelfVariant === "inactive" ? (
                <>
                  <Play className="h-2.5 w-2.5" /> Start
                </>
              ) : (
                <>
                  <RotateCcw className="h-2.5 w-2.5" /> Restore
                </>
              )}
            </button>
          ) : null}

          {hibernated && (
            <span
              data-testid={isGhost ? undefined : `session-hibernated-badge-${session.id}`}
              className="inline-flex shrink-0 items-center gap-0.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-pill-bg)] px-1.5 py-[1px] font-mono text-[9px] leading-tight text-[var(--gato-dimmed)]"
              title="Session hibernated — select to wake and resume"
            >
              <Moon className="h-2.5 w-2.5 shrink-0 opacity-80" />
              <span>zzz</span>
            </span>
          )}

          {!isGhost && !shelfVariant && onToggleMute && (
            <button
              type="button"
              data-testid={`session-mute-toggle-${session.id}`}
              onClick={(e) => {
                e.stopPropagation();
                onToggleMute(session.id);
              }}
              aria-label={
                muted
                  ? "Unmute session notifications"
                  : "Mute session notifications"
              }
              aria-pressed={muted}
              title={
                muted
                  ? "Notifications muted — click to unmute"
                  : "Mute notifications for this session"
              }
              className={`inline-flex h-4 w-4 shrink-0 items-center justify-center rounded transition-opacity cursor-pointer ${
                muted
                  ? "opacity-90 text-[var(--gato-waiting)] hover:opacity-100"
                  : "opacity-0 group-hover:opacity-75 focus:opacity-100 hover:opacity-100 text-[var(--gato-dimmed)]"
              }`}
            >
              {muted ? (
                <BellOff className="h-2.5 w-2.5" />
              ) : (
                <Bell className="h-2.5 w-2.5" />
              )}
            </button>
          )}

          <StatusIndicator session={session} runningSince={runningSince} />
        </div>

        {/* Line 2: Quiet location (ssh / branch / folder) + subtle stats & relative age */}
        <div className="flex min-w-0 items-center gap-1.5 text-[10.5px] leading-tight text-[var(--gato-dimmed)]">
          {session.ssh_host ? (
            <span
              className="flex min-w-0 items-center gap-1 truncate font-mono"
              style={{ color: "var(--gato-sandbox)" }}
              title={`Remote SSH: ${session.ssh_host}`}
            >
              <Server className="h-2.5 w-2.5 shrink-0 opacity-75" />
              <span className="truncate opacity-85">ssh:{session.ssh_host}</span>
            </span>
          ) : (
            <span className="flex min-w-0 items-center gap-1 truncate">
              {session.branch ? (
                <GitBranch
                  className="h-2.5 w-2.5 shrink-0 opacity-70"
                  style={{ color: "var(--gato-branch)" }}
                />
              ) : (
                <FolderOpen className="h-2.5 w-2.5 shrink-0 opacity-55" />
              )}
              <span
                className={`truncate font-mono ${
                  selected
                    ? "text-[var(--gato-dimmed)]"
                    : "text-[var(--gato-dimmed)]/80"
                }`}
                title={session.branch ?? session.project_path}
              >
                {locationLabel}
              </span>
            </span>
          )}

          {snoozed && (
            <span
              className="inline-flex shrink-0 items-center gap-0.5 font-mono text-[9.5px]"
              style={{ color: "var(--gato-waiting)" }}
              title="Snoozed"
            >
              <Clock className="h-2.5 w-2.5" />
            </span>
          )}

          {isMergedWorktree && (
            <span
              className="shrink-0 font-mono text-[9.5px] opacity-85"
              style={{ color: "var(--gato-running)" }}
              title="Worktree branch is merged into base branch"
            >
              ✓ merged
            </span>
          )}

          <span className="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-[10px] tabular-nums">
            {hasDiffStats && gitStatus && (
              <span
                className="inline-flex items-center gap-1 opacity-80"
                title={`${gitStatus.dirty_count} changed files (+${gitStatus.insertions} -${gitStatus.deletions})`}
              >
                {gitStatus.insertions > 0 && (
                  <span style={{ color: "var(--gato-diff-add)" }}>
                    +{gitStatus.insertions}
                  </span>
                )}
                {gitStatus.deletions > 0 && (
                  <span style={{ color: "var(--gato-diff-delete)" }}>
                    -{gitStatus.deletions}
                  </span>
                )}
              </span>
            )}
            <RelativeAgeLabel iso={activityIso} />
          </span>
        </div>

        {/* Optional Worktree Checkpoint Status & Comment Badges */}
        {(workspaceStatus || comment) && (
          <div className="flex min-w-0 items-center gap-1.5 text-[10px] leading-tight">
            {workspaceStatus && (
              <button
                type="button"
                data-testid={isGhost ? undefined : `session-status-badge-${session.id}`}
                onClick={
                  !isGhost && onOpenMetaEditor
                    ? (e) => {
                        e.stopPropagation();
                        onOpenMetaEditor(e, session);
                      }
                    : undefined
                }
                className="inline-flex shrink-0 items-center rounded-full border px-1.5 py-[1px] font-mono text-[9.5px] font-medium leading-none cursor-pointer"
                style={workspaceStatusStyle(workspaceStatus)}
                title={`Worktree status: ${workspaceStatus} (click to edit)`}
              >
                {workspaceStatus}
              </button>
            )}
            {comment && (
              <button
                type="button"
                data-testid={isGhost ? undefined : `session-comment-${session.id}`}
                onClick={
                  !isGhost && onOpenMetaEditor
                    ? (e) => {
                        e.stopPropagation();
                        onOpenMetaEditor(e, session);
                      }
                    : undefined
                }
                className="min-w-0 truncate text-left text-[10px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
                title={`${comment} (click to edit note)`}
              >
                {comment}
              </button>
            )}
          </div>
        )}

        {/* Line 3 (leaf-isolated): Quiet last-left-off bookmark for unselected cards */}
        <SessionResumeLine sessionId={session.id} selected={selected} />
      </div>
    </div>
  );
});

interface ContextMenuState {
  session: GatoSession;
  x: number;
  y: number;
}

interface MetaEditorState {
  session: GatoSession;
  x: number;
  y: number;
  workspaceStatus: string;
  comment: string;
}

export const WorkspaceSidebar = memo(function WorkspaceSidebar({
  sessions,
  workspaceOrdering,
  profiles,
  selectedProfile,
  onSelectProfile,
  selectedSessionId,
  onSelectSession,
  runningSinceById,
  gitStatusBySessionId,
  isMac,
  daemonRunning,
  isTauri,
  defaultSnoozeMinutes,
  deleteToTrash,
  configLoaded,
  initialInactiveCollapsed,
  initialArchivedCollapsed,
  onToggleSidebar,
  onFocusPrimaryPane,
  onOpenNewSession,
  remoteMachines,
  onOpenRemoteMachines,
  onOpenRename,
  onOpenAskAgent,
  onOpenChatDrawer,
  onOpenContext,
  onOpenLazygit,
  onStartSession,
  onStopSession,
  onArchiveSession,
  onSnoozeSession,
  onToggleUnread,
  onPinSession,
  onSetSessionColor,
  forkingSessionId = null,
  onForkSession,
  onTrashSession,
  onRestoreSession,
  onDeleteSession,
  onOpenExternal,
  onSetCheckpointMeta,
  onHibernateSession,
  onToggleMuteSession,
}: WorkspaceSidebarProps) {
  const [search, setSearch] = useState("");
  const [viewMenuOpen, setViewMenuOpen] = useState(false);
  const [groupMode, setGroupMode] = useState<SidebarGroupMode>(() => {
    try {
      const saved = localStorage.getItem(GROUP_MODE_STORAGE_KEY);
      if (saved === "project" || saved === "manual" || saved === "org") {
        return saved;
      }
    } catch {
      // ignore
    }
    return "project";
  });
  const [sortMode, setSortMode] = useState<SidebarSortMode>(() => {
    try {
      const saved = localStorage.getItem(SORT_MODE_STORAGE_KEY);
      if (
        saved === "manual" ||
        saved === "attention" ||
        saved === "newest" ||
        saved === "alphabetical"
      ) {
        return saved;
      }
    } catch {
      // ignore
    }
    return "manual";
  });

  const sidebarOrder = useSyncExternalStore(
    subscribeSidebarOrder,
    getSidebarOrderSnapshot,
    getSidebarOrderSnapshot
  );

  const mutedSessions = useSyncExternalStore(
    subscribeMutedSessions,
    getMutedSessionsSnapshot,
    getMutedSessionsSnapshot
  );

  // Subscribe to optimistic local checkpoint metadata & hibernation edits
  const metaVersion = useSyncExternalStore(
    subscribeSessionMetaOverrides,
    getSessionMetaOverrideVersion,
    getSessionMetaOverrideVersion
  );
  void metaVersion;

  const [metaEditor, setMetaEditor] = useState<MetaEditorState | null>(null);
  const [savingMeta, setSavingMeta] = useState(false);
  const metaEditorRef = useRef<HTMLDivElement | null>(null);

  // Smooth 120fps pointer-event drag-and-drop state (macOS WKWebView safe, 5px threshold)
  const [activeDrag, setActiveDrag] = useState<{
    kind: "session" | "group";
    id: string;
    groupKey: string;
    fromIndex: number;
    targetIndex: number;
    slots: DragSlotMetric[];
    originRect: {
      left: number;
      top: number;
      width: number;
      height: number;
    };
    promotedSingleSession: boolean;
    settling: boolean;
  } | null>(null);
  const activeDragRef = useRef(activeDrag);
  activeDragRef.current = activeDrag;
  const isSettlingDragRef = useRef(false);
  const suppressNextClickRef = useRef(false);
  const clickSuppressCleanupRef = useRef<(() => void) | null>(null);
  const dragCleanupRef = useRef<
    ((reason?: "unmount" | "restart" | "escape" | "cancel") => void) | null
  >(null);
  const scrollListRef = useRef<HTMLDivElement | null>(null);
  const shelfScrollRef = useRef<HTMLDivElement | null>(null);
  const ghostRef = useRef<HTMLDivElement | null>(null);
  const ghostTransformRef = useRef<{ x: number; y: number; scale: number }>({
    x: 0,
    y: 0,
    scale: 1.02,
  });

  const clearClickSuppression = useCallback(() => {
    clickSuppressCleanupRef.current?.();
    clickSuppressCleanupRef.current = null;
    suppressNextClickRef.current = false;
  }, []);

  const armClickSuppression = useCallback((waitForPointerUp: boolean) => {
    clickSuppressCleanupRef.current?.();
    clickSuppressCleanupRef.current = null;
    suppressNextClickRef.current = true;

    if (!waitForPointerUp) {
      const timer = window.setTimeout(() => {
        suppressNextClickRef.current = false;
        clickSuppressCleanupRef.current = null;
      }, 0);
      clickSuppressCleanupRef.current = () => {
        window.clearTimeout(timer);
      };
      return;
    }

    // Cancelled while pointer button is still down (e.g., Escape): keep click
    // suppressed until the user releases the button so mouse-up won't trigger
    // a trailing card select or group collapse toggle.
    let postUpTimer: number | null = null;
    const teardown = () => {
      window.removeEventListener("pointerup", onPostCancelPointerUp, true);
      window.removeEventListener("pointercancel", onPostCancelPointerUp, true);
      window.removeEventListener("pointerdown", onFreshPointerDown, true);
      window.clearTimeout(fallbackTimer);
      if (postUpTimer !== null) {
        window.clearTimeout(postUpTimer);
        postUpTimer = null;
      }
      clickSuppressCleanupRef.current = null;
    };
    const onPostCancelPointerUp = () => {
      window.removeEventListener("pointerup", onPostCancelPointerUp, true);
      window.removeEventListener("pointercancel", onPostCancelPointerUp, true);
      window.removeEventListener("pointerdown", onFreshPointerDown, true);
      window.clearTimeout(fallbackTimer);
      postUpTimer = window.setTimeout(() => {
        postUpTimer = null;
        suppressNextClickRef.current = false;
        clickSuppressCleanupRef.current = null;
      }, 0);
    };
    const onFreshPointerDown = () => {
      teardown();
      suppressNextClickRef.current = false;
    };
    const fallbackTimer = window.setTimeout(() => {
      teardown();
      suppressNextClickRef.current = false;
    }, 10_000);

    window.addEventListener("pointerup", onPostCancelPointerUp, true);
    window.addEventListener("pointercancel", onPostCancelPointerUp, true);
    window.addEventListener("pointerdown", onFreshPointerDown, true);
    clickSuppressCleanupRef.current = teardown;
  }, []);

  // Mount ghost at exact pointer pickup coordinates before paint (zero frame-1 jump)
  useLayoutEffect(() => {
    if (!activeDrag || activeDrag.settling || !ghostRef.current) return;
    const { x, y, scale } = ghostTransformRef.current;
    ghostRef.current.style.transition = "";
    ghostRef.current.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${scale})`;
  }, [activeDrag?.id, activeDrag?.kind, activeDrag?.groupKey]);

  useEffect(() => {
    return () => {
      dragCleanupRef.current?.("unmount");
      dragCleanupRef.current = null;
      clearClickSuppression();
    };
  }, [clearClickSuppression]);

  const [collapsedGroups, setCollapsedGroups] = useState<
    Record<string, boolean>
  >({});
  const [inactiveCollapsed, setInactiveCollapsed] = useState(
    initialInactiveCollapsed
  );
  const [archivedCollapsed, setArchivedCollapsed] = useState(
    initialArchivedCollapsed
  );
  const [trashCollapsed, setTrashCollapsed] = useState(true);

  const [ctxMenu, setCtxMenu] = useState<ContextMenuState | null>(null);
  const [openInExpanded, setOpenInExpanded] = useState(false);
  const [menuPos, setMenuPos] = useState<{ left: number; top: number }>({
    left: 0,
    top: 0,
  });
  const menuRef = useRef<HTMLDivElement | null>(null);
  const viewMenuRef = useRef<HTMLDivElement | null>(null);
  const sidebarRef = useRef<HTMLElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  // Sync initial collapsed preferences once bootstrap config loads
  const syncedInitRef = useRef(false);
  useEffect(() => {
    if (configLoaded && !syncedInitRef.current) {
      setInactiveCollapsed(initialInactiveCollapsed);
      setArchivedCollapsed(initialArchivedCollapsed);
      syncedInitRef.current = true;
    }
  }, [configLoaded, initialArchivedCollapsed, initialInactiveCollapsed]);

  // Close View Options popover on outside click / Escape
  useEffect(() => {
    if (!viewMenuOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      if (
        viewMenuRef.current &&
        !viewMenuRef.current.contains(e.target as Node)
      ) {
        setViewMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setViewMenuOpen(false);
    };
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [viewMenuOpen]);

  const handleGroupModeChange = useCallback((mode: SidebarGroupMode) => {
    setGroupMode(mode);
    try {
      localStorage.setItem(GROUP_MODE_STORAGE_KEY, mode);
    } catch {
      // ignore
    }
  }, []);

  const handleSortModeChange = useCallback((mode: SidebarSortMode) => {
    setSortMode(mode);
    try {
      localStorage.setItem(SORT_MODE_STORAGE_KEY, mode);
    } catch {
      // ignore
    }
  }, []);

  // Filter sessions by search query (including worktree status & checkpoint note)
  const filteredSessions = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return sessions;
    return sessions.filter((s) => {
      const meta = resolveSessionMeta(s);
      return (
        s.title.toLowerCase().includes(q) ||
        s.tool.toLowerCase().includes(q) ||
        s.project_path.toLowerCase().includes(q) ||
        (s.branch && s.branch.toLowerCase().includes(q)) ||
        (s.ssh_host && s.ssh_host.toLowerCase().includes(q)) ||
        (s.group_path && s.group_path.toLowerCase().includes(q)) ||
        (meta.workspaceStatus && meta.workspaceStatus.toLowerCase().includes(q)) ||
        (meta.comment && meta.comment.toLowerCase().includes(q))
      );
    });
  }, [search, sessions]);

  // Bucket into Active, Inactive, Archived (+ snoozed), Trash
  const { activeList, inactiveList, archivedList, trashList } = useMemo(() => {
    const active: GatoSession[] = [];
    const inactive: GatoSession[] = [];
    const archived: GatoSession[] = [];
    const trash: GatoSession[] = [];
    const now = Date.now();

    for (const s of filteredSessions) {
      if (s.trashed_at) {
        trash.push(s);
      } else if (s.archived_at || isSessionSnoozed(s, now)) {
        archived.push(s);
      } else if (s.status === "Stopped" || s.dormant) {
        inactive.push(s);
      } else {
        active.push(s);
      }
    }

    const savedSessionIndex = new Map<string, number>();
    sidebarOrder.sessionOrder.forEach((id, idx) => savedSessionIndex.set(id, idx));

    const orderIndex = new Map<string, number>();
    workspaceOrdering.forEach((key, idx) => orderIndex.set(key, idx));

    const sortSessions = (arr: GatoSession[]) => {
      arr.sort((a, b) => {
        if (sortMode === "manual") {
          // Strict user-controlled order: NEVER reorders on status changes, clicks, or activity.
          const sa = savedSessionIndex.get(a.id) ?? Number.MAX_SAFE_INTEGER;
          const sb = savedSessionIndex.get(b.id) ?? Number.MAX_SAFE_INTEGER;
          if (sa !== sb) return sa - sb;

          if (orderIndex.size > 0) {
            const oa =
              orderIndex.get(a.id) ??
              orderIndex.get(a.project_path) ??
              Number.MAX_SAFE_INTEGER;
            const ob =
              orderIndex.get(b.id) ??
              orderIndex.get(b.project_path) ??
              Number.MAX_SAFE_INTEGER;
            if (oa !== ob) return oa - ob;
          }

          // Immutable creation order ascending so brand-new chats append at the bottom.
          const ca = createdTimestamp(a);
          const cb = createdTimestamp(b);
          if (ca !== cb) return ca - cb;
          return a.id.localeCompare(b.id);
        }

        if (Boolean(a.pinned_at) !== Boolean(b.pinned_at)) {
          return a.pinned_at ? -1 : 1;
        }
        if (groupMode === "manual" && orderIndex.size > 0) {
          const oa =
            orderIndex.get(a.id) ??
            orderIndex.get(a.project_path) ??
            Number.MAX_SAFE_INTEGER;
          const ob =
            orderIndex.get(b.id) ??
            orderIndex.get(b.project_path) ??
            Number.MAX_SAFE_INTEGER;
          if (oa !== ob) return oa - ob;
        }
        if (sortMode === "attention") {
          const diff = statusAttentionPriority(a) - statusAttentionPriority(b);
          if (diff !== 0) return diff;
          return activityTimestamp(b) - activityTimestamp(a);
        }
        if (sortMode === "newest") {
          return activityTimestamp(b) - activityTimestamp(a);
        }
        return a.title.localeCompare(b.title, undefined, { sensitivity: "base" });
      });
    };

    sortSessions(active);
    sortSessions(inactive);
    archived.sort((a, b) => activityTimestamp(b) - activityTimestamp(a));
    trash.sort((a, b) => {
      const ta = a.trashed_at ? Date.parse(a.trashed_at) : 0;
      const tb = b.trashed_at ? Date.parse(b.trashed_at) : 0;
      return tb - ta;
    });

    return {
      activeList: active,
      inactiveList: inactive,
      archivedList: archived,
      trashList: trash,
    };
  }, [
    filteredSessions,
    groupMode,
    sidebarOrder.sessionOrder,
    sortMode,
    workspaceOrdering,
  ]);

  // Group active sessions according to `groupMode`
  const activeGroups = useMemo(() => {
    const map = new Map<
      string,
      { label: string; remoteHost: string | null; items: GatoSession[] }
    >();

    for (const s of activeList) {
      let key: string;
      let label: string;
      let remoteHost: string | null = null;
      if (s.remote_machine_host) {
        // Automatically place all sessions synced from a remote machine into one
        // dedicated collision-free group across every sidebar grouping mode so
        // local groups or other machines sharing a short name never merge.
        remoteHost = s.remote_machine_host;
        key = `remote:${s.remote_machine_host}`;
        label = s.group_path?.trim() || s.remote_machine_host;
      } else if (groupMode === "manual") {
        label = s.group_path?.trim() || "Ungrouped";
        key = label;
      } else if (groupMode === "org") {
        if (s.ssh_host) {
          label = "Remote SSH";
        } else if (s.scratch) {
          label = "Scratch";
        } else {
          label = parentDirName(s.main_repo_path || s.project_path);
        }
        key = label;
      } else {
        if (s.ssh_host) {
          label = `ssh:${s.ssh_host}`;
        } else {
          label = basename(s.main_repo_path || s.project_path);
        }
        key = label;
      }
      const existing = map.get(key);
      if (existing) existing.items.push(s);
      else map.set(key, { label, remoteHost, items: [s] });
    }

    const savedGroupOrder = sidebarOrder.groupOrder[groupMode] ?? [];
    const savedGroupIndex = new Map<string, number>();
    savedGroupOrder.forEach((name, idx) => savedGroupIndex.set(name, idx));

    const entries = Array.from(map.entries()).map(([key, entry]) => ({
      key,
      label: entry.label,
      remoteHost: entry.remoteHost,
      items: entry.items,
      topPriority: Math.min(...entry.items.map(statusAttentionPriority)),
      latestTs: Math.max(...entry.items.map(activityTimestamp)),
      earliestCreatedTs: Math.min(...entry.items.map(createdTimestamp)),
    }));

    entries.sort((a, b) => {
      if (sortMode === "manual") {
        // Strict user-controlled group order: NEVER shifts on status or activity changes.
        const ga = savedGroupIndex.get(a.key) ?? Number.MAX_SAFE_INTEGER;
        const gb = savedGroupIndex.get(b.key) ?? Number.MAX_SAFE_INTEGER;
        if (ga !== gb) return ga - gb;
        if (a.earliestCreatedTs !== b.earliestCreatedTs) {
          return a.earliestCreatedTs - b.earliestCreatedTs;
        }
        const byLabel = a.label.localeCompare(b.label, undefined, {
          sensitivity: "base",
        });
        return byLabel !== 0 ? byLabel : a.key.localeCompare(b.key);
      }
      if (sortMode === "attention") {
        if (a.topPriority !== b.topPriority) {
          return a.topPriority - b.topPriority;
        }
        return b.latestTs - a.latestTs;
      }
      if (sortMode === "newest") {
        return b.latestTs - a.latestTs;
      }
      const byLabel = a.label.localeCompare(b.label, undefined, {
        sensitivity: "base",
      });
      return byLabel !== 0 ? byLabel : a.key.localeCompare(b.key);
    });

    return entries;
  }, [activeList, groupMode, sidebarOrder.groupOrder, sortMode]);

  // Stable shelf quick action handler so memo(SessionCard) never invalidates
  const handleShelfQuickAction = useCallback(
    (item: GatoSession, variant: ShelfVariant) => {
      if (variant === "inactive") {
        onStartSession(item.id);
      } else if (variant === "archived") {
        if (isSessionSnoozed(item)) {
          onSnoozeSession(item.id, null);
        } else {
          onArchiveSession(item.id, false);
        }
      } else {
        onRestoreSession(item.id);
      }
    },
    [onArchiveSession, onRestoreSession, onSnoozeSession, onStartSession]
  );

  // Right-click context menu positioning + viewport clamping
  const openContextMenu = useCallback(
    (e: React.MouseEvent, session: GatoSession) => {
      e.preventDefault();
      e.stopPropagation();
      setOpenInExpanded(false);
      setMenuPos({ left: e.clientX, top: e.clientY });
      setCtxMenu({ session, x: e.clientX, y: e.clientY });
    },
    []
  );

  useLayoutEffect(() => {
    if (!ctxMenu || !menuRef.current) return;
    const rect = menuRef.current.getBoundingClientRect();
    const pad = 10;
    const maxLeft = Math.max(pad, window.innerWidth - rect.width - pad);
    const maxTop = Math.max(pad, window.innerHeight - rect.height - pad);
    const nextLeft = Math.min(Math.max(ctxMenu.x, pad), maxLeft);
    const nextTop = Math.min(Math.max(ctxMenu.y, pad), maxTop);
    setMenuPos({ left: nextLeft, top: nextTop });
  }, [ctxMenu, openInExpanded]);

  useEffect(() => {
    if (!ctxMenu) return;
    const onPointerDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setCtxMenu(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setCtxMenu(null);
      }
    };
    const onBlur = () => setCtxMenu(null);

    window.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("blur", onBlur);
    };
  }, [ctxMenu]);

  const closeMenu = useCallback(() => setCtxMenu(null), []);

  const handleToggleMute = useCallback(
    (sessionId: string) => {
      if (onToggleMuteSession) {
        onToggleMuteSession(sessionId);
      } else {
        toggleSessionMuted(sessionId);
      }
    },
    [onToggleMuteSession]
  );

  const openMetaEditor = useCallback(
    (pos: { x: number; y: number }, session: GatoSession) => {
      const meta = resolveSessionMeta(session);
      setMetaEditor({
        session,
        x: pos.x,
        y: pos.y,
        workspaceStatus: meta.workspaceStatus ?? "",
        comment: meta.comment ?? "",
      });
    },
    []
  );

  const handleOpenMetaEditorFromCard = useCallback(
    (e: React.MouseEvent, session: GatoSession) => {
      const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
      openMetaEditor({ x: rect.left, y: rect.bottom + 6 }, session);
    },
    [openMetaEditor]
  );

  const handleSaveMetaEditor = useCallback(async () => {
    if (!metaEditor) return;
    const sid = metaEditor.session.id;
    const nextComment = metaEditor.comment.trim() || null;
    const nextStatus = metaEditor.workspaceStatus.trim() || null;
    setSavingMeta(true);
    setLocalSessionMetaOverride(sid, {
      comment: nextComment,
      workspace_status: nextStatus,
    });
    try {
      if (onSetCheckpointMeta) {
        await onSetCheckpointMeta(sid, {
          comment: nextComment,
          workspaceStatus: nextStatus,
        });
      } else {
        await hubIpc
          .setSessionCheckpointMeta(sid, {
            comment: nextComment,
            workspaceStatus: nextStatus,
          })
          .catch(() => {});
      }
    } finally {
      setSavingMeta(false);
      setMetaEditor(null);
    }
  }, [metaEditor, onSetCheckpointMeta]);

  const handleHibernateAction = useCallback(
    async (session: GatoSession) => {
      setLocalSessionMetaOverride(session.id, { hibernated: true });
      if (onHibernateSession) {
        await onHibernateSession(session.id);
      } else {
        await hubIpc.hibernateSession(session.id).catch(() => {});
      }
    },
    [onHibernateSession]
  );

  // Outside click & Escape closes checkpoint metadata popover
  useEffect(() => {
    if (!metaEditor) return;
    const onMouseDown = (e: MouseEvent) => {
      if (
        metaEditorRef.current &&
        !metaEditorRef.current.contains(e.target as Node)
      ) {
        setMetaEditor(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setMetaEditor(null);
      }
    };
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [metaEditor]);

  const toggleGroup = useCallback((name: string) => {
    if (suppressNextClickRef.current) {
      suppressNextClickRef.current = false;
      return;
    }
    setCollapsedGroups((prev) => ({ ...prev, [name]: !prev[name] }));
  }, []);

  const handleSelectSessionCard = useCallback(
    (id: string) => {
      if (suppressNextClickRef.current) {
        suppressNextClickRef.current = false;
        return;
      }
      onSelectSession(id);
    },
    [onSelectSession]
  );

  // Keep latest rendered lists in a ref so pointer drag listeners never attach stale closures
  const dragContextRef = useRef({
    activeGroups,
    inactiveList,
    groupMode,
    sortMode,
    sidebarOrder,
    handleSortModeChange,
  });
  dragContextRef.current = {
    activeGroups,
    inactiveList,
    groupMode,
    sortMode,
    sidebarOrder,
    handleSortModeChange,
  };

  const beginSidebarDrag = useCallback(
    (
      e: React.PointerEvent<HTMLElement>,
      kind: "session" | "group",
      id: string,
      groupKey: string
    ) => {
      // Only primary mouse/touch button; ignore clicks on nested action buttons
      if (e.button !== 0) return;
      const targetEl = e.target as HTMLElement | null;
      if (kind === "session" && targetEl?.closest("button")) return;

      // Flush any previous drag still mid-settle before starting a fresh drag.
      const restartedFromSettle = isSettlingDragRef.current;
      dragCleanupRef.current?.("restart");

      const root = sidebarRef.current;
      if (!root) return;

      let effectiveKind = kind;
      let effectiveId = id;
      let effectiveGroupKey = groupKey;
      let promotedSingleSession = false;

      const resolveDragIdentity = (): boolean => {
        const ctx = dragContextRef.current;
        effectiveKind = kind;
        effectiveId = id;
        effectiveGroupKey = groupKey;
        promotedSingleSession = false;
        // If dragging a lone session inside a 1-item active group (with >=2 groups),
        // seamlessly reorder its workspace group so single-session projects drag naturally too!
        if (kind === "session" && groupKey !== "__inactive__") {
          const grp = ctx.activeGroups.find((g) => g.key === groupKey);
          if (!grp) return false;
          if (grp.items.length < 2) {
            if (ctx.activeGroups.length < 2) return false;
            effectiveKind = "group";
            effectiveId = grp.key;
            effectiveGroupKey = "__groups__";
            promotedSingleSession = true;
          }
        } else if (kind === "session" && groupKey === "__inactive__") {
          if (ctx.inactiveList.length < 2) return false;
        } else if (kind === "group") {
          if (ctx.activeGroups.length < 2) return false;
        }
        return true;
      };

      if (!restartedFromSettle && !resolveDragIdentity()) return;

      const findDragElements = (): HTMLElement[] =>
        effectiveKind === "group"
          ? Array.from(root.querySelectorAll<HTMLElement>("[data-sidebar-group]"))
          : Array.from(
              root.querySelectorAll<HTMLElement>("[data-session-id][data-drag-group]")
            ).filter((el) => el.getAttribute("data-drag-group") === effectiveGroupKey);

      const getElementId = (el: HTMLElement): string | null =>
        effectiveKind === "group"
          ? el.getAttribute("data-sidebar-group")
          : el.getAttribute("data-session-id");

      const activePointerId = e.pointerId;
      const pointerCaptureEl = e.currentTarget as HTMLElement | null;
      const startX = e.clientX;
      const startY = e.clientY;
      let latestClientX = startX;
      let latestClientY = startY;
      let originRect = { left: 0, top: 0, width: 0, height: 0 };
      let grabOffsetY = 0;

      let dragging = false;
      let settling = false;
      let disposed = false;
      let hasPointerCapture = false;
      let slots: DragSlotMetric[] = [];
      let fromIndex = -1;
      let currentTargetIndex = -1;
      let scrollEl: HTMLDivElement | null = null;
      let initialScrollTop = 0;

      let rafId: number | null = null;
      let lastFrameMs = 0;
      let pointerDirty = false;
      let settleTimerId: number | null = null;
      let settleGhostEl: HTMLDivElement | null = null;
      let settleTransitionHandler: ((ev: TransitionEvent) => void) | null = null;

      const prevCursor = document.body.style.cursor;

      const isMatchingPointer = (ev: PointerEvent): boolean =>
        typeof activePointerId !== "number" ||
        typeof ev.pointerId !== "number" ||
        ev.pointerId === activePointerId;

      const releasePointerCaptureSafe = () => {
        if (!hasPointerCapture) return;
        hasPointerCapture = false;
        if (typeof activePointerId !== "number") return;
        try {
          if (
            !pointerCaptureEl?.hasPointerCapture ||
            pointerCaptureEl.hasPointerCapture(activePointerId)
          ) {
            pointerCaptureEl?.releasePointerCapture?.(activePointerId);
          }
        } catch {
          // Element already unmounted or capture already released
        }
      };

      const stopRaf = () => {
        if (rafId !== null) {
          window.cancelAnimationFrame(rafId);
          rafId = null;
        }
        lastFrameMs = 0;
      };

      const clearSettleWatchers = () => {
        if (settleTimerId !== null) {
          window.clearTimeout(settleTimerId);
          settleTimerId = null;
        }
        if (settleGhostEl && settleTransitionHandler) {
          settleGhostEl.removeEventListener("transitionend", settleTransitionHandler);
          settleGhostEl = null;
          settleTransitionHandler = null;
        }
      };

      const restoreBodyDragStyle = () => {
        document.body.style.cursor = prevCursor;
        document.body.classList.remove("gato-sidebar-dragging");
      };

      const applyGhostTransform = () => {
        const rubberX = computeRubberBandX(latestClientX - startX, 10);
        const ghostX = originRect.left + rubberX;
        const ghostY = latestClientY - grabOffsetY;
        ghostTransformRef.current = { x: ghostX, y: ghostY, scale: 1.02 };
        if (ghostRef.current) {
          ghostRef.current.style.transform = `translate3d(${ghostX}px, ${ghostY}px, 0) scale(1.02)`;
        }
      };

      const updateTargetIndex = () => {
        if (slots.length < 2 || fromIndex < 0) return;
        const scrollDeltaY = scrollEl ? scrollEl.scrollTop - initialScrollTop : 0;
        const ghostTop = latestClientY - grabOffsetY;
        const ghostCenterY = ghostTop + originRect.height / 2;
        const nextTargetIndex = computeDragTargetIndex({
          slots,
          fromIndex,
          currentIndex: currentTargetIndex,
          ghostCenterY,
          scrollDeltaY,
          hysteresisPx: 4,
        });
        if (nextTargetIndex !== currentTargetIndex) {
          currentTargetIndex = nextTargetIndex;
          setActiveDrag((prev) =>
            prev && !prev.settling ? { ...prev, targetIndex: nextTargetIndex } : prev
          );
        }
      };

      const tick = (now: number) => {
        rafId = null;
        if (!dragging || settling || disposed) return;

        const dtScale =
          lastFrameMs > 0
            ? Math.min(2.5, Math.max(0.25, (now - lastFrameMs) / 16.667))
            : 1;
        lastFrameMs = now;

        let scrolled = false;
        let inEdgeZone = false;
        if (scrollEl) {
          const cRect = scrollEl.getBoundingClientRect();
          const vel = computeEdgeScrollVelocity(
            latestClientY,
            cRect.top,
            cRect.bottom,
            EDGE_SCROLL_ZONE_PX,
            EDGE_SCROLL_MAX_PX_PER_FRAME
          );
          if (vel !== 0) {
            inEdgeZone = true;
            const prevTop = scrollEl.scrollTop;
            const maxScroll = Math.max(0, scrollEl.scrollHeight - scrollEl.clientHeight);
            const nextTop = Math.min(maxScroll, Math.max(0, prevTop + vel * dtScale));
            if (Math.abs(nextTop - prevTop) > 0.01) {
              scrollEl.scrollTop = nextTop;
              scrolled = true;
            }
          }
        }

        if (pointerDirty || scrolled) {
          pointerDirty = false;
          applyGhostTransform();
          updateTargetIndex();
        }

        if (inEdgeZone && scrolled) {
          rafId = window.requestAnimationFrame(tick);
        } else {
          lastFrameMs = 0;
        }
      };

      const scheduleFrame = () => {
        if (rafId === null && dragging && !settling && !disposed) {
          rafId = window.requestAnimationFrame(tick);
        }
      };

      const onScrollDuringDrag = () => {
        if (!dragging || settling || disposed) return;
        updateTargetIndex();
      };

      const commitOrder = () => {
        if (currentTargetIndex < 0 || currentTargetIndex === fromIndex) return;
        const targetSlotId = slots[currentTargetIndex]?.id;
        if (!targetSlotId || targetSlotId === effectiveId) return;
        const position: "before" | "after" =
          currentTargetIndex < fromIndex ? "before" : "after";

        const latest = dragContextRef.current;
        if (effectiveKind === "group") {
          const visibleGroups = latest.activeGroups.map((g) => g.key);
          const nextGroupOrder = reorderStringList(
            visibleGroups,
            effectiveId,
            targetSlotId,
            position,
            latest.sidebarOrder.groupOrder[latest.groupMode] ?? []
          );
          setSidebarGroupOrder(latest.groupMode, nextGroupOrder);
          if (latest.sortMode !== "manual") {
            const allVisibleSessions = [
              ...latest.activeGroups.flatMap((g) => g.items.map((s) => s.id)),
              ...latest.inactiveList.map((s) => s.id),
            ];
            if (
              latest.sidebarOrder.sessionOrder.length === 0 &&
              allVisibleSessions.length > 0
            ) {
              setSidebarSessionOrder(allVisibleSessions);
            }
            latest.handleSortModeChange("manual");
          }
        } else {
          const visibleSessionIds =
            effectiveGroupKey === "__inactive__"
              ? latest.inactiveList.map((s) => s.id)
              : (latest.activeGroups
                  .find((g) => g.key === effectiveGroupKey)
                  ?.items.map((s) => s.id) ?? []);
          if (visibleSessionIds.length >= 2) {
            const baseOrder =
              latest.sidebarOrder.sessionOrder.length > 0
                ? latest.sidebarOrder.sessionOrder
                : [
                    ...latest.activeGroups.flatMap((g) => g.items.map((s) => s.id)),
                    ...latest.inactiveList.map((s) => s.id),
                  ];
            const nextSessionOrder = reorderStringList(
              visibleSessionIds,
              effectiveId,
              targetSlotId,
              position,
              baseOrder
            );
            setSidebarSessionOrder(nextSessionOrder);
            if (latest.sortMode !== "manual") {
              const visibleGroups = latest.activeGroups.map((g) => g.key);
              if (
                (latest.sidebarOrder.groupOrder[latest.groupMode]?.length ?? 0) === 0 &&
                visibleGroups.length > 0
              ) {
                setSidebarGroupOrder(latest.groupMode, visibleGroups);
              }
              latest.handleSortModeChange("manual");
            }
          }
        }
      };

      const detachPointerListeners = () => {
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("pointerup", onPointerUp);
        window.removeEventListener("pointercancel", onPointerCancel);
        window.removeEventListener("keydown", onKeyDown);
        window.removeEventListener("blur", onWindowBlur);
        scrollEl?.removeEventListener("scroll", onScrollDuringDrag);
        releasePointerCaptureSafe();
        stopRaf();
      };

      const finish = (
        commit: boolean,
        reason?: "unmount" | "restart" | "escape" | "cancel"
      ) => {
        if (disposed) return;

        if (settling) {
          disposed = true;
          settling = false;
          isSettlingDragRef.current = false;
          clearSettleWatchers();
          dragCleanupRef.current = null;
          restoreBodyDragStyle();
          if (reason === "restart") {
            commitOrder();
            setActiveDrag(null);
          } else if (reason === "cancel") {
            setActiveDrag(null);
          }
          return;
        }

        detachPointerListeners();
        restoreBodyDragStyle();

        if (!dragging) {
          disposed = true;
          dragCleanupRef.current = null;
          return;
        }

        if (reason !== "unmount") {
          armClickSuppression(reason === "escape");
        }

        if (!commit || reason === "unmount") {
          disposed = true;
          dragCleanupRef.current = null;
          if (reason !== "unmount") {
            setActiveDrag(null);
          }
          return;
        }

        const finalizeCommit = () => {
          if (disposed) return;
          disposed = true;
          settling = false;
          isSettlingDragRef.current = false;
          clearSettleWatchers();
          dragCleanupRef.current = null;
          commitOrder();
          setActiveDrag(null);
        };

        // Compute exact landing viewport Y accounting for any edge auto-scroll
        const scrollDeltaY = scrollEl ? scrollEl.scrollTop - initialScrollTop : 0;
        const initialDestTop = computeDraggedDestinationTop(
          slots,
          fromIndex,
          currentTargetIndex
        );
        const destX = originRect.left;
        const destY = initialDestTop - scrollDeltaY;
        const currentX = originRect.left + computeRubberBandX(latestClientX - startX, 10);
        const currentY = latestClientY - grabOffsetY;
        const distance = Math.hypot(destX - currentX, destY - currentY);
        const ghostEl = ghostRef.current;

        if (prefersReducedMotion() || distance < 1 || !ghostEl) {
          finalizeCommit();
          return;
        }

        // Silky 150ms drop settle to exact landing pixel, then commit + clear in same frame
        settling = true;
        isSettlingDragRef.current = true;
        setActiveDrag((prev) => (prev ? { ...prev, settling: true } : null));

        ghostEl.style.transform = `translate3d(${currentX}px, ${currentY}px, 0) scale(1.02)`;
        void ghostEl.offsetWidth;
        ghostTransformRef.current = { x: destX, y: destY, scale: 1 };
        ghostEl.style.transition = `transform ${DROP_SETTLE_MS}ms cubic-bezier(0.22, 1, 0.36, 1)`;
        ghostEl.style.transform = `translate3d(${destX}px, ${destY}px, 0) scale(1)`;

        const onTransitionEnd = (ev: TransitionEvent) => {
          if (ev.target === ghostEl && ev.propertyName === "transform") {
            finalizeCommit();
          }
        };
        settleGhostEl = ghostEl;
        settleTransitionHandler = onTransitionEnd;
        ghostEl.addEventListener("transitionend", onTransitionEnd);
        settleTimerId = window.setTimeout(finalizeCommit, DROP_SETTLE_MS + 16);
      };

      const onPointerMove = (ev: PointerEvent) => {
        if (!isMatchingPointer(ev)) return;
        latestClientX = ev.clientX;
        latestClientY = ev.clientY;
        const dx = latestClientX - startX;
        const dy = latestClientY - startY;

        if (!dragging) {
          if (Math.hypot(dx, dy) < DRAG_ACTIVATION_PX) return;
          // If a previous drag's commit hasn't flushed yet, wait for unshifted DOM.
          if (activeDragRef.current !== null) return;
          if (!resolveDragIdentity()) {
            finish(false, "cancel");
            return;
          }

          // Measure all sibling slots + origin rect ONCE from the unshifted DOM
          const nodes = findDragElements();
          const measured: DragSlotMetric[] = [];
          const rects: DOMRect[] = [];
          for (const el of nodes) {
            const itemId = getElementId(el);
            if (!itemId) continue;
            const r = el.getBoundingClientRect();
            measured.push({
              id: itemId,
              top: r.top,
              height: r.height,
              bottom: r.bottom,
              centerY: r.top + r.height / 2,
            });
            rects.push(r);
          }
          const idx = measured.findIndex((s) => s.id === effectiveId);
          if (idx < 0 || measured.length < 2) {
            finish(false, "cancel");
            return;
          }

          const rawOriginRect = rects[idx]!;
          originRect = {
            left: rawOriginRect.left,
            top: rawOriginRect.top,
            width: rawOriginRect.width,
            height: rawOriginRect.height,
          };
          grabOffsetY = Math.max(0, Math.min(originRect.height, startY - originRect.top));

          slots = measured;
          fromIndex = idx;
          scrollEl =
            effectiveGroupKey === "__inactive__"
              ? shelfScrollRef.current
              : scrollListRef.current;
          initialScrollTop = scrollEl ? scrollEl.scrollTop : 0;
          scrollEl?.addEventListener("scroll", onScrollDuringDrag, { passive: true });

          if (typeof activePointerId === "number") {
            try {
              pointerCaptureEl?.setPointerCapture?.(activePointerId);
              hasPointerCapture = true;
            } catch {
              // Ignore in JSDOM or if target cannot capture pointer
            }
          }

          const ghostX = originRect.left + computeRubberBandX(dx, 10);
          const ghostY = latestClientY - grabOffsetY;
          ghostTransformRef.current = { x: ghostX, y: ghostY, scale: 1.02 };

          const ghostCenterY = ghostY + originRect.height / 2;
          currentTargetIndex = computeDragTargetIndex({
            slots,
            fromIndex,
            currentIndex: fromIndex,
            ghostCenterY,
            scrollDeltaY: 0,
            hysteresisPx: 4,
          });

          dragging = true;
          document.body.style.cursor = "grabbing";
          document.body.classList.add("gato-sidebar-dragging");

          setActiveDrag({
            kind: effectiveKind,
            id: effectiveId,
            groupKey: effectiveGroupKey,
            fromIndex,
            targetIndex: currentTargetIndex,
            slots,
            originRect,
            promotedSingleSession,
            settling: false,
          });
        }

        ev.preventDefault();
        pointerDirty = true;
        updateTargetIndex();
        scheduleFrame();
      };

      const onPointerUp = (ev: PointerEvent) => {
        if (!isMatchingPointer(ev)) return;
        finish(true);
      };
      const onPointerCancel = (ev: PointerEvent) => {
        if (!isMatchingPointer(ev)) return;
        finish(false, "cancel");
      };
      const onWindowBlur = () => finish(false, "cancel");
      const onKeyDown = (ev: KeyboardEvent) => {
        if (ev.key === "Escape") {
          ev.preventDefault();
          finish(false, "escape");
        }
      };

      window.addEventListener("pointermove", onPointerMove);
      window.addEventListener("pointerup", onPointerUp);
      window.addEventListener("pointercancel", onPointerCancel);
      window.addEventListener("keydown", onKeyDown);
      window.addEventListener("blur", onWindowBlur);
      dragCleanupRef.current = (reason) => finish(false, reason);
    },
    [armClickSuppression]
  );

  // Precompute sibling & recessed-slot translateY offsets only when discrete targetIndex changes
  const dragOffsetsById = useMemo(() => {
    if (!activeDrag) return null;
    const offsets = computeVariableSiblingOffsets(
      activeDrag.slots,
      activeDrag.fromIndex,
      activeDrag.targetIndex
    );
    const map = new Map<string, number>();
    for (let i = 0; i < activeDrag.slots.length; i += 1) {
      map.set(activeDrag.slots[i]!.id, offsets[i] ?? 0);
    }
    return map;
  }, [activeDrag]);

  const draggedSession = useMemo(() => {
    if (!activeDrag || activeDrag.kind !== "session") return null;
    if (activeDrag.groupKey === "__inactive__") {
      return inactiveList.find((s) => s.id === activeDrag.id) ?? null;
    }
    const grp = activeGroups.find((g) => g.key === activeDrag.groupKey);
    return grp?.items.find((s) => s.id === activeDrag.id) ?? null;
  }, [activeDrag, activeGroups, inactiveList]);

  const draggedGroup = useMemo(() => {
    if (!activeDrag || activeDrag.kind !== "group") return null;
    return activeGroups.find((g) => g.key === activeDrag.id) ?? null;
  }, [activeDrag, activeGroups]);

  // Cancel active drag cleanly if the dragged item disappears mid-drag (e.g., background poll)
  useEffect(() => {
    if (!activeDrag) return;
    const stillPresent =
      activeDrag.kind === "session"
        ? draggedSession !== null
        : draggedGroup !== null;
    if (!stillPresent) {
      dragCleanupRef.current?.("cancel");
    }
  }, [activeDrag, draggedGroup, draggedSession]);

  // Cancel active drag if sidebar grouping or search filter changes mid-drag
  const prevDragContextKeyRef = useRef(`${groupMode}::${search}`);
  useEffect(() => {
    const nextKey = `${groupMode}::${search}`;
    if (prevDragContextKeyRef.current !== nextKey) {
      prevDragContextKeyRef.current = nextKey;
      if (activeDragRef.current) {
        dragCleanupRef.current?.("cancel");
      }
    }
  }, [groupMode, search]);

  const handleSessionPointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>, sessionId: string, groupKey: string) => {
      beginSidebarDrag(e, "session", sessionId, groupKey);
    },
    [beginSidebarDrag]
  );

  const handleGroupPointerDown = useCallback(
    (e: React.PointerEvent<HTMLButtonElement>, groupName: string) => {
      beginSidebarDrag(e, "group", groupName, "__groups__");
    },
    [beginSidebarDrag]
  );

  const hasMultipleProfiles = profiles.length > 1;
  const hasCustomView =
    groupMode !== "project" ||
    sortMode !== "manual" ||
    (hasMultipleProfiles && selectedProfile !== "all");

  const handleActivateSession = useCallback(
    (id: string) => {
      onSelectSession(id);
      if (onFocusPrimaryPane) {
        window.requestAnimationFrame(() => onFocusPrimaryPane());
      }
    },
    [onFocusPrimaryPane, onSelectSession]
  );

  const selectAndFocusSidebarSession = useCallback(
    (nextId: string | null) => {
      if (!nextId) return;
      if (nextId !== selectedSessionId) {
        onSelectSession(nextId);
      }
      window.requestAnimationFrame(() => {
        focusGatoPane("sidebar", nextId);
      });
    },
    [onSelectSession, selectedSessionId]
  );

  // Vim-style sidebar navigation when sidebar holds focus (j/k, ↑/↓, l/→, g/G, /)
  const handleSidebarKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLElement>) => {
      if (ctxMenu || viewMenuOpen) return;
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (isEditableElement(e.target as Element | null)) return;

      const key = e.key;
      if (key === "j" || key === "ArrowDown") {
        e.preventDefault();
        const ordered = getOrderedSidebarSessionIds(sessions);
        const focusedId =
          (e.target as HTMLElement | null)?.closest?.("[data-session-id]")?.getAttribute("data-session-id") ??
          selectedSessionId;
        selectAndFocusSidebarSession(stepSessionId(ordered, focusedId, 1));
        return;
      }
      if (key === "k" || key === "ArrowUp") {
        e.preventDefault();
        const ordered = getOrderedSidebarSessionIds(sessions);
        const focusedId =
          (e.target as HTMLElement | null)?.closest?.("[data-session-id]")?.getAttribute("data-session-id") ??
          selectedSessionId;
        selectAndFocusSidebarSession(stepSessionId(ordered, focusedId, -1));
        return;
      }
      if (key === "g" && !e.shiftKey) {
        e.preventDefault();
        const ordered = getOrderedSidebarSessionIds(sessions);
        selectAndFocusSidebarSession(ordered[0] ?? null);
        return;
      }
      if (key === "G") {
        e.preventDefault();
        const ordered = getOrderedSidebarSessionIds(sessions);
        selectAndFocusSidebarSession(ordered[ordered.length - 1] ?? null);
        return;
      }
      if (key === "l" || key === "ArrowRight") {
        e.preventDefault();
        const focusedId =
          (e.target as HTMLElement | null)?.closest?.("[data-session-id]")?.getAttribute("data-session-id") ??
          selectedSessionId;
        if (focusedId && focusedId !== selectedSessionId) {
          onSelectSession(focusedId);
        }
        if (onFocusPrimaryPane) {
          window.requestAnimationFrame(() => onFocusPrimaryPane());
        }
        return;
      }
      if (key === "/") {
        e.preventDefault();
        e.stopPropagation();
        searchInputRef.current?.focus();
      }
    },
    [
      ctxMenu,
      onFocusPrimaryPane,
      onSelectSession,
      selectAndFocusSidebarSession,
      selectedSessionId,
      sessions,
      viewMenuOpen,
    ]
  );

  const renderCard = (
    s: GatoSession,
    shelfVariant?: ShelfVariant,
    dragGroupKey?: string
  ) => {
    const runningSince =
      s.status === "Running" ? runningSinceById[s.id] : undefined;
    const snoozed = isSessionSnoozed(s);
    const effectiveDragGroup =
      dragGroupKey ?? (shelfVariant === "inactive" ? "__inactive__" : undefined);
    const isSessionDragInGroup =
      activeDrag?.kind === "session" && activeDrag.groupKey === effectiveDragGroup;
    const isDragging = isSessionDragInGroup && activeDrag.id === s.id;
    const dragOffsetY = isSessionDragInGroup
      ? (dragOffsetsById?.get(s.id) ?? 0)
      : 0;

    const meta = resolveSessionMeta(s);

    return (
      <SessionCard
        key={s.id}
        session={s}
        selected={s.id === selectedSessionId}
        runningSince={runningSince}
        gitStatus={gitStatusBySessionId[s.id]}
        snoozed={snoozed}
        muted={mutedSessions.has(s.id)}
        comment={meta.comment}
        workspaceStatus={meta.workspaceStatus}
        hibernated={meta.hibernated}
        shelfVariant={shelfVariant}
        dragGroupKey={effectiveDragGroup}
        isDragging={isDragging}
        isDragSibling={isSessionDragInGroup}
        dragOffsetY={dragOffsetY}
        onDragPointerDown={effectiveDragGroup ? handleSessionPointerDown : undefined}
        onSelect={handleSelectSessionCard}
        onActivate={handleActivateSession}
        onContextMenu={openContextMenu}
        onOpenChat={onOpenChatDrawer}
        onShelfQuickAction={handleShelfQuickAction}
        onToggleMute={handleToggleMute}
        onOpenMetaEditor={handleOpenMetaEditorFromCard}
      />
    );
  };

  return (
    <aside
      ref={sidebarRef}
      onKeyDown={handleSidebarKeyDown}
      className="liquid-glass-sidebar flex h-full w-full flex-col select-none"
    >
      {/* Compact h-10 Top Drag Strip (dead-centers macOS traffic lights) */}
      <div
        data-tauri-drag-region
        className={`flex h-10 shrink-0 items-center gap-1.5 pr-2 ${
          isMac ? "pl-[78px]" : "pl-3"
        }`}
      >
        <div
          data-tauri-drag-region
          className="flex h-full min-w-0 flex-1 items-center gap-2"
        >
          {hasMultipleProfiles && selectedProfile !== "all" && (
            <button
              type="button"
              data-no-drag
              onClick={() => setViewMenuOpen((v) => !v)}
              className="max-w-[74px] truncate rounded-md border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[10px] text-[var(--gato-dimmed)] transition-colors hover:text-[var(--gato-text)] cursor-pointer"
              title={`Profile: ${selectedProfile}`}
            >
              {selectedProfile}
            </button>
          )}
          {!daemonRunning && isTauri && (
            <span
              className="h-2 w-2 shrink-0 rounded-full"
              style={{ backgroundColor: "var(--gato-waiting)" }}
              title="Daemon reconnecting — showing local cache"
            />
          )}
        </div>

        {/* Remote Machines + New Session + Collapse Sidebar Controls */}
        {onOpenRemoteMachines && (() => {
          const connectedMachines = (remoteMachines ?? []).filter(
            (m) => m.status === "connected"
          );
          const connectingMachines = (remoteMachines ?? []).filter(
            (m) => m.status === "connecting"
          );
          const titleText =
            connectedMachines.length > 0
              ? `Remote Machines — ${connectedMachines.length} connected (${connectedMachines.reduce((acc, m) => acc + m.session_count, 0)} sessions synced)`
              : "Remote Machines — Auto-connect & sync remote Gato sessions";
          return (
            <button
              type="button"
              data-no-drag
              onClick={onOpenRemoteMachines}
              className={`liquid-glass-pill relative inline-flex h-7 shrink-0 items-center justify-center gap-1 rounded-lg px-1.5 text-[var(--gato-dimmed)] transition-colors hover:text-[var(--gato-accent)] cursor-pointer ${
                connectedMachines.length > 0
                  ? "border-[rgb(var(--gato-running-rgb)/0.38)] text-[var(--gato-text)]"
                  : ""
              }`}
              title={titleText}
              aria-label="Remote Machines"
            >
              <Server className="h-3.5 w-3.5" />
              {connectedMachines.length > 0 && (
                <span className="inline-flex items-center gap-1 font-mono text-[10px] font-semibold text-[var(--gato-running)]">
                  <span
                    aria-hidden
                    className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)]"
                  />
                  {connectedMachines.length}
                </span>
              )}
              {connectedMachines.length === 0 && connectingMachines.length > 0 && (
                <span
                  aria-hidden
                  className="h-1.5 w-1.5 rounded-full bg-[var(--gato-waiting)] animate-pulse"
                />
              )}
            </button>
          );
        })()}

        <button
          type="button"
          data-no-drag
          onClick={() => onOpenNewSession(false)}
          className="liquid-glass-pill inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-text)] hover:text-[var(--gato-accent)] cursor-pointer"
          title={`New Session (${isMac ? "⌘N" : "Ctrl+N"})`}
          aria-label="New Session"
        >
          <Plus className="h-3.5 w-3.5" />
        </button>

        <button
          type="button"
          data-no-drag
          onClick={onToggleSidebar}
          className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          title={`Hide sidebar (${isMac ? "⌘B" : "Ctrl+B"})`}
          aria-label="Hide sidebar"
        >
          <PanelLeftClose className="h-3.5 w-3.5" />
        </button>
      </div>

      {/* Single-Row Search + View Options Popover */}
      <div className="flex shrink-0 flex-col gap-1.5 px-2.5 pb-2">
        <div className="flex items-center gap-1.5">
          <div className="relative flex min-w-0 flex-1 items-center">
            <Search className="pointer-events-none absolute left-2.5 h-3 w-3 text-[var(--gato-hint)]" />
            <input
              ref={searchInputRef}
              type="text"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.preventDefault();
                  if (search) {
                    setSearch("");
                  } else {
                    searchInputRef.current?.blur();
                    focusGatoPane("sidebar", selectedSessionId);
                  }
                } else if (e.key === "ArrowDown" || e.key === "Enter") {
                  e.preventDefault();
                  const ordered = getOrderedSidebarSessionIds(sessions);
                  const target =
                    selectedSessionId && ordered.includes(selectedSessionId)
                      ? selectedSessionId
                      : ordered[0] ?? null;
                  selectAndFocusSidebarSession(target);
                }
              }}
              placeholder="Filter sessions…"
              className="h-7 w-full rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-surface)] pr-6 pl-7 text-[11.5px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none transition-colors focus:border-[rgb(var(--gato-accent-rgb)/0.5)] focus:bg-[var(--gato-surface)]"
            />
            {search && (
              <button
                type="button"
                onClick={() => setSearch("")}
                className="absolute right-2 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                aria-label="Clear filter"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>

          {/* Unified View Options Popover (Group / Sort / Profile) */}
          <div className="relative shrink-0" ref={viewMenuRef}>
            <button
              type="button"
              onClick={() => setViewMenuOpen((v) => !v)}
              aria-expanded={viewMenuOpen}
              aria-label="View and filter options"
              title="Group, sort & profile"
              className={`liquid-glass-pill relative inline-flex h-7 w-7 items-center justify-center rounded-lg transition-colors cursor-pointer ${
                viewMenuOpen
                  ? "border-[rgb(var(--gato-accent-rgb)/0.45)] text-[var(--gato-accent)]"
                  : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              {hasCustomView && (
                <span
                  aria-hidden
                  className="absolute top-1 right-1 h-1.5 w-1.5 rounded-full"
                  style={{ backgroundColor: "var(--gato-accent)" }}
                />
              )}
            </button>

            {viewMenuOpen && (
              <div className="liquid-glass-menu absolute right-0 z-40 mt-1.5 w-56 rounded-2xl p-2.5 text-[11.5px] text-[var(--gato-text)]">
                {/* Group By */}
                <div className="mb-2.5">
                  <div className="mb-1 px-0.5 font-mono text-[9.5px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                    Group by
                  </div>
                  <div
                    className="grid grid-cols-3 gap-0.5 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] p-0.5"
                    role="group"
                    aria-label="Group sessions by"
                  >
                    {(
                      [
                        ["project", "Project"],
                        ["manual", "Manual"],
                        ["org", "Org"],
                      ] as const
                    ).map(([mode, label]) => (
                      <button
                        key={mode}
                        type="button"
                        onClick={() => handleGroupModeChange(mode)}
                        className={`rounded-lg py-1 text-[11px] font-medium transition-colors cursor-pointer ${
                          groupMode === mode
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.38)]"
                            : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </div>

                {/* Sort By */}
                <div className={profiles.length > 0 ? "mb-2.5" : ""}>
                  <div className="mb-1 px-0.5 font-mono text-[9.5px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                    Sort by
                  </div>
                  <div
                    className="grid grid-cols-4 gap-0.5 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] p-0.5"
                    role="group"
                    aria-label="Sort sessions by"
                  >
                    {(
                      [
                        ["manual", "Custom"],
                        ["attention", "Attn"],
                        ["newest", "New"],
                        ["alphabetical", "A–Z"],
                      ] as const
                    ).map(([mode, label]) => (
                      <button
                        key={mode}
                        type="button"
                        onClick={() => handleSortModeChange(mode)}
                        className={`rounded-lg py-1 text-[10.5px] font-medium transition-colors cursor-pointer ${
                          sortMode === mode
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.38)]"
                            : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                  <div className="mt-1 px-0.5 text-[10px] text-[var(--gato-hint)]">
                    Drag chats or groups to reorder
                  </div>
                </div>

                {/* Profile Selector */}
                {profiles.length > 0 && (
                  <div className="border-t border-[var(--glass-edge)] pt-2">
                    <div className="mb-1 px-0.5 font-mono text-[9.5px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                      Profile
                    </div>
                    <div className="flex max-h-36 flex-col gap-0.5 overflow-y-auto">
                      <button
                        type="button"
                        onClick={() => {
                          onSelectProfile("all");
                          setViewMenuOpen(false);
                        }}
                        className={`flex w-full items-center justify-between rounded-lg px-2 py-1 text-left text-[11.5px] transition-colors cursor-pointer ${
                          selectedProfile === "all"
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] font-medium text-[var(--gato-text)]"
                            : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        <span>All profiles</span>
                        {selectedProfile === "all" && (
                          <Check className="h-3 w-3 text-[var(--gato-accent)]" />
                        )}
                      </button>
                      {profiles.map((p) => (
                        <button
                          key={p.name}
                          type="button"
                          onClick={() => {
                            onSelectProfile(p.name);
                            setViewMenuOpen(false);
                          }}
                          className={`flex w-full items-center justify-between rounded-lg px-2 py-1 text-left text-[11.5px] transition-colors cursor-pointer ${
                            selectedProfile === p.name
                              ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] font-medium text-[var(--gato-text)]"
                              : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)]"
                          }`}
                        >
                          <span className="truncate">{p.name}</span>
                          {selectedProfile === p.name && (
                            <Check className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
                          )}
                        </button>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Scrollable Active Sessions List */}
      <div ref={scrollListRef} className="min-h-0 flex-1 overflow-y-auto pb-2">
        {activeGroups.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 px-5 py-10 text-center">
            <Layers className="h-5 w-5 text-[var(--gato-hint)] opacity-55" />
            <p className="text-[12px] text-[var(--gato-dimmed)]">
              {search ? "No matching active sessions" : "No active sessions yet"}
            </p>
            {!search && (
              <button
                type="button"
                onClick={() => onOpenNewSession(false)}
                className="liquid-glass-pill mt-1 inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-medium text-[var(--gato-accent)] cursor-pointer"
              >
                <Plus className="h-3 w-3" /> New Session
              </button>
            )}
          </div>
        ) : (
          activeGroups.map((group) => {
            const isCollapsed = Boolean(collapsedGroups[group.key]);
            const isGroupDragActive = activeDrag?.kind === "group";
            const isDraggingGroup =
              isGroupDragActive && activeDrag.id === group.key;
            const groupDragOffsetY = isGroupDragActive
              ? (dragOffsetsById?.get(group.key) ?? 0)
              : 0;
            const remoteHost = group.remoteHost;
            const isRemoteConnected =
              remoteHost !== null &&
              (remoteMachines ?? []).some(
                (m) => m.host === remoteHost && m.status === "connected"
              );
            const groupTitleBase = remoteHost
              ? `${group.label} (${remoteHost})`
              : group.label;
            return (
              <div
                key={group.key}
                data-sidebar-group={group.key}
                className={`relative mt-2 first:mt-0.5 transition-opacity duration-100 ${
                  isGroupDragActive ? "gato-sidebar-drag-sibling" : ""
                }`}
                style={
                  isGroupDragActive
                    ? { transform: `translate3d(0, ${groupDragOffsetY}px, 0)` }
                    : undefined
                }
              >
                {isDraggingGroup && (
                  <div
                    aria-hidden
                    data-testid="sidebar-drop-slot"
                    className="gato-sidebar-drag-slot pointer-events-none absolute inset-x-1.5 inset-y-0 z-10 rounded-[12px]"
                  />
                )}
                <div
                  className={
                    isDraggingGroup ? "pointer-events-none opacity-35" : undefined
                  }
                >
                  <button
                    type="button"
                    onPointerDown={(e) => handleGroupPointerDown(e, group.key)}
                    onClick={() => toggleGroup(group.key)}
                    className="group/hdr flex w-full items-center gap-1.5 px-3 py-1 text-left text-[10.5px] font-medium tracking-[0.04em] uppercase text-[var(--gato-dimmed)]/85 transition-colors hover:text-[var(--gato-text)] cursor-pointer"
                    title={
                      activeGroups.length >= 2
                        ? `${groupTitleBase} — drag to reorder`
                        : groupTitleBase
                    }
                  >
                    {isCollapsed ? (
                      <ChevronRight className="h-3 w-3 shrink-0 opacity-65" />
                    ) : (
                      <ChevronDown className="h-3 w-3 shrink-0 opacity-65" />
                    )}
                    {remoteHost && (
                      <span
                        className="inline-flex shrink-0 items-center gap-1"
                        title={`Remote machine group (${remoteHost})`}
                      >
                        <Server className="h-2.5 w-2.5 text-[var(--gato-accent)]" />
                        {isRemoteConnected && (
                          <span
                            aria-hidden
                            className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)]"
                          />
                        )}
                      </span>
                    )}
                    <span className="truncate">{group.label}</span>
                    {activeGroups.length >= 2 && (
                      <GripVertical className="h-2.5 w-2.5 shrink-0 opacity-0 transition-opacity group-hover/hdr:opacity-45" />
                    )}
                    <span className="ml-auto font-mono text-[10px] font-normal text-[var(--gato-hint)]">
                      {group.items.length}
                    </span>
                  </button>
                  {!isCollapsed && (
                    <div>
                      {group.items.map((s) => renderCard(s, undefined, group.key))}
                    </div>
                  )}
                </div>
              </div>
            );
          })
        )}
      </div>

      {/* Pinned Collapsible Bottom Shelf: Inactive / Archived / Trash (crisp Lucide icons) */}
      <div
        ref={shelfScrollRef}
        className="max-h-[38%] shrink-0 overflow-y-auto border-t border-[var(--glass-edge)] bg-[var(--gato-bg)] py-1"
      >
        <ShelfSection
          icon={<PauseCircle className="h-[13px] w-[13px]" strokeWidth={1.75} />}
          label="Inactive"
          count={inactiveList.length}
          collapsed={inactiveCollapsed}
          onToggle={() => setInactiveCollapsed((v) => !v)}
        >
          {!inactiveCollapsed && inactiveList.map((s) => renderCard(s, "inactive"))}
        </ShelfSection>

        <ShelfSection
          icon={<Archive className="h-[13px] w-[13px]" strokeWidth={1.75} />}
          label="Archived"
          count={archivedList.length}
          collapsed={archivedCollapsed}
          onToggle={() => setArchivedCollapsed((v) => !v)}
        >
          {!archivedCollapsed && archivedList.map((s) => renderCard(s, "archived"))}
        </ShelfSection>

        <ShelfSection
          icon={<Trash2 className="h-[13px] w-[13px]" strokeWidth={1.75} />}
          label="Trash"
          count={trashList.length}
          collapsed={trashCollapsed}
          onToggle={() => setTrashCollapsed((v) => !v)}
        >
          {!trashCollapsed && trashList.map((s) => renderCard(s, "trash"))}
        </ShelfSection>
      </div>

      {/* Apple Liquid Glass Right-Click Context Menu */}
      {ctxMenu &&
        createPortal(
          <div
            ref={menuRef}
            role="menu"
            className="liquid-glass-menu fixed z-50 w-56 rounded-2xl p-1.5 text-[12px] text-[var(--gato-text)]"
            style={{ left: menuPos.left, top: menuPos.top }}
            onContextMenu={(e) => e.preventDefault()}
          >
            {/* Header badge */}
            <div className="mb-1 flex items-center gap-2 border-b border-[var(--glass-edge)] px-2.5 py-1.5">
              <ToolBadge tool={ctxMenu.session.tool} size={15} />
              <span
                className="truncate text-[11.5px] font-semibold"
                style={{
                  color: getSessionTitleColor(ctxMenu.session, { selected: true }),
                }}
              >
                {ctxMenu.session.title}
              </span>
            </div>

            <MenuItem
              icon={<Plus className="h-3.5 w-3.5" />}
              label="New Session"
              onClick={() => {
                closeMenu();
                onOpenNewSession(Boolean(ctxMenu.session.ssh_host));
              }}
            />

            {!ctxMenu.session.trashed_at &&
              (ctxMenu.session.status === "Stopped" ||
              ctxMenu.session.dormant ? (
                <MenuItem
                  icon={<Play className="h-3.5 w-3.5" />}
                  label="Start Session"
                  onClick={() => {
                    closeMenu();
                    onStartSession(ctxMenu.session.id);
                  }}
                />
              ) : (
                <>
                  <MenuItem
                    icon={<Moon className="h-3.5 w-3.5" />}
                    label="Sleep / Hibernate session"
                    onClick={() => {
                      const target = ctxMenu.session;
                      closeMenu();
                      void handleHibernateAction(target);
                    }}
                  />
                  <MenuItem
                    icon={<Square className="h-3.5 w-3.5" />}
                    label="Stop Session"
                    onClick={() => {
                      closeMenu();
                      onStopSession(ctxMenu.session.id);
                    }}
                  />
                </>
              ))}

            <MenuItem
              icon={<Pencil className="h-3.5 w-3.5" />}
              label="Rename"
              onClick={() => {
                closeMenu();
                onOpenRename(ctxMenu.session);
              }}
            />

            {!ctxMenu.session.trashed_at && (
              <>
                <MenuItem
                  icon={<Tag className="h-3.5 w-3.5" />}
                  label="Set status / note…"
                  onClick={() => {
                    const target = ctxMenu.session;
                    const pos = { x: menuPos.left, y: menuPos.top };
                    closeMenu();
                    openMetaEditor(pos, target);
                  }}
                />
                <MenuItem
                  icon={
                    mutedSessions.has(ctxMenu.session.id) ? (
                      <Bell className="h-3.5 w-3.5" />
                    ) : (
                      <BellOff className="h-3.5 w-3.5" />
                    )
                  }
                  label={
                    mutedSessions.has(ctxMenu.session.id)
                      ? "Unmute notifications"
                      : "Mute notifications"
                  }
                  onClick={() => {
                    const targetId = ctxMenu.session.id;
                    closeMenu();
                    handleToggleMute(targetId);
                  }}
                />
              </>
            )}

            <MenuDivider />

            {!ctxMenu.session.trashed_at && (
              <>
                <MenuItem
                  icon={
                    ctxMenu.session.archived_at ? (
                      <ArchiveRestore className="h-3.5 w-3.5" />
                    ) : (
                      <Archive className="h-3.5 w-3.5" />
                    )
                  }
                  label={ctxMenu.session.archived_at ? "Unarchive" : "Archive"}
                  onClick={() => {
                    closeMenu();
                    onArchiveSession(
                      ctxMenu.session.id,
                      !ctxMenu.session.archived_at
                    );
                  }}
                />

                <MenuItem
                  icon={<BellOff className="h-3.5 w-3.5" />}
                  label={
                    isSessionSnoozed(ctxMenu.session)
                      ? "Unsnooze"
                      : `Snooze (${defaultSnoozeMinutes}m)`
                  }
                  onClick={() => {
                    closeMenu();
                    onSnoozeSession(
                      ctxMenu.session.id,
                      isSessionSnoozed(ctxMenu.session)
                        ? null
                        : defaultSnoozeMinutes
                    );
                  }}
                />

                <MenuItem
                  icon={
                    ctxMenu.session.unread ? (
                      <Eye className="h-3.5 w-3.5" />
                    ) : (
                      <EyeOff className="h-3.5 w-3.5" />
                    )
                  }
                  label={
                    ctxMenu.session.unread ? "Mark read" : "Mark unread"
                  }
                  onClick={() => {
                    closeMenu();
                    onToggleUnread(ctxMenu.session.id, !ctxMenu.session.unread);
                  }}
                />

                <MenuItem
                  icon={
                    ctxMenu.session.pinned_at ? (
                      <PinOff className="h-3.5 w-3.5" />
                    ) : (
                      <Pin className="h-3.5 w-3.5" />
                    )
                  }
                  label={ctxMenu.session.pinned_at ? "Unpin" : "Pin"}
                  onClick={() => {
                    closeMenu();
                    onPinSession(
                      ctxMenu.session.id,
                      !ctxMenu.session.pinned_at
                    );
                  }}
                />

                {/* Inline Color Label Picker */}
                <div className="flex items-center justify-between px-2.5 py-1.5">
                  <span className="text-[11.5px] text-[var(--gato-dimmed)]">
                    Color label
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        closeMenu();
                        onSetSessionColor(ctxMenu.session.id, null);
                      }}
                      className={`flex h-4 w-4 items-center justify-center rounded-full border text-[9px] transition-transform hover:scale-110 cursor-pointer ${
                        !ctxMenu.session.color
                          ? "border-[var(--gato-accent)] text-[var(--gato-text)]"
                          : "border-[var(--glass-edge)] text-[var(--gato-hint)]"
                      }`}
                      title="No color"
                    >
                      ×
                    </button>
                    {SESSION_COLORS.map((c) => {
                      const active = ctxMenu.session.color === c;
                      return (
                        <button
                          key={c}
                          type="button"
                          onClick={() => {
                            closeMenu();
                            onSetSessionColor(
                              ctxMenu.session.id,
                              active ? null : c
                            );
                          }}
                          className={`h-4 w-4 rounded-full transition-transform hover:scale-110 cursor-pointer ${
                            active
                              ? "ring-2 ring-[var(--gato-text)] ring-offset-1 ring-offset-transparent"
                              : ""
                          }`}
                          style={{ backgroundColor: COLOR_SWATCH_MAP[c].dot }}
                          title={COLOR_SWATCH_MAP[c].label}
                        />
                      );
                    })}
                  </div>
                </div>

                {canForkSession(ctxMenu.session) && (
                  <MenuItem
                    icon={
                      forkingSessionId === ctxMenu.session.id ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <GitFork className="h-3.5 w-3.5" />
                      )
                    }
                    label={
                      forkingSessionId === ctxMenu.session.id
                        ? "Forking…"
                        : "Fork"
                    }
                    disabled={forkingSessionId !== null}
                    onClick={() => {
                      if (forkingSessionId !== null) return;
                      closeMenu();
                      onForkSession(ctxMenu.session.id);
                    }}
                  />
                )}

                <MenuDivider />

                <MenuItem
                  icon={
                    <Sparkles
                      className="h-3.5 w-3.5"
                      style={{ color: "var(--gato-accent)" }}
                    />
                  }
                  label="Chat with agent…"
                  accent
                  onClick={() => {
                    closeMenu();
                    onOpenAskAgent(ctxMenu.session);
                  }}
                />

                {(!ctxMenu.session.ssh_host ||
                  Boolean(ctxMenu.session.remote_machine_host)) && (
                  <MenuItem
                    icon={<Terminal className="h-3.5 w-3.5" />}
                    label="Lazygit"
                    onClick={() => {
                      closeMenu();
                      onOpenLazygit(ctxMenu.session);
                    }}
                  />
                )}

                <MenuItem
                  icon={<FileText className="h-3.5 w-3.5" />}
                  label="Open context"
                  onClick={() => {
                    closeMenu();
                    onOpenContext(ctxMenu.session);
                  }}
                />

                {/* Open in… collapsible submenu (local sessions) */}
                {!ctxMenu.session.ssh_host && (
                  <div>
                    <button
                      type="button"
                      onClick={() => setOpenInExpanded((v) => !v)}
                      className="flex w-full items-center gap-2 rounded-[10px] px-2.5 py-1.5 text-left transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                    >
                      <ExternalLink className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      <span className="flex-1">Open in…</span>
                      <ChevronRight
                        className={`h-3.5 w-3.5 text-[var(--gato-hint)] transition-transform ${
                          openInExpanded ? "rotate-90" : ""
                        }`}
                      />
                    </button>
                    {openInExpanded && (
                      <div className="mt-0.5 ml-4 flex flex-col gap-0.5 border-l border-[var(--glass-edge)] pl-2">
                        {OPEN_IN_TARGETS.map((item) => (
                          <button
                            key={item.target}
                            type="button"
                            onClick={() => {
                              closeMenu();
                              onOpenExternal(
                                ctxMenu.session.project_path,
                                item.target
                              );
                            }}
                            className="flex w-full items-center justify-between rounded-lg px-2 py-1 text-left text-[11.5px] text-[var(--gato-text)]/90 transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                          >
                            <span>{item.label}</span>
                          </button>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                <MenuDivider />
              </>
            )}

            {ctxMenu.session.trashed_at ? (
              <>
                <MenuItem
                  icon={<RotateCcw className="h-3.5 w-3.5" />}
                  label="Restore from Trash"
                  onClick={() => {
                    closeMenu();
                    onRestoreSession(ctxMenu.session.id);
                  }}
                />
                <MenuItem
                  icon={<Trash2 className="h-3.5 w-3.5" />}
                  label="Delete Permanently"
                  danger
                  onClick={() => {
                    closeMenu();
                    onDeleteSession(ctxMenu.session.id, true);
                  }}
                />
              </>
            ) : (
              <MenuItem
                icon={<Trash2 className="h-3.5 w-3.5" />}
                label={deleteToTrash ? "Move to Trash" : "Delete"}
                danger
                onClick={() => {
                  closeMenu();
                  if (deleteToTrash) {
                    onTrashSession(ctxMenu.session.id);
                  } else {
                    onDeleteSession(ctxMenu.session.id, false);
                  }
                }}
              />
            )}

            {/* Quick jump to Agent Chat log */}
            <MenuDivider />
            <MenuItem
              icon={<MessageSquare className="h-3.5 w-3.5" />}
              label="Open Agent Chat"
              onClick={() => {
                closeMenu();
                onOpenChatDrawer();
              }}
            />
          </div>,
          document.body
        )}

      {/* Quick Inline Worktree Checkpoint Status & Note Editor Popover */}
      {metaEditor &&
        createPortal(
          <div
            ref={metaEditorRef}
            role="dialog"
            aria-label="Edit worktree checkpoint status and note"
            data-testid="checkpoint-meta-popover"
            className="liquid-glass-menu fixed z-[60] w-68 rounded-2xl p-3 text-xs text-[var(--gato-text)] space-y-2.5"
            style={{
              left: Math.min(
                Math.max(10, metaEditor.x),
                Math.max(10, (typeof window !== "undefined" ? window.innerWidth : 1024) - 290)
              ),
              top: Math.min(
                Math.max(10, metaEditor.y),
                Math.max(10, (typeof window !== "undefined" ? window.innerHeight : 768) - 240)
              ),
            }}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="truncate font-semibold text-[11.5px] text-[var(--gato-text)]">
                Worktree Checkpoint · {metaEditor.session.title}
              </span>
              <button
                type="button"
                onClick={() => setMetaEditor(null)}
                aria-label="Close checkpoint editor"
                className="rounded p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="space-y-1.5">
              <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                Status badge
              </div>
              <div className="flex flex-wrap gap-1">
                {WORKSPACE_STATUS_PRESETS.map((preset) => {
                  const active = metaEditor.workspaceStatus === preset.value;
                  return (
                    <button
                      key={preset.label}
                      type="button"
                      onClick={() =>
                        setMetaEditor((prev) =>
                          prev ? { ...prev, workspaceStatus: preset.value } : null
                        )
                      }
                      className={`rounded-full border px-2 py-0.5 font-mono text-[10px] cursor-pointer transition-colors ${
                        active
                          ? "border-[var(--gato-accent)] bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)]"
                          : "border-[var(--glass-edge)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                      }`}
                    >
                      {preset.label}
                    </button>
                  );
                })}
              </div>
              <input
                type="text"
                value={metaEditor.workspaceStatus}
                onChange={(e) =>
                  setMetaEditor((prev) =>
                    prev ? { ...prev, workspaceStatus: e.target.value } : null
                  )
                }
                placeholder="Custom status (e.g. in-review, blocked, ready)"
                aria-label="Worktree status"
                className="w-full rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2.5 py-1 font-mono text-[11px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[var(--gato-accent)] focus:outline-none"
              />
            </div>

            <div className="space-y-1">
              <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                Note / Comment
              </div>
              <input
                type="text"
                value={metaEditor.comment}
                onChange={(e) =>
                  setMetaEditor((prev) =>
                    prev ? { ...prev, comment: e.target.value } : null
                  )
                }
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handleSaveMetaEditor();
                  }
                }}
                placeholder="Short checkpoint note…"
                aria-label="Worktree checkpoint note"
                className="w-full rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2.5 py-1.5 text-[11.5px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[var(--gato-accent)] focus:outline-none"
              />
            </div>

            <div className="flex items-center justify-end gap-1.5 pt-1">
              <button
                type="button"
                onClick={() => setMetaEditor(null)}
                className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2.5 py-1 text-[11px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                Cancel
              </button>
              <button
                type="button"
                disabled={savingMeta}
                onClick={() => void handleSaveMetaEditor()}
                data-testid="save-checkpoint-meta-btn"
                className="rounded-lg border border-[rgb(var(--gato-accent-rgb)/0.5)] bg-[rgb(var(--gato-accent-rgb)/0.22)] px-2.5 py-1 text-[11px] font-medium text-[var(--gato-text)] hover:opacity-90 cursor-pointer disabled:opacity-50"
              >
                {savingMeta ? "Saving…" : "Save"}
              </button>
            </div>
          </div>,
          document.body
        )}

      {/* 120fps GPU-Driven Floating Drag Ghost (zero backdrop-filter) */}
      {activeDrag &&
        (draggedSession || draggedGroup) &&
        createPortal(
          <div
            ref={ghostRef}
            aria-hidden
            data-testid="sidebar-drag-ghost"
            data-drag-kind={activeDrag.kind}
            data-drag-settling={activeDrag.settling ? "true" : "false"}
            className={`gato-sidebar-drag-ghost pointer-events-none fixed top-0 left-0 z-50 select-none ${
              activeDrag.settling ? "gato-sidebar-drag-ghost-settling" : ""
            }`}
            style={{ width: activeDrag.originRect.width }}
          >
            {draggedSession ? (
              <SessionCard
                session={draggedSession}
                selected={draggedSession.id === selectedSessionId}
                runningSince={
                  draggedSession.status === "Running"
                    ? runningSinceById[draggedSession.id]
                    : undefined
                }
                gitStatus={gitStatusBySessionId[draggedSession.id]}
                snoozed={isSessionSnoozed(draggedSession)}
                shelfVariant={
                  activeDrag.groupKey === "__inactive__" ? "inactive" : undefined
                }
                isGhost
                onSelect={handleSelectSessionCard}
                onContextMenu={openContextMenu}
                onOpenChat={onOpenChatDrawer}
                onShelfQuickAction={handleShelfQuickAction}
              />
            ) : draggedGroup ? (
              activeDrag.promotedSingleSession && draggedGroup.items[0] ? (
                <div className="gato-sidebar-drag-ghost-surface mx-1.5 rounded-[12px] py-0.5">
                  <div className="flex w-full items-center gap-1.5 px-2.5 py-1 text-left text-[10.5px] font-medium tracking-[0.04em] uppercase text-[var(--gato-text)]">
                    <ChevronDown className="h-3 w-3 shrink-0 opacity-70" />
                    <span className="truncate">{draggedGroup.label}</span>
                    <GripVertical className="h-2.5 w-2.5 shrink-0 opacity-55" />
                    <span className="ml-auto font-mono text-[10px] font-normal text-[var(--gato-dimmed)]">
                      {draggedGroup.items.length}
                    </span>
                  </div>
                  <div className="px-0.5 pb-0.5">
                    <SessionCard
                      session={draggedGroup.items[0]}
                      selected={draggedGroup.items[0].id === selectedSessionId}
                      runningSince={
                        draggedGroup.items[0].status === "Running"
                          ? runningSinceById[draggedGroup.items[0].id]
                          : undefined
                      }
                      gitStatus={gitStatusBySessionId[draggedGroup.items[0].id]}
                      snoozed={isSessionSnoozed(draggedGroup.items[0])}
                      isGhost
                      isEmbeddedInGroupGhost
                      onSelect={handleSelectSessionCard}
                      onContextMenu={openContextMenu}
                      onOpenChat={onOpenChatDrawer}
                      onShelfQuickAction={handleShelfQuickAction}
                    />
                  </div>
                </div>
              ) : (
                <div className="relative mx-1.5">
                  {draggedGroup.items.length > 1 && (
                    <div
                      aria-hidden
                      className="pointer-events-none absolute inset-x-2 -bottom-[4px] h-2 rounded-b-[10px] border border-t-0 border-[rgb(var(--gato-accent-rgb)/0.24)] bg-[var(--gato-surface)]"
                    />
                  )}
                  <div className="gato-sidebar-drag-ghost-surface relative flex w-full items-center gap-1.5 rounded-[11px] px-2.5 py-1.5 text-left text-[11px] font-medium tracking-[0.04em] uppercase text-[var(--gato-text)]">
                    {collapsedGroups[draggedGroup.key] ? (
                      <ChevronRight className="h-3 w-3 shrink-0 opacity-70" />
                    ) : (
                      <ChevronDown className="h-3 w-3 shrink-0 opacity-70" />
                    )}
                    <span className="truncate">{draggedGroup.label}</span>
                    <GripVertical className="h-2.5 w-2.5 shrink-0 text-[var(--gato-accent)] opacity-75" />
                    <span className="ml-auto rounded-full bg-[rgb(var(--gato-accent-rgb)/0.18)] px-1.5 py-[1px] font-mono text-[10px] font-medium text-[var(--gato-accent)]">
                      {draggedGroup.items.length}
                    </span>
                  </div>
                </div>
              )
            ) : null}
          </div>,
          document.body
        )}
    </aside>
  );
});

function ShelfSection({
  icon,
  label,
  count,
  collapsed,
  onToggle,
  children,
}: {
  icon: React.ReactNode;
  label: string;
  count: number;
  collapsed: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}) {
  return (
    <div>
      <button
        type="button"
        onClick={onToggle}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
      >
        {collapsed ? (
          <ChevronRight className="h-3 w-3 shrink-0 opacity-65" />
        ) : (
          <ChevronDown className="h-3 w-3 shrink-0 opacity-65" />
        )}
        <span className="shrink-0 opacity-75">{icon}</span>
        <span className="flex-1 truncate">{label}</span>
        <span
          className={`rounded-full bg-[var(--gato-surface)] px-1.5 py-[2px] font-mono text-[10px] leading-none text-[var(--gato-hint)] ${
            count === 0 ? "opacity-45" : ""
          }`}
        >
          {count}
        </span>
      </button>
      {!collapsed && count > 0 && <div className="pb-1">{children}</div>}
    </div>
  );
}

function MenuItem({
  icon,
  label,
  onClick,
  danger = false,
  accent = false,
  disabled = false,
}: {
  icon: React.ReactNode;
  label: string;
  onClick: () => void;
  danger?: boolean;
  accent?: boolean;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="menuitem"
      disabled={disabled}
      onClick={onClick}
      className={`flex w-full items-center gap-2 rounded-[10px] px-2.5 py-1.5 text-left transition-colors ${
        disabled ? "opacity-50 cursor-not-allowed" : "cursor-pointer"
      } ${
        danger
          ? "text-[var(--gato-error)] hover:bg-[rgb(var(--gato-error-rgb)/0.16)]"
          : accent
            ? "font-medium text-[var(--gato-accent)] hover:bg-[rgb(var(--gato-accent-rgb)/0.18)]"
            : "text-[var(--gato-text)] hover:bg-[var(--glass-hover)]"
      }`}
    >
      <span
        className={
          danger
            ? "text-[var(--gato-error)]"
            : accent
              ? "text-[var(--gato-accent)]"
              : "text-[var(--gato-dimmed)]"
        }
      >
        {icon}
      </span>
      <span className="truncate">{label}</span>
    </button>
  );
}

function MenuDivider() {
  return <div className="my-1 h-px bg-[var(--glass-edge)]" />;
}
