/**
 * Main Workspace Stage for Gato Desktop.
 * Serene "less is more" stage header (unified 40px dead-centering macOS traffic
 * lights), 3-pill core mode switcher (`Agent` | `Shell` | `Diff` -> embedded
 * theme-matched Lazygit), ONE prominent Workspace Folder Browser button (`⌘⇧E`),
 * live profile-wide `Peers` Slack toggle, consolidated `⋯` More popover,
 * draggable rAF-throttled split panes (`Cmd/Ctrl+\`), React.lazy secondary panes,
 * and an editorial Rico empty state.
 */

import React, {
  Suspense,
  lazy,
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ArrowLeft,
  ArrowLeftRight,
  CheckCircle2,
  ChevronRight,
  CircleDashed,
  Coffee,
  Columns2,
  ExternalLink,
  FileCode2,
  FolderOpen,
  FolderTree,
  GitBranch,
  GitCompare,
  GitFork,
  GitPullRequest,
  Globe,
  HelpCircle,
  MessageSquare,
  MessageSquareShare,
  MoreHorizontal,
  PanelLeftOpen,
  Play,
  Plus,
  RotateCcw,
  Search,
  Server,
  Settings,
  Sparkles,
  Terminal as TerminalIcon,
  Type,
  Upload,
  X,
  XCircle,
} from "lucide-react";
import {
  gatoIpc,
  type ExternalOpenTarget,
  type ProjectAction,
  type PtyPaneKind,
} from "../lib/ipc";
import {
  dispatchNewSessionWithFiles,
  dispatchResetTerminal,
  type CaffeinateStatus,
} from "../lib/ipcHub";
import {
  detectMediaKind,
  splitMediaFragment,
  stripFileScheme,
} from "../lib/mediaUrl";
import {
  canForkSession,
  getSessionTitleColor,
  getToolIconPath,
  type MainStageProps,
  type SplitRightTab,
  type StageTab,
} from "../lib/uiTypes";
import {
  getSessionViewState,
  MAX_TERMINAL_TABS,
  patchSessionViewState,
} from "../lib/workspaceState";
import type { DiffStageMode } from "./DiffStagePane";
import type { ControlCenterTab } from "./modals/ControlCenterModal";
import { TerminalPane, type PendingTerminalCommand } from "./TerminalPane";

const DiffStagePane = lazy(() => import("./DiffStagePane"));
const FilePreviewPane = lazy(() => import("./FilePreviewPane"));
const LocalhostPreviewPane = lazy(() => import("./LocalhostPreviewPane"));
const SessionChatPane = lazy(() => import("./SessionChatPane"));

const SPLIT_RATIO_STORAGE_KEY = "gato-desktop:split-ratio";
const DEFAULT_SPLIT_RATIO = 0.56;
const MIN_SPLIT_RATIO = 0.28;
const MAX_SPLIT_RATIO = 0.76;
const ACTIONS_CACHE_TTL_MS = 30_000;

const CORE_STAGE_TABS: ReadonlyArray<{
  id: "chat" | "terminal" | "diff";
  label: string;
}> = [
  { id: "chat", label: "Agent" },
  { id: "terminal", label: "Shell" },
  { id: "diff", label: "Diff" },
];

const RIGHT_TABS: ReadonlyArray<{
  id: Exclude<SplitRightTab, "lazygit">;
  label: string;
}> = [
  { id: "agent", label: "Raw PTY" },
  { id: "diff", label: "Diff" },
  { id: "terminal", label: "Shell" },
  { id: "files", label: "Files" },
  { id: "preview", label: "Preview" },
  { id: "chat", label: "Chat" },
];

const SECONDARY_TAB_LABELS: Record<"files" | "preview", string> = {
  files: "Files",
  preview: "Preview",
};

const OPEN_IN_TARGETS: ReadonlyArray<{
  target: ExternalOpenTarget;
  label: string;
}> = [
  { target: "cursor", label: "Cursor" },
  { target: "vscode", label: "VS Code" },
  { target: "zed", label: "Zed" },
  { target: "finder", label: "Finder / Files" },
  { target: "terminal", label: "System Terminal" },
];

interface CachedActionsEntry {
  actions: ProjectAction[];
  fetchedAt: number;
}

function loadSavedSplitRatio(): number {
  try {
    const raw = window.localStorage.getItem(SPLIT_RATIO_STORAGE_KEY);
    if (!raw) return DEFAULT_SPLIT_RATIO;
    const parsed = Number.parseFloat(raw);
    if (Number.isFinite(parsed)) {
      return Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, parsed));
    }
  } catch {
    // ignore storage errors
  }
  return DEFAULT_SPLIT_RATIO;
}

function statusDotColor(status: string): string {
  switch (status) {
    case "Running":
    case "Starting":
    case "Creating":
      return "var(--gato-running)";
    case "Waiting":
      return "var(--gato-waiting)";
    case "Error":
      return "var(--gato-error)";
    case "Idle":
      return "var(--gato-fresh-idle)";
    default:
      return "var(--gato-dimmed)";
  }
}

function normalizeDisplayStageTab(
  tab: StageTab
): Exclude<StageTab, "lazygit"> {
  return tab === "lazygit" ? "diff" : tab;
}

function normalizeDisplayRightTab(
  tab: SplitRightTab
): Exclude<SplitRightTab, "lazygit"> {
  return tab === "lazygit" ? "diff" : tab;
}

function isTerminalTab(tab: StageTab): tab is "agent" | "terminal" {
  return tab === "agent" || tab === "terminal";
}

function isSecondaryTab(tab: StageTab): tab is "files" | "preview" {
  return tab === "files" || tab === "preview";
}

function toolInitials(tool: string): string {
  const clean = tool.trim();
  if (!clean) return "G";
  return clean.slice(0, 2).toUpperCase();
}

export interface MainStageExtendedProps extends MainStageProps {
  terminalTabs?: number[];
  activeTerminalIndex?: number;
  onChangeTerminalTabs?: (tabs: number[], activeIndex: number) => void;
  /** Toggle workspace Folder & Subfolder Browser (`Cmd/Ctrl+Shift+E`). */
  onToggleFolderBrowser?: () => void;
  /** Monotonic nonce bumped when user explicitly requests Lazygit (e.g. `Ctrl+G`). */
  lazygitFocusNonce?: number;
  /** Whether the native docked Agent Slack panel is currently open. */
  chatOpen?: boolean;
  /** Profile-wide unread message count across all agents & channels. */
  peerChatUnreadCount?: number;
  /** Whether any peer in the active profile has active chat exchanges. */
  peerChatActive?: boolean;
  /** Count of currently live peers in the active profile. */
  peerChatActivePeers?: number;
  caffeinateStatus?: CaffeinateStatus;
  caffeinateBusy?: boolean;
  onToggleCaffeinate?: () => void;
  onOpenControlCenter?: (tab?: ControlCenterTab) => void;
  onOpenShortcuts?: () => void;
  onResetTerminal?: () => void;
}

interface MultiTerminalTabBarProps {
  sessionId: string;
  tabs: number[];
  activeIndex: number;
  onSelectTab: (idx: number) => void;
  onAddTab: () => void;
  onCloseTab: (idx: number) => void;
  onResetTerminal: () => void;
}

function MultiTerminalTabBar({
  tabs,
  activeIndex,
  onSelectTab,
  onAddTab,
  onCloseTab,
  onResetTerminal,
}: MultiTerminalTabBarProps) {
  return (
    <div
      data-testid="multi-terminal-tabbar"
      className="flex h-7 shrink-0 items-center justify-between gap-1.5 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 text-[11px] select-none"
    >
      <div className="flex min-w-0 items-center gap-1 overflow-x-auto">
        {tabs.map((tabIdx, pos) => {
          const active = tabIdx === activeIndex;
          return (
            <div
              key={tabIdx}
              data-terminal-tab={`terminal:${tabIdx}`}
              className={`group inline-flex h-5 shrink-0 items-center gap-1 rounded-md border px-2 font-mono text-[10.5px] transition-colors ${
                active
                  ? "border-[rgb(var(--gato-accent-rgb)/0.48)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)]"
                  : "border-transparent bg-transparent text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
              }`}
            >
              <button
                type="button"
                onClick={() => onSelectTab(tabIdx)}
                className="inline-flex items-center gap-1 cursor-pointer"
              >
                <TerminalIcon className="h-2.5 w-2.5 shrink-0 opacity-80" />
                <span>Shell {pos + 1}</span>
              </button>
              {tabs.length > 1 && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    onCloseTab(tabIdx);
                  }}
                  aria-label={`Close Shell ${pos + 1}`}
                  title={`Close terminal:${tabIdx}`}
                  className="rounded p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </div>
          );
        })}

        {tabs.length < MAX_TERMINAL_TABS && (
          <button
            type="button"
            onClick={onAddTab}
            data-testid="add-terminal-tab"
            aria-label="New terminal tab"
            title="New terminal tab"
            className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <Plus className="h-3 w-3" />
          </button>
        )}
      </div>

      <button
        type="button"
        onClick={onResetTerminal}
        data-testid="reset-terminal-btn"
        aria-label="Reset terminal"
        title="Reset terminal modes (clears wedged mouse / alt-screen states)"
        className="inline-flex h-5 shrink-0 items-center gap-1 rounded-md px-1.5 text-[10px] text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
      >
        <RotateCcw className="h-2.5 w-2.5" />
        <span className="hidden sm:inline">Reset</span>
      </button>
    </div>
  );
}

