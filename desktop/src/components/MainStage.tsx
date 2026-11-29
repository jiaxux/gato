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
  CheckCircle2,
  ChevronRight,
  CircleDashed,
  Columns2,
  ExternalLink,
  FileCode2,
  FolderOpen,
  GitBranch,
  GitCompare,
  GitPullRequest,
  Globe,
  MessageSquareShare,
  MoreHorizontal,
  PanelLeftOpen,
  Play,
  Plus,
  Search,
  Sparkles,
  Terminal as TerminalIcon,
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
  getToolIconPath,
  type MainStageProps,
  type SplitRightTab,
  type StageTab,
} from "../lib/uiTypes";
import { TerminalPane, type PendingTerminalCommand } from "./TerminalPane";

const DiffReviewPane = lazy(() => import("./DiffReviewPane"));
const FilePreviewPane = lazy(() => import("./FilePreviewPane"));
const LocalhostPreviewPane = lazy(() => import("./LocalhostPreviewPane"));

const SPLIT_RATIO_STORAGE_KEY = "gato-desktop:split-ratio";
const DEFAULT_SPLIT_RATIO = 0.56;
const MIN_SPLIT_RATIO = 0.28;
const MAX_SPLIT_RATIO = 0.76;
const ACTIONS_CACHE_TTL_MS = 30_000;

const CORE_STAGE_TABS: ReadonlyArray<{ id: "agent" | "terminal" | "diff"; label: string }> = [
  { id: "agent", label: "Agent" },
  { id: "terminal", label: "Shell" },
  { id: "diff", label: "Diff" },
];

