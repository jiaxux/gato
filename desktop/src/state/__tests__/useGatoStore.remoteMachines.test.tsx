// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";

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

import { remoteMachinesEqual, useGatoStore } from "../useGatoStore";
import {
  gatoIpc,
  type AppBootstrapInfo,
  type GatoSession,
  type RemoteMachineStatus,
} from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";
import { CommandPalette } from "../../components/modals/CommandPalette";
import { MainStage } from "../../components/MainStage";

function makeBootstrap(): AppBootstrapInfo {
  return {
    app_dir: "/Users/dev/.gato",
    platform: "macos",
    daemon_url: null,
    daemon_running: true,
    daemon_error: null,
    gato_binary: "/Users/dev/.local/bin/gato",
    default_profile: "main",
    tmux_socket: null,
    mux_backend: "native",
    mux_socket: "/Users/dev/.gato/mux.sock",
    mux_vt_engine: "vt100",
    mux_daemon_running: true,
    tmux_available: true,
    active_theme: DEFAULT_THEME,
    available_themes: [],
    config: {
      default_profile: "main",
      theme_name: "kanagawa-wave",
      theme_overrides: {},
      tmux_socket_name: null,
      unread_indicator: true,
      favorites_first: true,
      delete_to_trash: true,
      yolo_mode_default: false,
      snooze_duration_minutes: 30,
      row_tag: "branch",
      idle_decay_minutes: 0,
      archived_section_collapsed: true,
      inactive_section_collapsed: true,
      recent_ssh_hosts: [],
    },
    remote_ssh_tools: ["claude"],
    initial_sessions: [],
    initial_workspace_ordering: [],
    initial_profiles: [{ name: "main", is_default: true, description: null }],
  };
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "Demo",
    project_path: "/workspace/demo",
    artifact_dir: "",
    group_path: "",
    tool: "claude",
    status: "Running",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-06T10:00:00Z",
    last_accessed_at: "2026-12-06T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "main",
    main_repo_path: null,
    base_branch: null,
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
    has_managed_worktree: false,
    has_cleanable_worktree: false,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: false,
    profile: "main",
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
    swarm_active: false,
    ...overrides,
  };
}

describe("useGatoStore remoteMachines handling & equality", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  });

  afterEach(() => {
    cleanup();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("notifies an error toast (never green success) when connect_remote_machine resolves with status='error'", async () => {
    const failedStatus: RemoteMachineStatus = {
      host: "gpu-box",
      label: "GPU Box",
      auto_connect: true,
      status: "error",
      mode: "none",
      session_count: 0,
      error: "Permission denied (publickey)",
    };

    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(makeBootstrap());
    vi.spyOn(gatoIpc, "listSessions").mockResolvedValue({
      sessions: [],
      workspace_ordering: [],
    });
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([
      { name: "main", is_default: true, description: null },
    ]);
    vi.spyOn(gatoIpc, "listRemoteMachines")
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([failedStatus]);
    vi.spyOn(gatoIpc, "connectRemoteMachine").mockResolvedValue(failedStatus);
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onRemoteMachinesChanged").mockResolvedValue(() => {});

    const { result } = renderHook(() => useGatoStore());
    await waitFor(() => expect(result.current.loading).toBe(false));

    await act(async () => {
      await result.current.connectRemoteMachine("gpu-box", "GPU Box", true);
    });

    const latestToast = result.current.toasts[result.current.toasts.length - 1];
    expect(latestToast?.tone).toBe("error");
    expect(latestToast?.message).toContain("Permission denied (publickey)");
    expect(latestToast?.message).not.toContain("Connected to");
    expect(result.current.remoteMachines).toEqual([failedStatus]);
  });

  it("rolls back optimistic connecting row on thrown error when listRemoteMachines also fails, and guards !tauri", async () => {
    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(makeBootstrap());
    vi.spyOn(gatoIpc, "listSessions").mockResolvedValue({
      sessions: [],
      workspace_ordering: [],
    });
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([
      { name: "main", is_default: true, description: null },
    ]);
    vi.spyOn(gatoIpc, "listRemoteMachines")
      .mockResolvedValueOnce([])
      .mockRejectedValueOnce(new Error("bridge offline"));
    vi.spyOn(gatoIpc, "connectRemoteMachine").mockRejectedValue(
      new Error("Invalid SSH host '-bad'")
    );
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onRemoteMachinesChanged").mockResolvedValue(() => {});

    const { result, unmount } = renderHook(() => useGatoStore());
    await waitFor(() => expect(result.current.loading).toBe(false));

    await act(async () => {
      const res = await result.current.connectRemoteMachine("-bad");
      expect(res).toBeNull();
    });

    // Synthetic optimistic `"connecting"` row must be removed, not stuck spinning!
    expect(result.current.remoteMachines).toEqual([]);
    expect(result.current.toasts[result.current.toasts.length - 1]?.tone).toBe("error");
    unmount();

    // Non-Tauri browser preview must NOT leave a stuck optimistic connecting entry
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    const { result: nonTauri } = renderHook(() => useGatoStore());
    await waitFor(() => expect(nonTauri.current.loading).toBe(false));
    await act(async () => {
      const res = await nonTauri.current.connectRemoteMachine("gpu-box");
      expect(res).toBeNull();
    });
    expect(nonTauri.current.remoteMachines).toEqual([]);
    expect(nonTauri.current.toasts[nonTauri.current.toasts.length - 1]?.tone).toBe("error");
  });

  it("preserves remoteMachines array identity via remoteMachinesEqual on identical event payloads", async () => {
    let emitMachines: ((machines: RemoteMachineStatus[]) => void) | null = null;
    const initial: RemoteMachineStatus[] = [
      {
        host: "gpu-box",
        label: "GPU Box",
        auto_connect: true,
        status: "connected",
        mode: "daemon",
        session_count: 2,
        error: null,
      },
    ];

    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(makeBootstrap());
    vi.spyOn(gatoIpc, "listSessions").mockResolvedValue({
      sessions: [],
      workspace_ordering: [],
    });
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([
      { name: "main", is_default: true, description: null },
    ]);
    vi.spyOn(gatoIpc, "listRemoteMachines").mockResolvedValue(initial);
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onRemoteMachinesChanged").mockImplementation(async (cb) => {
      emitMachines = cb;
      return () => {};
    });

    const { result } = renderHook(() => useGatoStore());
    await waitFor(() => expect(result.current.remoteMachines).toHaveLength(1));

    const firstRef = result.current.remoteMachines;
    expect(remoteMachinesEqual(firstRef, [{ ...initial[0] }])).toBe(true);

    // Identical cloned payload via event bridge must preserve array reference
    act(() => {
      emitMachines?.([{ ...initial[0] }]);
    });
    expect(result.current.remoteMachines).toBe(firstRef);

    // Distinct status updates cleanly
    act(() => {
      emitMachines?.([{ ...initial[0], session_count: 3 }]);
    });
    expect(result.current.remoteMachines).not.toBe(firstRef);
    expect(result.current.remoteMachines[0].session_count).toBe(3);
  });
});

