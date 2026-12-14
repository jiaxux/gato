// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

const mockInvoke = vi.fn();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
  Channel: class MockChannel {
    onmessage: ((ev: unknown) => void) | null = null;
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    options: Record<string, unknown>;
    unicode = { activeVersion: "6" };
    cols = 100;
    rows = 30;
    buffer = { active: { baseY: 0, viewportY: 0 } };
    loadAddon = vi.fn();
    open = vi.fn();
    attachCustomKeyEventHandler = vi.fn();
    onData = vi.fn();
    onScroll = vi.fn(() => ({ dispose: vi.fn() }));
    scrollToBottom = vi.fn();
    scrollToLine = vi.fn();
    writeln = vi.fn();
    write = vi.fn();
    reset = vi.fn();
    focus = vi.fn();
    refresh = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();
    constructor(opts?: Record<string, unknown>) {
      this.options = { ...(opts ?? {}) };
    }
  }
  return { Terminal: MockTerminal };
});

vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class MockFitAddon {
    fit = vi.fn();
  },
}));
vi.mock("@xterm/addon-web-links", () => ({
  WebLinksAddon: class MockWebLinksAddon {},
}));
vi.mock("@xterm/addon-unicode11", () => ({
  Unicode11Addon: class MockUnicode11Addon {},
}));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class MockWebglAddon {
    onContextLoss = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();
  },
}));

