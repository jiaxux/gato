// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

const createdTerminals: Array<{
  options: Record<string, unknown>;
  clearTextureAtlas: ReturnType<typeof vi.fn>;
  dispose: ReturnType<typeof vi.fn>;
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
      createdTerminals.push(this);
    }
  }
  return { Terminal: MockTerminal };
});
vi.mock("@xterm/addon-fit", () => {
  class MockFitAddon {
    fit = vi.fn();
  }
  return { FitAddon: MockFitAddon };
});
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
  classifyTerminalShortcut,
  concatUint8Arrays,
  formatAttachError,
  resolveTerminalFontFamily,
} from "../TerminalPane";
import { DiffReviewPane, INITIAL_DIFF_LINES } from "../DiffReviewPane";
import { FilePreviewPane, INITIAL_PREVIEW_LINES } from "../FilePreviewPane";
import { MainStage } from "../MainStage";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import { QuickFileOpenModal } from "../modals/QuickFileOpenModal";
import { CommandPalette } from "../modals/CommandPalette";
import { ToastLeadingIcon } from "../../App";
import { gatoIpc, type GatoSession, type ThemeSummary } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";
import { getSessionTitleColor, getToolIconPath } from "../../lib/uiTypes";
import {
  resetDesktopFontSettings,
  updateDesktopFontSettings,
} from "../../hooks/useFontSettings";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "api-worker",
    project_path: "/tmp/repo-a",
    artifact_dir: "/tmp/artifacts",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/test",
    main_repo_path: "/tmp/repo-a",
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

describe("TerminalPane shortcut classification & chunk coalescing", () => {
  it("allows macOS Ctrl+* terminal control keys through while intercepting Cmd+* app, Ctrl+G Lazygit & Ctrl+H/J/K/L Vim shortcuts", () => {
    const ctrlKeys = ["p", "n", "b", "y", "\\", "-", "=", "0"];
    for (const key of ctrlKeys) {
      expect(
        classifyTerminalShortcut(
          { type: "keydown", key, metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
          true
        )
      ).toBeNull();
    }
    for (const key of ["h", "j", "k", "l", "g"]) {
      expect(
        classifyTerminalShortcut(
          { type: "keydown", key, metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
          true
        )
      ).toBe("passthrough");
    }

    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("passthrough");
    // Previous Cmd+G (Diff Review) shortcut is removed in favor of global Ctrl+G (Lazygit)
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "g", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBeNull();
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "U", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true },
        true
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: ",", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: ",", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        true
      )
    ).toBeNull();
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "=", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-in");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "-", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-out");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "0", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-reset");
  });

  it("uses Ctrl+* on Linux/non-macOS and ignores Meta+*", () => {
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "g", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: ",", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBeNull();
  });

  it("coalesces multiple Uint8Array chunks without copying single-chunk inputs", () => {
    const single = new Uint8Array([1, 2, 3]);
    expect(concatUint8Arrays([])).toEqual(new Uint8Array(0));
    expect(concatUint8Arrays([single])).toBe(single);

    const merged = concatUint8Arrays(
      [new Uint8Array([65, 66]), new Uint8Array([67, 68, 69])],
      5
    );
    expect(Array.from(merged)).toEqual([65, 66, 67, 68, 69]);
  });

  it("formats string, Error, and structured IPC attach rejections cleanly", () => {
    expect(formatAttachError("No live agent session found")).toBe(
      "No live agent session found"
    );
    expect(formatAttachError(new Error("tmux socket unavailable"))).toBe(
      "tmux socket unavailable"
    );
    expect(formatAttachError({ message: "Session is stopped" })).toBe(
      "Session is stopped"
    );
    expect(formatAttachError({ error: "resume_failed" })).toBe("resume_failed");
    expect(formatAttachError({})).toBe("Unexpected terminal attach error");
    expect(formatAttachError("   ")).toBe("Unexpected terminal attach error");
  });

  it("resolves Light-weight-capable monospace stacks with ui-monospace first on macOS and Nerd Font fallback", () => {
    const macStack = resolveTerminalFontFamily(true);
    expect(macStack.startsWith("ui-monospace,")).toBe(true);
    expect(macStack).toContain('"Symbols Nerd Font Mono"');
    expect(macStack).toContain('"JetBrains Mono"');

    const otherStack = resolveTerminalFontFamily(false);
    expect(otherStack.startsWith('"JetBrains Mono",')).toBe(true);
    expect(otherStack).toContain('"Symbols Nerd Font Mono"');
    expect(otherStack).toContain("ui-monospace");

    const customStack = resolveTerminalFontFamily(true, "Maple Mono");
    expect(customStack.startsWith('"Maple Mono", ui-monospace,')).toBe(true);
    expect(customStack).toContain('"Symbols Nerd Font Mono"');
  });
});

