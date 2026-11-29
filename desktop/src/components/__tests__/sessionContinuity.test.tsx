// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, waitFor } from "@testing-library/react";

const mockTerminals: Array<{
  write: ReturnType<typeof vi.fn>;
  reset: ReturnType<typeof vi.fn>;
  focus: ReturnType<typeof vi.fn>;
}> = [];

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    options: Record<string, unknown>;
    unicode = { activeVersion: "6" };
    cols = 100;
    rows = 30;
    loadAddon = vi.fn();
    open = vi.fn();
    attachCustomKeyEventHandler = vi.fn();
    onData = vi.fn();
    writeln = vi.fn();
    write = vi.fn();
    reset = vi.fn();
    focus = vi.fn();
    refresh = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();
    constructor(opts?: Record<string, unknown>) {
      this.options = { ...(opts ?? {}) };
      mockTerminals.push(this);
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

import {
  formatRelativeSavedTime,
  isResumeEnterShortcutTarget,
  TerminalPane,
} from "../TerminalPane";
import { useGatoStore } from "../../state/useGatoStore";
import { gatoIpc, type AppBootstrapInfo, type GatoSession } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";
import {
  DEFAULT_SESSION_VIEW_STATE,
  getSessionViewState,
  loadWorkspaceState,
  patchSessionViewState,
  persistSelectedSessionId,
  WORKSPACE_STATE_STORAGE_KEY,
} from "../../lib/workspaceState";

function installMemoryLocalStorage(): Storage {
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

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-stopped-1",
    title: "refactor-auth",
    project_path: "/Users/dev/app",
    artifact_dir: "",
    group_path: "",
    tool: "claude",
    status: "Stopped",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/auth",
    main_repo_path: null,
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
    has_managed_worktree: false,
    has_cleanable_worktree: false,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: false,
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
    swarm_active: false,
    ...overrides,
  };
}

