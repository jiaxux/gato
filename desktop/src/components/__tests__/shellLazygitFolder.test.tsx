// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

// Mock @tauri-apps/api/core invoke + Channel so we can test both IPC helpers and components
const invokeMock = vi.fn();

vi.mock("@tauri-apps/api/core", () => {
  class MockChannel<T> {
    onmessage: ((msg: T) => void) | null = null;
  }
  return {
    invoke: (...args: unknown[]) => invokeMock(...args),
    Channel: MockChannel,
  };
});

// Mock xterm.js + addons cleanly for TerminalPane & DiffStagePane tests
const mockTerms: Array<{
  options: Record<string, unknown>;
  cols: number;
  rows: number;
  writes: Array<string | Uint8Array>;
  oscHandlers: Map<number, (data: string) => boolean>;
  reset: ReturnType<typeof vi.fn>;
  focus: ReturnType<typeof vi.fn>;
  dispose: ReturnType<typeof vi.fn>;
}> = [];

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    options: Record<string, unknown>;
    cols = 100;
    rows = 30;
    writes: Array<string | Uint8Array> = [];
    oscHandlers = new Map<number, (data: string) => boolean>();
    unicode = { activeVersion: "11" };
    buffer = { active: { baseY: 0, viewportY: 0, type: "normal" } };
    parser = {
      registerOscHandler: (id: number, cb: (data: string) => boolean) => {
        this.oscHandlers.set(id, cb);
        return { dispose: () => this.oscHandlers.delete(id) };
      },
    };
    reset = vi.fn();
    focus = vi.fn();
    dispose = vi.fn();
    scrollToBottom = vi.fn();
    scrollToLine = vi.fn();
    clearTextureAtlas = vi.fn();
    refresh = vi.fn();

    constructor(opts: Record<string, unknown> = {}) {
      this.options = { ...opts };
      mockTerms.push(this);
    }
    loadAddon() {}
    open(el: HTMLElement) {
      const inner = document.createElement("div");
      inner.className = "xterm-viewport";
      el.appendChild(inner);
    }
    attachCustomKeyEventHandler() {}
    onData() {
      return { dispose() {} };
    }
    onScroll() {
      return { dispose() {} };
    }
    write(data: string | Uint8Array, cb?: () => void) {
      this.writes.push(data);
      cb?.();
    }
    writeln(line: string) {
      this.writes.push(line);
    }
  }
  return { Terminal: MockTerminal };
});

vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    fit() {}
  },
}));
vi.mock("@xterm/addon-web-links", () => ({
  WebLinksAddon: class {},
}));
vi.mock("@xterm/addon-unicode11", () => ({
  Unicode11Addon: class {},
}));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class {
    onContextLoss() {}
    clearTextureAtlas() {}
    dispose() {}
  },
}));

import {
  gatoIpc,
  type GatoSession,
  type PtyEvent,
  type SessionDirResponse,
} from "../../lib/ipc";
import { GATO_INJECT_CHAT_PROMPT_EVENT } from "../../lib/chatAttachments";
import { DEFAULT_THEME } from "../../lib/theme";
import {
  TerminalPane,
  buildLazygitThemePayload,
  buildTerminalSlotKey,
  classifyLazygitExit,
} from "../TerminalPane";
import { DiffStagePane } from "../DiffStagePane";
import { FilePreviewPane } from "../FilePreviewPane";

class MockResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

if (typeof window !== "undefined" && !("ResizeObserver" in window)) {
  (window as unknown as { ResizeObserver: typeof MockResizeObserver }).ResizeObserver =
    MockResizeObserver;
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "gato-ui",
    project_path: "/Users/dev/Code/gato",
    artifact_dir: "/tmp/gato-artifacts",
    group_path: "gato",
    tool: "claude",
    status: "Running",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-14T00:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: "feat/ux-polish",
    main_repo_path: "/Users/dev/Code/gato",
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
    view: "structured",
    acp_capable: true,
    acp_can_fork: false,
    acp_session_id: null,
    acp_agent: null,
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    remote_machine_host: null,
    remote_session_id: null,
    ...overrides,
  };
}