describe("Bounded large diff & file rendering", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("bounds initial DiffReviewPane line rendering and expands progressively", async () => {
    const totalAdded = INITIAL_DIFF_LINES + 400;
    const patchBody = [
      `@@ -1,0 +1,${totalAdded} @@`,
      ...Array.from({ length: totalAdded }, (_, i) => `+const line_${i + 1} = ${i + 1};`),
    ].join("\n");

    vi.spyOn(gatoIpc, "listDiffFiles").mockResolvedValue({
      files: [
        {
          path: "src/huge.ts",
          old_path: null,
          status: "modified",
          additions: totalAdded,
          deletions: 0,
          repo_name: null,
        },
      ],
      per_repo_bases: [
        {
          repo_name: null,
          base_branch: "main",
          repo_path: "/tmp/repo-a",
          base_override: null,
        },
      ],
      warning: null,
    });
    vi.spyOn(gatoIpc, "getDiffFile").mockResolvedValue({
      file: {
        path: "src/huge.ts",
        old_path: null,
        status: "modified",
        additions: totalAdded,
        deletions: 0,
        repo_name: null,
      },
      old_content: "",
      new_content: "",
      patch: patchBody,
      is_binary: false,
      truncated: false,
    });

    const { container, getByText, queryByText } = render(
      <DiffReviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(getByText(/Show next 1,500 lines/i)).toBeTruthy();
    });

    expect(container.querySelectorAll("pre").length).toBe(INITIAL_DIFF_LINES);

    fireEvent.click(getByText(/Show next 1,500 lines/i));
    expect(queryByText(/Show next 1,500 lines/i)).toBeNull();
    expect(container.querySelectorAll("pre").length).toBe(totalAdded + 1);
  });

  it("bounds initial FilePreviewPane line rendering before syntax highlighting", async () => {
    const totalLines = INITIAL_PREVIEW_LINES + 300;
    const content = Array.from(
      { length: totalLines },
      (_, i) => `const item_${i + 1} = "val-${i + 1}";`
    ).join("\n");

    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/large.ts"],
      truncated: false,
    });
    vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content,
      is_binary: false,
      truncated: false,
    });

    const { container, getByText, queryByText } = render(
      <FilePreviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        selectedFilePath="src/large.ts"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(getByText(/Show next 1,500 lines/i)).toBeTruthy();
    });

    expect(container.querySelectorAll("pre").length).toBe(INITIAL_PREVIEW_LINES);

    fireEvent.click(getByText(/Show all/i));
    expect(queryByText(/Show all/i)).toBeNull();
    expect(container.querySelectorAll("pre").length).toBe(totalLines);
  });
});