describe("Session continuity: stopped-dialogue recall & resume", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    mockTerminals.length = 0;
    installMemoryLocalStorage();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  });

  afterEach(() => {
    cleanup();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("formats relative snapshot timestamps and guards Enter shortcut targets cleanly", () => {
    const now = 1_700_000_000_000;
    expect(formatRelativeSavedTime(null, now)).toBe("");
    expect(formatRelativeSavedTime(0, now)).toBe("");
    expect(formatRelativeSavedTime(now - 10_000, now)).toBe("just now");
    expect(formatRelativeSavedTime(now - 5 * 60_000, now)).toBe("5m ago");
    expect(formatRelativeSavedTime(now - 3 * 3_600_000, now)).toBe("3h ago");
    expect(formatRelativeSavedTime(now - 2 * 86_400_000, now)).toBe("2d ago");

    const input = document.createElement("input");
    expect(isResumeEnterShortcutTarget(input)).toBe(false);

    const xtermHelper = document.createElement("textarea");
    xtermHelper.className = "xterm-helper-textarea";
    expect(isResumeEnterShortcutTarget(xtermHelper)).toBe(true);

    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    const inner = document.createElement("div");
    dialog.appendChild(inner);
    expect(isResumeEnterShortcutTarget(inner)).toBe(false);
  });

  it("renders saved VT snapshot into xterm for a Stopped session and resumes on click or Enter", async () => {
    const sampleText = "claude> Ready to merge PR #42\r\n";
    const sampleBase64 = window.btoa(sampleText);

    const snapSpy = vi.spyOn(gatoIpc, "ptyGetSnapshot").mockResolvedValue({
      data: sampleBase64,
      saved_at_ms: Date.now() - 180_000,
      byte_len: sampleText.length,
    });
    const attachSpy = vi.spyOn(gatoIpc, "ptyAttach").mockResolvedValue({
      key: "sess-stopped-1:agent",
      tmux_session: "aoe_refactor_sessstop",
      reused_warm: false,
      backend: "native",
    });
    const startSpy = vi
      .spyOn(gatoIpc, "startSession")
      .mockResolvedValue(makeSession({ status: "Running" }));
    const ensureSpy = vi.spyOn(gatoIpc, "ensureSession").mockResolvedValue({});
    const onRefresh = vi.fn();

    const { getByTestId, queryByTestId } = render(
      <TerminalPane
        session={makeSession({ id: "sess-stopped-1", status: "Stopped" })}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
        onRefreshSessions={onRefresh}
      />
    );

    // Loads saved snapshot instead of auto-attaching or throwing an error
    await waitFor(() => {
      expect(getByTestId("terminal-paused-pill")).toBeTruthy();
    });
    expect(snapSpy).toHaveBeenCalledWith("sess-stopped-1", "agent");
    expect(attachSpy).not.toHaveBeenCalled();
    expect(getByTestId("terminal-paused-pill").textContent).toContain("Dialogue paused");
    expect(getByTestId("terminal-paused-pill").textContent).toContain("Saved 3m ago");

    // Verify decoded VT bytes were written directly into xterm
    expect(mockTerminals.length).toBeGreaterThanOrEqual(1);
    const term = mockTerminals[mockTerminals.length - 1]!;
    expect(term.write).toHaveBeenCalledTimes(1);
    const writtenBytes = term.write.mock.calls[0]![0] as Uint8Array;
    expect(new TextDecoder().decode(writtenBytes)).toBe(sampleText);

    // Pressing Enter resumes the paused session via startSession + ensureSession + ptyAttach
    await act(async () => {
      fireEvent.keyDown(window, { key: "Enter" });
      await Promise.resolve();
    });

    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(1);
      expect(queryByTestId("terminal-paused-pill")).toBeNull();
    });
    expect(startSpy).toHaveBeenCalledWith("sess-stopped-1");
    expect(ensureSpy).toHaveBeenCalledWith("sess-stopped-1");
    expect(onRefresh).toHaveBeenCalledTimes(1);
  });

  it("falls back to saved VT snapshot when live ptyAttach finds no running pane", async () => {
    const sampleText = "codex> Finished tests before machine sleep\r\n";
    vi.spyOn(gatoIpc, "ptyAttach").mockRejectedValue(
      new Error("No live agent session found for 'sess-stale'")
    );
    vi.spyOn(gatoIpc, "ptyGetSnapshot").mockResolvedValue({
      data: window.btoa(sampleText),
      saved_at_ms: Date.now() - 10_000,
      byte_len: sampleText.length,
    });

    const { getByTestId, queryByText } = render(
      <TerminalPane
        session={makeSession({ id: "sess-stale", status: "Idle" })}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />
    );

    await waitFor(() => {
      expect(getByTestId("terminal-paused-pill")).toBeTruthy();
    });
    expect(queryByText(/Could not attach/i)).toBeNull();
    expect(getByTestId("terminal-paused-pill").textContent).toContain("Saved just now");
  });

  it("useGatoStore preserves persisted stopped selectedSessionId across empty pre-hydration ticks", async () => {
    persistSelectedSessionId("sess-stopped-remembered");

    const bootPayload: AppBootstrapInfo = {
      app_dir: "/Users/dev/.gato",
      platform: "macos",
      daemon_url: null,
      daemon_running: false,
      daemon_error: null,
      gato_binary: "/Users/dev/.local/bin/gato",
      default_profile: "default",
      tmux_socket: null,
      mux_backend: "native",
      mux_socket: "/Users/dev/.gato/mux.sock",
      mux_vt_engine: "vt100",
      mux_daemon_running: true,
      tmux_available: true,
      active_theme: DEFAULT_THEME,
      available_themes: [],
      config: {
        default_profile: "default",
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
      // Simulate cold boot where disk initially had 0 sessions before daemon sync
      initial_sessions: [],
      initial_workspace_ordering: [],
      initial_profiles: [],
    };

    const stoppedTarget = makeSession({
      id: "sess-stopped-remembered",
      title: "yesterday-dialogue",
      status: "Stopped",
    });
    const otherRunning = makeSession({
      id: "sess-other-running",
      title: "other-live",
      status: "Running",
    });

    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(bootPayload);
    vi.spyOn(gatoIpc, "listSessions").mockResolvedValue({
      sessions: [otherRunning, stoppedTarget],
      workspace_ordering: [],
    });
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});

    const { result } = renderHook(() => useGatoStore());

    // Even before live sessions resolve, persisted selectedSessionId is NOT clobbered
    expect(result.current.selectedSessionId).toBe("sess-stopped-remembered");

    await waitFor(() => {
      expect(result.current.sessions).toHaveLength(2);
    });
    expect(result.current.selectedSessionId).toBe("sess-stopped-remembered");
    expect(result.current.selectedSession?.title).toBe("yesterday-dialogue");
    const persisted = JSON.parse(
      window.localStorage.getItem(WORKSPACE_STATE_STORAGE_KEY) || "{}"
    );
    expect(persisted.selectedSessionId).toBe("sess-stopped-remembered");
  });

  it("upgrades persisted v1 agent-tab sessions to default chat once while preserving remembered selection and future raw PTY choices", () => {
    expect(DEFAULT_SESSION_VIEW_STATE.primaryTab).toBe("chat");

    window.localStorage.setItem(
      WORKSPACE_STATE_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        selectedSessionId: "sess-remembered-v1",
        selectedProfile: "default",
        layout: { sidebarWidth: 276, sidebarCollapsed: false, chatDrawerOpen: false },
        defaultSplitOpen: false,
        defaultSplitRatio: 0.56,
        sessions: {
          "sess-remembered-v1": {
            primaryTab: "agent",
            secondaryTab: "terminal",
            splitOpen: false,
            splitRatio: 0.56,
            previewFilePath: null,
            localhostUrl: null,
            updatedAt: 100,
          },
        },
      })
    );

    const upgraded = loadWorkspaceState();
    expect(upgraded.selectedSessionId).toBe("sess-remembered-v1");
    expect(getSessionViewState(upgraded, "sess-remembered-v1").primaryTab).toBe("chat");

    // Explicit user flip back to Raw PTY persists across subsequent reloads
    patchSessionViewState("sess-remembered-v1", { primaryTab: "agent" });
    const reloaded = loadWorkspaceState();
    expect(reloaded.selectedSessionId).toBe("sess-remembered-v1");
    expect(getSessionViewState(reloaded, "sess-remembered-v1").primaryTab).toBe("agent");
  });
});
