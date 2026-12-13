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
import {
  getToolIconPath,
  type SplitRightTab,
  type StageTab,
  type ToastMessage,
} from "./lib/uiTypes";
import {
  clampSidebarWidth,
  DEFAULT_SIDEBAR_WIDTH,
  flushWorkspaceState,
  getGlobalLayoutState,
  getSessionViewState,
  loadWorkspaceState,
  patchGlobalLayout,
  patchSessionViewState,
  type SessionViewPatch,
  type WorkspaceState,
} from "./lib/workspaceState";
import {
  classifyVimNavShortcut,
  focusGatoPane,
  getActiveFocusPane,
  getOrderedSidebarSessionIds,
  isEditableElement,
  resolveHorizontalTarget,
  stepSessionId,
} from "./lib/vimNavigation";
import { useGatoStore } from "./state/useGatoStore";
import { WorkspaceSidebar } from "./components/WorkspaceSidebar";
import { MainStage } from "./components/MainStage";
import {
  RicoCompanionOverlay,
  loadSavedRicoForever,
  saveRicoForever,
} from "./components/RicoCompanionOverlay";

// Lazy-load all modals directly (bypassing eager Modals.tsx barrel) for fast cold paint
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
const FontSettingsModal = lazy(() =>
  import("./components/modals/FontSettingsModal").then((m) => ({
    default: m.FontSettingsModal,
  }))
);
const RemoteMachinesModal = lazy(() =>
  import("./components/modals/RemoteMachinesModal").then((m) => ({
    default: m.RemoteMachinesModal,
  }))
);

export function ToastLeadingIcon({ toast }: { toast: Pick<ToastMessage, "tone" | "tool"> }) {
  const [imgFailed, setImgFailed] = useState(false);
  const iconPath = getToolIconPath(toast.tool);

  useEffect(() => {
    setImgFailed(false);
  }, [iconPath]);

  if (iconPath && !imgFailed) {
    return (
      <img
        src={iconPath}
        alt={toast.tool ?? "Agent"}
        width={18}
        height={18}
        onError={() => setImgFailed(true)}
        draggable={false}
        data-testid="toast-brand-icon"
        className="h-[18px] w-[18px] shrink-0 rounded-[4px] object-contain"
      />
    );
  }

  if (toast.tone === "error") {
    return (
      <AlertCircle
        className="h-4 w-4 shrink-0"
        style={{ color: "var(--gato-error)" }}
      />
    );
  }
  if (toast.tone === "success") {
    return (
      <CheckCircle2
        className="h-4 w-4 shrink-0"
        style={{ color: "var(--gato-running)" }}
      />
    );
  }
  return (
    <Info
      className="h-4 w-4 shrink-0"
      style={{ color: "var(--gato-accent)" }}
    />
  );
}