describe("Modal quality fixes", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("QuickFileOpenModal does not emit a duplicate toast on @path mention", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/app.ts"],
      truncated: false,
    });
    const onMention = vi.fn();
    const onNotify = vi.fn();
    const onClose = vi.fn();

    const { getByRole } = render(
      <QuickFileOpenModal
        open={true}
        session={makeSession()}
        onClose={onClose}
        onSelectFile={vi.fn()}
        onMentionInAgent={onMention}
        onNotify={onNotify}
      />
    );

    await waitFor(() => {
      expect(getByRole("button", { name: "Insert @src/app.ts into agent" })).toBeTruthy();
    });

    fireEvent.click(getByRole("button", { name: "Insert @src/app.ts into agent" }));
    expect(onMention).toHaveBeenCalledWith("src/app.ts");
    expect(onNotify).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("CommandPalette reverts unconfirmed live theme preview on external unmount", () => {
    const themes: ThemeSummary[] = [
      {
        name: "kanagawa",
        appearance: "dark",
        background: "#1f1f28",
        accent: "#7e9cd8",
        text: "#dcd7ba",
        builtin: true,
      },
      {
        name: "dracula",
        appearance: "dark",
        background: "#282a36",
        accent: "#bd93f9",
        text: "#f8f8f2",
        builtin: true,
      },
    ];
    const onSelectTheme = vi.fn();

    const { getByTitle, getByRole, unmount } = render(
      <CommandPalette
        open={true}
        sessions={[]}
        selectedSessionId={null}
        activeSession={null}
        profiles={[]}
        selectedProfile="all"
        themes={themes}
        activeThemeName="kanagawa"
        attentionCount={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={onSelectTheme}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );

    // Enter theme picker & navigate down to preview "dracula"
    fireEvent.click(getByTitle("Switch Theme"));
    fireEvent.keyDown(getByRole("dialog"), { key: "ArrowDown" });
    expect(onSelectTheme).toHaveBeenCalledWith("dracula", false);

    // Simulate closing externally (e.g., Cmd+K toggle) -> unmounts without handleClose
    unmount();
    expect(onSelectTheme).toHaveBeenLastCalledWith("kanagawa", false);
  });

  it("CommandPalette exposes Configure Fonts & Typography action and Aa pill", () => {
    const onOpenFontSettings = vi.fn();
    const onClose = vi.fn();

    const { getByRole } = render(
      <CommandPalette
        open={true}
        sessions={[]}
        selectedSessionId={null}
        activeSession={null}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa"
        attentionCount={0}
        isMac={true}
        onClose={onClose}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenFontSettings={onOpenFontSettings}
        onOpenExternal={vi.fn()}
      />
    );

    const aaButton = getByRole("button", { name: "Configure Fonts & Typography" });
    fireEvent.click(aaButton);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onOpenFontSettings).toHaveBeenCalledTimes(1);
  });
});

