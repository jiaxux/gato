/**
 * Main Workspace Stage for Gato Desktop.
 * Serene "less is more" Liquid Glass stage header (unified 40px dead-centering
 * macOS traffic lights), 3-pill core mode switcher (`Agent` | `Shell` | `Diff`),
 * consolidated `⋯` More popover (`Lazygit`, `Files`, `Preview`, `▶ Run`,
 * `Open in…`, `Ask Agent`), draggable rAF-throttled split panes (`Cmd/Ctrl+\`),
 * React.lazy secondary panes, and an editorial Rico empty state.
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
  CheckCircle2,
  ChevronRight,
  CircleDashed,
  Columns2,
  ExternalLink,
  FileCode2,
  FolderOpen,
  GitBranch,
  GitCompare,
  GitFork,
  GitPullRequest,
  Globe,
  MessageSquare,
  MessageSquareShare,
  MoreHorizontal,
  PanelLeftOpen,
  Play,
  Plus,
  Search,
  Server,
  Sparkles,
  Terminal as TerminalIcon,
  Type,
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
import { TerminalPane, type PendingTerminalCommand } from "./TerminalPane";

const DiffReviewPane = lazy(() => import("./DiffReviewPane"));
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

const RIGHT_TABS: ReadonlyArray<{ id: SplitRightTab; label: string }> = [
  { id: "agent", label: "Raw PTY" },
  { id: "diff", label: "Diff" },
  { id: "terminal", label: "Shell" },
  { id: "lazygit", label: "Lazygit" },
  { id: "files", label: "Files" },
  { id: "preview", label: "Preview" },
  { id: "chat", label: "Chat" },
];

const SECONDARY_TAB_LABELS: Record<"lazygit" | "files" | "preview", string> = {
  lazygit: "Lazygit",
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

function isTerminalTab(tab: StageTab): tab is "agent" | "terminal" | "lazygit" {
  return tab === "agent" || tab === "terminal" || tab === "lazygit";
}

function isSecondaryTab(tab: StageTab): tab is "lazygit" | "files" | "preview" {
  return tab === "lazygit" || tab === "files" || tab === "preview";
}

function toolInitials(tool: string): string {
  const clean = tool.trim();
  if (!clean) return "G";
  return clean.slice(0, 2).toUpperCase();
}

export const MainStage: React.FC<MainStageProps> = memo(({
  session,
  hasPeerSessions,
  theme,
  gitStatus,
  activeTab,
  splitOpen,
  rightTab,
  splitRatio: splitRatioProp,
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
  onSelectFile,
  onChangeLocalhostUrl,
  onOpenChat,
  onOpenAskAgent,
  onForkSession,
  onOpenQuickFile,
  onOpenCommandPalette,
  onOpenFontSettings,
  onOpenRemoteMachines,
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

  // Sync per-session split ratio when switching sessions or restoring workspace state
  useEffect(() => {
    if (splitRatioProp !== undefined && Number.isFinite(splitRatioProp)) {
      setSplitRatio(Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, splitRatioProp)));
    }
  }, [splitRatioProp]);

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

  // Unified Agent primary pane: modern Chat by default (with 1-click flip to Raw PTY).
  // In Split View, left pane is the unified Agent view (`"chat"`, or `"agent"` when in Raw PTY)
  // and `effectiveRightTab` is guaranteed distinct from `leftPaneTab` (never Chat|Chat or Raw|Raw).
  const leftPaneTab: StageTab = splitOpen
    ? activeTab === "agent"
      ? "agent"
      : "chat"
    : activeTab;
  const effectiveRightTab: SplitRightTab =
    rightTab === leftPaneTab
      ? leftPaneTab === "chat"
        ? "agent"
        : "chat"
      : rightTab;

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

  // Strict single-owner TerminalPane mounting:
  // - Never eagerly mounts xterm/PTY on default Chat load.
  // - Keeps warm hidden xterm DOM once visited on a pane.
  // - NEVER double-mounts two TerminalPane instances for the same `(session.id, paneKind)`!
  let mountedLeftTermKind: PtyPaneKind | null = leftTerminalKind ?? visitedLeft;
  let mountedRightTermKind: PtyPaneKind | null =
    rightTerminalKind ?? (splitOpen ? visitedRight : null);
  if (
    mountedLeftTermKind !== null &&
    mountedLeftTermKind === mountedRightTermKind
  ) {
    if (rightTerminalKind !== null) {
      mountedLeftTermKind = null;
    } else {
      mountedRightTermKind = null;
    }
  }

  // Close More popover on session switch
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
  // hidden side when the opposite split pane actively takes ownership.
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
    (tab: StageTab) => {
      setMoreMenuOpen(false);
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

      if (!session.ssh_host) {
        // Local media files (including ~/... and paths outside project_path)
        // preview natively via InlineMediaCard in FilePreviewPane without
        // attempting UTF-8 text reads.
        if (mediaKind !== null) {
          const target =
            projectRoot && cleaned.startsWith(`${projectRoot}/`)
              ? cleaned.slice(projectRoot.length + 1)
              : !isAbsolute && !isHomeRelative
                ? cleaned.replace(/^\.\//, "")
                : cleaned;
          onSelectFile(target);
          if (splitOpen) {
            onChangeRightTab("files");
          } else {
            onChangeTab("files");
          }
          return;
        }
        if (!isAbsolute && !isHomeRelative) {
          const rel = cleaned.replace(/^\.\//, "");
          onSelectFile(rel);
          if (splitOpen) {
            onChangeRightTab("files");
          } else {
            onChangeTab("files");
          }
          return;
        }
        if (projectRoot && cleaned.startsWith(`${projectRoot}/`)) {
          const rel = cleaned.slice(projectRoot.length + 1);
          onSelectFile(rel);
          if (splitOpen) {
            onChangeRightTab("files");
          } else {
            onChangeTab("files");
          }
          return;
        }
      }

      void gatoIpc
        .openExternal(cleaned, mediaKind !== null ? "default" : "finder")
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

  // ============================================================================
  // Editorial Rico Empty State (no session selected)
  // ============================================================================
  if (!session) {
    return (
      <div
        className="w-full h-full flex-1 min-w-0 min-h-0 flex flex-col relative overflow-hidden"
        style={{ backgroundColor: "var(--gato-bg)" }}
      >
        {/* Unified 40px top drag strip dead-centering macOS traffic lights */}
        <div
          className={`flex h-10 shrink-0 items-center gap-2 pr-3 ${
            sidebarCollapsed ? (isMac ? "pl-[78px]" : "pl-2.5") : "pl-3"
          }`}
          data-tauri-drag-region
        >
          {sidebarToggleBtn}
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

          <div className="mt-8 flex flex-wrap items-center justify-center gap-2 text-[11px]">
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
                <kbd className="gato-kbd">{mod},</kbd>
                <span>Fonts</span>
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
  const activeSecondaryTab = !splitOpen && isSecondaryTab(activeTab) ? activeTab : null;
  const canUseLazygit = !session.ssh_host || Boolean(session.remote_machine_host);
  const visibleRightTabs = RIGHT_TABS.filter(
    (t) => t.id !== leftPaneTab && (t.id !== "lazygit" || canUseLazygit)
  );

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
          backgroundColor: "rgb(var(--gato-surface-rgb) / 0.5)",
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
              className="hidden sm:inline-flex shrink-0 items-center gap-1.5 rounded-md border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-0.5 text-[11px] font-mono"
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
                    backgroundColor: "rgb(var(--gato-surface-rgb) / 0.55)",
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
                  style={{ backgroundColor: "rgb(var(--gato-surface-rgb) / 0.45)" }}
                  title={`${gitStatus.dirty_count} modified files · Open Diff Review`}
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

        {/* Right: Serene 3-pill core switcher (Agent | Shell | Diff) + divider + Split + optional :port + Peers + `⋯` More */}
        <div className="flex items-center gap-1.5 shrink-0" data-no-drag>
          <nav
            aria-label="Stage pane modes"
            className="flex h-7 items-center rounded-lg border p-0.5"
            style={{
              backgroundColor: "rgb(var(--gato-bg-rgb) / 0.55)",
              borderColor: "var(--glass-edge)",
            }}
          >
            {CORE_STAGE_TABS.map((tab) => {
              const isPrimaryActive =
                tab.id === "chat"
                  ? leftPaneTab === "chat" || leftPaneTab === "agent"
                  : !splitOpen && activeTab === tab.id;
              const isSplitSecondary =
                splitOpen && tab.id !== "chat" && effectiveRightTab === tab.id;
              const tabTitle =
                tab.id === "chat"
                  ? leftPaneTab === "agent"
                    ? `Agent Raw Terminal · Click for Chat (${mod}1)`
                    : `Agent Chat (${mod}1)`
                  : tab.id === "diff"
                    ? "Git Diff Review"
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
                        ? "rgb(var(--gato-surface-rgb) / 0.9)"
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

          {/* Split View Toggle (`Cmd/Ctrl+\`) */}
          <button
            type="button"
            onClick={onToggleSplit}
            title={`Toggle Split View (${mod}\\)`}
            aria-label="Toggle Split View"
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

          {/* Compact `✦ Peers` Multi-Agent Bus Pill */}
          <button
            type="button"
            onClick={onOpenChat}
            className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium cursor-pointer transition-colors"
            style={{
              color:
                session.chat_unread > 0 ? "var(--gato-unread)" : "var(--gato-text)",
              borderColor:
                session.chat_unread > 0
                  ? "rgb(var(--gato-waiting-rgb) / 0.45)"
                  : session.chat_active
                    ? "rgb(var(--gato-accent-rgb) / 0.38)"
                    : undefined,
              boxShadow:
                session.chat_unread > 0
                  ? "0 0 12px rgb(var(--gato-waiting-rgb) / 0.16)"
                  : undefined,
            }}
            title={`Open Multi-Agent Peer Chat (${mod}Y)`}
          >
            <Sparkles className="w-3 h-3" style={{ color: "var(--gato-accent)" }} />
            <span>Peers</span>
            {session.chat_unread > 0 && (
              <span
                className="px-1.5 rounded-full text-[10px] font-mono font-bold leading-4"
                style={{
                  backgroundColor: "var(--gato-unread)",
                  color: "var(--gato-bg)",
                }}
              >
                {session.chat_unread}
              </span>
            )}
          </button>

          {/* Consolidated `⋯` More Liquid Glass Popover */}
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
              title="More tools (Lazygit, Files, Preview, Run, Open in…)"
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

                {canUseLazygit && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => handleClickHeaderTab("lazygit")}
                    className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      <TerminalIcon className="w-3.5 h-3.5 text-[var(--gato-branch)]" />
                      <span>Lazygit</span>
                    </span>
                    <span className="inline-flex items-center gap-1.5">
                      {(splitOpen
                        ? effectiveRightTab === "lazygit"
                        : activeTab === "lazygit") && (
                        <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-accent)]" />
                      )}
                      <kbd className="gato-kbd">{isMac ? "⌃G" : "Ctrl+G"}</kbd>
                    </span>
                  </button>
                )}

                <button
                  type="button"
                  role="menuitem"
                  onClick={() => handleClickHeaderTab("files")}
                  className="w-full flex items-center justify-between gap-2 rounded-xl px-2.5 py-1.5 text-left text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-2">
                    <FileCode2 className="w-3.5 h-3.5 text-[var(--gato-fresh-idle)]" />
                    <span>Files</span>
                  </span>
                  <kbd className="gato-kbd">{mod}P</kbd>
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
                        <kbd className="gato-kbd">{mod},</kbd>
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
      {/* Main Stage Body (Single View or Draggable Split View)                */}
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
              className="flex-1 min-w-0 min-h-0 flex"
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
              <TerminalPane
                session={session}
                paneKind={mountedLeftTermKind}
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
                  backgroundColor: "rgb(var(--gato-surface-rgb) / 0.78)",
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
          {!splitOpen && activeTab === "diff" && (
            <Suspense fallback={null}>
              <DiffReviewPane
                session={session}
                theme={theme}
                onNotify={onNotify}
                onSentToAgent={handleDiffSentToAgent}
              />
            </Suspense>
          )}

          {!splitOpen && activeTab === "files" && (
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

          {!splitOpen && activeTab === "preview" && (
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
                  backgroundColor: "rgb(var(--gato-surface-rgb) / 0.4)",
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
                    className="flex-1 min-w-0 min-h-0 flex"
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
                    <TerminalPane
                      session={session}
                      paneKind={mountedRightTermKind}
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
                    <DiffReviewPane
                      session={session}
                      theme={theme}
                      compact={true}
                      onNotify={onNotify}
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