describe("Lazygit plain-SSH vs synced-remote guards in CommandPalette and MainStage", () => {
  afterEach(() => {
    cleanup();
  });

  it("hides Open Lazygit in CommandPalette for plain SSH sessions and wires synced remote sessions to onToggleLazygit", () => {
    const plainSsh = makeSession({
      id: "sess-plain-ssh",
      ssh_host: "legacy-box",
      remote_machine_host: null,
    });
    const syncedRemote = makeSession({
      id: "remote::gpu-box::r1",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
      remote_session_id: "r1",
    });

    const onToggleLazygit = vi.fn();
    const { rerender } = render(
      <CommandPalette
        open={true}
        sessions={[plainSsh]}
        selectedSessionId={plainSsh.id}
        activeSession={plainSsh}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa-wave"
        attentionCount={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onToggleLazygit={onToggleLazygit}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );
    expect(screen.queryByText("Open Lazygit")).toBeNull();

    rerender(
      <CommandPalette
        open={true}
        sessions={[syncedRemote]}
        selectedSessionId={syncedRemote.id}
        activeSession={syncedRemote}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa-wave"
        attentionCount={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onToggleLazygit={onToggleLazygit}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );
    const lazygitBtn = screen.getByText("Open Lazygit").closest("button")!;
    fireEvent.click(lazygitBtn);
    expect(onToggleLazygit).toHaveBeenCalledTimes(1);
  });

  it("renders unified Diff (theme-matched embedded Lazygit + Patch) in MainStage split view for both plain SSH and synced remote sessions", async () => {
    const plainSsh = makeSession({
      id: "sess-plain-ssh",
      ssh_host: "legacy-box",
      remote_machine_host: null,
    });
    const syncedRemote = makeSession({
      id: "remote::gpu-box::r1",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
      remote_session_id: "r1",
    });

    const baseProps = {
      hasPeerSessions: false,
      theme: DEFAULT_THEME,
      gitStatus: null,
      activeTab: "chat" as const,
      splitOpen: true,
      rightTab: "diff" as const,
      selectedFilePath: null,
      detectedPorts: [],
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

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue({
      sessionId: "sess-plain-ssh",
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
    vi.spyOn(gatoIpc, "syncLazygitTheme").mockResolvedValue({
      path: "/tmp/lazygit-theme.yml",
    });

    const { rerender } = render(<MainStage {...baseProps} session={plainSsh} />);
    const plainDiffPane = await screen.findByTestId("diff-stage-pane");
    expect(plainDiffPane.getAttribute("data-diff-mode")).toBe("lazygit");
    expect(screen.getByTestId("diff-stage-mode-lazygit")).toBeTruthy();
    expect(screen.getByTestId("diff-stage-mode-patch")).toBeTruthy();

    rerender(<MainStage {...baseProps} session={syncedRemote} />);
    const remoteDiffPane = await screen.findByTestId("diff-stage-pane");
    expect(remoteDiffPane.getAttribute("data-diff-mode")).toBe("lazygit");
    expect(screen.getByTestId("diff-stage-mode-lazygit")).toBeTruthy();
  });
});