describe("Desktop UI polish: status title colors, no waiting pill, and toast brand icons", () => {
  afterEach(() => {
    cleanup();
  });

  it("maps session statuses to matching title CSS colors with crisp archived selection fallback", () => {
    expect(getSessionTitleColor(makeSession({ status: "Running" }))).toBe("var(--gato-running)");
    expect(getSessionTitleColor(makeSession({ status: "Starting" }))).toBe("var(--gato-running)");
    expect(getSessionTitleColor(makeSession({ status: "Waiting" }))).toBe("var(--gato-waiting)");
    expect(getSessionTitleColor(makeSession({ status: "Error" }))).toBe("var(--gato-error)");
    expect(getSessionTitleColor(makeSession({ status: "Idle" }))).toBe("var(--gato-text)");
    expect(getSessionTitleColor(makeSession({ status: "Stopped" }))).toBe("var(--gato-text)");
    expect(
      getSessionTitleColor(makeSession({ status: "Waiting", archived_at: "2026-11-29T12:00:00Z" }))
    ).toBe("var(--gato-dimmed)");
    expect(
      getSessionTitleColor(
        makeSession({ status: "Waiting", archived_at: "2026-11-29T12:00:00Z" }),
        { selected: true }
      )
    ).toBe("var(--gato-text)");
  });

  it("WorkspaceSidebar omits the top waiting pill and colors session titles by status", () => {
    const sessions: GatoSession[] = [
      makeSession({ id: "s-run", title: "runner", status: "Running" }),
      makeSession({ id: "s-wait", title: "waiter", status: "Waiting" }),
      makeSession({ id: "s-err", title: "broken", status: "Error" }),
      makeSession({ id: "s-idle", title: "calm", status: "Idle" }),
    ];

    const { getByTestId, queryByText } = render(
      <WorkspaceSidebar
        sessions={sessions}
        workspaceOrdering={[]}
        profiles={[]}
        selectedProfile="all"
        onSelectProfile={vi.fn()}
        selectedSessionId="s-run"
        onSelectSession={vi.fn()}
        runningSinceById={{ "s-run": Date.now() - 5000 }}
        gitStatusBySessionId={{}}
        isMac={true}
        daemonRunning={true}
        isTauri={false}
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

    expect(queryByText(/\d+\s+waiting/i)).toBeNull();
    expect(getByTestId("session-title-s-run").style.color).toBe("var(--gato-running)");
    expect(getByTestId("session-title-s-wait").style.color).toBe("var(--gato-waiting)");
    expect(getByTestId("session-title-s-err").style.color).toBe("var(--gato-error)");
    expect(getByTestId("session-title-s-idle").style.color).toBe("var(--gato-text)");
  });

  it("MainStage colors active header title by status, opens font settings, and live-syncs TerminalPane fonts", () => {
    createdTerminals.length = 0;
    resetDesktopFontSettings();
    const onOpenFontSettings = vi.fn();
    const { getByTestId, getByRole } = render(
      <MainStage
        session={makeSession({ title: "waiting-chat", status: "Waiting" })}
        hasPeerSessions={false}
        theme={DEFAULT_THEME}
        gitStatus={null}
        activeTab="agent"
        splitOpen={false}
        rightTab="terminal"
        selectedFilePath={null}
        detectedPorts={[]}
        sidebarCollapsed={false}
        isMac={true}
        onToggleSidebar={vi.fn()}
        onPortDetected={vi.fn()}
        onChangeTab={vi.fn()}
        onToggleSplit={vi.fn()}
        onChangeRightTab={vi.fn()}
        onSelectFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenAskAgent={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenCommandPalette={vi.fn()}
        onOpenFontSettings={onOpenFontSettings}
        onOpenNewSession={vi.fn()}
        onRefreshSessions={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    expect(getByTestId("stage-session-title").style.color).toBe("var(--gato-waiting)");

    fireEvent.click(getByRole("button", { name: "More workspace tools" }));
    fireEvent.click(getByRole("menuitem", { name: /Fonts & Typography/i }));
    expect(onOpenFontSettings).toHaveBeenCalledTimes(1);

    // Live font store updates propagate to mounted xterm instances & clear texture atlas
    expect(createdTerminals.length).toBeGreaterThanOrEqual(1);
    const term = createdTerminals[createdTerminals.length - 1]!;
    act(() => {
      updateDesktopFontSettings({
        terminalFontFamily: "Maple Mono",
        terminalFontSize: 16,
        terminalLineHeight: 1.48,
      });
    });
    expect(String(term.options.fontFamily)).toContain('"Maple Mono"');
    expect(term.options.fontSize).toBe(16);
    expect(term.options.lineHeight).toBe(1.48);
    expect(term.clearTextureAtlas).toHaveBeenCalled();
    act(() => {
      resetDesktopFontSettings();
    });
  });

  it("MainStage empty state shows Fonts quick pill that opens font settings", () => {
    const onOpenFontSettings = vi.fn();
    const { getByRole } = render(
      <MainStage
        session={null}
        hasPeerSessions={false}
        theme={DEFAULT_THEME}
        gitStatus={null}
        activeTab="agent"
        splitOpen={false}
        rightTab="terminal"
        selectedFilePath={null}
        detectedPorts={[]}
        sidebarCollapsed={false}
        isMac={true}
        onToggleSidebar={vi.fn()}
        onPortDetected={vi.fn()}
        onChangeTab={vi.fn()}
        onToggleSplit={vi.fn()}
        onChangeRightTab={vi.fn()}
        onSelectFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenAskAgent={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenCommandPalette={vi.fn()}
        onOpenFontSettings={onOpenFontSettings}
        onOpenNewSession={vi.fn()}
        onRefreshSessions={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    fireEvent.click(getByRole("button", { name: /Fonts/i }));
    expect(onOpenFontSettings).toHaveBeenCalledTimes(1);
  });

  it("resolves AI brand icon aliases and renders brand img in toasts with Lucide fallback", () => {
    expect(getToolIconPath("open-code")).toBe("/icons/opencode.png");
    expect(getToolIconPath("github-copilot")).toBe("/icons/copilot.png");
    expect(getToolIconPath("agent")).toBe("/icons/cursor.png");
    expect(getToolIconPath("kimi-code")).toBe("/icons/kimi.png");
    expect(getToolIconPath("agy")).toBe("/icons/antigravity.png");
    expect(getToolIconPath("claude-code")).toBe("/icons/claude.png");
    expect(getToolIconPath("shell")).toBeNull();

    const branded = render(
      <ToastLeadingIcon toast={{ tone: "success", tool: "claude-code" }} />
    );
    const img = branded.getByTestId("toast-brand-icon") as HTMLImageElement;
    expect(img.getAttribute("src")).toBe("/icons/claude.png");
    expect(img.width).toBe(18);
    expect(img.height).toBe(18);
    branded.unmount();

    const system = render(<ToastLeadingIcon toast={{ tone: "info" }} />);
    expect(system.queryByTestId("toast-brand-icon")).toBeNull();
    expect(system.container.querySelector("svg")).not.toBeNull();
  });

  it("MainStage uses serene 3-tab header (Agent | Shell | Diff) with Chat default, Raw PTY flip, and zero double-mount in split view", async () => {
    createdTerminals.length = 0;
    const onChangeTab = vi.fn();
    const onToggleSplit = vi.fn();
    const onChangeRightTab = vi.fn();

    const baseProps = {
      session: makeSession({ id: "sess-chat-default", title: "modern-agent" }),
      hasPeerSessions: false,
      theme: DEFAULT_THEME,
      gitStatus: null,
      splitOpen: false,
      rightTab: "agent" as const,
      selectedFilePath: null,
      detectedPorts: [] as number[],
      sidebarCollapsed: false,
      isMac: true,
      onToggleSidebar: vi.fn(),
      onPortDetected: vi.fn(),
      onChangeTab,
      onToggleSplit,
      onChangeRightTab,
      onSelectFile: vi.fn(),
      onOpenChat: vi.fn(),
      onOpenAskAgent: vi.fn(),
      onOpenQuickFile: vi.fn(),
      onOpenCommandPalette: vi.fn(),
      onOpenNewSession: vi.fn(),
      onRefreshSessions: vi.fn(),
      onNotify: vi.fn(),
    };

    // 1. Default unified Agent view (`activeTab="chat"`): serene 3-pill header, no eager xterm mount
    let view!: ReturnType<typeof render>;
    await act(async () => {
      view = render(<MainStage {...baseProps} activeTab="chat" />);
    });
    const nav = view.getByRole("navigation", { name: "Stage pane modes" });
    const tabButtons = Array.from(nav.querySelectorAll("button"));
    expect(tabButtons.map((b) => b.textContent?.trim())).toEqual(["Agent", "Shell", "Diff"]);
    expect(tabButtons[0]!.style.color).toBe("var(--gato-text)");
    expect(view.queryByTestId("raw-terminal-back-to-chat")).toBeNull();
    expect(createdTerminals.length).toBe(0);

    // More menu exposes "Toggle Raw Terminal" which flips `"chat"` -> `"agent"`
    fireEvent.click(view.getByRole("button", { name: "More workspace tools" }));
    fireEvent.click(view.getByRole("menuitem", { name: /Toggle Raw Terminal/i }));
    expect(onChangeTab).toHaveBeenCalledWith("agent");

    // 2. Raw PTY inside Agent tab (`activeTab="agent"`): Agent pill stays highlighted + floating `← Chat` pill
    onChangeTab.mockClear();
    await act(async () => {
      view.rerender(<MainStage {...baseProps} activeTab="agent" />);
    });
    const rawTabButtons = Array.from(
      view.getByRole("navigation", { name: "Stage pane modes" }).querySelectorAll("button")
    );
    expect(rawTabButtons[0]!.style.color).toBe("var(--gato-text)");
    expect(createdTerminals.length).toBe(1);
    const backToChatBtn = view.getByRole("button", { name: "Back to Agent Chat" });
    fireEvent.click(backToChatBtn);
    expect(onChangeTab).toHaveBeenCalledWith("chat");

    // Clicking Agent pill while in Raw PTY also flips smoothly back to `"chat"`
    onChangeTab.mockClear();
    fireEvent.click(rawTabButtons[0]!);
    expect(onChangeTab).toHaveBeenCalledWith("chat");

    // 3. Secondary chip close `X` returns to `"chat"`
    onChangeTab.mockClear();
    await act(async () => {
      view.rerender(<MainStage {...baseProps} activeTab="files" />);
    });
    fireEvent.click(view.getByTitle("Return to Agent view"));
    expect(onChangeTab).toHaveBeenCalledWith("chat");

    // 4. Split View `Chat | Raw PTY` after previously visiting left Raw PTY:
    // right-pane switcher offers Raw PTY/Diff/Shell/Lazygit/Files/Preview (omitting duplicate Chat),
    // and left warm TerminalPane yields so only ONE live TerminalPane exists (never double-mounted!).
    await act(async () => {
      view.rerender(
        <MainStage {...baseProps} activeTab="chat" splitOpen={true} rightTab="agent" />
      );
    });
    expect(view.getByRole("button", { name: "Raw PTY" })).toBeTruthy();
    expect(view.queryByTestId("raw-terminal-back-to-chat")).toBeNull();
    const liveAfterSplitRaw = createdTerminals.filter(
      (t) => t.dispose.mock.calls.length === 0
    );
    expect(liveAfterSplitRaw.length).toBe(1);

    // Switching right pane to Diff then back to Raw PTY reuses the warm right instance without remounting
    const countAfterSplitRaw = createdTerminals.length;
    await act(async () => {
      view.rerender(
        <MainStage {...baseProps} activeTab="chat" splitOpen={true} rightTab="diff" />
      );
    });
    await act(async () => {
      view.rerender(
        <MainStage {...baseProps} activeTab="chat" splitOpen={true} rightTab="agent" />
      );
    });
    expect(createdTerminals.length).toBe(countAfterSplitRaw);
    expect(
      createdTerminals.filter((t) => t.dispose.mock.calls.length === 0).length
    ).toBe(1);
  });

  it("CommandPalette exposes Session Chat, Toggle Raw Terminal, and Split Raw Terminal actions", () => {
    const onOpenStageTab = vi.fn();
    const onOpenSplitTab = vi.fn();
    const onToggleRawTerminal = vi.fn();
    const onClose = vi.fn();

    const { getByText } = render(
      <CommandPalette
        open={true}
        sessions={[]}
        selectedSessionId={null}
        activeSession={null}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa"
        attentionCount={0}
        isMac={true}
        onClose={onClose}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={onOpenStageTab}
        onOpenSplitTab={onOpenSplitTab}
        onToggleRawTerminal={onToggleRawTerminal}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );

    fireEvent.click(getByText("Switch to Session Chat").closest("button")!);
    expect(onOpenStageTab).toHaveBeenCalledWith("chat");

    fireEvent.click(getByText("Toggle Raw Terminal").closest("button")!);
    expect(onToggleRawTerminal).toHaveBeenCalledTimes(1);

    fireEvent.click(getByText("Split Raw Terminal Side-by-Side").closest("button")!);
    expect(onOpenSplitTab).toHaveBeenCalledWith("agent");

    fireEvent.click(getByText("Split Chat Side-by-Side").closest("button")!);
    expect(onOpenSplitTab).toHaveBeenCalledWith("chat");
    expect(onClose).toHaveBeenCalledTimes(4);
  });
});