describe("IPC Contract Additions (#56 Section A)", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue({});
  });

  it("forwards terminalIndex on ptyAttach, exposes closeTerminal, syncLazygitTheme, listSessionDir, and defaults sendChatMessage sourceTool to desktop", async () => {
    invokeMock.mockResolvedValue({ ok: true });

    await gatoIpc.ptyAttach(
      {
        sessionId: "sess-a",
        paneKind: "terminal",
        terminalIndex: 2,
        cols: 120,
        rows: 40,
      },
      () => {},
    );
    expect(invokeMock).toHaveBeenCalledWith(
      "pty_attach",
      expect.objectContaining({
        sessionId: "sess-a",
        paneKind: "terminal",
        terminalIndex: 2,
        cols: 120,
        rows: 40,
      }),
    );

    await gatoIpc.closeTerminal("sess-a", 2);
    expect(invokeMock).toHaveBeenCalledWith("close_terminal", {
      sessionId: "sess-a",
      index: 2,
    });

    await gatoIpc.ptyKill("sess-a:lazygit:0");
    expect(invokeMock).toHaveBeenCalledWith("pty_kill", {
      key: "sess-a:lazygit:0",
    });

    const lgTheme = buildLazygitThemePayload(DEFAULT_THEME, "JetBrains Mono");
    await gatoIpc.syncLazygitTheme(lgTheme);
    expect(invokeMock).toHaveBeenCalledWith("sync_lazygit_theme", {
      accent: DEFAULT_THEME.accent,
      border: DEFAULT_THEME.border,
      waiting: DEFAULT_THEME.waiting,
      selection: DEFAULT_THEME.selection,
      sessionSelection: DEFAULT_THEME.session_selection,
      diffDelete: DEFAULT_THEME.diff_delete,
      isLight: false,
      nerdFont: true,
    });

    await gatoIpc.listSessionDir("sess-a", "src/components", true);
    expect(invokeMock).toHaveBeenCalledWith("list_session_dir", {
      sessionId: "sess-a",
      relPath: "src/components",
      showHidden: true,
    });

    await gatoIpc.sendChatMessage({ to: "peer-1", body: "hello" });
    expect(invokeMock).toHaveBeenCalledWith("send_chat_message", {
      payload: {
        to: "peer-1",
        body: "hello",
        source_tool: "desktop",
      },
      sourceTool: "desktop",
    });

    await gatoIpc.sendChatMessage(
      { to: "peer-1", body: "override" },
      "custom-client",
    );
    expect(invokeMock).toHaveBeenCalledWith("send_chat_message", {
      payload: {
        to: "peer-1",
        body: "override",
        source_tool: "custom-client",
      },
      sourceTool: "custom-client",
    });
  });
});

