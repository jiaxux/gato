import React, {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";
import type { ExternalOpenTarget, GatoSession } from "./lib/ipc";
import type { SplitRightTab, StageTab } from "./lib/uiTypes";
import { useGatoStore } from "./state/useGatoStore";
import { WorkspaceSidebar } from "./components/WorkspaceSidebar";
import { MainStage } from "./components/MainStage";

// Lazy-load all 7 modals directly (bypassing eager Modals.tsx barrel) for fast cold paint
const NewSessionModal = lazy(() =>
  import("./components/modals/NewSessionModal").then((m) => ({
    default: m.NewSessionModal,
  }))
);
const CommandPalette = lazy(() =>
  import("./components/modals/CommandPalette").then((m) => ({
    default: m.CommandPalette,
  }))
);
const QuickFileOpenModal = lazy(() =>
  import("./components/modals/QuickFileOpenModal").then((m) => ({
    default: m.QuickFileOpenModal,
  }))
);
const AskAgentModal = lazy(() =>
  import("./components/modals/AskAgentModal").then((m) => ({
    default: m.AskAgentModal,
  }))
);
const AgentChatDrawer = lazy(() =>
  import("./components/modals/AgentChatDrawer").then((m) => ({
    default: m.AgentChatDrawer,
  }))
);
const RenameSessionModal = lazy(() =>
  import("./components/modals/RenameSessionModal").then((m) => ({
    default: m.RenameSessionModal,
  }))
);
const SessionContextModal = lazy(() =>
  import("./components/modals/SessionContextModal").then((m) => ({
    default: m.SessionContextModal,
  }))
);

const SIDEBAR_WIDTH_KEY = "gato.desktop.sidebarWidth";
const SIDEBAR_COLLAPSED_KEY = "gato.desktop.sidebarCollapsed";
const SPLIT_OPEN_KEY = "gato.desktop.splitOpen";
const MIN_SIDEBAR_WIDTH = 224;
const MAX_SIDEBAR_WIDTH = 440;
const DEFAULT_SIDEBAR_WIDTH = 276;
const EMPTY_PORTS: number[] = [];

function clampSidebarWidth(w: number): number {
  return Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, w));
}