const RIGHT_TABS: ReadonlyArray<{ id: SplitRightTab; label: string }> = [
  { id: "terminal", label: "Shell" },
  { id: "lazygit", label: "Lazygit" },
  { id: "diff", label: "Diff" },
  { id: "files", label: "Files" },
  { id: "preview", label: "Preview" },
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
  selectedFilePath,
  detectedPorts,
  sidebarCollapsed,
  isMac,
  onToggleSidebar,
  onPortDetected,
  onChangeTab,
  onToggleSplit,
  onChangeRightTab,
  onSelectFile,
  onOpenChat,
  onOpenAskAgent,
  onOpenQuickFile,
  onOpenCommandPalette,
  onOpenNewSession,
  onRefreshSessions,
  onNotify,
}) => {
  const [splitRatio, setSplitRatio] = useState<number>(loadSavedSplitRatio);
  const [isDraggingSplit, setIsDraggingSplit] = useState(false);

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
  const [rightTermPaneKind, setRightTermPaneKind] = useState<"terminal" | "lazygit" | null>(
    null
  );

  const splitContainerRef = useRef<HTMLDivElement | null>(null);
  const moreMenuRef = useRef<HTMLDivElement | null>(null);
  const actionsCacheRef = useRef<Map<string, CachedActionsEntry>>(new Map());
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const cmdSeqRef = useRef(1);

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

  // Lazily track right-side terminal kind so we never eagerly spawn Shell/Lazygit
  // until visited, yet preserve warm xterm DOM once opened in split view.
  useEffect(() => {
    if (splitOpen && (rightTab === "terminal" || rightTab === "lazygit")) {
      setRightTermPaneKind(rightTab);
    }
  }, [splitOpen, rightTab]);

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
        try {
          window.localStorage.setItem(SPLIT_RATIO_STORAGE_KEY, finalRatio.toFixed(4));
        } catch {
          // ignore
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
    [splitRatio]
  );

  const handleResetSplitRatio = useCallback(() => {
    setSplitRatio(DEFAULT_SPLIT_RATIO);
    try {
      window.localStorage.setItem(SPLIT_RATIO_STORAGE_KEY, String(DEFAULT_SPLIT_RATIO));
    } catch {
      // ignore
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
      onNotify(`Running "${action.label}" in shell`, "info");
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
          "error"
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
        "error"
      );
    }
  }, [gitStatus?.pr?.url, onNotify]);

  const handleInsertPathToAgent = useCallback(
    (mention: string) => {
      if (!session) return;
      const id = ++cmdSeqRef.current;
      setPendingAgentCmd({ id, text: mention });
      if (!splitOpen && activeTab !== "agent") {
        onChangeTab("agent");
      }
      onNotify(`Inserted ${mention.trim()} into ${session.title}`, "info");
    },
    [session, splitOpen, activeTab, onChangeTab, onNotify]
  );

  const handleClickHeaderTab = useCallback(
    (tab: StageTab) => {
      setMoreMenuOpen(false);
      if (splitOpen) {
        if (tab === "agent") {
          onToggleSplit();
          onChangeTab("agent");
        } else {
          onChangeRightTab(tab);
        }
      } else {
        onChangeTab(tab);
      }
    },
    [splitOpen, onToggleSplit, onChangeTab, onChangeRightTab]
  );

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
      if (splitOpen || activeTab === "agent" || !isTerminalTab(activeTab)) {
        setPendingAgentCmd((prev) => (prev?.id === id ? null : prev));
      } else {
        setPendingShellCmd((prev) => (prev?.id === id ? null : prev));
      }
    },
    [splitOpen, activeTab]
  );

  const handleRightPendingConsumed = useCallback((id: number) => {
    setPendingShellCmd((prev) => (prev?.id === id ? null : prev));
  }, []);

  const handleSentToAgent = useCallback(() => {
    onChangeTab("agent");
  }, [onChangeTab]);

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
  const primaryPaneKind: PtyPaneKind = splitOpen
    ? "agent"
    : isTerminalTab(activeTab)
      ? activeTab
      : "agent";
  const showPrimaryTerminal = splitOpen || isTerminalTab(activeTab);
  const activeSecondaryTab = !splitOpen && isSecondaryTab(activeTab) ? activeTab : null;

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
            className="text-[13px] font-semibold truncate max-w-[190px]"
            style={{ color: "var(--gato-text)" }}
            title={`${session.title} — ${session.project_path}`}
          >
            {session.title}
          </span>

          {/* Quiet inline SSH pill OR Git branch + diff stats + PR/CI */}
          {session.ssh_host ? (
            <span
              className="hidden sm:inline-flex shrink-0 items-center gap-1 rounded-md border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-0.5 text-[11px] font-mono"
              style={{ color: "var(--gato-sandbox)" }}
            >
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
              onClick={() => onChangeTab("agent")}
              className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.42)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2 py-0.5 text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
              title="Return to Agent view"
            >
              <span>{SECONDARY_TAB_LABELS[activeSecondaryTab]}</span>
              <X className="h-3 w-3 opacity-80" />
            </button>
          )}
        </div>

        {/* Right: Minimal 3-pill core switcher + divider + Split + optional :port + Chat + `⋯` More */}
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
              const isPrimaryActive = splitOpen
                ? tab.id === "agent"
                : activeTab === tab.id;
              const isSplitSecondary = splitOpen && tab.id === rightTab;
              return (
                <button
                  key={tab.id}
                  type="button"
                  onClick={() => handleClickHeaderTab(tab.id)}
                  className="h-6 rounded-[6px] px-2.5 text-[11px] font-medium cursor-pointer transition-colors hover:text-[var(--gato-text)]"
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
                  {tab.label}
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

          {/* Compact `✦ Chat` Pill */}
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
            title={`Open Agent Chat (${mod}Y)`}
          >
            <Sparkles className="w-3 h-3" style={{ color: "var(--gato-accent)" }} />
            <span>Chat</span>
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

                {!session.ssh_host && (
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
                    {(splitOpen ? rightTab === "lazygit" : activeTab === "lazygit") && (
                      <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-accent)]" />
                    )}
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

                {/* Peer Handoff (`Ask Agent`) */}
                {hasPeerSessions && (
                  <>
                    <div className="my-1.5 border-t border-[var(--glass-edge)]" />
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
          className="relative min-w-0 min-h-0 flex flex-col overflow-hidden"
          style={
            splitOpen
              ? { width: `${splitRatio * 100}%`, flexShrink: 0 }
              : { flex: 1 }
          }
        >
          {/* Keep primary TerminalPane mounted in warm DOM even when viewing Diff/Files/Preview */}
          <div
            className="flex-1 min-w-0 min-h-0 flex"
            style={
              showPrimaryTerminal
                ? { position: "relative", visibility: "visible" }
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
              paneKind={primaryPaneKind}
              theme={theme}
              isMac={isMac}
              isActive={showPrimaryTerminal}
              onPortDetected={onPortDetected}
              onNotify={onNotify}
              onRefreshSessions={onRefreshSessions}
              pendingCommand={primaryPaneKind === "agent" ? pendingAgentCmd : pendingShellCmd}
              onPendingCommandConsumed={handlePrimaryPendingConsumed}
            />
          </div>

          {/* Lazy-loaded non-terminal full-stage panes when Split View is OFF */}
          {!splitOpen && activeTab === "diff" && (
            <Suspense fallback={null}>
              <DiffReviewPane
                session={session}
                theme={theme}
                onNotify={onNotify}
                onSentToAgent={handleSentToAgent}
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

            <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
              {/* Slim Right-Pane Switcher Header */}
              <div
                className="shrink-0 h-8 px-2 flex items-center justify-between gap-2 border-b text-[11px] select-none"
                style={{
                  backgroundColor: "rgb(var(--gato-surface-rgb) / 0.4)",
                  borderColor: "var(--glass-edge)",
                }}
              >
                <div className="flex items-center gap-1 min-w-0 overflow-x-auto">
                  {RIGHT_TABS.map((t) => {
                    const active = rightTab === t.id;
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
                {rightTermPaneKind !== null && (
                  <div
                    className="flex-1 min-w-0 min-h-0 flex"
                    style={
                      rightTab === "terminal" || rightTab === "lazygit"
                        ? { position: "relative", visibility: "visible" }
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
                      paneKind={rightTermPaneKind}
                      theme={theme}
                      isMac={isMac}
                      isActive={rightTab === "terminal" || rightTab === "lazygit"}
                      onPortDetected={onPortDetected}
                      onNotify={onNotify}
                      onRefreshSessions={onRefreshSessions}
                      pendingCommand={
                        rightTermPaneKind === "terminal" ? pendingShellCmd : null
                      }
                      onPendingCommandConsumed={handleRightPendingConsumed}
                    />
                  </div>
                )}

                {rightTab === "diff" && (
                  <Suspense fallback={null}>
                    <DiffReviewPane
                      session={session}
                      theme={theme}
                      compact={true}
                      onNotify={onNotify}
                    />
                  </Suspense>
                )}

                {rightTab === "files" && (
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

                {rightTab === "preview" && (
                  <Suspense fallback={null}>
                    <LocalhostPreviewPane
                      session={session}
                      detectedPorts={detectedPorts}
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