describe("TerminalPane multi-terminal keying, pure Raw Shell & Lazygit", () => {
  beforeEach(() => {
    mockTerms.length = 0;
    invokeMock.mockReset();
    invokeMock.mockResolvedValue({});
    (window as unknown as { __TAURI_INTERNALS__?: object }).__TAURI_INTERNALS__ =
      {};
  });

  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: object })
      .__TAURI_INTERNALS__;
    cleanup();
    vi.restoreAllMocks();
  });

  it("keys warm slots by (sessionId, paneKind, terminalIndex) and passes terminalIndex to ptyAttach", async () => {
    expect(buildTerminalSlotKey("s1", "terminal", 0)).toBe("s1:terminal:0");
    expect(buildTerminalSlotKey("s1", "terminal", 1)).toBe("s1:terminal:1");
    expect(buildTerminalSlotKey("s1", "terminal", 2)).toBe("s1:terminal:2");

    const attachSpy = vi
      .spyOn(gatoIpc, "ptyAttach")
      .mockImplementation(async (params) => ({
        key: `${params.sessionId}:${params.paneKind}:${params.terminalIndex ?? 0}`,
        tmux_session: "gato-t",
        reused_warm: false,
      }));
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);

    const session = makeSession({ id: "sess-multi" });
    const { rerender, container } = render(
      <TerminalPane
        session={session}
        paneKind="terminal"
        terminalIndex={0}
        theme={DEFAULT_THEME}
      />,
    );

    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(1);
    });
    expect(attachSpy.mock.calls[0]![0]).toMatchObject({
      sessionId: "sess-multi",
      paneKind: "terminal",
      terminalIndex: 0,
    });

    rerender(
      <TerminalPane
        session={session}
        paneKind="terminal"
        terminalIndex={1}
        theme={DEFAULT_THEME}
      />,
    );

    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(2);
    });
    expect(attachSpy.mock.calls[1]![0]).toMatchObject({
      sessionId: "sess-multi",
      paneKind: "terminal",
      terminalIndex: 1,
    });

    // Both slots stay warm in the DOM with distinct keys
    expect(container.querySelector('[data-slot-key="sess-multi:terminal:0"]')).toBeTruthy();
    expect(container.querySelector('[data-slot-key="sess-multi:terminal:1"]')).toBeTruthy();
    // Crisp 400 fontWeight for raw shell
    expect(mockTerms[0]!.options.fontWeight).toBe("400");
  });

  it("never blocks Raw Shell on Stopped or Archived sessions and shows clean Shell exited bar with resilient New Shell recovery", async () => {
    const snapSpy = vi.spyOn(gatoIpc, "ptyGetSnapshot").mockResolvedValue(null);
    const openTermSpy = vi
      .spyOn(gatoIpc, "openTerminal")
      .mockRejectedValue(new Error("Remote machine 'gpu' is not connected via daemon tunnel"));

    let ptyCallback: ((ev: PtyEvent) => void) | null = null;
    const attachSpy = vi
      .spyOn(gatoIpc, "ptyAttach")
      .mockImplementation(async (params, cb) => {
        ptyCallback = cb;
        return {
          key: `${params.sessionId}:terminal:${params.terminalIndex ?? 0}`,
          tmux_session: "direct-ssh",
          reused_warm: false,
        };
      });
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);

    const stoppedRemoteCliSession = makeSession({
      id: "remote::gpu::stopped-1",
      status: "Stopped",
      archived_at: "2026-12-10T00:00:00Z",
      ssh_host: "gpu",
      remote_machine_host: "gpu",
    });
    const onNotify = vi.fn();

    render(
      <TerminalPane
        session={stoppedRemoteCliSession}
        paneKind="terminal"
        terminalIndex={2}
        theme={DEFAULT_THEME}
        onNotify={onNotify}
      />,
    );

    // Immediately attaches raw shell without snapshot-first blocking
    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(1);
    });
    expect(snapSpy).not.toHaveBeenCalled();
    expect(screen.queryByTestId("terminal-paused-pill")).toBeNull();
    expect(screen.queryByText(/Dialogue paused/i)).toBeNull();

    // OSC 133 non-zero exit in raw shell must NOT spam error toasts
    act(() => {
      mockTerms[0]!.oscHandlers.get(133)?.("D;130");
    });
    expect(onNotify).not.toHaveBeenCalled();

    // Exiting the shell (Ctrl+D / exit) renders clean "Shell exited · [New Shell ↵]" bar
    act(() => {
      ptyCallback?.({ event: "exited", reason: "EOF" });
    });

    await waitFor(() => {
      expect(screen.getByTestId("terminal-shell-exited-bar")).toBeTruthy();
    });
    expect(screen.getByTestId("terminal-shell-exited-bar").textContent).toContain(
      "Shell exited",
    );
    expect(screen.getByTestId("terminal-shell-exited-bar").textContent).toContain(
      "New Shell",
    );
    expect(screen.queryByText(/Dialogue paused/i)).toBeNull();

    // Clicking "New Shell" calls openTerminal(sessionId, 2), catches CLI-only daemon error, and still calls ptyAttach!
    await act(async () => {
      fireEvent.click(screen.getByTestId("terminal-new-shell-btn"));
    });

    await waitFor(() => {
      expect(openTermSpy).toHaveBeenCalledWith("remote::gpu::stopped-1", 2);
      expect(attachSpy).toHaveBeenCalledTimes(2);
    });
    expect(screen.queryByTestId("terminal-shell-exited-bar")).toBeNull();
  });
});