if (typeof globalThis.ResizeObserver === "undefined") {
  globalThis.ResizeObserver = class ResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

import { gatoIpc, type GatoSession } from "../../lib/ipc";
import {
  clearLocalSessionMetaOverridesForTests,
  GATO_NEW_SESSION_WITH_FILES_EVENT,
  GATO_RESET_TERMINAL_EVENT,
  hubIpc,
  shouldPlayNotificationSound,
  type GatoSessionWithMeta,
} from "../../lib/ipcHub";
import { DEFAULT_THEME } from "../../lib/theme";
import {
  clampBottomRatio,
  getSessionViewState,
  isSessionMuted,
  loadWorkspaceState,
  patchSessionViewState,
  resetWorkspaceStateCacheForTests,
  setSessionMuted,
  toggleSessionMuted,
} from "../../lib/workspaceState";
import { MainStage } from "../MainStage";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import { ShortcutsModal } from "../modals/ShortcutsModal";
import { ControlCenterModal } from "../modals/ControlCenterModal";
import App from "../../App";

function installMemoryStorage(): Storage {
  const map = new Map<string, string>();
  const storage: Storage = {
    get length() {
      return map.size;
    },
    clear() {
      map.clear();
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null;
    },
    key(index: number) {
      return Array.from(map.keys())[index] ?? null;
    },
    removeItem(key: string) {
      map.delete(key);
    },
    setItem(key: string, value: string) {
      map.set(key, String(value));
    },
  };
  Object.defineProperty(window, "localStorage", {
    value: storage,
    configurable: true,
    writable: true,
  });
  return storage;
}

function makeSession(overrides: Partial<GatoSessionWithMeta> = {}): GatoSessionWithMeta {
  return {
    id: "sess-hub-1",
    title: "layout-worker",
    project_path: "/tmp/gato",
    artifact_dir: "/tmp/gato/.artifacts",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-14T10:00:00Z",
    last_accessed_at: "2026-12-14T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/hub",
    main_repo_path: "/tmp/gato",
    base_branch: "main",
    base_branch_override: null,
    is_sandboxed: false,
    ssh_host: null,
    ssh_remote_tmux: false,
    scratch: false,
    favorited: false,
    color: null,
    urgent: false,
    pinned_at: null,
    archived_at: null,
    snoozed_until: null,
    trashed_at: null,
    unread: false,
    has_managed_worktree: true,
    has_cleanable_worktree: false,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: true,
    profile: "default",
    cleanup_defaults: {
      delete_worktree: false,
      delete_branch: false,
      delete_sandbox: false,
      delete_to_trash: true,
    },
    remote_owner: null,
    remote_owner_key: null,
    view: "terminal",
    acp_capable: false,
    acp_can_fork: false,
    acp_session_id: null,
    acp_agent: null,
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    ...overrides,
  };
}

describe("ipcHub contract, workspaceState docks/tabs/mute & notification sound rules", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockInvoke.mockResolvedValue({ ok: true });
    installMemoryStorage();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  it("invokes exact #13 Section B IPC command names and payloads", async () => {
    await hubIpc.getSettingsSchema();
    expect(mockInvoke).toHaveBeenLastCalledWith("get_settings_schema");

    await hubIpc.updateSetting("notifications.sound", "Glass");
    expect(mockInvoke).toHaveBeenLastCalledWith("update_setting", {
      key: "notifications.sound",
      value: "Glass",
    });

    await hubIpc.listMcpServers();
    expect(mockInvoke).toHaveBeenLastCalledWith("list_mcp_servers");

    await hubIpc.listSkills();
    expect(mockInvoke).toHaveBeenLastCalledWith("list_skills");

    await hubIpc.listPlugins();
    expect(mockInvoke).toHaveBeenLastCalledWith("list_plugins");

    await hubIpc.getFleetStatus();
    expect(mockInvoke).toHaveBeenLastCalledWith("get_fleet_status");

    await hubIpc.getCaffeinateStatus();
    expect(mockInvoke).toHaveBeenLastCalledWith("get_caffeinate_status");

    await hubIpc.setCaffeinateEnabled(true);
    expect(mockInvoke).toHaveBeenLastCalledWith("set_caffeinate_enabled", {
      enabled: true,
    });

    await hubIpc.listNotificationSounds();
    expect(mockInvoke).toHaveBeenLastCalledWith("list_notification_sounds");

    await hubIpc.playNotificationSound("Ping");
    expect(mockInvoke).toHaveBeenLastCalledWith("play_notification_sound", {
      sound: "Ping",
    });

    await hubIpc.setSessionCheckpointMeta("s1", {
      comment: "Ready for PR",
      workspaceStatus: "in-review",
    });
    expect(mockInvoke).toHaveBeenLastCalledWith("set_session_checkpoint_meta", {
      sessionId: "s1",
      comment: "Ready for PR",
      workspaceStatus: "in-review",
    });

    await hubIpc.hibernateSession("s1");
    expect(mockInvoke).toHaveBeenLastCalledWith("hibernate_session", {
      sessionId: "s1",
    });
  });

  it("persists bottom dock state, multi-terminal tabs, and per-session mute in workspaceState", () => {
    expect(clampBottomRatio(0.1)).toBe(0.3);
    expect(clampBottomRatio(0.95)).toBe(0.8);

    patchSessionViewState("s-multi", {
      splitOpen: true,
      secondaryTab: "diff",
      bottomOpen: true,
      bottomTab: "terminal",
      bottomRatio: 0.62,
      terminalTabs: [0, 1, 2],
      activeTerminalIndex: 2,
    });

    setSessionMuted("s-multi", true);
    expect(isSessionMuted("s-multi")).toBe(true);

    // Reload cleanly from localStorage
    resetWorkspaceStateCacheForTests();
    const reloaded = loadWorkspaceState();
    const view = getSessionViewState(reloaded, "s-multi");
    expect(view.bottomOpen).toBe(true);
    expect(view.bottomTab).toBe("terminal");
    expect(view.bottomRatio).toBe(0.62);
    expect(view.terminalTabs).toEqual([0, 1, 2]);
    expect(view.activeTerminalIndex).toBe(2);
    expect(isSessionMuted("s-multi")).toBe(true);

    expect(toggleSessionMuted("s-multi")).toBe(false);
    expect(isSessionMuted("s-multi")).toBe(false);
  });

  it("plays notification sounds only on unmuted Waiting/Idle/Error transitions", () => {
    const running = { status: "Running", swarmActive: false };
    const idleSession = makeSession({ status: "Idle", swarm_active: false });
    const waitingSession = makeSession({ status: "Waiting", swarm_active: false });
    const swarmIdleSession = makeSession({ status: "Idle", swarm_active: true });

    expect(
      shouldPlayNotificationSound(running, waitingSession, {
        muted: false,
        sound: "Glass",
      })
    ).toBe(true);
    expect(
      shouldPlayNotificationSound(running, idleSession, {
        muted: false,
        sound: "Glass",
      })
    ).toBe(true);
    expect(
      shouldPlayNotificationSound(running, idleSession, {
        muted: true,
        sound: "Glass",
      })
    ).toBe(false);
    expect(
      shouldPlayNotificationSound(running, idleSession, {
        muted: false,
        sound: "none",
      })
    ).toBe(false);
    expect(
      shouldPlayNotificationSound(running, swarmIdleSession, {
        muted: false,
        sound: "Glass",
      })
    ).toBe(false);
  });
});

