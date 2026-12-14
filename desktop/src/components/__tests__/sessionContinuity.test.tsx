// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, waitFor } from "@testing-library/react";

const mockTerminals: Array<{
  write: ReturnType<typeof vi.fn>;
  reset: ReturnType<typeof vi.fn>;
  focus: ReturnType<typeof vi.fn>;
  scrollToBottom: ReturnType<typeof vi.fn>;
  scrollToLine: ReturnType<typeof vi.fn>;
  onScroll: ReturnType<typeof vi.fn>;
  containerEl: HTMLElement | null;
  buffer: { active: { baseY: number; viewportY: number } };
  emitScroll: () => void;
}> = [];

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    options: Record<string, unknown>;
    unicode = { activeVersion: "6" };
    cols = 100;
    rows = 30;
    buffer = { active: { baseY: 120, viewportY: 120 } };
    containerEl: HTMLElement | null = null;
    private scrollListeners: Array<() => void> = [];
    loadAddon = vi.fn();
    open = vi.fn((el: HTMLElement) => {
      this.containerEl = el;
    });
    attachCustomKeyEventHandler = vi.fn();
    onData = vi.fn();
    onScroll = vi.fn((cb: () => void) => {
      this.scrollListeners.push(cb);
      return {
        dispose: () => {
          const idx = this.scrollListeners.indexOf(cb);
          if (idx >= 0) this.scrollListeners.splice(idx, 1);
        },
      };
    });
    emitScroll = () => {
      for (const cb of this.scrollListeners) cb();
    };
    scrollToBottom = vi.fn(() => {
      this.buffer.active.viewportY = this.buffer.active.baseY;
    });
    scrollToLine = vi.fn((line: number) => {
      this.buffer.active.viewportY = line;
    });
    writeln = vi.fn();
    write = vi.fn((_data?: unknown, cb?: () => void) => {
      cb?.();
    });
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
import { DiffReviewPane } from "../DiffReviewPane";
import { LocalhostPreviewPane } from "../LocalhostPreviewPane";
import { FilePreviewPane } from "../FilePreviewPane";
import {
  SessionChatPane,
  resetSessionChatDraftMemoryForTests,
} from "../SessionChatPane";
import { AgentChatDrawer } from "../modals/AgentChatDrawer";
import { useGatoStore } from "../../state/useGatoStore";
import {
  gatoIpc,
  type AppBootstrapInfo,
  type GatoSession,
  type SessionChatTimeline,
} from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";
import {
  DEFAULT_SESSION_VIEW_STATE,
  flushWorkspaceState,
  getGlobalLayoutState,
  getSessionBookmarkSnapshot,
  getSessionViewState,
  loadWorkspaceState,
  markSessionTransition,
  patchSessionViewState,
  persistSelectedSessionId,
  resetWorkspaceStateCacheForTests,
  updateSessionViewState,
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

describe("End-to-end per-session pane continuity & past chat history", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    mockTerminals.length = 0;
    installMemoryLocalStorage();
    resetWorkspaceStateCacheForTests();
    resetSessionChatDraftMemoryForTests();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
    resetSessionChatDraftMemoryForTests();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("DiffReviewPane restores selected file, unsent queued comments, and active inline composer draft across unmount/remount and session switch", async () => {
    const fileA = {
      path: "src/alpha.ts",
      old_path: null,
      status: "M",
      additions: 1,
      deletions: 0,
      repo_name: null,
    };
    const fileB = {
      path: "src/beta.ts",
      old_path: null,
      status: "M",
      additions: 2,
      deletions: 0,
      repo_name: null,
    };

    vi.spyOn(gatoIpc, "listDiffFiles").mockResolvedValue({
      files: [fileA, fileB],
      per_repo_bases: [
        {
          repo_name: null,
          base_branch: "main",
          repo_path: "/Users/dev/app",
          base_override: null,
        },
      ],
      warning: null,
    });
    vi.spyOn(gatoIpc, "getDiffFile").mockImplementation(async (_sid, path) => ({
      file: path === fileB.path ? fileB : fileA,
      old_content: "const a = 1;\n",
      new_content: "const a = 1;\nconst b = 2;\nconst c = 3;\n",
      patch: [
        "@@ -1,1 +1,3 @@",
        " const a = 1;",
        "+const b = 2;",
        "+const c = 3;",
      ].join("\n"),
      is_binary: false,
      truncated: false,
    }));

    const sessA = makeSession({ id: "sess-diff-a", title: "Diff A", status: "Idle" });
    const sessB = makeSession({ id: "sess-diff-b", title: "Diff B", status: "Idle" });

    const first = render(
      <DiffReviewPane session={sessA} theme={DEFAULT_THEME} onNotify={vi.fn()} />
    );

    // Wait for file list, then pick src/beta.ts
    const betaBtn = await waitFor(() => first.getByText("beta.ts").closest("button")!);
    fireEvent.click(betaBtn);

    await waitFor(() => {
      expect(first.getByTitle("Comment on src/beta.ts:2")).toBeTruthy();
    });

    // Queue a review comment on line 2
    fireEvent.click(first.getByTitle("Comment on src/beta.ts:2"));
    const composer1 = first.getByPlaceholderText(/Write feedback for the agent/i) as HTMLTextAreaElement;
    fireEvent.change(composer1, { target: { value: "Extract helper function" } });
    fireEvent.click(first.getByRole("button", { name: "Add comment" }));

    await waitFor(() => {
      expect(first.getByText("Extract helper function")).toBeTruthy();
    });

    // Open an active unsent inline composer draft on line 3 (without saving)
    fireEvent.click(first.getByTitle("Comment on src/beta.ts:3"));
    const composer2 = first.getByPlaceholderText(/Write feedback for the agent/i) as HTMLTextAreaElement;
    fireEvent.change(composer2, { target: { value: "Check retry timeout here" } });

    expect(getSessionViewState(sessA.id).diffFilePath).toBe("src/beta.ts");
    expect(getSessionViewState(sessA.id).diffComments).toHaveLength(1);
    expect(getSessionViewState(sessA.id).diffComposerDraft?.text).toBe(
      "Check retry timeout here"
    );

    // 1. Unmount & remount -> restores src/beta.ts, queued comment, and active composer draft
    first.unmount();

    const second = render(
      <DiffReviewPane session={sessA} theme={DEFAULT_THEME} onNotify={vi.fn()} />
    );

    await waitFor(() => {
      expect(second.getByText("Extract helper function")).toBeTruthy();
      const restoredComposer = second.getByPlaceholderText(
        /Write feedback for the agent/i
      ) as HTMLTextAreaElement;
      expect(restoredComposer.value).toBe("Check retry timeout here");
    });

    // 2. Switch to Session B (clean state), then switch back to Session A (fully restored)
    second.rerender(
      <DiffReviewPane session={sessB} theme={DEFAULT_THEME} onNotify={vi.fn()} />
    );

    await waitFor(() => {
      expect(second.queryByText("Extract helper function")).toBeNull();
      expect(second.queryByPlaceholderText(/Write feedback for the agent/i)).toBeNull();
    });

    second.rerender(
      <DiffReviewPane session={sessA} theme={DEFAULT_THEME} onNotify={vi.fn()} />
    );

    await waitFor(() => {
      expect(second.getByText("Extract helper function")).toBeTruthy();
      const restoredAgain = second.getByPlaceholderText(
        /Write feedback for the agent/i
      ) as HTMLTextAreaElement;
      expect(restoredAgain.value).toBe("Check retry timeout here");
    });
  });

  it("LocalhostPreviewPane restores viewportMode and unsent urlDraft across unmount/remount and session switch", () => {
    const sessA = makeSession({ id: "sess-prev-a", title: "Preview A", status: "Running" });
    const sessB = makeSession({ id: "sess-prev-b", title: "Preview B", status: "Running" });

    const first = render(
      <LocalhostPreviewPane
        session={sessA}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />
    );

    // Flip to Mobile viewport and edit URL draft without submitting
    fireEvent.click(first.getByTitle("Switch to Mobile viewport (390px)"));
    expect(first.getByTitle("Switch to Desktop viewport")).toBeTruthy();

    const urlInput = first.getByPlaceholderText(
      /http:\/\/localhost:5173/i
    ) as HTMLInputElement;
    fireEvent.change(urlInput, {
      target: { value: "http://localhost:5173/settings?tab=billing" },
    });

    expect(getSessionViewState(sessA.id).previewViewportMode).toBe("mobile");
    expect(getSessionViewState(sessA.id).previewUrlDraft).toBe(
      "http://localhost:5173/settings?tab=billing"
    );

    // Unmount & remount restores both viewportMode and unsent urlDraft
    first.unmount();

    const second = render(
      <LocalhostPreviewPane
        session={sessA}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />
    );
    expect(second.getByTitle("Switch to Desktop viewport")).toBeTruthy();
    expect(
      (second.getByPlaceholderText(/http:\/\/localhost:5173/i) as HTMLInputElement).value
    ).toBe("http://localhost:5173/settings?tab=billing");

    // Switch to Session B -> clean desktop default; switch back -> restored mobile + draft
    second.rerender(
      <LocalhostPreviewPane session={sessB} detectedPorts={[]} onNotify={vi.fn()} />
    );
    expect(second.getByTitle("Switch to Mobile viewport (390px)")).toBeTruthy();
    expect(
      (second.getByPlaceholderText(/http:\/\/localhost:5173/i) as HTMLInputElement).value
    ).toBe("");

    second.rerender(
      <LocalhostPreviewPane
        session={sessA}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />
    );
    expect(second.getByTitle("Switch to Desktop viewport")).toBeTruthy();
    expect(
      (second.getByPlaceholderText(/http:\/\/localhost:5173/i) as HTMLInputElement).value
    ).toBe("http://localhost:5173/settings?tab=billing");
  });

  it("TerminalPane persists and restores terminalScrollByKind and uses snapshot-first path for archived/stopped agent sessions", async () => {
    const sampleText = "claude> git log --oneline\r\nabc1234 feat: continuity\r\n";
    const snapSpy = vi.spyOn(gatoIpc, "ptyGetSnapshot").mockResolvedValue({
      data: window.btoa(sampleText),
      saved_at_ms: Date.now() - 120_000,
      byte_len: sampleText.length,
    });
    const attachSpy = vi.spyOn(gatoIpc, "ptyAttach").mockResolvedValue({
      key: "sess-arch-term:agent",
      tmux_session: "aoe_arch_term",
      reused_warm: false,
      backend: "native",
    });

    const archivedSession = makeSession({
      id: "sess-arch-term",
      title: "archived-agent",
      status: "Idle",
      archived_at: "2026-11-28T15:00:00Z",
    });

    // Seed sibling pane scroll so we also confirm merging doesn't clobber sibling kinds
    updateSessionViewState(archivedSession.id, {
      terminalScrollByKind: { terminal: { atBottom: false, offsetFromBottom: 12 } },
    });

    const first = render(
      <TerminalPane
        session={archivedSession}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />
    );

    // Archived agent session uses snapshot-first path instead of auto-attaching a dead pane
    await waitFor(() => {
      expect(first.getByTestId("terminal-paused-pill")).toBeTruthy();
    });
    expect(snapSpy).toHaveBeenCalledWith("sess-arch-term", "agent");
    expect(attachSpy).not.toHaveBeenCalled();

    const firstTerm = mockTerminals[mockTerminals.length - 1]!;
    // Give the mounted xterm slot container realistic dimensions so onScroll records scroll state
    const slotContainer = firstTerm.containerEl!;
    expect(slotContainer).toBeTruthy();
    Object.defineProperty(slotContainer, "clientWidth", { value: 900, configurable: true });
    Object.defineProperty(slotContainer, "clientHeight", { value: 500, configurable: true });

    // Simulate user scrolling up 45 lines from bottom (baseY=120, viewportY=75)
    fireEvent.wheel(slotContainer);
    firstTerm.buffer.active.baseY = 120;
    firstTerm.buffer.active.viewportY = 75;
    act(() => {
      firstTerm.emitScroll();
    });

    const savedMap = getSessionViewState(archivedSession.id).terminalScrollByKind;
    expect(savedMap.agent).toEqual({ atBottom: false, offsetFromBottom: 45 });
    expect(savedMap.terminal).toEqual({ atBottom: false, offsetFromBottom: 12 });

    // Unmount & remount (simulating >8-slot LRU eviction or app restart)
    first.unmount();

    const second = render(
      <TerminalPane
        session={archivedSession}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />
    );

    await waitFor(() => {
      expect(second.getByTestId("terminal-paused-pill")).toBeTruthy();
    });

    const remountTerm = mockTerminals[mockTerminals.length - 1]!;
    expect(remountTerm.scrollToLine).toHaveBeenCalledWith(75);
    expect(attachSpy).not.toHaveBeenCalled();
  });

  it("AgentChatDrawer restores wideDrawer, unsent peerChatDraft, and peerChatSelectedPeerId across close/reopen and session switch", async () => {
    const sessA = makeSession({ id: "sess-peer-a", title: "Alpha Agent", status: "Running" });
    const sessB = makeSession({ id: "sess-peer-b", title: "Beta Agent", status: "Running" });

    vi.spyOn(gatoIpc, "listChatPeers").mockResolvedValue({
      profile: "default",
      peers: [
        {
          id: "sess-peer-a",
          title: "Alpha Agent",
          tool: "claude",
          status: "Running",
          state: "live",
          group: "",
          path: "/Users/dev/app",
          is_self: true,
          is_structured: false,
          unread: 0,
        },
        {
          id: "sess-peer-b",
          title: "Beta Agent",
          tool: "codex",
          status: "Running",
          state: "live",
          group: "",
          path: "/Users/dev/app",
          is_self: false,
          is_structured: false,
          unread: 0,
        },
      ],
    });
    const listMessagesSpy = vi.spyOn(gatoIpc, "listChatMessages").mockResolvedValue({
      profile: "default",
      messages: [],
      latest_seq: 0,
    });
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});

    const view = render(
      <AgentChatDrawer
        open={true}
        profile="default"
        sessions={[sessA, sessB]}
        activeSessionId={sessA.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    // Wait for peers to hydrate
    const betaPeerBtn = await waitFor(() =>
      view.getByRole("tab", { name: /Beta Agent/i })
    );

    // Expand drawer width, filter by Beta Agent, and type an unsent draft
    fireEvent.click(view.getByRole("button", { name: "Expand drawer width" }));
    expect(getGlobalLayoutState().chatDrawerWide).toBe(true);

    fireEvent.click(betaPeerBtn);
    expect(getSessionViewState(sessA.id).peerChatSelectedPeerId).toBe("sess-peer-b");

    const draftInput = view.getByLabelText("Chat message") as HTMLTextAreaElement;
    fireEvent.change(draftInput, {
      target: { value: "Please verify the API contract before merge" },
    });
    expect(getSessionViewState(sessA.id).peerChatDraft).toBe(
      "Please verify the API contract before merge"
    );

    // Close drawer (unmounts inner) and reopen -> wideDrawer, peer filter & draft all restore
    view.rerender(
      <AgentChatDrawer
        open={false}
        profile="default"
        sessions={[sessA, sessB]}
        activeSessionId={sessA.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />
    );
    expect(view.queryByLabelText("Chat message")).toBeNull();

    view.rerender(
      <AgentChatDrawer
        open={true}
        profile="default"
        sessions={[sessA, sessB]}
        activeSessionId={sessA.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(
        view.getByRole("button", { name: "Compact drawer width" }).getAttribute("aria-pressed")
      ).toBe("true");
    });
    expect((view.getByLabelText("Chat message") as HTMLTextAreaElement).value).toBe(
      "Please verify the API contract before merge"
    );
    expect(listMessagesSpy).toHaveBeenCalledWith(
      expect.objectContaining({ peerId: "sess-peer-b" })
    );

    // Switch activeSessionId to sessB (independent empty draft), then back to sessA
    view.rerender(
      <AgentChatDrawer
        open={true}
        profile="default"
        sessions={[sessA, sessB]}
        activeSessionId={sessB.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />
    );
    await waitFor(() => {
      expect((view.getByLabelText("Chat message") as HTMLTextAreaElement).value).toBe("");
    });

    view.rerender(
      <AgentChatDrawer
        open={true}
        profile="default"
        sessions={[sessA, sessB]}
        activeSessionId={sessA.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />
    );
    await waitFor(() => {
      expect((view.getByLabelText("Chat message") as HTMLTextAreaElement).value).toBe(
        "Please verify the API contract before merge"
      );
    });
  });

  it("SessionChatPane restores chatScroll, chatSearchOpen/Query, syncs draft to workspaceState, and renders cached_history & saved_snapshot with savedAtMs on stopped/archived sessions", async () => {
    const timeline: SessionChatTimeline = {
      sessionId: "sess-chat-cont",
      source: "jsonl",
      viewMode: "terminal",
      fingerprint: "fp-cont-1",
      unchanged: false,
      items: [
        {
          id: "u1",
          role: "user",
          markdown: "Compare latency benchmark across engines",
          thinking: null,
          toolCalls: [],
          timestamp: "2026-11-29T10:00:00Z",
          turnId: "t1",
          streaming: false,
        },
        {
          id: "a1",
          role: "assistant",
          markdown: "NativeMux completed in 1.2ms during the benchmark run.",
          thinking: null,
          toolCalls: [],
          timestamp: "2026-11-29T10:00:05Z",
          turnId: "t1",
          streaming: false,
        },
      ],
      canSendAcp: false,
      canCancel: false,
      agentRunning: false,
      artifactDir: null,
      transcriptPath: "/tmp/t.jsonl",
    };

    const timelineSpy = vi
      .spyOn(gatoIpc, "getSessionChatTimeline")
      .mockResolvedValue(timeline);

    const sessLive = makeSession({
      id: "sess-chat-cont",
      title: "Continuity Chat",
      status: "Idle",
    });

    const first = render(<SessionChatPane session={sessLive} onNotify={vi.fn()} />);

    await waitFor(() => {
      expect(first.getByText(/NativeMux completed/i)).toBeTruthy();
    });

    // Wait for initial pinViewportToBottom programmatic scroll guard rAF to release
    await act(async () => {
      await new Promise<void>((resolve) =>
        window.requestAnimationFrame(() =>
          window.requestAnimationFrame(() => resolve())
        )
      );
    });

    // Scroll up 480px from bottom
    const vp1 = first.container.querySelector(".gato-chat-scroll") as HTMLDivElement;
    Object.defineProperty(vp1, "scrollHeight", { value: 2400, configurable: true });
    Object.defineProperty(vp1, "clientHeight", { value: 400, configurable: true });
    Object.defineProperty(vp1, "clientWidth", { value: 720, configurable: true });
    vp1.scrollTop = 1520; // distFromBottom = 2400 - 1520 - 400 = 480
    fireEvent.wheel(vp1);
    fireEvent.scroll(vp1);

    // Open search and filter
    fireEvent.click(first.getByRole("button", { name: "Search chat" }));
    const searchInput = first.getByLabelText("Search chat messages") as HTMLInputElement;
    fireEvent.change(searchInput, { target: { value: "NativeMux" } });

    // Type an unsent composer draft -> syncs to workspaceState & sidebar bookmark badge
    const composer = first.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(composer, { target: { value: "Follow up on p99 tail latency" } });

    const saved = getSessionViewState(sessLive.id);
    expect(saved.chatScroll).toEqual({ atBottom: false, offsetFromBottom: 480 });
    expect(saved.chatSearchOpen).toBe(true);
    expect(saved.chatSearchQuery).toBe("NativeMux");
    expect(saved.chatDraft).toBe("Follow up on p99 tail latency");
    expect(saved.hasChatDraft).toBe(true);
    expect(getSessionBookmarkSnapshot(sessLive.id)?.hasDraft).toBe(true);

    // Flush workspaceState, simulate cold restart with empty legacy chatDrafts.v1 (disk-mirror recovery path)
    flushWorkspaceState({ includeDisk: false });
    first.unmount();
    window.localStorage.removeItem("gato.desktop.chatDrafts.v1");
    resetSessionChatDraftMemoryForTests({ keepPersisted: true });

    const second = render(<SessionChatPane session={sessLive} onNotify={vi.fn()} />);
    const vp2 = second.container.querySelector(".gato-chat-scroll") as HTMLDivElement;
    Object.defineProperty(vp2, "scrollHeight", { value: 2600, configurable: true });
    Object.defineProperty(vp2, "clientHeight", { value: 400, configurable: true });

    await waitFor(() => {
      expect(second.getByText(/NativeMux completed/i)).toBeTruthy();
    });

    // Persisted search, draft fallback, and exact reading offset all restored!
    expect((second.getByLabelText("Search chat messages") as HTMLInputElement).value).toBe(
      "NativeMux"
    );
    expect((second.getByLabelText("Message agent") as HTMLTextAreaElement).value).toBe(
      "Follow up on p99 tail latency"
    );
    expect(vp2.scrollTop).toBe(2600 - 400 - 480);

    second.unmount();

    // Past cached_history on a Stopped session with lastLeftAt + savedAtMs
    const now = Date.now();
    markSessionTransition("sess-past-cached", "sess-other", now - 12 * 60_000);
    timelineSpy.mockResolvedValueOnce({
      ...timeline,
      sessionId: "sess-past-cached",
      source: "cached_history",
      savedAtMs: now - 5 * 60_000,
    });

    const stoppedView = render(
      <SessionChatPane
        session={makeSession({ id: "sess-past-cached", title: "Stopped History", status: "Stopped" })}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(stoppedView.getByTestId("chat-saved-history-banner")).toBeTruthy();
    });
    expect(stoppedView.queryByTestId("session-chat-empty")).toBeNull();
    expect(stoppedView.getByText(/NativeMux completed/i)).toBeTruthy();
    const cachedBanner = stoppedView.getByTestId("chat-saved-history-banner").textContent ?? "";
    expect(cachedBanner).toContain("Saved history");
    expect(cachedBanner).toContain("5m ago");
    expect(cachedBanner).toContain("Left 12m");
    expect(cachedBanner).toContain("Stopped");
    stoppedView.unmount();

    // Past saved_snapshot on an Archived session with savedAtMs
    timelineSpy.mockResolvedValueOnce({
      sessionId: "sess-past-snap",
      source: "saved_snapshot",
      viewMode: "terminal",
      fingerprint: "snap:1",
      unchanged: false,
      items: [
        {
          id: "snap-1",
          role: "assistant",
          markdown: "ssh@gpu> nvidia-smi\nGPU 0: H100 OK",
          thinking: null,
          toolCalls: [],
          timestamp: null,
          turnId: null,
          streaming: false,
        },
      ],
      canSendAcp: false,
      canCancel: false,
      agentRunning: false,
      artifactDir: null,
      transcriptPath: null,
      savedAtMs: now - 2 * 3_600_000,
    });

    const archivedView = render(
      <SessionChatPane
        session={makeSession({
          id: "sess-past-snap",
          title: "Archived GPU",
          status: "Stopped",
          archived_at: "2026-11-28T18:00:00Z",
        })}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(archivedView.getByTestId("saved-snapshot-transcript")).toBeTruthy();
    });
    expect(archivedView.queryByTestId("session-chat-empty")).toBeNull();
    expect(archivedView.getByTestId("saved-snapshot-transcript").textContent).toContain(
      "GPU 0: H100 OK"
    );
    const snapBanner = archivedView.getByTestId("chat-saved-history-banner").textContent ?? "";
    expect(snapBanner).toContain("Saved terminal snapshot");
    expect(snapBanner).toContain("2h ago");
    expect(snapBanner).toContain("Archived");
  });

  it("FilePreviewPane restores fileFilter, fileShowTree, fileTreeScrollTop, and fileScrollTop across unmount/remount and session switch", async () => {
    const fileList = Array.from({ length: 30 }, (_, i) => `src/module-${i}.ts`);
    const fileLines = Array.from({ length: 80 }, (_, i) => `export const line${i} = ${i};`).join(
      "\n"
    );

    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: fileList,
      truncated: false,
    });
    vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content: fileLines,
      is_binary: false,
      truncated: false,
    });

    const rafSpy = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation((cb: FrameRequestCallback) => {
        cb(0);
        return 1;
      });

    const sessA = makeSession({ id: "sess-files-a", title: "Files A", status: "Idle" });
    const sessB = makeSession({ id: "sess-files-b", title: "Files B", status: "Idle" });

    try {
      const first = render(
        <FilePreviewPane
          session={sessA}
          theme={DEFAULT_THEME}
          selectedFilePath="src/module-1.ts"
          onSelectFile={vi.fn()}
          onInsertPathToAgent={vi.fn()}
          onNotify={vi.fn()}
        />
      );

      await waitFor(() => {
        expect(first.getByText("module-1.ts")).toBeTruthy();
        expect(first.getByText(/line79/)).toBeTruthy();
      });

      // Persist filter, tree scrollTop, and code scrollTop
      const filterInput = first.getByPlaceholderText(/Filter files/i) as HTMLInputElement;
      fireEvent.change(filterInput, { target: { value: "module-1" } });

      const treeScroll = first.getByTestId("file-preview-tree-scroll");
      treeScroll.scrollTop = 165;
      fireEvent.scroll(treeScroll);

      const contentScroll = first.getByTestId("file-preview-content-scroll");
      contentScroll.scrollTop = 340;
      fireEvent.scroll(contentScroll);

      const savedA = getSessionViewState(sessA.id);
      expect(savedA.fileFilter).toBe("module-1");
      expect(savedA.fileTreeScrollTop).toBe(165);
      expect(savedA.fileScrollTop).toBe(340);

      // Unmount & remount -> filter + both scroll offsets restore cleanly
      first.unmount();

      const second = render(
        <FilePreviewPane
          session={sessA}
          theme={DEFAULT_THEME}
          selectedFilePath="src/module-1.ts"
          onSelectFile={vi.fn()}
          onInsertPathToAgent={vi.fn()}
          onNotify={vi.fn()}
        />
      );

      await waitFor(() => {
        expect(second.getByText(/line79/)).toBeTruthy();
        expect(second.getByTestId("file-preview-tree-scroll").scrollTop).toBe(165);
        expect(second.getByTestId("file-preview-content-scroll").scrollTop).toBe(340);
      });
      expect((second.getByPlaceholderText(/Filter files/i) as HTMLInputElement).value).toBe(
        "module-1"
      );

      // Hide file tree -> persists fileShowTree: false across unmount/remount & session switch
      fireEvent.click(second.getByTitle("Hide file list"));
      expect(getSessionViewState(sessA.id).fileShowTree).toBe(false);
      expect(second.queryByTestId("file-preview-tree-scroll")).toBeNull();

      second.rerender(
        <FilePreviewPane
          session={sessB}
          theme={DEFAULT_THEME}
          selectedFilePath="src/module-0.ts"
          onSelectFile={vi.fn()}
          onInsertPathToAgent={vi.fn()}
          onNotify={vi.fn()}
        />
      );
      await waitFor(() => {
        expect(second.getByTestId("file-preview-tree-scroll")).toBeTruthy();
      });
      expect((second.getByPlaceholderText(/Filter files/i) as HTMLInputElement).value).toBe("");

      second.rerender(
        <FilePreviewPane
          session={sessA}
          theme={DEFAULT_THEME}
          selectedFilePath="src/module-1.ts"
          onSelectFile={vi.fn()}
          onInsertPathToAgent={vi.fn()}
          onNotify={vi.fn()}
        />
      );
      await waitFor(() => {
        expect(second.getByText(/line79/)).toBeTruthy();
      });
      expect(second.queryByTestId("file-preview-tree-scroll")).toBeNull();
    } finally {
      rafSpy.mockRestore();
    }
  });
});