describe("DiffStagePane default Lazygit, Patch toggle & missing-binary fallback", () => {
  beforeEach(() => {
    mockTerms.length = 0;
    invokeMock.mockReset();
    invokeMock.mockResolvedValue({});
    (window as unknown as { __TAURI_INTERNALS__?: object }).__TAURI_INTERNALS__ =
      {};
  });

  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: object })
      .__TAURI_INTERNALS__;
    cleanup();
    vi.restoreAllMocks();
  });

  it("defaults to theme-matched Lazygit with tight padding & zero utility clutter, toggles to Patch, and falls back on missing binary", async () => {
    expect(classifyLazygitExit("GATO_LG_NOT_INSTALLED\n", "")).toBe(
      "not-installed",
    );
    expect(classifyLazygitExit("GATO_LG_NOT_GIT_REPO\n", "")).toBe(
      "not-git-repo",
    );
    expect(classifyLazygitExit("", "exited with status 0")).toBe("closed");

    const syncThemeSpy = vi
      .spyOn(gatoIpc, "syncLazygitTheme")
      .mockResolvedValue({ path: "/tmp/lazygit-theme.yml" });
    let ptyCallback: ((ev: PtyEvent) => void) | null = null;
    const attachSpy = vi
      .spyOn(gatoIpc, "ptyAttach")
      .mockImplementation(async (_params, cb) => {
        ptyCallback = cb;
        return {
          key: "sess-1:lazygit:0",
          tmux_session: "direct-lg",
          reused_warm: false,
        };
      });
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "listDiffFiles").mockResolvedValue({
      files: [],
      per_repo_bases: [],
      warning: null,
    });

    const onModeChange = vi.fn();
    const { container } = render(
      <DiffStagePane
        session={makeSession()}
        theme={DEFAULT_THEME}
        onModeChange={onModeChange}
      />,
    );

    // Defaults to Lazygit mode with slim header switcher + Restart button
    expect(screen.getByTestId("diff-stage-pane").getAttribute("data-diff-mode")).toBe(
      "lazygit",
    );
    expect(screen.getByTestId("diff-stage-restart-lazygit")).toBeTruthy();

    await waitFor(() => {
      expect(syncThemeSpy).toHaveBeenCalled();
      expect(attachSpy).toHaveBeenCalled();
    });
    expect(attachSpy.mock.calls[0]![0]).toMatchObject({ paneKind: "lazygit" });
    // Zero floating utility bar clutter + tight px-1.5 py-1 padding + crisp 400 weight
    expect(screen.queryByTestId("terminal-utility-bar")).toBeNull();
    const slotWrapper = container.querySelector('[data-slot-key="sess-1:lazygit:0"]');
    expect(slotWrapper?.className).toContain("px-1.5");
    expect(slotWrapper?.className).toContain("py-1");
    expect(mockTerms[0]!.options.fontWeight).toBe("400");

    // Emit GATO_LG_NOT_INSTALLED sentinel and exit -> shows opaque Install card with Switch to Patch View
    act(() => {
      ptyCallback?.({
        event: "data",
        data: window.btoa("GATO_LG_NOT_INSTALLED\r\n"),
      });
      ptyCallback?.({ event: "exited", reason: "code 127" });
    });

    await waitFor(() => {
      expect(screen.getByTestId("lazygit-not-installed-overlay")).toBeTruthy();
    });
    expect(screen.getByTestId("lazygit-install-command").textContent).toContain(
      "lazygit",
    );
    expect(screen.queryByText(/Dialogue paused/i)).toBeNull();

    // 1-click fallback to Patch mode
    fireEvent.click(screen.getByTestId("lazygit-switch-to-patch-btn"));
    await waitFor(() => {
      expect(
        screen.getByTestId("diff-stage-pane").getAttribute("data-diff-mode"),
      ).toBe("patch");
    });
    expect(onModeChange).toHaveBeenCalledWith("patch");
    expect(screen.queryByTestId("diff-stage-restart-lazygit")).toBeNull();

    // Toggle back to Lazygit cleanly
    fireEvent.click(screen.getByTestId("diff-stage-mode-lazygit"));
    await waitFor(() => {
      expect(
        screen.getByTestId("diff-stage-pane").getAttribute("data-diff-mode"),
      ).toBe("lazygit");
    });
    expect(onModeChange).toHaveBeenCalledWith("lazygit");
  });

  it("shows Not a Git repository overlay on GATO_LG_NOT_GIT_REPO and restarts Lazygit on Restart click", async () => {
    vi.spyOn(gatoIpc, "syncLazygitTheme").mockResolvedValue({
      path: "/tmp/lazygit-theme.yml",
    });
    let ptyCallback: ((ev: PtyEvent) => void) | null = null;
    const callOrder: string[] = [];
    const attachSpy = vi
      .spyOn(gatoIpc, "ptyAttach")
      .mockImplementation(async (_params, cb) => {
        callOrder.push("ptyAttach");
        ptyCallback = cb;
        return {
          key: "sess-nogit:lazygit:0",
          tmux_session: "direct-lg",
          reused_warm: false,
        };
      });
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);
    const killSpy = vi
      .spyOn(gatoIpc, "ptyKill")
      .mockImplementation(async () => {
        callOrder.push("ptyKill");
      });

    render(
      <DiffStagePane
        session={makeSession({ id: "sess-nogit" })}
        theme={DEFAULT_THEME}
      />,
    );

    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(1);
    });

    act(() => {
      ptyCallback?.({
        event: "data",
        data: window.btoa("GATO_LG_NOT_GIT_REPO\r\n"),
      });
      ptyCallback?.({ event: "exited", reason: "code 1" });
    });

    await waitFor(() => {
      expect(screen.getByTestId("lazygit-not-git-overlay")).toBeTruthy();
    });
    expect(screen.getByTestId("lazygit-not-git-overlay").textContent).toContain(
      "Not a Git repository",
    );

    // Clicking Restart terminates the existing PTY via `ptyKill` BEFORE re-attaching Lazygit
    await act(async () => {
      fireEvent.click(screen.getByTestId("diff-stage-restart-lazygit"));
    });

    await waitFor(() => {
      expect(attachSpy).toHaveBeenCalledTimes(2);
    });
    expect(killSpy).toHaveBeenCalledWith("sess-nogit:lazygit:0");
    expect(callOrder).toEqual(["ptyAttach", "ptyKill", "ptyAttach"]);
    expect(screen.queryByTestId("lazygit-not-git-overlay")).toBeNull();
  });

  it("shows clean Lazygit closed bar on normal q exit (never Dialogue paused)", async () => {
    vi.spyOn(gatoIpc, "syncLazygitTheme").mockResolvedValue({
      path: "/tmp/lazygit-theme.yml",
    });
    let ptyCallback: ((ev: PtyEvent) => void) | null = null;
    vi.spyOn(gatoIpc, "ptyAttach").mockImplementation(async (_params, cb) => {
      ptyCallback = cb;
      return {
        key: "sess-q:lazygit:0",
        tmux_session: "direct-lg",
        reused_warm: false,
      };
    });
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);

    render(
      <DiffStagePane
        session={makeSession({ id: "sess-q" })}
        theme={DEFAULT_THEME}
      />,
    );

    await waitFor(() => {
      expect(ptyCallback).not.toBeNull();
    });

    act(() => {
      ptyCallback?.({ event: "exited", reason: "exited with code 0" });
    });

    await waitFor(() => {
      expect(screen.getByTestId("lazygit-closed-overlay")).toBeTruthy();
    });
    expect(screen.getByTestId("lazygit-closed-overlay").textContent).toContain(
      "Lazygit closed",
    );
    expect(screen.getByTestId("lazygit-reopen-btn")).toBeTruthy();
    expect(screen.getByTestId("lazygit-switch-to-patch-btn")).toBeTruthy();
    expect(screen.queryByText(/Dialogue paused/i)).toBeNull();
  });
});