describe("MainStage multi-terminal tabs, header polish, Diff/Lazygit & empty drop target", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockInvoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case "get_session_chat_timeline":
          return Promise.resolve({
            sessionId: "sess-hub-1",
            source: "empty",
            viewMode: "terminal",
            fingerprint: "fp-0",
            unchanged: false,
            items: [],
            canSendAcp: false,
            canCancel: false,
            agentRunning: false,
            artifactDir: null,
            transcriptPath: null,
          });
        case "get_session_diff":
          return Promise.resolve({
            branch: "feat/hub",
            base_branch: "main",
            files: [],
            raw_diff: "",
            stats: { files_changed: 0, insertions: 0, deletions: 0 },
          });
        case "list_session_dir":
          return Promise.resolve({ dir: "", entries: [] });
        case "list_session_files":
          return Promise.resolve({ files: [] });
        case "sync_lazygit_theme":
          return Promise.resolve({ path: "/tmp/lazygit-theme.yml" });
        default:
          return Promise.resolve({ ok: true });
      }
    });
    installMemoryStorage();
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
  });

  function baseStageProps() {
    return {
      session: makeSession() as GatoSession,
      hasPeerSessions: false,
      theme: DEFAULT_THEME,
      gitStatus: null,
      activeTab: "terminal" as const,
      splitOpen: false,
      rightTab: "diff" as const,
      selectedFilePath: null,
      detectedPorts: [] as number[],
      sidebarCollapsed: false,
      isMac: true,
      onToggleSidebar: vi.fn(),
      onPortDetected: vi.fn(),
      onChangeTab: vi.fn(),
      onToggleSplit: vi.fn(),
      onChangeRightTab: vi.fn(),
      onSelectFile: vi.fn(),
      onOpenChat: vi.fn(),
      onOpenAskAgent: vi.fn(),
      onOpenQuickFile: vi.fn(),
      onOpenCommandPalette: vi.fn(),
      onOpenNewSession: vi.fn(),
      onRefreshSessions: vi.fn(),
      onNotify: vi.fn(),
    };
  }

  it("supports multi-terminal tabs (+ / switch / close calling open_terminal & close_terminal with terminalIndex) and Reset Terminal event", async () => {
    const openTermSpy = vi
      .spyOn(gatoIpc, "openTerminal")
      .mockResolvedValue({ ok: true });
    const closeTermSpy = vi
      .spyOn(gatoIpc, "closeTerminal")
      .mockResolvedValue({ ok: true });
    const resetEvents: string[] = [];
    const onReset = (e: Event) => {
      resetEvents.push((e as CustomEvent<{ sessionId: string }>).detail.sessionId);
    };
    window.addEventListener(GATO_RESET_TERMINAL_EVENT, onReset);

    const view = render(<MainStage {...baseStageProps()} />);

    expect(view.container.querySelector('[data-terminal-tab="terminal:0"]')).not.toBeNull();
    expect(view.container.querySelector('[data-slot-key="sess-hub-1:terminal:0"]')).not.toBeNull();

    fireEvent.click(view.getByTestId("add-terminal-tab"));
    expect(openTermSpy).toHaveBeenCalledWith("sess-hub-1", 1);
    expect(view.container.querySelector('[data-terminal-tab="terminal:1"]')).not.toBeNull();
    expect(view.container.querySelector('[data-slot-key="sess-hub-1:terminal:1"]')).not.toBeNull();

    // Close Shell 2 -> invokes closeTerminal IPC & returns to Shell 1
    fireEvent.click(view.getByRole("button", { name: "Close Shell 2" }));
    expect(closeTermSpy).toHaveBeenCalledWith("sess-hub-1", 1);
    expect(view.container.querySelector('[data-terminal-tab="terminal:1"]')).toBeNull();

    // Reset terminal button dispatches `gato:reset-terminal`
    fireEvent.click(view.getByTestId("reset-terminal-btn"));
    expect(resetEvents).toEqual(["sess-hub-1"]);

    window.removeEventListener(GATO_RESET_TERMINAL_EVENT, onReset);
    openTermSpy.mockRestore();
    closeTermSpy.mockRestore();
  });

  it("declutters top-right bar (removes bottom dock, layout presets & duplicate settings), exposes ONE Folder Browser button, conditional Caffeinate pill, and profile-wide Peers toggle", async () => {
    const onToggleCaffeinate = vi.fn();
    const onOpenControlCenter = vi.fn();
    const onChangeTab = vi.fn();
    const onToggleSplit = vi.fn();
    const onChangeRightTab = vi.fn();
    const onOpenChat = vi.fn();

    const origInnerWidth = window.innerWidth;
    Object.defineProperty(window, "innerWidth", {
      value: 1280,
      configurable: true,
      writable: true,
    });

    try {
      const view = render(
        <MainStage
          {...baseStageProps()}
          activeTab="chat"
          onChangeTab={onChangeTab}
          onToggleSplit={onToggleSplit}
          onChangeRightTab={onChangeRightTab}
          onOpenChat={onOpenChat}
          chatOpen={false}
          peerChatUnreadCount={4}
          peerChatActive={true}
          peerChatActivePeers={3}
          caffeinateStatus={{ enabled: false, active: false }}
          onToggleCaffeinate={onToggleCaffeinate}
          onOpenControlCenter={onOpenControlCenter}
        />
      );

      // Removed controls are gone from active top bar
      expect(view.queryByTestId("toggle-bottom-dock")).toBeNull();
      expect(view.queryByTestId("layout-presets-btn")).toBeNull();
      expect(view.queryByTestId("bottom-dock-pane")).toBeNull();
      expect(view.queryByTestId("control-center-btn")).toBeNull();
      // Caffeinate pill is hidden when disabled
      expect(view.queryByTestId("caffeinate-toggle")).toBeNull();

      // ONE prominent Folder Browser button opens right split Files on wide viewports
      const folderBtn = view.getByTestId("workspace-folder-browser-btn");
      expect(folderBtn.getAttribute("aria-pressed")).toBe("false");
      fireEvent.click(folderBtn);
      expect(onToggleSplit).toHaveBeenCalledTimes(1);
      expect(onChangeRightTab).toHaveBeenCalledWith("files");

      // Clicking again while open in split closes cleanly back to Chat
      onToggleSplit.mockClear();
      onChangeRightTab.mockClear();
      view.rerender(
        <MainStage
          {...baseStageProps()}
          activeTab="chat"
          splitOpen={true}
          rightTab="files"
          onChangeTab={onChangeTab}
          onToggleSplit={onToggleSplit}
          onChangeRightTab={onChangeRightTab}
          onOpenChat={onOpenChat}
          chatOpen={true}
          peerChatUnreadCount={4}
          peerChatActive={true}
          caffeinateStatus={{ enabled: true, active: true }}
          onToggleCaffeinate={onToggleCaffeinate}
          onOpenControlCenter={onOpenControlCenter}
        />
      );
      expect(
        view.getByTestId("workspace-folder-browser-btn").getAttribute("aria-pressed")
      ).toBe("true");
      fireEvent.click(view.getByTestId("workspace-folder-browser-btn"));
      expect(onToggleSplit).toHaveBeenCalledTimes(1);

      // Caffeinate pill appears ONLY when enabled, and clicking toggles it
      fireEvent.click(view.getByTestId("caffeinate-toggle"));
      expect(onToggleCaffeinate).toHaveBeenCalledTimes(1);

      // Upgraded Peers button shows profile-wide unread count, live pulse, and active pressed state
      const peersBtn = view.getByTestId("peers-chat-toggle");
      expect(peersBtn.getAttribute("aria-pressed")).toBe("true");
      expect(view.getByTestId("peers-unread-badge").textContent).toBe("4");
      expect(view.getByTestId("peers-active-pulse")).toBeTruthy();
      fireEvent.click(peersBtn);
      expect(onOpenChat).toHaveBeenCalledTimes(1);

      // Control Center and Caffeinate toggle remain accessible in `⋯` More menu
      fireEvent.click(view.getByRole("button", { name: "More workspace tools" }));
      expect(view.getByTestId("menu-caffeinate-toggle")).toBeTruthy();
      fireEvent.click(view.getByRole("menuitem", { name: /Control Center/i }));
      expect(onOpenControlCenter).toHaveBeenCalledWith("settings");

      // On narrow viewport (< 900px), Folder Browser toggles full-stage Files <-> Chat
      Object.defineProperty(window, "innerWidth", {
        value: 760,
        configurable: true,
        writable: true,
      });
      onChangeTab.mockClear();
      onToggleSplit.mockClear();
      view.rerender(
        <MainStage
          {...baseStageProps()}
          activeTab="chat"
          splitOpen={false}
          onChangeTab={onChangeTab}
          onToggleSplit={onToggleSplit}
          onChangeRightTab={onChangeRightTab}
        />
      );
      fireEvent.click(view.getByTestId("workspace-folder-browser-btn"));
      expect(onToggleSplit).not.toHaveBeenCalled();
      expect(onChangeTab).toHaveBeenCalledWith("files");

      onChangeTab.mockClear();
      view.rerender(
        <MainStage
          {...baseStageProps()}
          activeTab="files"
          splitOpen={false}
          onChangeTab={onChangeTab}
          onToggleSplit={onToggleSplit}
          onChangeRightTab={onChangeRightTab}
        />
      );
      fireEvent.click(view.getByTestId("workspace-folder-browser-btn"));
      expect(onChangeTab).toHaveBeenCalledWith("chat");
    } finally {
      Object.defineProperty(window, "innerWidth", {
        value: origInnerWidth,
        configurable: true,
        writable: true,
      });
    }
  });

  it("wires Diff tab (primary & split) and legacy 'lazygit' tab alias to theme-matched embedded Lazygit (DiffStagePane)", async () => {
    const syncThemeSpy = vi
      .spyOn(gatoIpc, "syncLazygitTheme")
      .mockResolvedValue({ path: "/tmp/lazygit-theme.yml" });

    const view = render(
      <MainStage {...baseStageProps()} activeTab="diff" splitOpen={false} />
    );

    await waitFor(() => {
      expect(view.getByTestId("diff-stage-pane")).toBeTruthy();
    });
    expect(view.getByTestId("diff-stage-pane").getAttribute("data-diff-mode")).toBe(
      "lazygit"
    );

    // Switch to Patch mode via DiffStagePane switcher
    fireEvent.click(view.getByTestId("diff-stage-mode-patch"));
    expect(view.getByTestId("diff-stage-pane").getAttribute("data-diff-mode")).toBe(
      "patch"
    );

    // Legacy saved "lazygit" tab aliases cleanly onto DiffStagePane in lazygit mode
    view.rerender(
      <MainStage
        {...baseStageProps()}
        activeTab="chat"
        splitOpen={true}
        rightTab="lazygit"
      />
    );
    await waitFor(() => {
      expect(view.getByTestId("diff-stage-pane").getAttribute("data-diff-mode")).toBe(
        "lazygit"
      );
    });

    syncThemeSpy.mockRestore();
  });

  it("opens clicked chat file links inside FilePreviewPane for both synced remote and unmanaged SSH sessions (never local Finder)", async () => {
    const openExternalSpy = vi
      .spyOn(gatoIpc, "openExternal")
      .mockResolvedValue(undefined);
    mockInvoke.mockImplementation((cmd: string) => {
      if (cmd === "get_session_chat_timeline") {
        return Promise.resolve({
          sessionId: "sess-ssh-file",
          source: "jsonl",
          viewMode: "terminal",
          fingerprint: "fp-ssh-1",
          unchanged: false,
          items: [
            {
              id: "msg-1",
              role: "assistant",
              timestamp: "2026-12-14T10:05:00Z",
              markdown:
                "Updated [src/app.rs](src/app.rs) and [main.rs](~/repos/demo/src/main.rs) on the remote host.",
              toolCalls: [],
              attachments: [],
            },
          ],
          canSendAcp: false,
          canCancel: false,
          agentRunning: false,
          artifactDir: null,
          transcriptPath: null,
        });
      }
      return Promise.resolve({ ok: true });
    });

    const onSelectFile = vi.fn();
    const onChangeTab = vi.fn();
    const sshSession = makeSession({
      id: "sess-ssh-file",
      title: "ssh-worker",
      project_path: "~/repos/demo",
      ssh_host: "dev-box",
      remote_machine_host: null,
    });

    const view = render(
      <MainStage
        {...baseStageProps()}
        session={sshSession as GatoSession}
        activeTab="chat"
        splitOpen={false}
        onSelectFile={onSelectFile}
        onChangeTab={onChangeTab}
      />
    );

    const fileBtn = await view.findByRole("button", { name: /src\/app\.rs/i });
    fireEvent.click(fileBtn);

    expect(onSelectFile).toHaveBeenCalledWith("src/app.rs");
    expect(onChangeTab).toHaveBeenCalledWith("files");
    expect(openExternalSpy).not.toHaveBeenCalled();

    // Tilde in-project path strips project_path cleanly on remote/SSH sessions
    onSelectFile.mockClear();
    onChangeTab.mockClear();
    const tildeBtn = view.getByRole("button", { name: /main\.rs/i });
    fireEvent.click(tildeBtn);
    expect(onSelectFile).toHaveBeenCalledWith("src/main.rs");
    expect(onChangeTab).toHaveBeenCalledWith("files");
    expect(openExternalSpy).not.toHaveBeenCalled();

    openExternalSpy.mockRestore();
  });

  it("marks empty landing stage with data-drop-target='empty-stage', exposes Peers pill, and dispatches gato:new-session-with-files on drop", () => {
    const received: string[][] = [];
    const onDropEvt = (e: Event) => {
      received.push((e as CustomEvent<{ paths: string[] }>).detail.paths);
    };
    window.addEventListener(GATO_NEW_SESSION_WITH_FILES_EVENT, onDropEvt);

    const view = render(
      <MainStage
        {...baseStageProps()}
        session={null}
        peerChatUnreadCount={2}
        peerChatActive={true}
      />
    );
    expect(view.getByTestId("peers-chat-toggle")).toBeTruthy();
    expect(view.getByTestId("peers-unread-badge").textContent).toBe("2");
    expect(view.getByTestId("peers-active-pulse")).toBeTruthy();

    const dropZone = view.container.querySelector('[data-drop-target="empty-stage"]');
    expect(dropZone).not.toBeNull();
    expect(view.getByTestId("empty-stage-drop-hint").textContent).toContain(
      "Drop files anywhere to start a new session with them"
    );

    const fakeFile = new File(["hello"], "design.png", { type: "image/png" });
    Object.defineProperty(fakeFile, "path", { value: "/tmp/design.png" });
    fireEvent.drop(dropZone!, {
      dataTransfer: { files: [fakeFile] },
    });

    expect(received).toEqual([["/tmp/design.png"]]);
    window.removeEventListener(GATO_NEW_SESSION_WITH_FILES_EVENT, onDropEvt);
  });
});