export default function App() {
  const {
    isTauri,
    loading,
    platform,
    daemonRunning,
    daemonError,
    bootstrapInfo,
    theme,
    availableThemes,
    profiles,
    agents,
    sshHosts,
    remoteSshTools,
    sessions,
    profileSessions,
    workspaceOrdering,
    selectedProfile,
    setSelectedProfile,
    selectedSessionId,
    selectedSession,
    selectSession,
    attentionSessions,
    jumpToNextAttention,
    runningSinceById,
    selectedGitStatus,
    gitStatusBySessionId,
    refreshGitStatusForSelected,
    detectedPortsBySession,
    recordDetectedPort,
    chatVersion,
    toasts,
    notify,
    dismissToast,
    ensureCreationMetadata,
    refreshSessions,
    refreshSshHosts,
    startSession,
    stopSession,
    renameSession,
    archiveSession,
    snoozeSession,
    toggleUnread,
    pinSession,
    setSessionColor,
    forkSession,
    trashSession,
    restoreSession,
    deleteSession,
    openExternal,
    setThemePreview,
    sendSessionInput,
  } = useGatoStore();

  const isMac = platform === "macos";

  // Resizable & collapsible sidebar state
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => {
    try {
      const raw = Number(localStorage.getItem(SIDEBAR_WIDTH_KEY));
      if (Number.isFinite(raw) && raw >= MIN_SIDEBAR_WIDTH) {
        return clampSidebarWidth(raw);
      }
    } catch {
      // ignore
    }
    return DEFAULT_SIDEBAR_WIDTH;
  });
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => {
    try {
      return localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "true";
    } catch {
      return false;
    }
  });
  const [resizingSidebar, setResizingSidebar] = useState(false);

  // Stage tab & split view state
  const [activeTab, setActiveTab] = useState<StageTab>("agent");
  const [splitOpen, setSplitOpen] = useState<boolean>(() => {
    try {
      return localStorage.getItem(SPLIT_OPEN_KEY) === "true";
    } catch {
      return false;
    }
  });
  const [rightTab, setRightTab] = useState<SplitRightTab>("terminal");
  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);

  // Modals & Drawers state
  const [newSessionOpen, setNewSessionOpen] = useState(false);
  const [newSessionRemote, setNewSessionRemote] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [quickFileOpen, setQuickFileOpen] = useState(false);
  const [chatOpen, setChatOpen] = useState(false);
  const [askAgentSession, setAskAgentSession] = useState<GatoSession | null>(
    null
  );
  const [renameSessionTarget, setRenameSessionTarget] =
    useState<GatoSession | null>(null);
  const [contextSessionTarget, setContextSessionTarget] =
    useState<GatoSession | null>(null);

  const dragStartRef = useRef<{ x: number; width: number } | null>(null);
  const latestSidebarWidthRef = useRef<number>(sidebarWidth);
  latestSidebarWidthRef.current = sidebarWidth;

  // Refs for stable callbacks & global keydown listener (no teardown/re-bind churn)
  const splitOpenRef = useRef(splitOpen);
  splitOpenRef.current = splitOpen;
  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;
  const selectedSessionRef = useRef<GatoSession | null>(selectedSession);
  selectedSessionRef.current = selectedSession;

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(SIDEBAR_COLLAPSED_KEY, String(next));
      } catch {
        // ignore
      }
      return next;
    });
  }, []);

  const handleToggleSplit = useCallback(() => {
    setSplitOpen((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(SPLIT_OPEN_KEY, String(next));
      } catch {
        // ignore
      }
      if (next && activeTabRef.current !== "agent") {
        setRightTab(activeTabRef.current);
        setActiveTab("agent");
      }
      return next;
    });
  }, []);

  // rAF-throttled sidebar drag resize handlers
  const handleResizeStart = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
    dragStartRef.current = {
      x: e.clientX,
      width: latestSidebarWidthRef.current,
    };
    setResizingSidebar(true);
  }, []);

  useEffect(() => {
    if (!resizingSidebar) return;
    let rafId: number | null = null;
    let pendingWidth: number | null = null;

    const flushWidth = () => {
      rafId = null;
      if (pendingWidth !== null) {
        setSidebarWidth(pendingWidth);
        pendingWidth = null;
      }
    };

    const onMove = (e: MouseEvent) => {
      if (!dragStartRef.current) return;
      const delta = e.clientX - dragStartRef.current.x;
      const next = clampSidebarWidth(dragStartRef.current.width + delta);
      latestSidebarWidthRef.current = next;
      pendingWidth = next;
      if (rafId === null) {
        rafId = window.requestAnimationFrame(flushWidth);
      }
    };

    const onUp = () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (pendingWidth !== null) {
        setSidebarWidth(pendingWidth);
        pendingWidth = null;
      }
      setResizingSidebar(false);
      dragStartRef.current = null;
      try {
        localStorage.setItem(
          SIDEBAR_WIDTH_KEY,
          String(latestSidebarWidthRef.current)
        );
      } catch {
        // ignore
      }
    };

    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, [resizingSidebar]);

  // Reset selectedFilePath when switching sessions
  useEffect(() => {
    setSelectedFilePath(null);
  }, [selectedSessionId]);

  const openNewSession = useCallback(
    (remote = false) => {
      setNewSessionRemote(remote);
      setNewSessionOpen(true);
      void ensureCreationMetadata();
    },
    [ensureCreationMetadata]
  );

  const handleSelectSession = useCallback(
    (id: string) => {
      selectSession(id);
    },
    [selectSession]
  );

  const handleJumpToNextAttention = useCallback(() => {
    const target = jumpToNextAttention();
    if (target) {
      setActiveTab("agent");
    }
  }, [jumpToNextAttention]);

  const handleOpenStageTab = useCallback((tab: StageTab) => {
    if (splitOpenRef.current && tab !== "agent") {
      setRightTab(tab);
    } else {
      setActiveTab(tab);
    }
  }, []);

  const handleOpenLazygit = useCallback(
    (session: GatoSession) => {
      selectSession(session.id);
      if (splitOpenRef.current) {
        setRightTab("lazygit");
      } else {
        setActiveTab("lazygit");
      }
    },
    [selectSession]
  );

  const handleOpenFileInSplit = useCallback((path: string) => {
    setSelectedFilePath(path);
    setRightTab("files");
    setSplitOpen(true);
    setActiveTab("agent");
    try {
      localStorage.setItem(SPLIT_OPEN_KEY, "true");
    } catch {
      // ignore
    }
  }, []);

  const handleMentionFileInAgent = useCallback(
    (path: string) => {
      const target = selectedSessionRef.current;
      if (!target) return;
      void sendSessionInput(target.id, `@${path} `, true);
      notify(`Inserted @${path} into ${target.title}`, "success");
    },
    [notify, sendSessionInput]
  );

  const handleSessionsCreated = useCallback(
    (created: GatoSession[]) => {
      setNewSessionOpen(false);
      if (created.length > 0) {
        selectSession(created[0].id);
        setActiveTab("agent");
      }
      void refreshSessions();
      void refreshSshHosts();
    },
    [refreshSessions, refreshSshHosts, selectSession]
  );

  // Stable void-returning wrappers so memo(WorkspaceSidebar) & memo(MainStage) never invalidate
  const handleOpenChat = useCallback(() => setChatOpen(true), []);
  const handleOpenQuickFile = useCallback(() => setQuickFileOpen(true), []);
  const handleOpenCommandPalette = useCallback(() => setPaletteOpen(true), []);
  const handleRefreshAll = useCallback(() => {
    void refreshSessions();
    void refreshGitStatusForSelected(true);
  }, [refreshGitStatusForSelected, refreshSessions]);

  const handleStartSession = useCallback(
    (id: string) => {
      void startSession(id);
    },
    [startSession]
  );
  const handleStopSession = useCallback(
    (id: string) => {
      void stopSession(id);
    },
    [stopSession]
  );
  const handleArchiveSession = useCallback(
    (id: string, archived: boolean) => {
      void archiveSession(id, archived);
    },
    [archiveSession]
  );
  const handleSnoozeSession = useCallback(
    (id: string, minutes: number | null) => {
      void snoozeSession(id, minutes);
    },
    [snoozeSession]
  );
  const handleToggleUnread = useCallback(
    (id: string, unread: boolean) => {
      void toggleUnread(id, unread);
    },
    [toggleUnread]
  );
  const handlePinSession = useCallback(
    (id: string, pinned: boolean) => {
      void pinSession(id, pinned);
    },
    [pinSession]
  );
  const handleSetSessionColor = useCallback(
    (id: string, color: string | null) => {
      void setSessionColor(id, color);
    },
    [setSessionColor]
  );
  const handleForkSession = useCallback(
    (id: string) => {
      void forkSession(id);
    },
    [forkSession]
  );
  const handleTrashSession = useCallback(
    (id: string) => {
      void trashSession(id);
    },
    [trashSession]
  );
  const handleRestoreSession = useCallback(
    (id: string) => {
      void restoreSession(id);
    },
    [restoreSession]
  );
  const handleDeleteSession = useCallback(
    (id: string, force?: boolean) => {
      void deleteSession(id, force ? { force_delete: true } : undefined);
    },
    [deleteSession]
  );
  const handleOpenExternal = useCallback(
    (pathOrUrl: string, target: ExternalOpenTarget) => {
      void openExternal(pathOrUrl, target);
    },
    [openExternal]
  );

  // Global keyboard shortcuts (bound once per platform; reads refs for live state)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = isMac
        ? e.metaKey && !e.ctrlKey && !e.altKey
        : e.ctrlKey && !e.metaKey && !e.altKey;
      if (!mod) return;

      const key = e.key.toLowerCase();

      if (key === "n") {
        e.preventDefault();
        openNewSession(e.shiftKey);
        return;
      }
      if (key === "k") {
        e.preventDefault();
        setPaletteOpen((v) => !v);
        return;
      }
      if (key === "y") {
        e.preventDefault();
        setChatOpen((v) => !v);
        return;
      }
      if (key === "p") {
        e.preventDefault();
        if (selectedSessionRef.current) {
          setQuickFileOpen((v) => !v);
        }
        return;
      }
      if (e.key === "\\") {
        e.preventDefault();
        handleToggleSplit();
        return;
      }
      if (key === "g" && !e.shiftKey) {
        e.preventDefault();
        if (splitOpenRef.current) {
          setRightTab("diff");
        } else {
          setActiveTab((cur) => (cur === "diff" ? "agent" : "diff"));
        }
        return;
      }
      if (key === "u" && e.shiftKey) {
        e.preventDefault();
        handleJumpToNextAttention();
        return;
      }
      if (key === "b" && !e.shiftKey) {
        e.preventDefault();
        toggleSidebar();
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [
    handleJumpToNextAttention,
    handleToggleSplit,
    isMac,
    openNewSession,
    toggleSidebar,
  ]);

  const effectiveProfile = useMemo(() => {
    if (selectedProfile && selectedProfile !== "all") {
      return selectedProfile;
    }
    return bootstrapInfo?.default_profile || "default";
  }, [bootstrapInfo?.default_profile, selectedProfile]);

  const existingGroups = useMemo(() => {
    const set = new Set<string>();
    for (const s of sessions) {
      const g = s.group_path?.trim();
      if (g) set.add(g);
    }
    return Array.from(set).sort((a, b) => a.localeCompare(b));
  }, [sessions]);

  const activeDetectedPorts = useMemo(() => {
    if (!selectedSessionId) return EMPTY_PORTS;
    return detectedPortsBySession[selectedSessionId] ?? EMPTY_PORTS;
  }, [detectedPortsBySession, selectedSessionId]);

  return (
    <div
      className={`relative flex h-screen w-screen overflow-hidden bg-transparent text-[var(--gato-text)] ${
        resizingSidebar ? "cursor-col-resize select-none" : ""
      }`}
    >
      {/* Resizable Liquid Glass Workspace Sidebar (directly over native macOS vibrancy) */}
      {!sidebarCollapsed && (
        <div
          className="relative flex h-full shrink-0"
          style={{ width: sidebarWidth }}
        >
          <WorkspaceSidebar
            sessions={profileSessions}
            workspaceOrdering={workspaceOrdering}
            profiles={profiles}
            selectedProfile={selectedProfile}
            onSelectProfile={setSelectedProfile}
            selectedSessionId={selectedSessionId}
            onSelectSession={handleSelectSession}
            attentionCount={attentionSessions.length}
            onJumpToNextAttention={handleJumpToNextAttention}
            runningSinceById={runningSinceById}
            gitStatusBySessionId={gitStatusBySessionId}
            isMac={isMac}
            daemonRunning={daemonRunning}
            isTauri={isTauri}
            defaultSnoozeMinutes={
              bootstrapInfo?.config.snooze_duration_minutes ?? 60
            }
            deleteToTrash={bootstrapInfo?.config.delete_to_trash ?? true}
            configLoaded={bootstrapInfo !== null}
            initialInactiveCollapsed={
              bootstrapInfo?.config.inactive_section_collapsed ?? true
            }
            initialArchivedCollapsed={
              bootstrapInfo?.config.archived_section_collapsed ?? true
            }
            onToggleSidebar={toggleSidebar}
            onOpenNewSession={openNewSession}
            onOpenRename={setRenameSessionTarget}
            onOpenAskAgent={setAskAgentSession}
            onOpenChatDrawer={handleOpenChat}
            onOpenContext={setContextSessionTarget}
            onOpenLazygit={handleOpenLazygit}
            onStartSession={handleStartSession}
            onStopSession={handleStopSession}
            onArchiveSession={handleArchiveSession}
            onSnoozeSession={handleSnoozeSession}
            onToggleUnread={handleToggleUnread}
            onPinSession={handlePinSession}
            onSetSessionColor={handleSetSessionColor}
            onForkSession={handleForkSession}
            onTrashSession={handleTrashSession}
            onRestoreSession={handleRestoreSession}
            onDeleteSession={handleDeleteSession}
            onOpenExternal={handleOpenExternal}
          />

          {/* Sidebar Resize Drag Handle */}
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize sidebar"
            onMouseDown={handleResizeStart}
            onDoubleClick={() => {
              setSidebarWidth(DEFAULT_SIDEBAR_WIDTH);
              try {
                localStorage.setItem(
                  SIDEBAR_WIDTH_KEY,
                  String(DEFAULT_SIDEBAR_WIDTH)
                );
              } catch {
                // ignore
              }
            }}
            className="group absolute top-0 -right-1 bottom-0 z-20 w-2 cursor-col-resize"
          >
            <div
              className={`mx-auto h-full w-[2px] transition-colors ${
                resizingSidebar
                  ? "bg-[var(--gato-accent)]"
                  : "bg-transparent group-hover:bg-[rgb(var(--gato-accent-rgb)/0.55)]"
              }`}
            />
          </div>
        </div>
      )}

      {/* Main Stage Column (crisp glass hairline separator + translucent stage fill) */}
      <div
        className={`relative flex min-w-0 flex-1 flex-col overflow-hidden ${
          sidebarCollapsed ? "" : "border-l border-[var(--glass-edge)]"
        }`}
        style={{ backgroundColor: "var(--glass-stage-bg)" }}
      >
        {/* Daemon warning banner if backend had an error */}
        {isTauri && !loading && !daemonRunning && daemonError && (
          <div
            className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5 text-[11.5px]"
            style={{
              borderColor: "rgb(var(--gato-waiting-rgb) / 0.35)",
              backgroundColor: "rgb(var(--gato-waiting-rgb) / 0.12)",
              color: "var(--gato-waiting)",
            }}
          >
            <span className="truncate">
              Gato daemon unavailable ({daemonError}) — showing cached sessions.
            </span>
            <button
              type="button"
              onClick={() => void refreshSessions()}
              className="shrink-0 rounded-md border border-current/30 px-2 py-0.5 text-[10.5px] font-medium hover:bg-current/10 cursor-pointer"
            >
              Retry
            </button>
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-hidden">
          <MainStage
            session={selectedSession}
            hasPeerSessions={sessions.length > 1}
            theme={theme}
            gitStatus={selectedGitStatus}
            activeTab={activeTab}
            splitOpen={splitOpen}
            rightTab={rightTab}
            selectedFilePath={selectedFilePath}
            detectedPorts={activeDetectedPorts}
            sidebarCollapsed={sidebarCollapsed}
            isMac={isMac}
            onToggleSidebar={toggleSidebar}
            onPortDetected={recordDetectedPort}
            onChangeTab={setActiveTab}
            onToggleSplit={handleToggleSplit}
            onChangeRightTab={setRightTab}
            onSelectFile={setSelectedFilePath}
            onOpenChat={handleOpenChat}
            onOpenAskAgent={setAskAgentSession}
            onOpenQuickFile={handleOpenQuickFile}
            onOpenCommandPalette={handleOpenCommandPalette}
            onOpenNewSession={openNewSession}
            onRefreshSessions={handleRefreshAll}
            onNotify={notify}
          />
        </div>
      </div>

      {/* Lazy-Loaded Liquid Glass Modals & Agent Chat Drawer */}
      {newSessionOpen && (
        <Suspense fallback={null}>
          <NewSessionModal
            open={newSessionOpen}
            initialRemote={newSessionRemote}
            defaultProfile={effectiveProfile}
            defaultPath={
              selectedSession && !selectedSession.ssh_host
                ? selectedSession.project_path
                : undefined
            }
            defaultYolo={bootstrapInfo?.config.yolo_mode_default ?? false}
            profiles={profiles}
            agents={agents}
            sshHosts={sshHosts}
            remoteSshTools={remoteSshTools}
            existingGroups={existingGroups}
            onClose={() => setNewSessionOpen(false)}
            onCreated={handleSessionsCreated}
            onNotify={notify}
          />
        </Suspense>
      )}

      {paletteOpen && (
        <Suspense fallback={null}>
          <CommandPalette
            open={paletteOpen}
            sessions={sessions}
            selectedSessionId={selectedSessionId}
            activeSession={selectedSession}
            profiles={profiles}
            selectedProfile={selectedProfile}
            themes={availableThemes}
            activeThemeName={theme.name}
            attentionCount={attentionSessions.length}
            onClose={() => setPaletteOpen(false)}
            onSelectSession={handleSelectSession}
            onSelectProfile={setSelectedProfile}
            onSelectTheme={(name, persist) => {
              void setThemePreview(name, persist ?? true);
            }}
            onOpenNewSession={openNewSession}
            onJumpToNextAttention={handleJumpToNextAttention}
            onToggleSplit={handleToggleSplit}
            onOpenStageTab={handleOpenStageTab}
            onOpenQuickFile={handleOpenQuickFile}
            onOpenChat={handleOpenChat}
            onOpenExternal={handleOpenExternal}
          />
        </Suspense>
      )}

      {quickFileOpen && (
        <Suspense fallback={null}>
          <QuickFileOpenModal
            open={quickFileOpen}
            session={selectedSession}
            onClose={() => setQuickFileOpen(false)}
            onSelectFile={handleOpenFileInSplit}
            onMentionInAgent={handleMentionFileInAgent}
            onNotify={notify}
          />
        </Suspense>
      )}

      {askAgentSession !== null && (
        <Suspense fallback={null}>
          <AskAgentModal
            open={true}
            sourceSession={askAgentSession}
            sessions={sessions}
            profile={effectiveProfile}
            onClose={() => setAskAgentSession(null)}
            onOpenChatDrawer={() => {
              setAskAgentSession(null);
              setChatOpen(true);
            }}
            onNotify={notify}
          />
        </Suspense>
      )}

      {chatOpen && (
        <Suspense fallback={null}>
          <AgentChatDrawer
            open={chatOpen}
            profile={effectiveProfile}
            sessions={sessions}
            activeSessionId={selectedSessionId}
            chatVersion={chatVersion}
            onClose={() => setChatOpen(false)}
            onSelectSession={handleSelectSession}
            onNotify={notify}
          />
        </Suspense>
      )}

      {renameSessionTarget !== null && (
        <Suspense fallback={null}>
          <RenameSessionModal
            open={true}
            session={renameSessionTarget}
            onClose={() => setRenameSessionTarget(null)}
            onRename={async (id, title, renameBranch) => {
              await renameSession(id, title, renameBranch);
              setRenameSessionTarget(null);
            }}
          />
        </Suspense>
      )}

      {contextSessionTarget !== null && (
        <Suspense fallback={null}>
          <SessionContextModal
            open={true}
            session={contextSessionTarget}
            onClose={() => setContextSessionTarget(null)}
            onOpenExternal={handleOpenExternal}
            onNotify={notify}
          />
        </Suspense>
      )}

      {/* Floating Liquid Glass Toast Stack */}
      {toasts.length > 0 && (
        <div
          aria-live="polite"
          className="pointer-events-none fixed right-4 bottom-4 z-50 flex max-w-sm flex-col gap-2"
        >
          {toasts.map((toast) => (
            <div
              key={toast.id}
              className="liquid-glass-menu pointer-events-auto flex items-center gap-2.5 rounded-xl px-3.5 py-2.5 text-[12px] text-[var(--gato-text)]"
              style={{
                borderColor:
                  toast.tone === "error"
                    ? "rgb(var(--gato-error-rgb) / 0.5)"
                    : toast.tone === "success"
                      ? "rgb(var(--gato-running-rgb) / 0.45)"
                      : "var(--glass-edge)",
              }}
            >
              {toast.tone === "error" ? (
                <AlertCircle
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--gato-error)" }}
                />
              ) : toast.tone === "success" ? (
                <CheckCircle2
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--gato-running)" }}
                />
              ) : (
                <Info
                  className="h-4 w-4 shrink-0"
                  style={{ color: "var(--gato-accent)" }}
                />
              )}
              <span className="min-w-0 flex-1 leading-snug">
                {toast.message}
              </span>
              <button
                type="button"
                onClick={() => dismissToast(toast.id)}
                className="shrink-0 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                aria-label="Dismiss notification"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