describe("FilePreviewPane lazy folder tree, breadcrumbs, hover actions & remote safety", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue({});
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("lazily expands subfolders, drills in with breadcrumbs & Up (..), toggles hidden/collapse, and dispatches @mention", async () => {
    const listDirSpy = vi
      .spyOn(gatoIpc, "listSessionDir")
      .mockImplementation(async (_sid, relPath, showHidden) => {
        if (!relPath) {
          return {
            dir: "/Users/dev/Code/gato",
            entries: [
              ...(showHidden
                ? [{ name: ".env", path: ".env", is_dir: false }]
                : []),
              { name: "src", path: "src", is_dir: true },
              { name: "README.md", path: "README.md", is_dir: false, size: 1200 },
            ],
          };
        }
        if (relPath === "src") {
          return {
            dir: "/Users/dev/Code/gato/src",
            entries: [
              { name: "components", path: "src/components", is_dir: true },
              { name: "main.ts", path: "src/main.ts", is_dir: false, size: 420 },
            ],
          };
        }
        if (relPath === "src/components") {
          return {
            dir: "/Users/dev/Code/gato/src/components",
            entries: [
              {
                name: "DiffStagePane.tsx",
                path: "src/components/DiffStagePane.tsx",
                is_dir: false,
              },
            ],
          };
        }
        return { dir: "/Users/dev/Code/gato", entries: [] };
      });

    const onSelectFile = vi.fn();
    const onInsertPathToAgent = vi.fn();
    const injectedEvents: Array<{ sessionId: string; prompt: string }> = [];
    const onInject = (ev: Event) => {
      injectedEvents.push(
        (ev as CustomEvent<{ sessionId: string; prompt: string }>).detail,
      );
    };
    window.addEventListener(GATO_INJECT_CHAT_PROMPT_EVENT, onInject);

    try {
      render(
        <FilePreviewPane
          session={makeSession({ id: "sess-tree-1" })}
          theme={DEFAULT_THEME}
          selectedFilePath={null}
          onSelectFile={onSelectFile}
          onInsertPathToAgent={onInsertPathToAgent}
          onNotify={vi.fn()}
        />,
      );

      // Root loads lazily; subfolders NOT fetched yet
      await waitFor(() => {
        expect(screen.getByTestId("tree-row-src")).toBeTruthy();
        expect(screen.getByTestId("tree-row-README.md")).toBeTruthy();
      });
      expect(listDirSpy).toHaveBeenCalledTimes(1);
      expect(screen.queryByTestId("tree-row-src/main.ts")).toBeNull();
      expect(screen.queryByTestId("folder-up-btn")).toBeNull();

      // Single-click "src" expands inline & lazily calls listSessionDir("sess-tree-1", "src", false)
      fireEvent.click(screen.getByText("src"));
      await waitFor(() => {
        expect(screen.getByTestId("tree-row-src/components")).toBeTruthy();
        expect(screen.getByTestId("tree-row-src/main.ts")).toBeTruthy();
      });
      expect(listDirSpy).toHaveBeenCalledWith("sess-tree-1", "src", false);

      // Per-row hover @mention action dispatches gato:inject-chat-prompt
      fireEvent.click(screen.getByTestId("tree-row-mention-src/main.ts"));
      expect(injectedEvents).toEqual([
        { sessionId: "sess-tree-1", prompt: "@src/main.ts ", autoSend: false },
      ]);

      // Collapse all collapses expanded dirs cleanly
      fireEvent.click(screen.getByTestId("folder-collapse-all"));
      expect(screen.queryByTestId("tree-row-src/main.ts")).toBeNull();

      // Double-click "src" drills into subfolder with clickable breadcrumbs + Up (..)
      fireEvent.doubleClick(screen.getByText("src"));
      await waitFor(() => {
        expect(screen.getByTestId("folder-up-btn")).toBeTruthy();
        expect(screen.getByTestId("folder-breadcrumb-src")).toBeTruthy();
        expect(screen.getByTestId("tree-row-src/components")).toBeTruthy();
      });

      // Click Up (..) ascends cleanly back to workspace root
      fireEvent.click(screen.getByTestId("folder-up-btn"));
      await waitFor(() => {
        expect(screen.queryByTestId("folder-up-btn")).toBeNull();
        expect(screen.getByTestId("tree-row-README.md")).toBeTruthy();
      });

      // Toggle Show Hidden (.) re-fetches with showHidden=true and reveals .env
      fireEvent.click(screen.getByTestId("folder-toggle-hidden"));
      await waitFor(() => {
        expect(screen.getByTestId("tree-row-.env")).toBeTruthy();
      });
      expect(listDirSpy).toHaveBeenCalledWith("sess-tree-1", undefined, true);
    } finally {
      window.removeEventListener(GATO_INJECT_CHAT_PROMPT_EVENT, onInject);
    }
  });

  it("guards remote sessions from local-only launchers & local media probes and discards stale responses on session switch", async () => {
    let resolveSlowSessionA: ((v: SessionDirResponse) => void) | null = null;
    vi.spyOn(gatoIpc, "listSessionDir").mockImplementation((sid) => {
      if (sid === "remote::hostA::slow") {
        return new Promise<SessionDirResponse>((resolve) => {
          resolveSlowSessionA = resolve;
        });
      }
      return Promise.resolve({
        dir: "/srv/hostB/repo",
        entries: [
          { name: "diagram.png", path: "assets/diagram.png", is_dir: false },
        ],
      });
    });
    const resolveLocalMediaSpy = vi.spyOn(gatoIpc, "resolveLocalMedia");
    const customResolveMedia = vi.fn();

    const remoteA = makeSession({
      id: "remote::hostA::slow",
      project_path: "/srv/hostA/repo",
      ssh_host: "hostA",
      remote_machine_host: "hostA",
    });
    const remoteB = makeSession({
      id: "remote::hostB::fast",
      project_path: "/srv/hostB/repo",
      ssh_host: "hostB",
      remote_machine_host: "hostB",
    });

    const { rerender } = render(
      <FilePreviewPane
        session={remoteA}
        theme={DEFAULT_THEME}
        selectedFilePath="assets/diagram.png"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={customResolveMedia}
      />,
    );

    // Switch immediately to remoteB BEFORE remoteA resolves
    rerender(
      <FilePreviewPane
        session={remoteB}
        theme={DEFAULT_THEME}
        selectedFilePath="assets/diagram.png"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={customResolveMedia}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("tree-row-assets/diagram.png")).toBeTruthy();
    });

    // Now resolve stale session A late — must NEVER overwrite session B's tree!
    await act(async () => {
      resolveSlowSessionA?.({
        dir: "/srv/hostA/repo",
        entries: [{ name: "STALE_FILE.txt", path: "STALE_FILE.txt", is_dir: false }],
      });
      await Promise.resolve();
    });

    expect(screen.queryByTestId("tree-row-STALE_FILE.txt")).toBeNull();
    expect(screen.getByTestId("tree-row-assets/diagram.png")).toBeTruthy();

    // Remote media renders solid-opaque Remote Media Info Card and NEVER probes local disk or shows Finder/Default App
    expect(screen.getByTestId("remote-media-info-card")).toBeTruthy();
    expect(screen.getByTestId("remote-media-info-card").textContent).toContain(
      "hostB:/srv/hostB/repo/assets/diagram.png",
    );
    expect(resolveLocalMediaSpy).not.toHaveBeenCalled();
    expect(customResolveMedia).not.toHaveBeenCalled();
    expect(screen.queryByLabelText("Open in Default App")).toBeNull();
    expect(screen.queryByLabelText("Reveal in Finder")).toBeNull();
    expect(screen.queryByLabelText("Open in Editor")).toBeNull();
  });
});