describe("ShortcutsModal & ControlCenterModal", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    installMemoryStorage();
  });

  afterEach(() => {
    cleanup();
  });

  it("ShortcutsModal searches shortcuts interactively and closes on Escape", () => {
    const onClose = vi.fn();
    const view = render(
      <ShortcutsModal open={true} isMac={true} onClose={onClose} />
    );

    const search = view.getByLabelText("Search keyboard shortcuts");
    fireEvent.change(search, { target: { value: "Folder Browser" } });
    expect(view.getByText("Toggle Workspace Folder Browser")).toBeTruthy();
    expect(view.queryByText("Peer Agent Chat")).toBeNull();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("ControlCenterModal loads all 5 tabs (Settings + Sound Picker, MCP, Skills, Plugins, Fleet Ops) and handles offline fallback", async () => {
    mockInvoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case "get_settings_schema":
          return Promise.resolve([
            {
              section: "acp",
              field: "auto_approve",
              category: "Agent",
              label: "Auto Approve Tools",
              description: "Allow safe tool calls automatically",
              widget: { kind: "toggle" },
              default: false,
            },
          ]);
        case "list_notification_sounds":
          return Promise.resolve({
            sounds: ["Glass", "Ping", "Hero"],
            selected: "Glass",
          });
        case "update_setting":
        case "play_notification_sound":
          return Promise.resolve({ ok: true });
        case "list_mcp_servers":
          return Promise.resolve({
            agent: "claude",
            effective: [{ name: "github", transport: "stdio", provenance: "global" }],
            keptOnRemoval: [],
            conflicts: [{ name: "linear", agent: "claude" }],
            driftPaused: false,
          });
        case "list_skills":
          return Promise.resolve({
            skills: [
              {
                directory: "gato-chat",
                name: "Gato Chat",
                description: "Cross-session agent messaging",
                provenanceLabel: "aoe-managed",
                writable: true,
              },
            ],
            roots: ["~/.agents/skills"],
          });
        case "list_plugins":
          return Promise.resolve({
            plugins: [
              {
                id: "core.git",
                name: "Git Toolkit",
                version: "1.2.0",
                description: "Worktree & PR automation",
                enabled: true,
                validation: "builtin",
                capabilities: ["git.read"],
              },
            ],
            load_errors: [],
          });
        case "get_fleet_status":
          return Promise.resolve({
            sessions: 4,
            budget: { active_workers: 2, max_active_workers: 6, active_weight: 2 },
            conflicts: [
              {
                repository: "gato",
                path: "src/main.rs",
                session_ids: ["s1", "s2"],
                sessions: ["alpha", "beta"],
              },
            ],
            campaign: { total: 5, ready: 1, running: 2, completed: 2, failed: 0, blocked: 0 },
            trials: [{ id: "t1", title: "Rust parser bench", winner: "claude" }],
            attention: [],
            readiness: [{ session_id: "s1", title: "alpha", verdict: "ready" }],
          });
        default:
          return Promise.reject(new Error(`Unexpected command ${cmd}`));
      }
    });

    const onSelectedSoundChange = vi.fn();
    const view = render(
      <ControlCenterModal
        open={true}
        isMac={true}
        selectedSound="Glass"
        onSelectedSoundChange={onSelectedSoundChange}
        onClose={vi.fn()}
      />
    );

    // 1. Settings tab + Sound Picker
    await waitFor(() => {
      expect(view.getByText("Auto Approve Tools")).toBeTruthy();
    });
    fireEvent.click(view.getByRole("switch", { name: "Auto Approve Tools" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("update_setting", {
        key: "acp.auto_approve",
        value: true,
      });
    });

    fireEvent.change(view.getByTestId("notification-sound-select"), {
      target: { value: "Ping" },
    });
    expect(onSelectedSoundChange).toHaveBeenCalledWith("Ping");
    fireEvent.click(view.getByTestId("test-notification-sound-btn"));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("play_notification_sound", {
        sound: "Ping",
      });
    });

    // 2. MCP Servers tab
    fireEvent.click(view.getByTestId("control-center-tab-mcp"));
    await waitFor(() => {
      expect(view.getByText("github")).toBeTruthy();
      expect(view.getByText("linear")).toBeTruthy();
    });

    // 3. Skills tab
    fireEvent.click(view.getByTestId("control-center-tab-skills"));
    await waitFor(() => {
      expect(view.getByText("Gato Chat")).toBeTruthy();
    });

    // 4. Plugins tab
    fireEvent.click(view.getByTestId("control-center-tab-plugins"));
    await waitFor(() => {
      expect(view.getByText("Git Toolkit")).toBeTruthy();
    });

    // 5. Fleet Ops tab
    fireEvent.click(view.getByTestId("control-center-tab-fleet"));
    await waitFor(() => {
      expect(view.getByText("Budget Governor")).toBeTruthy();
      expect(view.getByText("src/main.rs")).toBeTruthy();
      expect(view.getByText("Rust parser bench")).toBeTruthy();
    });

    // Offline graceful degradation test
    mockInvoke.mockRejectedValueOnce(new Error("Connection refused"));
    fireEvent.click(view.getByRole("button", { name: "Refresh active tab" }));
    await waitFor(() => {
      expect(view.getByText("Fleet Operations unavailable")).toBeTruthy();
    });
  });
});