const EMPTY_PORTS: number[] = [];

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
    remoteMachines,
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
    connectRemoteMachine,
    disconnectRemoteMachine,
    removeRemoteMachine,
    setRemoteMachineAutoConnect,
    syncRemoteMachines,
    startSession,
    stopSession,
    renameSession,
    archiveSession,
    snoozeSession,
    toggleUnread,
    pinSession,
    setSessionColor,
    forkingSessionId,
    forkSession,
    trashSession,
    restoreSession,
    deleteSession,
    openExternal,
    setThemePreview,
    sendSessionInput,
  } = useGatoStore();

  const isMac = platform === "macos";

  // Hydrate persisted workspace layout & per-session stage state once on boot
  const initialWorkspaceRef = useRef<WorkspaceState | null>(null);
  if (initialWorkspaceRef.current === null) {
    initialWorkspaceRef.current = loadWorkspaceState();
  }
  const initialView = getSessionViewState(
    initialWorkspaceRef.current,
    selectedSessionId
  );

  // Resizable & collapsible sidebar state (global layout)
  const [sidebarWidth, setSidebarWidth] = useState<number>(
    () => initialWorkspaceRef.current!.layout.sidebarWidth
  );
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(
    () => initialWorkspaceRef.current!.layout.sidebarCollapsed
  );
  const [resizingSidebar, setResizingSidebar] = useState(false);

  // Per-session stage tab, split pane, ratio, file preview & localhost URL state
  const [activeTab, setActiveTabState] = useState<StageTab>(
    () => initialView.primaryTab
  );
  const [splitOpen, setSplitOpenState] = useState<boolean>(
    () => initialView.splitOpen
  );
  const [rightTab, setRightTabState] = useState<SplitRightTab>(
    () => initialView.secondaryTab
  );
  const [splitRatio, setSplitRatioState] = useState<number>(
    () => initialView.splitRatio
  );
  const [selectedFilePath, setSelectedFilePathState] = useState<string | null>(
    () => initialView.previewFilePath
  );
  const [localhostUrl, setLocalhostUrlState] = useState<string | null>(
    () => initialView.localhostUrl
  );

  // Modals & Drawers state
  const [newSessionOpen, setNewSessionOpen] = useState(false);
  const [newSessionRemote, setNewSessionRemote] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [quickFileOpen, setQuickFileOpen] = useState(false);
  const [chatOpen, setChatOpenState] = useState<boolean>(
    () => initialWorkspaceRef.current!.layout.chatDrawerOpen
  );
  const [chatDrawerWide, setChatDrawerWideState] = useState<boolean>(
    () => initialWorkspaceRef.current!.layout.chatDrawerWide ?? false
  );
  const userEditedLayoutRef = useRef(false);
  const userEditedStageRef = useRef(false);
  const [askAgentSession, setAskAgentSession] = useState<GatoSession | null>(
    null
  );
  const [renameSessionTarget, setRenameSessionTarget] =
    useState<GatoSession | null>(null);
  const [contextSessionTarget, setContextSessionTarget] =
    useState<GatoSession | null>(null);
  const [fontSettingsOpen, setFontSettingsOpen] = useState(false);
  const [remoteMachinesOpen, setRemoteMachinesOpen] = useState(false);

  const dragStartRef = useRef<{ x: number; width: number } | null>(null);
  const latestSidebarWidthRef = useRef<number>(sidebarWidth);
  latestSidebarWidthRef.current = sidebarWidth;

  // Refs for stable callbacks & global keydown listener (no teardown/re-bind churn)
  const splitOpenRef = useRef(splitOpen);
  splitOpenRef.current = splitOpen;
  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;
  const rightTabRef = useRef(rightTab);
  rightTabRef.current = rightTab;
  const selectedSessionRef = useRef<GatoSession | null>(selectedSession);
  selectedSessionRef.current = selectedSession;
  const selectedSessionIdRef = useRef<string | null>(selectedSessionId);
  selectedSessionIdRef.current = selectedSessionId;
  const lastAppliedSessionIdRef = useRef<string | null>(selectedSessionId);
  const sidebarCollapsedRef = useRef(sidebarCollapsed);
  sidebarCollapsedRef.current = sidebarCollapsed;
  const profileSessionsRef = useRef<GatoSession[]>(profileSessions);
  profileSessionsRef.current = profileSessions;
  const chatOpenRef = useRef(chatOpen);
  chatOpenRef.current = chatOpen;
  const blockingModalOpenRef = useRef(false);
  blockingModalOpenRef.current =
    newSessionOpen ||
    paletteOpen ||
    quickFileOpen ||
    askAgentSession !== null ||
    renameSessionTarget !== null ||
    contextSessionTarget !== null ||
    fontSettingsOpen ||
    remoteMachinesOpen;
  const anyModalOpenRef = useRef(false);
  anyModalOpenRef.current = blockingModalOpenRef.current || chatOpen;

  const handleFocusPrimaryPane = useCallback(() => {
    focusGatoPane("primary", selectedSessionIdRef.current);
  }, []);

  const commitSessionView = useCallback(
    (targetSessionId: string | null, patch: SessionViewPatch) => {
      if (!targetSessionId) return;
      userEditedStageRef.current = true;
      patchSessionViewState(targetSessionId, patch);
    },
    []
  );

  const setActiveTab = useCallback(
    (nextOrUpdater: StageTab | ((prev: StageTab) => StageTab)) => {
      setActiveTabState((prev) => {
        const next =
          typeof nextOrUpdater === "function"
            ? nextOrUpdater(prev)
            : nextOrUpdater;
        if (next !== prev) {
          commitSessionView(selectedSessionIdRef.current, { primaryTab: next });
        }
        return next;
      });
    },
    [commitSessionView]
  );

  const setRightTab = useCallback(
    (next: SplitRightTab) => {
      setRightTabState(next);
      commitSessionView(selectedSessionIdRef.current, { secondaryTab: next });
    },
    [commitSessionView]
  );

  const setSplitRatio = useCallback(
    (ratio: number) => {
      setSplitRatioState(ratio);
      commitSessionView(selectedSessionIdRef.current, { splitRatio: ratio });
    },
    [commitSessionView]
  );

  const setSelectedFilePath = useCallback(
    (path: string | null) => {
      setSelectedFilePathState(path);
      commitSessionView(selectedSessionIdRef.current, {
        previewFilePath: path,
      });
    },
    [commitSessionView]
  );

  const setLocalhostUrl = useCallback(
    (url: string | null) => {
      setLocalhostUrlState(url);
      commitSessionView(selectedSessionIdRef.current, { localhostUrl: url });
    },
    [commitSessionView]
  );

  const setChatOpen = useCallback(
    (nextOrUpdater: boolean | ((prev: boolean) => boolean)) => {
      setChatOpenState((prev) => {
        const next =
          typeof nextOrUpdater === "function"
            ? nextOrUpdater(prev)
            : nextOrUpdater;
        if (next !== prev) {
          userEditedLayoutRef.current = true;
          patchGlobalLayout({ chatDrawerOpen: next });
        }
        return next;
      });
    },
    []
  );

  const setChatDrawerWide = useCallback((next: boolean) => {
    userEditedLayoutRef.current = true;
    setChatDrawerWideState(next);
    patchGlobalLayout({ chatDrawerWide: next });
  }, []);

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      userEditedLayoutRef.current = true;
      patchGlobalLayout({ sidebarCollapsed: next });
      return next;
    });
  }, []);

  const handleToggleSplit = useCallback(() => {
    setSplitOpenState((prev) => {
      const next = !prev;
      const patch: SessionViewPatch = { splitOpen: next };
      if (next) {
        if (activeTabRef.current !== "chat") {
          setRightTabState(activeTabRef.current);
          setActiveTabState("chat");
          patch.secondaryTab = activeTabRef.current;
          patch.primaryTab = "chat";
        } else if (rightTabRef.current === "chat") {
          setRightTabState("agent");
          patch.secondaryTab = "agent";
        }
      }
      commitSessionView(selectedSessionIdRef.current, patch);
      return next;
    });
  }, [commitSessionView]);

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
      userEditedLayoutRef.current = true;
      patchGlobalLayout({ sidebarWidth: latestSidebarWidthRef.current });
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

  // Re-sync global layout & active stage view once if cold-boot disk mirror
  // hydrated fresher state than empty/stale localStorage.
  const initialResumeStateJson = bootstrapInfo?.initial_resume_state ?? null;
  useEffect(() => {
    if (!initialResumeStateJson) return;
    if (!userEditedLayoutRef.current) {
      const layout = getGlobalLayoutState();
      setSidebarWidth(layout.sidebarWidth);
      setSidebarCollapsed(layout.sidebarCollapsed);
      setChatOpenState(layout.chatDrawerOpen);
      setChatDrawerWideState(Boolean(layout.chatDrawerWide));
    }
    const activeId = selectedSessionIdRef.current;
    if (activeId && !userEditedStageRef.current) {
      const view = getSessionViewState(activeId);
      setActiveTabState(view.primaryTab);
      setRightTabState(view.secondaryTab);
      setSplitOpenState(view.splitOpen);
      setSplitRatioState(view.splitRatio);
      setSelectedFilePathState(view.previewFilePath);
      setLocalhostUrlState(view.localhostUrl);
    }
  }, [initialResumeStateJson]);

  // Ensure any debounced pane resume state flushes on App unmount
  useEffect(() => {
    return () => {
      flushWorkspaceState({ includeDisk: true });
    };
  }, []);

  // Restore exact per-session stage state when switching sessions
  useEffect(() => {
    if (selectedSessionId === lastAppliedSessionIdRef.current) return;
    lastAppliedSessionIdRef.current = selectedSessionId;

    if (!selectedSessionId) {
      setSelectedFilePathState(null);
      setLocalhostUrlState(null);
      return;
    }

    const view = getSessionViewState(selectedSessionId);
    setActiveTabState(view.primaryTab);
    setRightTabState(view.secondaryTab);
    setSplitOpenState(view.splitOpen);
    setSplitRatioState(view.splitRatio);
    setSelectedFilePathState(view.previewFilePath);
    setLocalhostUrlState(view.localhostUrl);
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
      commitSessionView(target.id, { primaryTab: "chat" });
      setActiveTabState("chat");
    }
  }, [commitSessionView, jumpToNextAttention]);

  const handleOpenStageTab = useCallback(
    (tab: StageTab) => {
      if (tab === "chat") {
        if (
          splitOpenRef.current &&
          activeTabRef.current === "agent" &&
          rightTabRef.current !== "chat"
        ) {
          setActiveTab("chat");
        } else {
          if (splitOpenRef.current) {
            setSplitOpenState(false);
          }
          setActiveTabState("chat");
          commitSessionView(selectedSessionIdRef.current, {
            splitOpen: false,
            primaryTab: "chat",
          });
        }
        return;
      }
      if (splitOpenRef.current) {
        if (activeTabRef.current === tab) {
          setSplitOpenState(false);
          commitSessionView(selectedSessionIdRef.current, { splitOpen: false });
        } else {
          setRightTab(tab);
        }
      } else {
        setActiveTab(tab);
      }
    },
    [commitSessionView, setActiveTab, setRightTab]
  );

  const handleOpenSplitTab = useCallback(
    (tab: SplitRightTab) => {
      const primary: StageTab = tab === "chat" ? "agent" : "chat";
      setRightTabState(tab);
      setSplitOpenState(true);
      setActiveTabState(primary);
      commitSessionView(selectedSessionIdRef.current, {
        primaryTab: primary,
        secondaryTab: tab,
        splitOpen: true,
      });
    },
    [commitSessionView]
  );

  const handleToggleRawTerminal = useCallback(() => {
    if (!selectedSessionRef.current) return;
    if (splitOpenRef.current) {
      if (activeTabRef.current === "agent") {
        if (rightTabRef.current === "chat") {
          setSplitOpenState(false);
          setActiveTabState("chat");
          commitSessionView(selectedSessionIdRef.current, {
            splitOpen: false,
            primaryTab: "chat",
          });
        } else {
          setActiveTab("chat");
        }
      } else if (rightTabRef.current === "agent") {
        setSplitOpenState(false);
        commitSessionView(selectedSessionIdRef.current, { splitOpen: false });
      } else {
        setRightTab("agent");
      }
    } else {
      setActiveTab((cur) => (cur === "agent" ? "chat" : "agent"));
    }
  }, [commitSessionView, setActiveTab, setRightTab]);

  const handleOpenLazygit = useCallback(
    (session: GatoSession) => {
      const targetView = getSessionViewState(session.id);
      if (targetView.splitOpen) {
        commitSessionView(session.id, { secondaryTab: "lazygit" });
        if (selectedSessionIdRef.current === session.id) {
          setRightTabState("lazygit");
        }
      } else {
        commitSessionView(session.id, { primaryTab: "lazygit" });
        if (selectedSessionIdRef.current === session.id) {
          setActiveTabState("lazygit");
        }
      }
      selectSession(session.id);
    },
    [commitSessionView, selectSession]
  );

  const handleToggleLazygit = useCallback(() => {
    const sess = selectedSessionRef.current;
    if (!sess) return;

    if (splitOpenRef.current && rightTabRef.current === "lazygit") {
      setSplitOpenState(false);
      if (activeTabRef.current === "lazygit") {
        setActiveTabState("chat");
        commitSessionView(sess.id, { splitOpen: false, primaryTab: "chat" });
      } else {
        commitSessionView(sess.id, { splitOpen: false });
      }
      return;
    }
    if (!splitOpenRef.current && activeTabRef.current === "lazygit") {
      setActiveTab("chat");
      return;
    }

    if (sess.ssh_host && !sess.remote_machine_host) {
      notify(
        "Lazygit is only available for local or synced remote Gato sessions",
        "info",
        sess.tool
      );
      return;
    }

    if (splitOpenRef.current) {
      setRightTab("lazygit");
    } else if (
      activeTabRef.current === "chat" ||
      activeTabRef.current === "agent"
    ) {
      setRightTabState("lazygit");
      setSplitOpenState(true);
      commitSessionView(sess.id, {
        splitOpen: true,
        secondaryTab: "lazygit",
      });
    } else {
      setRightTabState("lazygit");
      setSplitOpenState(true);
      setActiveTabState("chat");
      commitSessionView(sess.id, {
        primaryTab: "chat",
        secondaryTab: "lazygit",
        splitOpen: true,
      });
    }
  }, [commitSessionView, notify, setActiveTab, setRightTab]);

  const handleOpenFileInSplit = useCallback(
    (path: string) => {
      setSelectedFilePathState(path);
      setRightTabState("files");
      setSplitOpenState(true);
      setActiveTabState("chat");
      commitSessionView(selectedSessionIdRef.current, {
        primaryTab: "chat",
        secondaryTab: "files",
        splitOpen: true,
        previewFilePath: path,
      });
    },
    [commitSessionView]
  );

  const handleMentionFileInAgent = useCallback(
    (path: string) => {
      const target = selectedSessionRef.current;
      if (!target) return;
      void sendSessionInput(target.id, `@${path} `, true);
      notify(`Inserted @${path} into ${target.title}`, "success", target.tool);
    },
    [notify, sendSessionInput]
  );

  const handleSessionsCreated = useCallback(
    (created: GatoSession[]) => {
      setNewSessionOpen(false);
      if (created.length > 0) {
        commitSessionView(created[0].id, { primaryTab: "chat" });
        selectSession(created[0].id);
        setActiveTabState("chat");
      }
      void refreshSessions();
      void refreshSshHosts();
    },
    [commitSessionView, refreshSessions, refreshSshHosts, selectSession]
  );

  // Stable void-returning wrappers so memo(WorkspaceSidebar) & memo(MainStage) never invalidate
  const [ricoForever, setRicoForever] = useState<boolean>(() => loadSavedRicoForever());
  const [ricoForeverPulse, setRicoForeverPulse] = useState(0);
  const handleRicoForever = useCallback(() => {
    setRicoForever(true);
    setRicoForeverPulse((prev) => prev + 1);
    saveRicoForever(true);
  }, []);
  const handleRicoHome = useCallback(() => {
    setRicoForever(false);
    saveRicoForever(false);
  }, []);

  const handleOpenChat = useCallback(() => setChatOpen(true), [setChatOpen]);
  const handleOpenQuickFile = useCallback(() => setQuickFileOpen(true), []);
  const handleOpenCommandPalette = useCallback(() => setPaletteOpen(true), []);
  const handleOpenFontSettings = useCallback(() => setFontSettingsOpen(true), []);
  const handleOpenRemoteMachines = useCallback(() => {
    setRemoteMachinesOpen(true);
  }, []);
  const handleCloseRemoteMachines = useCallback(() => {
    setRemoteMachinesOpen(false);
  }, []);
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
      void forkSession(id).then((forked) => {
        if (forked) {
          commitSessionView(forked.id, { primaryTab: "chat", splitOpen: false });
          setSplitOpenState(false);
          setActiveTabState("chat");
        }
      });
    },
    [commitSessionView, forkSession]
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
      // Vim-style pane & session navigation (`Ctrl+H/J/K/L` on macOS;
      // `Ctrl+H/J/L` + `Alt+H/J/K/L` on Linux/Windows) works globally across
      // Sidebar, Primary Agent/Chat, and Split panes whenever no modal is open.
      // Exception on Linux/Windows: if the user actively highlighted text inside
      // a chat thread and pressed `Ctrl+L`, yield to Chat's Antigravity Quote shortcut.
      const vimAction = classifyVimNavShortcut(e, isMac);
      const yieldCtrlLToChatQuote =
        !isMac &&
        vimAction === "focus-right" &&
        e.ctrlKey &&
        !e.altKey &&
        (() => {
          const sel = window.getSelection?.();
          if (!sel || sel.isCollapsed || !sel.toString().trim()) return false;
          const anchorEl =
            sel.anchorNode?.nodeType === 1
              ? (sel.anchorNode as Element)
              : sel.anchorNode?.parentElement;
          return Boolean(anchorEl?.closest?.('[data-gato-chat-thread="true"]'));
        })();
      if (vimAction && !yieldCtrlLToChatQuote && !anyModalOpenRef.current) {
        e.preventDefault();
        e.stopPropagation();

        const currentPane = getActiveFocusPane(
          document.activeElement,
          Boolean(selectedSessionIdRef.current)
        );

        if (vimAction === "focus-left") {
          // If inside the sidebar filter input, Ctrl+H returns focus to the session list
          if (currentPane === "sidebar" && isEditableElement(document.activeElement)) {
            (document.activeElement as HTMLElement).blur();
            focusGatoPane("sidebar", selectedSessionIdRef.current);
            return;
          }
          const target = resolveHorizontalTarget(
            currentPane,
            "left",
            splitOpenRef.current
          );
          if (target === "sidebar" && sidebarCollapsedRef.current) {
            userEditedLayoutRef.current = true;
            setSidebarCollapsed(false);
            patchGlobalLayout({ sidebarCollapsed: false });
            window.requestAnimationFrame(() => {
              focusGatoPane("sidebar", selectedSessionIdRef.current);
            });
          } else {
            focusGatoPane(target, selectedSessionIdRef.current);
          }
          return;
        }

        if (vimAction === "focus-right") {
          const target = resolveHorizontalTarget(
            currentPane,
            "right",
            splitOpenRef.current
          );
          focusGatoPane(target, selectedSessionIdRef.current);
          return;
        }

        // Ctrl+J (next) / Ctrl+K (prev): step through visible sessions in sidebar order
        const orderedIds = getOrderedSidebarSessionIds(profileSessionsRef.current);
        const delta: 1 | -1 = vimAction === "next-session" ? 1 : -1;
        const nextId = stepSessionId(
          orderedIds,
          selectedSessionIdRef.current,
          delta
        );
        if (nextId) {
          if (nextId !== selectedSessionIdRef.current) {
            handleSelectSession(nextId);
          }
          window.requestAnimationFrame(() => {
            focusGatoPane(currentPane, nextId);
          });
        }
        return;
      }

      // Global `Ctrl+G` opens/toggles Lazygit alongside the active dialogue on both
      // macOS and Linux/Windows (works inside Chat, Agent Chat Drawer, Sidebar, and Terminal).
      if (
        !e.isComposing &&
        e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === "g" &&
        !blockingModalOpenRef.current
      ) {
        e.preventDefault();
        e.stopPropagation();
        const sess = selectedSessionRef.current;
        if (!sess) return;
        const canToggleLazygit =
          !sess.ssh_host ||
          Boolean(sess.remote_machine_host) ||
          (splitOpenRef.current && rightTabRef.current === "lazygit") ||
          (!splitOpenRef.current && activeTabRef.current === "lazygit");
        if (chatOpenRef.current && canToggleLazygit) {
          setChatOpen(false);
        }
        handleToggleLazygit();
        return;
      }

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
      if (key === "1" && !e.shiftKey) {
        e.preventDefault();
        if (selectedSessionRef.current) {
          if (splitOpenRef.current) {
            setSplitOpenState(false);
          }
          setActiveTabState("chat");
          commitSessionView(selectedSessionIdRef.current, {
            splitOpen: false,
            primaryTab: "chat",
          });
        }
        return;
      }
      if ((key === "2" && !e.shiftKey) || (key === "t" && e.shiftKey)) {
        e.preventDefault();
        handleToggleRawTerminal();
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
        return;
      }
      if (key === "," && !e.shiftKey) {
        e.preventDefault();
        setFontSettingsOpen((v) => !v);
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [
    commitSessionView,
    handleJumpToNextAttention,
    handleSelectSession,
    handleToggleLazygit,
    handleToggleRawTerminal,
    handleToggleSplit,
    isMac,
    openNewSession,
    setChatOpen,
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
      className={`relative flex h-screen w-screen overflow-hidden bg-[var(--gato-bg)] text-[var(--gato-text)] ${
        resizingSidebar ? "cursor-col-resize select-none" : ""
      }`}
    >
      {/* Resizable Solid Workspace Sidebar */}
      {!sidebarCollapsed && (
        <div
          data-gato-pane="sidebar"
          tabIndex={-1}
          className="relative flex h-full shrink-0 outline-none"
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
            onFocusPrimaryPane={handleFocusPrimaryPane}
            onOpenNewSession={openNewSession}
            remoteMachines={remoteMachines}
            onOpenRemoteMachines={handleOpenRemoteMachines}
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
            forkingSessionId={forkingSessionId}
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
              userEditedLayoutRef.current = true;
              setSidebarWidth(DEFAULT_SIDEBAR_WIDTH);
              patchGlobalLayout({ sidebarWidth: DEFAULT_SIDEBAR_WIDTH });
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

      {/* Main Stage Column (crisp opaque separator + solid stage fill) */}
      <div
        className={`relative flex min-w-0 flex-1 flex-col overflow-hidden ${
          sidebarCollapsed ? "" : "border-l border-[var(--glass-edge)]"
        }`}
        style={{ backgroundColor: "var(--gato-bg)" }}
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
            splitRatio={splitRatio}
            selectedFilePath={selectedFilePath}
            localhostUrl={localhostUrl}
            detectedPorts={activeDetectedPorts}
            sidebarCollapsed={sidebarCollapsed}
            isMac={isMac}
            forkingSessionId={forkingSessionId}
            onToggleSidebar={toggleSidebar}
            onPortDetected={recordDetectedPort}
            onChangeTab={setActiveTab}
            onToggleSplit={handleToggleSplit}
            onChangeRightTab={setRightTab}
            onChangeSplitRatio={setSplitRatio}
            onSelectFile={setSelectedFilePath}
            onChangeLocalhostUrl={setLocalhostUrl}
            onOpenChat={handleOpenChat}
            onOpenAskAgent={setAskAgentSession}
            onForkSession={handleForkSession}
            onOpenQuickFile={handleOpenQuickFile}
            onOpenCommandPalette={handleOpenCommandPalette}
            onOpenFontSettings={handleOpenFontSettings}
            onOpenRemoteMachines={handleOpenRemoteMachines}
            onOpenNewSession={openNewSession}
            onRefreshSessions={handleRefreshAll}
            onRicoForever={handleRicoForever}
            onRicoHome={handleRicoHome}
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
            isMac={isMac}
            forkingSessionId={forkingSessionId}
            onClose={() => setPaletteOpen(false)}
            onSelectSession={handleSelectSession}
            onSelectProfile={setSelectedProfile}
            onSelectTheme={(name, persist) => {
              void setThemePreview(name, persist ?? true);
            }}
            onOpenNewSession={openNewSession}
            onForkSession={handleForkSession}
            onJumpToNextAttention={handleJumpToNextAttention}
            onToggleSplit={handleToggleSplit}
            onOpenStageTab={handleOpenStageTab}
            onOpenSplitTab={handleOpenSplitTab}
            onToggleRawTerminal={handleToggleRawTerminal}
            onToggleLazygit={handleToggleLazygit}
            onOpenQuickFile={handleOpenQuickFile}
            onOpenChat={handleOpenChat}
            onOpenFontSettings={handleOpenFontSettings}
            onOpenRemoteMachines={handleOpenRemoteMachines}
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
            wideDrawer={chatDrawerWide}
            onWideDrawerChange={setChatDrawerWide}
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

      {fontSettingsOpen && (
        <Suspense fallback={null}>
          <FontSettingsModal
            open={fontSettingsOpen}
            isMac={isMac}
            onClose={() => setFontSettingsOpen(false)}
          />
        </Suspense>
      )}

      {remoteMachinesOpen && (
        <Suspense fallback={null}>
          <RemoteMachinesModal
            open={remoteMachinesOpen}
            machines={remoteMachines}
            sshHosts={sshHosts}
            onClose={handleCloseRemoteMachines}
            onConnect={connectRemoteMachine}
            onDisconnect={disconnectRemoteMachine}
            onRemove={removeRemoteMachine}
            onSetAutoConnect={setRemoteMachineAutoConnect}
            onSyncAll={syncRemoteMachines}
            onRefreshSshHosts={refreshSshHosts}
          />
        </Suspense>
      )}

      {/* `/gato-forever` Persistent Mouse-Tracking Rico Desktop Companion */}
      <RicoCompanionOverlay
        active={ricoForever}
        summonPulse={ricoForeverPulse}
      />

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
              <ToastLeadingIcon toast={toast} />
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
