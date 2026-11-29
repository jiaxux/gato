import React from "react";
import { describe, expect, it, vi, afterEach } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/react";
import type { GatoSession } from "../../lib/ipc";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import { CommandPalette } from "../modals/CommandPalette";

afterEach(() => {
  cleanup();
});

function makeSession(id: string, title: string): GatoSession {
  return {
    id,
    title,
    project_path: `/tmp/${title}`,
    artifact_dir: `/tmp/${title}/.gato`,
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T12:00:00Z",
    idle_entered_at: "2026-11-29T12:00:00Z",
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
  };
}

describe("WorkspaceSidebar Vim keyboard navigation", () => {
  it("supports j/k/g/G session stepping, l/Enter focus-right, and / to focus filter", () => {
    const sessions = [
      makeSession("s1", "alpha"),
      makeSession("s2", "beta"),
      makeSession("s3", "gamma"),
    ];
    const onSelectSession = vi.fn();
    const onFocusPrimaryPane = vi.fn();

    function StatefulSidebarHarness() {
      const [selected, setSelected] = React.useState<string | null>("s1");
      return (
        <div data-gato-pane="sidebar" tabIndex={-1}>
          <WorkspaceSidebar
            sessions={sessions}
            workspaceOrdering={[]}
            profiles={[]}
            selectedProfile="all"
            onSelectProfile={vi.fn()}
            selectedSessionId={selected}
            onSelectSession={(id) => {
              onSelectSession(id);
              setSelected(id);
            }}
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
            onFocusPrimaryPane={onFocusPrimaryPane}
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
        </div>
      );
    }

    const rafSpy = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation((cb) => {
        cb(0);
        return 1;
      });

    try {
      const { container } = render(<StatefulSidebarHarness />);

      const cards = container.querySelectorAll<HTMLElement>("[data-session-id]");
      expect(cards.length).toBe(3);

      // Focus first rendered session card and step down with `j`
      const firstId = cards[0]!.getAttribute("data-session-id")!;
      const secondId = cards[1]!.getAttribute("data-session-id")!;
      const lastId = cards[2]!.getAttribute("data-session-id")!;

      cards[0]!.focus();
      fireEvent.keyDown(cards[0]!, { key: "j" });
      expect(onSelectSession).toHaveBeenCalledWith(secondId);

      // Jump to bottom with `G` and back to top with `g`
      fireEvent.keyDown(cards[0]!, { key: "G", shiftKey: true });
      expect(onSelectSession).toHaveBeenCalledWith(lastId);

      fireEvent.keyDown(cards[2]!, { key: "g" });
      expect(onSelectSession).toHaveBeenCalledWith(firstId);

      // Focus primary pane right with `l` and `Enter`
      fireEvent.keyDown(cards[0]!, { key: "l" });
      expect(onFocusPrimaryPane).toHaveBeenCalledTimes(1);

      fireEvent.keyDown(cards[0]!, { key: "Enter" });
      expect(onFocusPrimaryPane).toHaveBeenCalledTimes(2);

      // Press `/` to focus filter input, then typing `j` inside filter must not step sessions
      onSelectSession.mockClear();
      fireEvent.keyDown(cards[0]!, { key: "/" });
      const searchInput = container.querySelector<HTMLInputElement>(
        'input[placeholder="Filter sessions…"]'
      );
      expect(document.activeElement).toBe(searchInput);

      fireEvent.keyDown(searchInput!, { key: "j" });
      expect(onSelectSession).not.toHaveBeenCalled();
    } finally {
      rafSpy.mockRestore();
    }
  });
});

describe("CommandPalette Ctrl+J/K navigation", () => {
  it("moves active selection with Ctrl+J and Ctrl+K", () => {
    const onSelectSession = vi.fn();
    const onClose = vi.fn();
    const sessions = [makeSession("s1", "alpha"), makeSession("s2", "beta")];

    const { getByRole } = render(
      <CommandPalette
        open={true}
        sessions={sessions}
        selectedSessionId="s1"
        activeSession={sessions[0]!}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa-wave"
        attentionCount={0}
        isMac={true}
        onClose={onClose}
        onSelectSession={onSelectSession}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );

    const dialog = getByRole("dialog");
    // Item 0 is `alpha`, Ctrl+J moves to item 1 (`beta`), Enter selects `beta`
    fireEvent.keyDown(dialog, { key: "j", ctrlKey: true });
    fireEvent.keyDown(dialog, { key: "Enter" });
    expect(onSelectSession).toHaveBeenCalledWith("s2");
    expect(onClose).toHaveBeenCalled();
  });
});