describe("WorkspaceSidebar checkpoints, hibernation badge & per-session mute", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockInvoke.mockResolvedValue({ ok: true });
    installMemoryStorage();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  it("renders checkpoint badges, saves inline edits via set_session_checkpoint_meta, hibernates via context menu, and toggles mute bell", async () => {
    const s1 = makeSession({
      id: "s-check-1",
      title: "pr-branch",
      status: "Idle",
      workspace_status: "in-review",
      comment: "Waiting on CI",
      hibernated: false,
    });
    const s2 = makeSession({
      id: "s-sleep-2",
      title: "sleeping-agent",
      status: "Idle",
      hibernated: true,
    });

    const onSelectSession = vi.fn();
    const view = render(
      <WorkspaceSidebar
        sessions={[s1, s2]}
        workspaceOrdering={[]}
        profiles={[]}
        selectedProfile="all"
        onSelectProfile={vi.fn()}
        selectedSessionId="s-check-1"
        onSelectSession={onSelectSession}
        runningSinceById={{}}
        gitStatusBySessionId={{}}
        isMac={true}
        daemonRunning={true}
        isTauri={true}
        defaultSnoozeMinutes={60}
        deleteToTrash={true}
        configLoaded={true}
        initialInactiveCollapsed={true}
        initialArchivedCollapsed={true}
        onToggleSidebar={vi.fn()}
        onOpenNewSession={vi.fn()}
        onOpenRename={vi.fn()}
        onOpenAskAgent={vi.fn()}
        onOpenChatDrawer={vi.fn()}
        onOpenContext={vi.fn()}
        onOpenLazygit={vi.fn()}
        onStartSession={vi.fn()}
        onStopSession={vi.fn()}
        onArchiveSession={vi.fn()}
        onSnoozeSession={vi.fn()}
        onToggleUnread={vi.fn()}
        onPinSession={vi.fn()}
        onSetSessionColor={vi.fn()}
        onForkSession={vi.fn()}
        onTrashSession={vi.fn()}
        onRestoreSession={vi.fn()}
        onDeleteSession={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );

    // Status pill & comment badge visible
    expect(view.getByTestId("session-status-badge-s-check-1").textContent).toBe(
      "in-review"
    );
    expect(view.getByTestId("session-comment-s-check-1").textContent).toBe(
      "Waiting on CI"
    );
    // Hibernated badge visible on s2
    expect(view.getByTestId("session-hibernated-badge-s-sleep-2")).toBeTruthy();

    // Per-session mute toggle works without selecting the card
    const muteBtn = view.getByTestId("session-mute-toggle-s-check-1");
    expect(isSessionMuted("s-check-1")).toBe(false);
    fireEvent.click(muteBtn);
    expect(isSessionMuted("s-check-1")).toBe(true);
    expect(onSelectSession).not.toHaveBeenCalled();

    // Inline checkpoint meta edit popover
    fireEvent.click(view.getByTestId("session-status-badge-s-check-1"));
    expect(view.getByTestId("checkpoint-meta-popover")).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: "Ready" }));
    fireEvent.change(view.getByLabelText("Worktree checkpoint note"), {
      target: { value: "All checks green" },
    });
    await act(async () => {
      fireEvent.click(view.getByTestId("save-checkpoint-meta-btn"));
    });

    expect(mockInvoke).toHaveBeenCalledWith("set_session_checkpoint_meta", {
      sessionId: "s-check-1",
      comment: "All checks green",
      workspaceStatus: "ready",
    });
    expect(view.getByTestId("session-status-badge-s-check-1").textContent).toBe(
      "ready"
    );
    expect(view.getByTestId("session-comment-s-check-1").textContent).toBe(
      "All checks green"
    );

    // Right-click menu -> Session ▸ "Hibernate (Free RAM)" calls `hibernate_session`
    const card1 = view.container.querySelector('[data-session-id="s-check-1"]')!;
    fireEvent.contextMenu(card1);
    fireEvent.click(view.getByRole("menuitem", { name: "Session" }));
    await act(async () => {
      fireEvent.click(
        view.getByRole("menuitem", { name: "Hibernate (Free RAM)" })
      );
    });
    expect(mockInvoke).toHaveBeenCalledWith("hibernate_session", {
      sessionId: "s-check-1",
    });
    expect(view.getByTestId("session-hibernated-badge-s-check-1")).toBeTruthy();
  });
});