export const MainStage: React.FC<MainStageExtendedProps> = memo(({
  session,
  hasPeerSessions,
  theme,
  gitStatus,
  activeTab,
  splitOpen,
  rightTab,
  splitRatio: splitRatioProp,
  terminalTabs: terminalTabsProp,
  activeTerminalIndex: activeTerminalIndexProp,
  selectedFilePath,
  localhostUrl = null,
  detectedPorts,
  sidebarCollapsed,
  isMac,
  forkingSessionId = null,
  onToggleSidebar,
  onPortDetected,
  onChangeTab,
  onToggleSplit,
  onChangeRightTab,
  onChangeSplitRatio,
  onChangeTerminalTabs,
  onToggleFolderBrowser,
  lazygitFocusNonce = 0,
  chatOpen = false,
  peerChatUnreadCount,
  peerChatActive,
  peerChatActivePeers,
  onSelectFile,
  onChangeLocalhostUrl,
  onOpenChat,
  onOpenAskAgent,
  onForkSession,
  onOpenQuickFile,
  onOpenCommandPalette,
  onOpenFontSettings,
  onOpenRemoteMachines,
  onOpenControlCenter,
  onOpenShortcuts,
  onResetTerminal,
  caffeinateStatus,
  caffeinateBusy = false,
  onToggleCaffeinate,
  onOpenNewSession,
  onRefreshSessions,
  onRicoForever,
  onRicoHome,
  onNotify,
}) => {
  const [splitRatio, setSplitRatio] = useState<number>(() =>
    splitRatioProp !== undefined && Number.isFinite(splitRatioProp)
      ? Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, splitRatioProp))
      : loadSavedSplitRatio()
  );
  const [isDraggingSplit, setIsDraggingSplit] = useState(false);

  // Multi-terminal tab state (`terminal:0`, `terminal:1`, ...) per session
  const [localTerminalTabs, setLocalTerminalTabs] = useState<number[]>([0]);
  const [localActiveTerminalIndex, setLocalActiveTerminalIndex] = useState<number>(0);
  const [shellRestartNonce, setShellRestartNonce] = useState(0);
  const closedTerminalSlotsRef = useRef<Set<string>>(new Set());

  // Unified Diff mode (`lazygit` default, 1-click switch to `patch`)
  const [diffMode, setDiffMode] = useState<DiffStageMode>("lazygit");

  const [emptyStageDragOver, setEmptyStageDragOver] = useState(false);

  const terminalTabs =
    terminalTabsProp && terminalTabsProp.length > 0
      ? terminalTabsProp
      : localTerminalTabs;
  const activeTerminalIndex =
    activeTerminalIndexProp !== undefined
      ? activeTerminalIndexProp
      : localActiveTerminalIndex;

  // Sync per-session split/terminal state when switching sessions
  useEffect(() => {
    if (splitRatioProp !== undefined && Number.isFinite(splitRatioProp)) {
      setSplitRatio(Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, splitRatioProp)));
    }
  }, [splitRatioProp]);

  useEffect(() => {
    if (!session) return;
    if (terminalTabsProp === undefined || activeTerminalIndexProp === undefined) {
      const saved = getSessionViewState(session.id);
      if (terminalTabsProp === undefined) setLocalTerminalTabs(saved.terminalTabs);
      if (activeTerminalIndexProp === undefined) {
        setLocalActiveTerminalIndex(saved.activeTerminalIndex);
      }
    }
  }, [session?.id, terminalTabsProp, activeTerminalIndexProp]);

  // Reset DiffStagePane back to Lazygit default on session switch or explicit Lazygit request
  useEffect(() => {
    setDiffMode("lazygit");
  }, [session?.id]);

  useEffect(() => {
    if (lazygitFocusNonce > 0 || activeTab === "lazygit" || rightTab === "lazygit") {
      setDiffMode("lazygit");
    }
  }, [lazygitFocusNonce, activeTab, rightTab]);

  const [moreMenuOpen, setMoreMenuOpen] = useState(false);
  const [runSectionOpen, setRunSectionOpen] = useState(false);
  const [openInSectionOpen, setOpenInSectionOpen] = useState(false);
  const [projectActions, setProjectActions] = useState<ProjectAction[]>([]);
  const [loadingActions, setLoadingActions] = useState(false);

  const [pendingAgentCmd, setPendingAgentCmd] = useState<PendingTerminalCommand | null>(
    null
  );
  const [pendingShellCmd, setPendingShellCmd] = useState<PendingTerminalCommand | null>(
    null
  );
  const [visitedLeftTerm, setVisitedLeftTerm] = useState<{
    sessionId: string;
    kind: PtyPaneKind;
  } | null>(null);
  const [visitedRightTerm, setVisitedRightTerm] = useState<{
    sessionId: string;
    kind: PtyPaneKind;
  } | null>(null);

  const splitContainerRef = useRef<HTMLDivElement | null>(null);
  const moreMenuRef = useRef<HTMLDivElement | null>(null);
  const actionsCacheRef = useRef<Map<string, CachedActionsEntry>>(new Map());
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const cmdSeqRef = useRef(1);

  // Alias legacy saved `"lazygit"` tabs seamlessly onto unified `"diff"` (Lazygit default).
  const normalizedActiveTab = normalizeDisplayStageTab(activeTab);
  const normalizedRightTab = normalizeDisplayRightTab(rightTab);

  // Unified Agent primary pane: modern Chat by default (with 1-click flip to Raw PTY).
  // In Split View, left pane is the unified Agent view (`"chat"`, or `"agent"` when in Raw PTY)
  // and `effectiveRightTab` is guaranteed distinct from `leftPaneTab` (never Chat|Chat or Raw|Raw).
  const leftPaneTab: Exclude<StageTab, "lazygit"> = splitOpen
    ? normalizedActiveTab === "agent"
      ? "agent"
      : "chat"
    : normalizedActiveTab;
  const effectiveRightTab: Exclude<SplitRightTab, "lazygit"> =
    normalizedRightTab === leftPaneTab
      ? leftPaneTab === "chat"
        ? "agent"
        : "chat"
      : normalizedRightTab;

  const isFolderBrowserOpen =
    (splitOpen && effectiveRightTab === "files") ||
    (!splitOpen && leftPaneTab === "files");

  const leftTerminalKind: PtyPaneKind | null =
    session && isTerminalTab(leftPaneTab) ? leftPaneTab : null;
  const rightTerminalKind: PtyPaneKind | null =
    session && splitOpen && isTerminalTab(effectiveRightTab)
      ? effectiveRightTab
      : null;
  const showLeftTerminal = leftTerminalKind !== null;
  const showRightTerminal = rightTerminalKind !== null;

  const visitedLeft =
    session && visitedLeftTerm?.sessionId === session.id
      ? visitedLeftTerm.kind
      : null;
  const visitedRight =
    session && visitedRightTerm?.sessionId === session.id
      ? visitedRightTerm.kind
      : null;

  // Strict single-owner TerminalPane mounting across Primary and Right split panes:
  // - Never eagerly mounts xterm/PTY on default Chat load.
  // - Keeps warm hidden xterm DOM once visited on a pane.
  // - NEVER double-mounts two TerminalPane instances for the same `(session.id, paneKind)`!
  let mountedLeftTermKind: PtyPaneKind | null = leftTerminalKind ?? visitedLeft;
  let mountedRightTermKind: PtyPaneKind | null =
    rightTerminalKind ?? (splitOpen ? visitedRight : null);

  if (
    rightTerminalKind !== null &&
    mountedLeftTermKind === rightTerminalKind &&
    leftTerminalKind !== rightTerminalKind
  ) {
    mountedLeftTermKind = null;
  }
  if (
    leftTerminalKind !== null &&
    mountedRightTermKind === leftTerminalKind &&
    rightTerminalKind !== leftTerminalKind
  ) {
    mountedRightTermKind = null;
  }
  if (mountedLeftTermKind !== null && mountedLeftTermKind === mountedRightTermKind) {
    mountedRightTermKind = null;
  }

  // Close popovers on session switch
  useEffect(() => {
    setMoreMenuOpen(false);
    setRunSectionOpen(false);
    setOpenInSectionOpen(false);
  }, [session?.id]);

  // Clean up any in-flight split drag listeners on unmount
  useEffect(() => {
    return () => {
      dragCleanupRef.current?.();
      dragCleanupRef.current = null;
    };
  }, []);

  // Lazily track visited terminal kinds per session while clearing any conflicting
  // hidden side when the other pane actively takes ownership.
  useEffect(() => {
    if (!session) return;
    const sid = session.id;
    setVisitedLeftTerm((prev) => {
      const base = prev?.sessionId === sid ? prev.kind : null;
      const nextKind =
        leftTerminalKind !== null
          ? leftTerminalKind
          : rightTerminalKind !== null && base === rightTerminalKind
            ? null
            : base;
      if (nextKind === null) return prev === null ? prev : null;
      if (prev && prev.sessionId === sid && prev.kind === nextKind) return prev;
      return { sessionId: sid, kind: nextKind };
    });
    setVisitedRightTerm((prev) => {
      const base = prev?.sessionId === sid ? prev.kind : null;
      const nextKind =
        rightTerminalKind !== null
          ? rightTerminalKind
          : leftTerminalKind !== null && base === leftTerminalKind
            ? null
            : base;
      if (nextKind === null) return prev === null ? prev : null;
      if (prev && prev.sessionId === sid && prev.kind === nextKind) return prev;
      return { sessionId: sid, kind: nextKind };
    });
  }, [session?.id, leftTerminalKind, rightTerminalKind]);

  // Outside click & Escape closes More popover
  useEffect(() => {
    if (!moreMenuOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (moreMenuRef.current && !moreMenuRef.current.contains(target)) {
        setMoreMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setMoreMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onMouseDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [moreMenuOpen]);

  // Smooth rAF-throttled draggable split handle with pointercancel & unmount cleanup
  const handleStartDragSplit = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      e.preventDefault();
      const container = splitContainerRef.current;
      if (!container) return;

      dragCleanupRef.current?.();
      setIsDraggingSplit(true);

      let rafId: number | null = null;
      let latestClientX = e.clientX;
      let lastRatio = splitRatio;

      const computeRatio = (clientX: number): number | null => {
        const rect = container.getBoundingClientRect();
        if (rect.width <= 0) return null;
        const raw = (clientX - rect.left) / rect.width;
        return Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, raw));
      };

      const flushFrame = () => {
        rafId = null;
        const next = computeRatio(latestClientX);
        if (next !== null) {
          lastRatio = next;
          setSplitRatio(next);
        }
      };

      const onPointerMove = (moveEvent: PointerEvent) => {
        latestClientX = moveEvent.clientX;
        if (rafId === null) {
          rafId = window.requestAnimationFrame(flushFrame);
        }
      };

      const cleanup = () => {
        if (rafId !== null) {
          window.cancelAnimationFrame(rafId);
          rafId = null;
        }
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("pointerup", onPointerEnd);
        window.removeEventListener("pointercancel", onPointerCancel);
        dragCleanupRef.current = null;
      };

      const onPointerEnd = (upEvent: PointerEvent) => {
        const finalRatio = computeRatio(upEvent.clientX) ?? lastRatio;
        cleanup();
        setSplitRatio(finalRatio);
        setIsDraggingSplit(false);
        if (onChangeSplitRatio) {
          onChangeSplitRatio(finalRatio);
        } else {
          try {
            window.localStorage.setItem(SPLIT_RATIO_STORAGE_KEY, finalRatio.toFixed(4));
          } catch {
            // ignore
          }
        }
      };

      const onPointerCancel = () => {
        cleanup();
        setIsDraggingSplit(false);
      };

      dragCleanupRef.current = cleanup;
      window.addEventListener("pointermove", onPointerMove);
      window.addEventListener("pointerup", onPointerEnd);
      window.addEventListener("pointercancel", onPointerCancel);
    },
    [splitRatio, onChangeSplitRatio]
  );

  const handleResetSplitRatio = useCallback(() => {
    setSplitRatio(DEFAULT_SPLIT_RATIO);
    if (onChangeSplitRatio) {
      onChangeSplitRatio(DEFAULT_SPLIT_RATIO);
    } else {
      try {
        window.localStorage.setItem(SPLIT_RATIO_STORAGE_KEY, String(DEFAULT_SPLIT_RATIO));
      } catch {
        // ignore
      }
    }
  }, [onChangeSplitRatio]);

  const handleSwapPrimaryRight = useCallback(() => {
    if (!splitOpen) return;
    if (effectiveRightTab === "chat" || effectiveRightTab === "agent") {
      const prevLeft = leftPaneTab;
      onChangeTab(effectiveRightTab);
      onChangeRightTab(prevLeft);
    }
  }, [splitOpen, effectiveRightTab, leftPaneTab, onChangeTab, onChangeRightTab]);

  const handleToggleFolderBrowser = useCallback(() => {
    setMoreMenuOpen(false);
    if (onToggleFolderBrowser) {
      onToggleFolderBrowser();
      return;
    }
    if (isFolderBrowserOpen) {
      if (splitOpen) {
        onToggleSplit();
      } else {
        onChangeTab("chat");
      }
      return;
    }
    const wideEnough = typeof window === "undefined" || window.innerWidth >= 900;
    if (splitOpen) {
      onChangeRightTab("files");
    } else if (wideEnough) {
      onToggleSplit();
      onChangeRightTab("files");
    } else {
      onChangeTab("files");
    }
  }, [
    isFolderBrowserOpen,
    onChangeRightTab,
    onChangeTab,
    onToggleFolderBrowser,
    onToggleSplit,
    splitOpen,
  ]);

  const commitTerminalTabs = useCallback(
    (nextTabs: number[], nextActive: number) => {
      if (onChangeTerminalTabs) {
        onChangeTerminalTabs(nextTabs, nextActive);
      } else {
        setLocalTerminalTabs(nextTabs);
        setLocalActiveTerminalIndex(nextActive);
        if (session) {
          patchSessionViewState(session.id, {
            terminalTabs: nextTabs,
            activeTerminalIndex: nextActive,
          });
        }
      }
    },
    [onChangeTerminalTabs, session]
  );

  const handleAddTerminalTab = useCallback(() => {
    if (!session || terminalTabs.length >= MAX_TERMINAL_TABS) return;
    const nextIdx =
      terminalTabs.length === 0 ? 0 : Math.max(...terminalTabs) + 1;
    const slotId = `${session.id}:${nextIdx}`;
    if (closedTerminalSlotsRef.current.delete(slotId)) {
      setShellRestartNonce((n) => n + 1);
    }
    const nextTabs = [...terminalTabs, nextIdx];
    commitTerminalTabs(nextTabs, nextIdx);
    void gatoIpc.openTerminal(session.id, nextIdx).catch(() => {});
  }, [commitTerminalTabs, session, terminalTabs]);

  const handleSelectTerminalTab = useCallback(
    (idx: number) => {
      if (!session) return;
      commitTerminalTabs(terminalTabs, idx);
      void gatoIpc.openTerminal(session.id, idx).catch(() => {});
    },
    [commitTerminalTabs, session, terminalTabs]
  );

  const handleCloseTerminalTab = useCallback(
    (idx: number) => {
      if (!session || terminalTabs.length <= 1) return;
      const pos = terminalTabs.indexOf(idx);
      const nextTabs = terminalTabs.filter((t) => t !== idx);
      const nextActive =
        activeTerminalIndex === idx
          ? (nextTabs[Math.max(0, pos - 1)] ?? nextTabs[0] ?? 0)
          : activeTerminalIndex;
      if (closedTerminalSlotsRef.current.size > 64) {
        closedTerminalSlotsRef.current.clear();
      }
      closedTerminalSlotsRef.current.add(`${session.id}:${idx}`);
      commitTerminalTabs(nextTabs, nextActive);
      void gatoIpc.closeTerminal(session.id, idx).catch(() => {});
    },
    [activeTerminalIndex, commitTerminalTabs, session, terminalTabs]
  );

  const handleTriggerResetTerminal = useCallback(() => {
    if (!session) return;
    if (onResetTerminal) {
      onResetTerminal();
    } else {
      dispatchResetTerminal(session.id);
      onNotify("Reset terminal modes", "info", session.tool);
    }
  }, [onNotify, onResetTerminal, session]);

  const handleEmptyStageDrop = useCallback((e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setEmptyStageDragOver(false);
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    const paths = files
      .map((f) => {
        const withPath = f as File & { path?: string };
        return typeof withPath.path === "string" && withPath.path.trim()
          ? withPath.path.trim()
          : f.name;
      })
      .filter(Boolean);
    if (paths.length > 0) {
      dispatchNewSessionWithFiles(paths);
    }
  }, []);

  // Load `▶ Run` project actions lazily with 30s TTL client cache
  const loadProjectActionsIfNeeded = useCallback(async () => {
    if (!session || session.ssh_host || !session.project_path) return;
    const now = Date.now();
    const cached = actionsCacheRef.current.get(session.project_path);
    if (cached && now - cached.fetchedAt < ACTIONS_CACHE_TTL_MS) {
      setProjectActions(cached.actions);
      return;
    }

    setLoadingActions(true);
    try {
      const detected = await gatoIpc.detectProjectActions(session.project_path);
      actionsCacheRef.current.set(session.project_path, {
        actions: detected,
        fetchedAt: Date.now(),
      });
      setProjectActions(detected);
    } catch {
      setProjectActions([]);
    } finally {
      setLoadingActions(false);
    }
  }, [session]);

  const handleToggleRunSection = useCallback(() => {
    setRunSectionOpen((prev) => {
      const next = !prev;
      if (next) {
        setOpenInSectionOpen(false);
        void loadProjectActionsIfNeeded();
      }
      return next;
    });
  }, [loadProjectActionsIfNeeded]);

  const handleRunProjectAction = useCallback(
    (action: ProjectAction) => {
      if (!session) return;
      setMoreMenuOpen(false);
      setRunSectionOpen(false);
      if (!splitOpen) {
        onToggleSplit();
      }
      onChangeRightTab("terminal");
      const id = ++cmdSeqRef.current;
      setPendingShellCmd({ id, text: `${action.command}\r` });
      onNotify(`Running "${action.label}" in shell`, "info", session.tool);
    },
    [session, splitOpen, onToggleSplit, onChangeRightTab, onNotify]
  );

  const handleOpenExternal = useCallback(
    async (target: ExternalOpenTarget) => {
      if (!session) return;
      setMoreMenuOpen(false);
      setOpenInSectionOpen(false);
      try {
        await gatoIpc.openExternal(session.project_path, target);
      } catch (err) {
        onNotify(
          `Could not open in ${target}: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool
        );
      }
    },
    [session, onNotify]
  );

  const handleOpenPrUrl = useCallback(async () => {
    const url = gitStatus?.pr?.url;
    if (!url) return;
    try {
      await gatoIpc.openExternal(url, "browser");
    } catch (err) {
      onNotify(
        `Could not open PR: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session?.tool
      );
    }
  }, [gitStatus?.pr?.url, onNotify, session?.tool]);

  const handleInsertPathToAgent = useCallback(
    (mention: string) => {
      if (!session) return;
      if (mountedLeftTermKind === "agent" || mountedRightTermKind === "agent") {
        const id = ++cmdSeqRef.current;
        setPendingAgentCmd({ id, text: mention });
        onNotify(`Inserted ${mention.trim()} into ${session.title}`, "info", session.tool);
        return;
      }
      void gatoIpc
        .sendSessionInput(session.id, mention, true)
        .then(() => {
          onNotify(`Inserted ${mention.trim()} into ${session.title}`, "info", session.tool);
        })
        .catch((err) => {
          onNotify(
            `Could not insert path: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool
          );
        });
    },
    [session, mountedLeftTermKind, mountedRightTermKind, onNotify]
  );

  const handleClickHeaderTab = useCallback(
    (rawTab: StageTab) => {
      setMoreMenuOpen(false);
      const tab = normalizeDisplayStageTab(rawTab);
      if (rawTab === "lazygit") {
        setDiffMode("lazygit");
      }
      if (splitOpen) {
        if (tab === "chat") {
          if (leftPaneTab === "agent" && effectiveRightTab !== "chat") {
            onChangeTab("chat");
          } else {
            onToggleSplit();
            onChangeTab("chat");
          }
        } else {
          onChangeRightTab(tab);
        }
      } else {
        onChangeTab(tab);
      }
    },
    [
      splitOpen,
      leftPaneTab,
      effectiveRightTab,
      onToggleSplit,
      onChangeTab,
      onChangeRightTab,
    ]
  );

  const handleReturnToChat = useCallback(() => {
    if (splitOpen && effectiveRightTab === "chat") {
      onToggleSplit();
    }
    onChangeTab("chat");
  }, [splitOpen, effectiveRightTab, onToggleSplit, onChangeTab]);

  const handleSwitchToRawTerminal = useCallback(() => {
    if (splitOpen && effectiveRightTab === "agent") {
      onToggleSplit();
    }
    onChangeTab("agent");
  }, [splitOpen, effectiveRightTab, onToggleSplit, onChangeTab]);

  const handleOpenTerminalForSlash = useCallback(
    (command: string) => {
      if (!session) return;
      const alreadyShowingAgentPty =
        leftPaneTab === "agent" || (splitOpen && effectiveRightTab === "agent");
      if (!alreadyShowingAgentPty) {
        const wideEnoughForSplit =
          typeof window === "undefined" || window.innerWidth >= 1040;
        if (splitOpen) {
          onChangeRightTab("agent");
        } else if (wideEnoughForSplit) {
          onToggleSplit();
          onChangeRightTab("agent");
        } else {
          onChangeTab("agent");
        }
      }
      onNotify(
        `Opened Live Terminal for ${command} — use ↑↓ and Enter, then return to Chat`,
        "info",
        session.tool
      );
    },
    [
      session,
      leftPaneTab,
      splitOpen,
      effectiveRightTab,
      onChangeRightTab,
      onToggleSplit,
      onChangeTab,
      onNotify,
    ]
  );

  const handleToggleRawTerminal = useCallback(() => {
    if (splitOpen) {
      if (leftPaneTab === "agent") {
        if (effectiveRightTab === "chat") {
          onToggleSplit();
        }
        onChangeTab("chat");
      } else if (effectiveRightTab === "agent") {
        onToggleSplit();
      } else {
        onChangeRightTab("agent");
      }
    } else {
      onChangeTab(activeTab === "agent" ? "chat" : "agent");
    }
  }, [
    splitOpen,
    leftPaneTab,
    effectiveRightTab,
    activeTab,
    onToggleSplit,
    onChangeTab,
    onChangeRightTab,
  ]);

  const handleClickDiffStat = useCallback(() => {
    if (splitOpen) {
      onChangeRightTab("diff");
    } else {
      onChangeTab("diff");
    }
  }, [splitOpen, onChangeRightTab, onChangeTab]);

  const handleClickDetectedPort = useCallback(() => {
    if (!splitOpen) {
      onToggleSplit();
    }
    onChangeRightTab("preview");
  }, [splitOpen, onToggleSplit, onChangeRightTab]);

  const handleTriggerAttentionShortcut = useCallback(() => {
    window.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "u",
        shiftKey: true,
        metaKey: isMac,
        ctrlKey: !isMac,
        bubbles: true,
      })
    );
  }, [isMac]);

  const handlePrimaryPendingConsumed = useCallback(
    (id: number) => {
      if (mountedLeftTermKind === "agent") {
        setPendingAgentCmd((prev) => (prev?.id === id ? null : prev));
      } else {
        setPendingShellCmd((prev) => (prev?.id === id ? null : prev));
      }
    },
    [mountedLeftTermKind]
  );

  const handleRightPendingConsumed = useCallback(
    (id: number) => {
      if (mountedRightTermKind === "agent") {
        setPendingAgentCmd((prev) => (prev?.id === id ? null : prev));
      } else {
        setPendingShellCmd((prev) => (prev?.id === id ? null : prev));
      }
    },
    [mountedRightTermKind]
  );

  const handleDiffSentToAgent = useCallback(() => {
    onChangeTab("chat");
  }, [onChangeTab]);

  const handleOpenFileFromChat = useCallback(
    (rawPath: string) => {
      if (!session) return;
      const trimmed = rawPath.trim();
      if (!trimmed) return;

      if (/^https?:\/\//i.test(trimmed)) {
        void gatoIpc.openExternal(trimmed, "browser").catch((err) => {
          onNotify(
            `Could not open URL: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool
          );
        });
        return;
      }

      // Strip optional file:// prefix (decoding %XX), #fragment (#L10-L20 / #page=4),
      // and trailing :line(:col) suffix cleanly.
      const { path: pathWithoutFrag } = splitMediaFragment(trimmed);
      let cleaned = stripFileScheme(pathWithoutFrag);
      cleaned = cleaned.replace(/:\d+(?::\d+)?$/, "").trim();
      if (!cleaned) return;

      const projectRoot = session.project_path.replace(/\/+$/, "");
      const isHomeRelative = cleaned === "~" || cleaned.startsWith("~/");
      const isAbsolute = cleaned.startsWith("/") || /^[A-Za-z]:[\\/]/.test(cleaned);
      const mediaKind = detectMediaKind(cleaned);
      const isRemote = Boolean(session.ssh_host || session.remote_machine_host);

      const openInFilesPane = (target: string) => {
        onSelectFile(target);
        if (splitOpen) {
          onChangeRightTab("files");
        } else {
          onChangeTab("files");
        }
      };

      // Media files (local native preview or safe remote info card) open in
      // FilePreviewPane without attempting UTF-8 text reads.
      if (mediaKind !== null) {
        const target =
          projectRoot && cleaned.startsWith(`${projectRoot}/`)
            ? cleaned.slice(projectRoot.length + 1)
            : !isAbsolute && !isHomeRelative
              ? cleaned.replace(/^\.\//, "")
              : cleaned;
        openInFilesPane(target);
        return;
      }

      if (!isAbsolute && !isHomeRelative) {
        openInFilesPane(cleaned.replace(/^\.\//, ""));
        return;
      }

      if (projectRoot && cleaned.startsWith(`${projectRoot}/`)) {
        openInFilesPane(cleaned.slice(projectRoot.length + 1));
        return;
      }

      // Synced remote and unmanaged SSH sessions must NEVER probe local Finder.
      if (isRemote) {
        openInFilesPane(cleaned);
        return;
      }

      void gatoIpc
        .openExternal(cleaned, "finder")
        .catch((err) => {
          onNotify(
            `Could not open file: ${err instanceof Error ? err.message : String(err)}`,
            "error",
            session.tool
          );
        });
    },
    [session, splitOpen, onSelectFile, onChangeRightTab, onChangeTab, onNotify]
  );

  const groupedActions = useMemo(() => {
    const groups = new Map<string, ProjectAction[]>();
    for (const action of projectActions) {
      const list = groups.get(action.source);
      if (list) list.push(action);
      else groups.set(action.source, [action]);
    }
    return Array.from(groups.entries());
  }, [projectActions]);

  const mod = isMac ? "⌘" : "Ctrl+";
  const sidebarToggleBtn = sidebarCollapsed ? (
    <button
      type="button"
      data-no-drag
      onClick={onToggleSidebar}
      className="liquid-glass-pill inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
      title={`Show sidebar (${mod}B)`}
      aria-label="Show sidebar"
    >
      <PanelLeftOpen className="h-3.5 w-3.5" />
    </button>
  ) : null;

  // Show Caffeinate status pill in top bar ONLY when enabled (toggle lives in `⋯` & Control Center).
  const caffeinatePillBtn =
    onToggleCaffeinate && caffeinateStatus?.enabled ? (
      <button
        type="button"
        data-no-drag
        data-testid="caffeinate-toggle"
        disabled={caffeinateBusy}
        onClick={onToggleCaffeinate}
        aria-pressed={true}
        aria-label="Toggle keep awake (Caffeinate)"
        title={
          caffeinateStatus.active
            ? "Keep-awake active (preventing sleep while agents work) · Click to disable"
            : "Keep-awake armed (prevents sleep when agents run) · Click to disable"
        }
        className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2 text-[11px] font-medium cursor-pointer transition-colors disabled:opacity-50"
        style={{
          backgroundColor: "rgb(var(--gato-running-rgb) / 0.16)",
          borderColor: "rgb(var(--gato-running-rgb) / 0.42)",
          color: "var(--gato-running)",
        }}
      >
        <Coffee className="h-3.5 w-3.5 shrink-0" />
        <span
          aria-hidden
          className="h-1.5 w-1.5 rounded-full"
          style={{
            backgroundColor: caffeinateStatus.active
              ? "var(--gato-running)"
              : "var(--gato-waiting)",
          }}
        />
      </button>
    ) : null;

  const resolvedPeerUnread = peerChatUnreadCount ?? (session?.chat_unread ?? 0);
  const resolvedPeerActive = peerChatActive ?? Boolean(session?.chat_active);
  const peerUnreadLabel =
    resolvedPeerUnread > 99 ? "99+" : String(resolvedPeerUnread);

  const peersPillBtn = (
    <button
      type="button"
      data-no-drag
      data-testid="peers-chat-toggle"
      onClick={onOpenChat}
      aria-pressed={chatOpen}
      aria-label={
        resolvedPeerUnread > 0
          ? `Peers (${resolvedPeerUnread} unread)`
          : "Peers"
      }
      className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium cursor-pointer transition-colors"
      style={{
        backgroundColor: chatOpen
          ? "rgb(var(--gato-accent-rgb) / 0.22)"
          : undefined,
        color: chatOpen
          ? "var(--gato-accent)"
          : resolvedPeerUnread > 0
            ? "var(--gato-unread)"
            : "var(--gato-text)",
        borderColor: chatOpen
          ? "rgb(var(--gato-accent-rgb) / 0.52)"
          : resolvedPeerUnread > 0
            ? "rgb(var(--gato-waiting-rgb) / 0.48)"
            : resolvedPeerActive
              ? "rgb(var(--gato-running-rgb) / 0.42)"
              : undefined,
      }}
      title={
        peerChatActivePeers && peerChatActivePeers > 0
          ? `${chatOpen ? "Hide" : "Open"} Agent Slack (${peerChatActivePeers} live · ${mod}Y)`
          : `${chatOpen ? "Hide" : "Open"} Multi-Agent Peer Chat (${mod}Y)`
      }
    >
      <span className="relative inline-flex items-center justify-center">
        <Sparkles className="w-3 h-3" style={{ color: "var(--gato-accent)" }} />
        {resolvedPeerActive && (
          <span
            data-testid="peers-active-pulse"
            aria-hidden
            className="absolute -top-0.5 -right-0.5 flex h-1.5 w-1.5"
          >
            <span
              className="gato-pulse-ring absolute inset-0 rounded-full"
              style={{ backgroundColor: "var(--gato-running)" }}
            />
            <span
              className="relative h-1.5 w-1.5 rounded-full"
              style={{ backgroundColor: "var(--gato-running)" }}
            />
          </span>
        )}
      </span>
      <span>Peers</span>
      {resolvedPeerUnread > 0 && (
        <span
          data-testid="peers-unread-badge"
          className="px-1.5 rounded-full text-[10px] font-mono font-bold leading-4"
          style={{
            backgroundColor: "var(--gato-unread)",
            color: "var(--gato-bg)",
          }}
        >
          {peerUnreadLabel}
        </span>
      )}
    </button>
  );

  const controlCenterBtn = onOpenControlCenter ? (
    <button
      type="button"
      data-no-drag
      data-testid="control-center-btn"
      onClick={() => onOpenControlCenter("settings")}
      aria-label="Open Control Center"
      title={`Control Center — Settings, MCP, Skills, Plugins, Fleet (${mod},)`}
      className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer transition-colors"
    >
      <Settings className="h-3.5 w-3.5" />
    </button>
  ) : null;

  // ============================================================================
  // Editorial Rico Empty State (no session selected)
  // ============================================================================
  if (!session) {
    return (
      <div
        data-drop-target="empty-stage"
        onDragOver={(e) => {
          e.preventDefault();
          if (!emptyStageDragOver) setEmptyStageDragOver(true);
        }}
        onDragLeave={(e) => {
          if (e.currentTarget === e.target) setEmptyStageDragOver(false);
        }}
        onDrop={handleEmptyStageDrop}
        className={`w-full h-full flex-1 min-w-0 min-h-0 flex flex-col relative overflow-hidden ${
          emptyStageDragOver
            ? "ring-2 ring-inset ring-[var(--gato-accent)]"
            : ""
        }`}
        style={{ backgroundColor: "var(--gato-bg)" }}
      >
        {/* Unified 40px top drag strip dead-centering macOS traffic lights */}
        <div
          className={`flex h-10 shrink-0 items-center justify-between gap-2 pr-3 ${
            sidebarCollapsed ? (isMac ? "pl-[78px]" : "pl-2.5") : "pl-3"
          }`}
          data-tauri-drag-region
        >
          <div className="flex items-center gap-2">{sidebarToggleBtn}</div>
          <div className="flex items-center gap-1.5" data-no-drag>
            {caffeinatePillBtn}
            {peersPillBtn}
            {onOpenShortcuts && (
              <button
                type="button"
                onClick={onOpenShortcuts}
                aria-label="Keyboard shortcuts"
                title="Keyboard shortcuts (?)"
                className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <HelpCircle className="h-3.5 w-3.5" />
              </button>
            )}
            {controlCenterBtn}
          </div>
        </div>

        <div className="flex-1 flex flex-col items-center justify-center px-6 pb-14 text-center">
          <div className="relative mb-6">
            {/* Soft radial Kanagawa halo behind crest */}
            <div
              className="pointer-events-none absolute -inset-7 rounded-full blur-3xl opacity-30"
              style={{
                background:
                  "radial-gradient(circle, var(--gato-accent) 0%, var(--gato-branch) 52%, transparent 75%)",
              }}
            />
            <img
              src="/icons/rico-icon.png"
              alt="Gato Desktop"
              className="relative h-[84px] w-[84px] rounded-[22px] shadow-2xl select-none"
              style={{
                boxShadow:
                  "0 24px 48px -12px rgba(0, 0, 0, 0.55), 0 0 0 1px var(--glass-rim-top)",
              }}
              draggable={false}
            />
          </div>

          <h1
            className="text-[21px] font-semibold tracking-tight"
            style={{ color: "var(--gato-text)" }}
          >
            Gato Desktop
          </h1>
          <p
            className="mt-2 max-w-[360px] text-[12.5px] leading-relaxed"
            style={{ color: "var(--gato-dimmed)" }}
          >
            Zero-lag multi-agent terminal workspace with isolated worktrees,
            split panes, inline diff review, and live agent chat.
          </p>

          <div className="mt-7 flex flex-wrap items-center justify-center gap-2.5">
            <button
              type="button"
              onClick={() => onOpenNewSession(false)}
              className="liquid-glass-pill inline-flex h-9 items-center gap-2 rounded-xl px-4 text-xs font-semibold cursor-pointer transition-opacity hover:opacity-90"
              style={{
                backgroundColor: "rgb(var(--gato-accent-rgb) / 0.24)",
                borderColor: "rgb(var(--gato-accent-rgb) / 0.52)",
                color: "var(--gato-text)",
              }}
            >
              <Plus className="h-3.5 w-3.5" />
              <span>New Session</span>
              <kbd className="gato-kbd ml-0.5">{mod}N</kbd>
            </button>

            <button
              type="button"
              onClick={onOpenCommandPalette}
              className="liquid-glass-pill inline-flex h-9 items-center gap-2 rounded-xl px-4 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-text)" }}
            >
              <Search className="h-3.5 w-3.5" style={{ color: "var(--gato-dimmed)" }} />
              <span>Command Palette</span>
              <kbd className="gato-kbd ml-0.5">{mod}K</kbd>
            </button>

            {onOpenRemoteMachines && (
              <button
                type="button"
                onClick={onOpenRemoteMachines}
                className="liquid-glass-pill inline-flex h-9 items-center gap-1.5 rounded-xl px-3.5 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                style={{ color: "var(--gato-text)" }}
              >
                <Server
                  className="h-3.5 w-3.5"
                  style={{ color: "var(--gato-accent)" }}
                />
                <span>Remote Machines</span>
              </button>
            )}

            <button
              type="button"
              onClick={() => onOpenNewSession(true)}
              className="inline-flex h-9 items-center gap-1.5 rounded-xl px-3 text-xs font-medium cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
            >
              <TerminalIcon className="h-3.5 w-3.5" />
              <span>Remote SSH</span>
            </button>
          </div>

          <div
            data-testid="empty-stage-drop-hint"
            className={`mt-6 inline-flex items-center gap-2 rounded-xl border border-dashed px-4 py-2 text-[11.5px] transition-colors ${
              emptyStageDragOver
                ? "border-[var(--gato-accent)] bg-[var(--gato-elevated)] text-[var(--gato-accent)]"
                : "border-[var(--glass-edge)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)]"
            }`}
          >
            <Upload className="h-3.5 w-3.5 shrink-0 opacity-80" />
            <span>Drop files anywhere to start a new session with them</span>
          </div>

          <div className="mt-6 flex flex-wrap items-center justify-center gap-2 text-[11px]">
            <button
              type="button"
              onClick={onOpenQuickFile}
              className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <kbd className="gato-kbd">{mod}P</kbd>
              <span>Files</span>
            </button>
            <button
              type="button"
              onClick={onToggleSplit}
              className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <kbd className="gato-kbd">{mod}\</kbd>
              <span>Split</span>
            </button>
            <button
              type="button"
              onClick={handleTriggerAttentionShortcut}
              className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <kbd className="gato-kbd">{isMac ? "⌘⇧U" : "Ctrl+Shift+U"}</kbd>
              <span>Attention</span>
            </button>
            <button
              type="button"
              onClick={onOpenChat}
              className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <kbd className="gato-kbd">{mod}Y</kbd>
              <span>Chat</span>
            </button>
            {onOpenFontSettings && (
              <button
                type="button"
                onClick={onOpenFontSettings}
                className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <kbd className="gato-kbd">{mod}⇧,</kbd>
                <span>Fonts</span>
              </button>
            )}
            {onOpenShortcuts && (
              <button
                type="button"
                onClick={onOpenShortcuts}
                className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[var(--gato-hint)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <kbd className="gato-kbd">?</kbd>
                <span>Shortcuts</span>
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  const toolIcon = getToolIconPath(session.tool);
  const displayBranch = gitStatus?.branch || session.branch;
  const hasDiffStats =
    !session.ssh_host &&
    gitStatus !== null &&
    (gitStatus.insertions > 0 || gitStatus.deletions > 0 || gitStatus.dirty_count > 0);
  const activeSecondaryTab =
    !splitOpen && isSecondaryTab(normalizedActiveTab) ? normalizedActiveTab : null;
  const visibleRightTabs = RIGHT_TABS.filter((t) => t.id !== leftPaneTab);

  const pr = gitStatus?.pr ?? null;
  const prChecksColor =
    pr?.checks_status === "success"
      ? "var(--gato-running)"
      : pr?.checks_status === "failure"
        ? "var(--gato-error)"
        : pr?.checks_status === "pending"
          ? "var(--gato-waiting)"
          : "var(--gato-dimmed)";

  const isStatusLivePulse =
    session.status === "Running" || session.status === "Waiting";

  return (
    <div
      className="w-full h-full flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* ==================================================================== */}
      {/* Unified 40px Serene "Less-is-More" Liquid Glass Stage Header         */}
      {/* ==================================================================== */}
      <header
        className={`shrink-0 h-10 pr-2.5 flex items-center justify-between gap-2 border-b select-none ${
          sidebarCollapsed ? (isMac ? "pl-[78px]" : "pl-2.5") : "pl-3"
        }`}
        style={{
          backgroundColor: "var(--gato-surface)",
          borderColor: "var(--glass-edge)",
        }}
        data-tauri-drag-region
      >
        {/* Left: optional sidebar toggle, session icon + title, quiet ssh/branch, diff & PR */}
        <div className="flex items-center gap-2 min-w-0 flex-1" data-tauri-drag-region>
          {sidebarToggleBtn}

          <div className="relative shrink-0">
            <div className="flex h-6 w-6 items-center justify-center rounded-[7px] border border-[var(--glass-edge)] bg-[var(--glass-icon-well)]">
              {toolIcon ? (
                <img
                  src={toolIcon}
                  alt={session.tool}
                  className="h-4 w-4 rounded-[4px] object-contain"
                  draggable={false}
                />
              ) : (
                <span
                  className="text-[9px] font-mono font-bold"
                  style={{ color: "var(--gato-accent)" }}
                >
                  {toolInitials(session.tool)}
                </span>
              )}
            </div>
            <span
              className="absolute -bottom-0.5 -right-0.5 flex h-2 w-2 items-center justify-center"
              title={session.status}
            >
              {isStatusLivePulse && (
                <span
                  className="gato-pulse-ring absolute inset-0 rounded-full"
                  style={{ backgroundColor: statusDotColor(session.status) }}
                />
              )}
              <span
                className="relative h-2 w-2 rounded-full ring-1 ring-[var(--gato-bg)]"
                style={{ backgroundColor: statusDotColor(session.status) }}
              />
            </span>
          </div>

          <span
            data-testid="stage-session-title"
            className="text-[13px] font-semibold truncate max-w-[190px]"
            style={{ color: getSessionTitleColor(session, { selected: true }) }}
            title={`${session.title} — ${session.project_path}`}
          >
            {session.title}
          </span>

          {/* Quiet inline SSH pill OR Git branch + diff stats + PR/CI */}
          {session.ssh_host ? (
            <span
              className="hidden sm:inline-flex shrink-0 items-center gap-1.5 rounded-md border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-1.5 py-0.5 text-[11px] font-mono"
              style={{ color: "var(--gato-sandbox)" }}
              title={
                session.remote_machine_host
                  ? `Synced remote Gato session on ${session.remote_machine_host}`
                  : `Remote SSH session on ${session.ssh_host}`
              }
            >
              {session.remote_machine_host && (
                <span
                  aria-hidden
                  className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)]"
                />
              )}
              <span>ssh:{session.ssh_host}</span>
              {session.ssh_remote_tmux && (
                <span className="opacity-65 text-[10px]">·tmux</span>
              )}
            </span>
          ) : (
            <>
              {displayBranch && (
                <span
                  className="hidden md:inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md text-[11px] font-mono max-w-[140px] truncate"
                  style={{
                    backgroundColor: "var(--gato-pill-bg)",
                    color: "var(--gato-branch)",
                  }}
                  title={`Branch: ${displayBranch}`}
                >
                  <GitBranch className="w-3 h-3 shrink-0 opacity-85" />
                  <span className="truncate">{displayBranch}</span>
                </span>
              )}

              {hasDiffStats && gitStatus && (
                <button
                  type="button"
                  data-no-drag
                  onClick={handleClickDiffStat}
                  className="shrink-0 inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md text-[11px] font-mono cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                  style={{ backgroundColor: "var(--gato-pill-bg)" }}
                  title={`${gitStatus.dirty_count} modified files · Open Diff & Lazygit`}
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
                  {gitStatus.insertions === 0 && gitStatus.deletions === 0 && (
                    <span style={{ color: "var(--gato-diff-modified)" }}>
                      {gitStatus.dirty_count}Δ
                    </span>
                  )}
                </button>
              )}

              {pr && (
                <button
                  type="button"
                  data-no-drag
                  onClick={() => void handleOpenPrUrl()}
                  className="liquid-glass-pill shrink-0 hidden lg:inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] font-mono cursor-pointer transition-opacity hover:opacity-90"
                  style={{ color: "var(--gato-text)" }}
                  title={`PR #${pr.number}: ${pr.title} (${pr.state})`}
                >
                  <GitPullRequest className="w-3 h-3" style={{ color: prChecksColor }} />
                  <span>#{pr.number}</span>
                  {pr.is_draft ? (
                    <span className="text-[10px]" style={{ color: "var(--gato-dimmed)" }}>
                      Draft
                    </span>
                  ) : pr.checks_status === "success" ? (
                    <CheckCircle2 className="w-3 h-3" style={{ color: prChecksColor }} />
                  ) : pr.checks_status === "failure" ? (
                    <XCircle className="w-3 h-3" style={{ color: prChecksColor }} />
                  ) : pr.checks_status === "pending" ? (
                    <CircleDashed
                      className="w-3 h-3 animate-spin"
                      style={{ color: prChecksColor }}
                    />
                  ) : null}
                </button>
              )}
            </>
          )}

          {/* Active secondary view chip with 1-click return to Agent */}
          {activeSecondaryTab && (
            <button
              type="button"
              data-no-drag
              onClick={() => onChangeTab("chat")}
              className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.42)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2 py-0.5 text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
              title="Return to Agent view"
            >
              <span>{SECONDARY_TAB_LABELS[activeSecondaryTab]}</span>
              <X className="h-3 w-3 opacity-80" />
            </button>
          )}
        </div>

        {/* Right: Serene 3-pill core switcher (Agent | Shell | Diff) + divider + Folder Browser + Split + optional Caffeinate + optional :port + Peers + `⋯` More */}
        <div className="flex items-center gap-1.5 shrink-0" data-no-drag>
          <nav
            aria-label="Stage pane modes"
            className="flex h-7 items-center rounded-lg border p-0.5"
            style={{
              backgroundColor: "var(--gato-bg)",
              borderColor: "var(--glass-edge)",
            }}
          >
            {CORE_STAGE_TABS.map((tab) => {
              const isPrimaryActive =
                tab.id === "chat"
                  ? leftPaneTab === "chat" || leftPaneTab === "agent"
                  : !splitOpen && normalizedActiveTab === tab.id;
              const isSplitSecondary =
                splitOpen && tab.id !== "chat" && effectiveRightTab === tab.id;
              const tabTitle =
                tab.id === "chat"
                  ? leftPaneTab === "agent"
                    ? `Agent Raw Terminal · Click for Chat (${mod}1)`
                    : `Agent Chat (${mod}1)`
                  : tab.id === "diff"
                    ? `Git Diff & Lazygit (${isMac ? "⌃G" : "Ctrl+G"})`
                    : "Auxiliary Shell";
              return (
                <button
                  key={tab.id}
                  type="button"
                  onClick={() => handleClickHeaderTab(tab.id)}
                  title={tabTitle}
                  className="inline-flex h-6 items-center gap-1 rounded-[6px] px-2.5 text-[11px] font-medium cursor-pointer transition-colors hover:text-[var(--gato-text)]"
                  style={{
                    backgroundColor: isPrimaryActive
                      ? "rgb(var(--gato-accent-rgb) / 0.24)"
                      : isSplitSecondary
                        ? "var(--gato-active-bg)"
                        : "transparent",
                    color:
                      isPrimaryActive || isSplitSecondary
                        ? "var(--gato-text)"
                        : "var(--gato-dimmed)",
                  }}
                >
                  <span>{tab.label}</span>
                </button>
              );
            })}
          </nav>

          <div className="h-4 w-px bg-[var(--glass-edge)]" aria-hidden="true" />

          {/* ONE Prominent Workspace Folder & Subfolder Browser Toggle (`Cmd/Ctrl+Shift+E`) */}
          <button
            type="button"
            onClick={handleToggleFolderBrowser}
            data-testid="workspace-folder-browser-btn"
            aria-label="Toggle Workspace Folder Browser"
            aria-pressed={isFolderBrowserOpen}
            title={`Workspace Folder Browser (${mod}⇧E)`}
            className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2 text-[11px] font-medium cursor-pointer transition-colors"
            style={{
              backgroundColor: isFolderBrowserOpen
                ? "rgb(var(--gato-accent-rgb) / 0.22)"
                : undefined,
              borderColor: isFolderBrowserOpen
                ? "rgb(var(--gato-accent-rgb) / 0.5)"
                : undefined,
              color: isFolderBrowserOpen
                ? "var(--gato-accent)"
                : "var(--gato-dimmed)",
            }}
          >
            <FolderTree className="w-3.5 h-3.5 shrink-0" />
            <span className="hidden xl:inline">Files</span>
          </button>

          {/* Split View Toggle (`Cmd/Ctrl+\`) */}
          <button
            type="button"
            onClick={onToggleSplit}
            title={`Toggle Right Split (${mod}\\)`}
            aria-label="Toggle Split View"
            aria-pressed={splitOpen}
            className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg cursor-pointer transition-colors"
            style={{
              backgroundColor: splitOpen
                ? "rgb(var(--gato-accent-rgb) / 0.22)"
                : undefined,
              borderColor: splitOpen
                ? "rgb(var(--gato-accent-rgb) / 0.5)"
                : undefined,
              color: splitOpen ? "var(--gato-accent)" : "var(--gato-dimmed)",
            }}
          >
            <Columns2 className="w-3.5 h-3.5" />
          </button>

          {caffeinatePillBtn}

          {/* Auto-Detected Localhost Port Pill (only when a dev server is running) */}
          {detectedPorts.length > 0 && (
            <button
              type="button"
              onClick={handleClickDetectedPort}
              className="liquid-glass-pill inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[11px] font-mono cursor-pointer transition-opacity hover:opacity-90"
              style={{
                backgroundColor: "rgb(var(--gato-running-rgb) / 0.14)",
                borderColor: "rgb(var(--gato-running-rgb) / 0.35)",
                color: "var(--gato-running)",
              }}
              title="Open live localhost preview"
            >
              <Globe className="w-3 h-3" />
              <span>:{detectedPorts[0]}</span>
            </button>
          )}

          {/* Live Profile-Wide `✦ Peers` Agent Slack Toggle Pill */}
          {peersPillBtn}

          {/* Consolidated `⋯` More Popover */}
          <div className="relative" ref={moreMenuRef}>
            <button
              type="button"
              onClick={() => {
                setMoreMenuOpen((v) => !v);
                setRunSectionOpen(false);
                setOpenInSectionOpen(false);
              }}
              aria-haspopup="menu"
              aria-expanded={moreMenuOpen}
              aria-label="More workspace tools"
              title="More tools (Raw Terminal, Lazygit, Files, Preview, Run, Settings)"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg cursor-pointer transition-colors"
              style={{
                backgroundColor:
                  moreMenuOpen || activeSecondaryTab
                    ? "rgb(var(--gato-accent-rgb) / 0.2)"
                    : undefined,
                borderColor:
                  moreMenuOpen || activeSecondaryTab
                    ? "rgb(var(--gato-accent-rgb) / 0.45)"
                    : undefined,
                color:
                  moreMenuOpen || activeSecondaryTab
                    ? "var(--gato-accent)"
                    : "var(--gato-dimmed)",
              }}
            >
              <MoreHorizontal className="w-3.5 h-3.5" />
            </button>

            {moreMenuOpen && (
              <div
                role="menu"
                className="liquid-glass-menu absolute right-0 mt-1.5 w-60 max-h-[75vh] overflow-y-auto rounded-2xl p-1.5 z-50 text-xs"
              >
                {/* Secondary Stage Views */}
                <div className="px-2.5 pt-1 pb-1 font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                  Tools
                </div>

                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setMoreMenuOpen(false);
                    handleToggleRawTerminal();
                  }}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <TerminalIcon className="w-3.5 h-3.5 text-[var(--gato-accent)]" />
                    <span>Toggle Raw Terminal</span>
                  </span>
                  <span className="inline-flex items-center gap-1.5">
                    {(leftPaneTab === "agent" ||
                      (splitOpen && effectiveRightTab === "agent")) && (
                      <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-accent)]" />
                    )}
                    <kbd className="gato-kbd">{mod}2</kbd>
                  </span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  onClick={() => handleClickHeaderTab("lazygit")}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <GitBranch className="w-3.5 h-3.5 text-[var(--gato-branch)]" />
                    <span>Lazygit</span>
                  </span>
                  <span className="inline-flex items-center gap-1.5">
                    {(splitOpen
                      ? effectiveRightTab === "diff"
                      : normalizedActiveTab === "diff") &&
                      diffMode === "lazygit" && (
                        <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-accent)]" />
                      )}
                    <kbd className="gato-kbd">{isMac ? "⌃G" : "Ctrl+G"}</kbd>
                  </span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  onClick={handleToggleFolderBrowser}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <FolderTree className="w-3.5 h-3.5 text-[var(--gato-fresh-idle)]" />
                    <span>Folder Browser</span>
                  </span>
                  <kbd className="gato-kbd">{mod}⇧E</kbd>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  onClick={() => handleClickHeaderTab("preview")}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <Globe className="w-3.5 h-3.5 text-[var(--gato-running)]" />
                    <span>Localhost Preview</span>
                  </span>
                  {detectedPorts.length > 0 && (
                    <span className="font-mono text-[10px] text-[var(--gato-running)]">
                      :{detectedPorts[0]}
                    </span>
                  )}
                </button>

                {/* Local Repo Actions: `▶ Run` scripts + `Open in…` */}
                {!session.ssh_host && (
                  <>
                    <div className="my-1.5 border-t border-[var(--glass-edge)]" />

                    {/* Expandable `▶ Run` project scripts */}
                    <div>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={handleToggleRunSection}
                        className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                      >
                        <span className="inline-flex items-center gap-2">
                          <Play className="w-3.5 h-3.5 text-[var(--gato-running)]" />
                          <span>Run script…</span>
                        </span>
                        <ChevronRight
                          className={`w-3.5 h-3.5 text-[var(--gato-hint)] transition-transform ${
                            runSectionOpen ? "rotate-90" : ""
                          }`}
                        />
                      </button>

                      {runSectionOpen && (
                        <div className="mt-1 ml-3 max-h-52 overflow-y-auto border-l border-[var(--glass-edge)] pl-2 space-y-1">
                          {loadingActions ? (
                            <div className="px-2 py-1.5 text-[11px] text-[var(--gato-dimmed)]">
                              Detecting project scripts…
                            </div>
                          ) : groupedActions.length === 0 ? (
                            <div className="px-2 py-1.5 text-[11px] leading-relaxed text-[var(--gato-dimmed)]">
                              No scripts detected in{" "}
                              <span className="font-mono">package.json</span>,{" "}
                              <span className="font-mono">Cargo.toml</span>, or{" "}
                              <span className="font-mono">Makefile</span>.
                            </div>
                          ) : (
                            groupedActions.map(([source, actions]) => (
                              <div key={source} className="space-y-0.5">
                                <div className="px-2 pt-1 font-mono text-[9.5px] uppercase tracking-wider text-[var(--gato-hint)]">
                                  {source}
                                </div>
                                {actions.map((action) => (
                                  <button
                                    key={action.id}
                                    type="button"
                                    onClick={() => handleRunProjectAction(action)}
                                    className="w-full text-left rounded-lg px-2 py-1 flex flex-col gap-0.5 cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                                  >
                                    <span className="text-[11.5px] font-medium truncate text-[var(--gato-text)]">
                                      {action.label}
                                    </span>
                                    <span className="text-[10px] font-mono truncate text-[var(--gato-dimmed)]">
                                      {action.command}
                                    </span>
                                  </button>
                                ))}
                              </div>
                            ))
                          )}
                        </div>
                      )}
                    </div>

                    {/* Expandable `Open in…` targets */}
                    <div>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setOpenInSectionOpen((v) => !v);
                          setRunSectionOpen(false);
                        }}
                        className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                      >
                        <span className="inline-flex items-center gap-2">
                          <FolderOpen className="w-3.5 h-3.5 text-[var(--gato-dimmed)]" />
                          <span>Open in…</span>
                        </span>
                        <ChevronRight
                          className={`w-3.5 h-3.5 text-[var(--gato-hint)] transition-transform ${
                            openInSectionOpen ? "rotate-90" : ""
                          }`}
                        />
                      </button>

                      {openInSectionOpen && (
                        <div className="mt-1 ml-3 border-l border-[var(--glass-edge)] pl-2 space-y-0.5">
                          {OPEN_IN_TARGETS.map((item) => (
                            <button
                              key={item.target}
                              type="button"
                              onClick={() => void handleOpenExternal(item.target)}
                              className="w-full flex items-center justify-between rounded-lg px-2 py-1 text-[11.5px] text-[var(--gato-text)] cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                            >
                              <span>{item.label}</span>
                              <ExternalLink className="w-3 h-3 text-[var(--gato-dimmed)]" />
                            </button>
                          ))}
                        </div>
                      )}
                    </div>
                  </>
                )}

                {/* Session Fork & Peer Handoff (`Ask Agent`) */}
                {((onForkSession && canForkSession(session)) || hasPeerSessions) && (
                  <>
                    <div className="my-1.5 border-t border-[var(--glass-edge)]" />
                    {onForkSession && canForkSession(session) && (
                      <button
                        type="button"
                        role="menuitem"
                        disabled={forkingSessionId !== null}
                        onClick={() => {
                          if (forkingSessionId !== null) return;
                          setMoreMenuOpen(false);
                          onForkSession(session.id);
                        }}
                        className={`w-full flex items-center gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] ${
                          forkingSessionId !== null
                            ? "opacity-50 cursor-not-allowed"
                            : "cursor-pointer"
                        }`}
                      >
                        <GitFork className="w-3.5 h-3.5 text-[var(--gato-accent)]" />
                        <span>
                          {forkingSessionId === session.id
                            ? "Forking session…"
                            : "Fork session"}
                        </span>
                      </button>
                    )}
                    {hasPeerSessions && (
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onOpenAskAgent(session);
                        }}
                        className="w-full flex items-center gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-accent)] font-medium transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                      >
                        <MessageSquareShare className="w-3.5 h-3.5" />
                        <span>Ask another agent…</span>
                      </button>
                    )}
                  </>
                )}

                <div className="my-1.5 border-t border-[var(--glass-edge)]" />
                {onToggleCaffeinate && (
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="menu-caffeinate-toggle"
                    disabled={caffeinateBusy}
                    onClick={() => {
                      setMoreMenuOpen(false);
                      onToggleCaffeinate();
                    }}
                    className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer disabled:opacity-50"
                  >
                    <span className="inline-flex items-center gap-2">
                      <Coffee
                        className="w-3.5 h-3.5"
                        style={{
                          color: caffeinateStatus?.enabled
                            ? "var(--gato-running)"
                            : "var(--gato-dimmed)",
                        }}
                      />
                      <span>Keep Awake (Caffeinate)</span>
                    </span>
                    <span
                      className="font-mono text-[10px]"
                      style={{
                        color: caffeinateStatus?.enabled
                          ? "var(--gato-running)"
                          : "var(--gato-hint)",
                      }}
                    >
                      {caffeinateStatus?.enabled ? "On" : "Off"}
                    </span>
                  </button>
                )}

                <button
                  type="button"
                  role="menuitem"
                  data-testid="menu-reset-terminal"
                  onClick={() => {
                    setMoreMenuOpen(false);
                    handleTriggerResetTerminal();
                  }}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <RotateCcw className="w-3.5 h-3.5 text-[var(--gato-dimmed)]" />
                    <span>Reset Terminal</span>
                  </span>
                  <kbd className="gato-kbd">{isMac ? "⌘⌥R" : "Ctrl+Alt+R"}</kbd>
                </button>

                {onOpenControlCenter && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      onOpenControlCenter("settings");
                    }}
                    className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      <Settings className="w-3.5 h-3.5 text-[var(--gato-accent)]" />
                      <span>Control Center…</span>
                    </span>
                    <kbd className="gato-kbd">{mod},</kbd>
                  </button>
                )}

                {onOpenShortcuts && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      onOpenShortcuts();
                    }}
                    className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      <HelpCircle className="w-3.5 h-3.5 text-[var(--gato-dimmed)]" />
                      <span>Keyboard Shortcuts…</span>
                    </span>
                    <kbd className="gato-kbd">?</kbd>
                  </button>
                )}

                {(onOpenRemoteMachines || onOpenFontSettings) && (
                  <>
                    <div className="my-1.5 border-t border-[var(--glass-edge)]" />
                    {onOpenRemoteMachines && (
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onOpenRemoteMachines();
                        }}
                        className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                      >
                        <span className="inline-flex items-center gap-2">
                          <Server className="w-3.5 h-3.5 text-[var(--gato-accent)]" />
                          <span>Remote Machines…</span>
                        </span>
                      </button>
                    )}
                    {onOpenFontSettings && (
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onOpenFontSettings();
                        }}
                        className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                      >
                        <span className="inline-flex items-center gap-2">
                          <Type className="w-3.5 h-3.5 text-[var(--gato-accent)]" />
                          <span>Fonts &amp; Typography…</span>
                        </span>
                        <kbd className="gato-kbd">{mod}⇧,</kbd>
                      </button>
                    )}
                  </>
                )}
              </div>
            )}
          </div>
        </div>
      </header>

      {/* ==================================================================== */}
      {/* Main Stage Body (Primary Pane + Optional Right Split Pane)           */}
      {/* ==================================================================== */}
      <div
        ref={splitContainerRef}
        className="relative flex-1 min-w-0 min-h-0 flex overflow-hidden"
      >
        {/* Left / Primary Pane */}
        <div
          data-gato-pane="primary"
          tabIndex={-1}
          className={`relative min-w-0 min-h-0 flex flex-col overflow-hidden outline-none ${
            splitOpen
              ? "focus-within:ring-1 focus-within:ring-inset focus-within:ring-[rgb(var(--gato-accent-rgb)/0.32)]"
              : ""
          }`}
          style={
            splitOpen
              ? { width: `${splitRatio * 100}%`, flexShrink: 0 }
              : { flex: 1 }
          }
        >
          {/* Mount left TerminalPane lazily on demand; preserve warm DOM once visited
              without ever double-mounting the same `(session.id, paneKind)` in split view. */}
          {mountedLeftTermKind !== null && (
            <div
              className="flex-1 min-w-0 min-h-0 flex flex-col"
              style={
                showLeftTerminal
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
              {showLeftTerminal && mountedLeftTermKind === "terminal" && (
                <MultiTerminalTabBar
                  sessionId={session.id}
                  tabs={terminalTabs}
                  activeIndex={activeTerminalIndex}
                  onSelectTab={handleSelectTerminalTab}
                  onAddTab={handleAddTerminalTab}
                  onCloseTab={handleCloseTerminalTab}
                  onResetTerminal={handleTriggerResetTerminal}
                />
              )}
              <div className="relative flex-1 min-w-0 min-h-0 flex">
                <TerminalPane
                  session={session}
                  paneKind={mountedLeftTermKind}
                  terminalIndex={
                    mountedLeftTermKind === "terminal" ? activeTerminalIndex : 0
                  }
                  restartNonce={
                    mountedLeftTermKind === "terminal" ? shellRestartNonce : undefined
                  }
                  theme={theme}
                  isMac={isMac}
                  isActive={showLeftTerminal}
                  onPortDetected={onPortDetected}
                  onNotify={onNotify}
                  onRefreshSessions={onRefreshSessions}
                  pendingCommand={
                    mountedLeftTermKind === "agent"
                      ? pendingAgentCmd
                      : mountedLeftTermKind === "terminal"
                        ? pendingShellCmd
                        : null
                  }
                  onPendingCommandConsumed={handlePrimaryPendingConsumed}
                />
              </div>
            </div>
          )}

          {/* Whisper-quiet floating top-right `← Chat` flip pill when viewing Raw PTY inside Agent tab */}
          {leftPaneTab === "agent" && (
            <div
              className="pointer-events-none absolute top-2.5 right-3 z-20 flex items-center"
              data-testid="raw-terminal-back-to-chat"
            >
              <button
                type="button"
                onClick={handleReturnToChat}
                title={`Back to Agent Chat (${mod}1)`}
                aria-label="Back to Agent Chat"
                className="liquid-glass-pill pointer-events-auto inline-flex h-7 items-center gap-1.5 rounded-full px-2.5 text-[11px] font-medium text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] transition-colors cursor-pointer"
                style={{
                  backgroundColor: "var(--gato-elevated)",
                  borderColor: "var(--glass-edge)",
                }}
              >
                <ArrowLeft className="h-3 w-3 text-[var(--gato-accent)]" />
                <span>Chat</span>
              </button>
            </div>
          )}

          {/* Unified Agent Modern Chat view (default primary pane in single & split view) */}
          {leftPaneTab === "chat" && (
            <Suspense fallback={null}>
              <SessionChatPane
                session={session}
                theme={theme}
                isActive={true}
                onSwitchToTerminal={handleSwitchToRawTerminal}
                onOpenTerminalForSlash={handleOpenTerminalForSlash}
                onForkSession={
                  onForkSession && canForkSession(session) ? onForkSession : undefined
                }
                onOpenFile={handleOpenFileFromChat}
                onRefreshSessions={onRefreshSessions}
                onRicoForever={onRicoForever}
                onRicoHome={onRicoHome}
                onNotify={onNotify}
              />
            </Suspense>
          )}

          {/* Lazy-loaded non-terminal full-stage panes when Split View is OFF */}
          {!splitOpen && leftPaneTab === "diff" && (
            <Suspense fallback={null}>
              <DiffStagePane
                session={session}
                theme={theme}
                isMac={isMac}
                active={true}
                mode={diffMode}
                onModeChange={setDiffMode}
                onOpenFile={handleOpenFileFromChat}
                onNotify={onNotify}
                onSentToAgent={handleDiffSentToAgent}
              />
            </Suspense>
          )}

          {!splitOpen && leftPaneTab === "files" && (
            <Suspense fallback={null}>
              <FilePreviewPane
                session={session}
                theme={theme}
                selectedFilePath={selectedFilePath}
                onSelectFile={onSelectFile}
                onInsertPathToAgent={handleInsertPathToAgent}
                onNotify={onNotify}
              />
            </Suspense>
          )}

          {!splitOpen && leftPaneTab === "preview" && (
            <Suspense fallback={null}>
              <LocalhostPreviewPane
                session={session}
                detectedPorts={detectedPorts}
                savedUrl={localhostUrl}
                onUrlChange={onChangeLocalhostUrl}
                onNotify={onNotify}
              />
            </Suspense>
          )}
        </div>

        {/* Draggable Split Divider + Right Companion Pane */}
        {splitOpen && (
          <>
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize split panes"
              onPointerDown={handleStartDragSplit}
              onDoubleClick={handleResetSplitRatio}
              title="Drag to resize · Double-click to reset"
              className="group relative w-[5px] shrink-0 cursor-col-resize flex items-center justify-center z-20"
              style={{
                backgroundColor: "rgb(var(--gato-border-rgb) / 0.14)",
              }}
            >
              <div
                className="w-[2px] h-full transition-colors"
                style={{
                  backgroundColor: isDraggingSplit
                    ? "var(--gato-accent)"
                    : "rgb(var(--gato-border-rgb) / 0.35)",
                }}
              />
            </div>

            <div
              data-gato-pane="split"
              tabIndex={-1}
              className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden outline-none focus-within:ring-1 focus-within:ring-inset focus-within:ring-[rgb(var(--gato-accent-rgb)/0.32)]"
            >
              {/* Slim Right-Pane Switcher Header */}
              <div
                className="shrink-0 h-8 px-2 flex items-center justify-between gap-2 border-b text-[11px] select-none"
                style={{
                  backgroundColor: "var(--gato-surface)",
                  borderColor: "var(--glass-edge)",
                }}
              >
                <div className="flex items-center gap-1 min-w-0 overflow-x-auto">
                  {visibleRightTabs.map((t) => {
                    const active = effectiveRightTab === t.id;
                    return (
                      <button
                        key={t.id}
                        type="button"
                        onClick={() => onChangeRightTab(t.id)}
                        className="px-2 py-0.5 rounded-md font-medium cursor-pointer transition-colors inline-flex items-center gap-1 shrink-0 hover:bg-[var(--glass-hover)]"
                        style={{
                          backgroundColor: active
                            ? "rgb(var(--gato-accent-rgb) / 0.2)"
                            : undefined,
                          color: active ? "var(--gato-text)" : "var(--gato-dimmed)",
                        }}
                      >
                        {t.id === "agent" && <TerminalIcon className="w-3 h-3" />}
                        {t.id === "chat" && <MessageSquare className="w-3 h-3" />}
                        {t.id === "diff" && <GitCompare className="w-3 h-3" />}
                        {t.id === "files" && <FileCode2 className="w-3 h-3" />}
                        {t.id === "preview" && <Globe className="w-3 h-3" />}
                        <span>{t.label}</span>
                      </button>
                    );
                  })}
                </div>

                <div className="flex items-center gap-1 shrink-0">
                  {(effectiveRightTab === "chat" || effectiveRightTab === "agent") && (
                    <button
                      type="button"
                      onClick={handleSwapPrimaryRight}
                      className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                      title="Swap split panes"
                      aria-label="Swap split panes"
                      style={{ color: "var(--gato-dimmed)" }}
                    >
                      <ArrowLeftRight className="w-3 h-3" />
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={onOpenQuickFile}
                    className="gato-kbd cursor-pointer transition-colors hover:text-[var(--gato-text)]"
                    title={`Quick Open File (${mod}P)`}
                  >
                    {mod}P
                  </button>
                  <button
                    type="button"
                    onClick={onToggleSplit}
                    className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                    title={`Close split pane (${mod}\\)`}
                    aria-label="Close split pane"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    <X className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>

              {/* Right Split Pane Body */}
              <div className="relative flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
                {mountedRightTermKind !== null && (
                  <div
                    className="flex-1 min-w-0 min-h-0 flex flex-col"
                    style={
                      showRightTerminal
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
                    {showRightTerminal && mountedRightTermKind === "terminal" && (
                      <MultiTerminalTabBar
                        sessionId={session.id}
                        tabs={terminalTabs}
                        activeIndex={activeTerminalIndex}
                        onSelectTab={handleSelectTerminalTab}
                        onAddTab={handleAddTerminalTab}
                        onCloseTab={handleCloseTerminalTab}
                        onResetTerminal={handleTriggerResetTerminal}
                      />
                    )}
                    <div className="relative flex-1 min-w-0 min-h-0 flex">
                      <TerminalPane
                        session={session}
                        paneKind={mountedRightTermKind}
                        terminalIndex={
                          mountedRightTermKind === "terminal"
                            ? activeTerminalIndex
                            : 0
                        }
                        restartNonce={
                          mountedRightTermKind === "terminal"
                            ? shellRestartNonce
                            : undefined
                        }
                        theme={theme}
                        isMac={isMac}
                        isActive={showRightTerminal}
                        onPortDetected={onPortDetected}
                        onNotify={onNotify}
                        onRefreshSessions={onRefreshSessions}
                        pendingCommand={
                          mountedRightTermKind === "agent"
                            ? pendingAgentCmd
                            : mountedRightTermKind === "terminal"
                              ? pendingShellCmd
                              : null
                        }
                        onPendingCommandConsumed={handleRightPendingConsumed}
                      />
                    </div>
                  </div>
                )}

                {effectiveRightTab === "chat" && (
                  <Suspense fallback={null}>
                    <SessionChatPane
                      session={session}
                      theme={theme}
                      isActive={true}
                      compact={true}
                      onSwitchToTerminal={onToggleSplit}
                      onOpenTerminalForSlash={handleOpenTerminalForSlash}
                      onForkSession={
                        onForkSession && canForkSession(session) ? onForkSession : undefined
                      }
                      onOpenFile={handleOpenFileFromChat}
                      onRefreshSessions={onRefreshSessions}
                      onRicoForever={onRicoForever}
                      onRicoHome={onRicoHome}
                      onNotify={onNotify}
                    />
                  </Suspense>
                )}

                {effectiveRightTab === "diff" && (
                  <Suspense fallback={null}>
                    <DiffStagePane
                      session={session}
                      theme={theme}
                      isMac={isMac}
                      active={true}
                      compact={true}
                      mode={diffMode}
                      onModeChange={setDiffMode}
                      onOpenFile={handleOpenFileFromChat}
                      onNotify={onNotify}
                      onSentToAgent={handleDiffSentToAgent}
                    />
                  </Suspense>
                )}

                {effectiveRightTab === "files" && (
                  <Suspense fallback={null}>
                    <FilePreviewPane
                      session={session}
                      theme={theme}
                      selectedFilePath={selectedFilePath}
                      compact={true}
                      onSelectFile={onSelectFile}
                      onInsertPathToAgent={handleInsertPathToAgent}
                      onNotify={onNotify}
                    />
                  </Suspense>
                )}

                {effectiveRightTab === "preview" && (
                  <Suspense fallback={null}>
                    <LocalhostPreviewPane
                      session={session}
                      detectedPorts={detectedPorts}
                      savedUrl={localhostUrl}
                      onUrlChange={onChangeLocalhostUrl}
                      isDraggingSplit={isDraggingSplit}
                      onNotify={onNotify}
                    />
                  </Suspense>
                )}
              </div>
            </div>
          </>
        )}
      </div>
    </div>
  );
});