describe("App global shortcuts (? / Cmd+, / Cmd+Shift+J) & gato:new-session-with-files", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockInvoke.mockResolvedValue({ ok: true });
    installMemoryStorage();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
  });

  it("opens ShortcutsModal on `?` (not inside input), ControlCenterModal on Cmd+,, Activity Jump on Cmd+Shift+J, and NewSessionModal on gato:new-session-with-files", async () => {
    Object.defineProperty(navigator, "platform", {
      value: "MacIntel",
      configurable: true,
    });
    const view = render(<App />);

    // Typing `?` inside an input does NOT open ShortcutsModal
    const filterInput = view.getByPlaceholderText("Filter sessions…");
    filterInput.focus();
    fireEvent.keyDown(filterInput, { key: "?" });
    expect(view.queryByTestId("shortcuts-modal")).toBeNull();
    filterInput.blur();

    // Pressing `?` outside inputs opens ShortcutsModal
    fireEvent.keyDown(window, { key: "?" });
    await waitFor(() => {
      expect(view.getByTestId("shortcuts-modal")).toBeTruthy();
    });
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(view.queryByTestId("shortcuts-modal")).toBeNull();
    });

    // Pressing Cmd+, opens ControlCenterModal
    fireEvent.keyDown(window, { key: ",", code: "Comma", metaKey: true });
    await waitFor(() => {
      expect(view.getByTestId("control-center-modal")).toBeTruthy();
    });
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(view.queryByTestId("control-center-modal")).toBeNull();
    });

    // Pressing Cmd+Shift+J opens Activity Jump overlay
    fireEvent.keyDown(window, { key: "J", metaKey: true, shiftKey: true });
    expect(view.getByTestId("activity-jump-modal")).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(view.queryByTestId("activity-jump-modal")).toBeNull();

    // Dispatching `gato:new-session-with-files` opens NewSessionModal
    act(() => {
      window.dispatchEvent(
        new CustomEvent(GATO_NEW_SESSION_WITH_FILES_EVENT, {
          detail: { paths: ["/tmp/spec.md"] },
        })
      );
    });
    await waitFor(() => {
      expect(view.getByText(/Opening New Session with 1 dropped file/i)).toBeTruthy();
    });
  });

  it("mounts AgentChatDrawer natively docked (no modal scrim) inside App flex shell on Cmd+Y and toggles cleanly", async () => {
    Object.defineProperty(navigator, "platform", {
      value: "MacIntel",
      configurable: true,
    });
    const listPeersSpy = vi
      .spyOn(gatoIpc, "listChatPeers")
      .mockResolvedValue({ profile: "default", peers: [] });
    const listMsgsSpy = vi
      .spyOn(gatoIpc, "listChatMessages")
      .mockResolvedValue({ profile: "default", messages: [], latest_seq: 0 });

    const view = render(<App />);

    expect(view.queryByTestId("agent-chat-drawer")).toBeNull();

    // Open native docked Agent Slack via Cmd+Y
    fireEvent.keyDown(window, { key: "y", metaKey: true });
    await waitFor(() => {
      expect(view.getByTestId("agent-chat-drawer")).toBeTruthy();
    });

    const drawer = view.getByTestId("agent-chat-drawer");
    expect(drawer.getAttribute("data-docked")).toBe("true");
    expect(drawer.getAttribute("role")).toBe("region");
    expect(drawer.getAttribute("aria-modal")).toBeNull();
    expect(view.getByTestId("peers-chat-toggle").getAttribute("aria-pressed")).toBe(
      "true"
    );

    // Toggle closed cleanly via top-right Peers pill
    fireEvent.click(view.getByTestId("peers-chat-toggle"));
    await waitFor(() => {
      expect(view.queryByTestId("agent-chat-drawer")).toBeNull();
    });

    listPeersSpy.mockRestore();
    listMsgsSpy.mockRestore();
  });
});
