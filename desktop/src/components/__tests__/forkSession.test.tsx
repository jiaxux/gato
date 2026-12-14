// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

import { canForkSession } from "../../lib/uiTypes";
import { CommandPalette } from "../modals/CommandPalette";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import type { GatoSession, ThemeSummary } from "../../lib/ipc";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "aoe-app",
    project_path: "/Users/dev/gato",
    artifact_dir: "/tmp/artifacts",
    group_path: "",
    tool: "antigravity",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: null,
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
    has_terminal: true,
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
    ...overrides,
  };
}

const THEMES: ThemeSummary[] = [
  {
    name: "kanagawa-wave",
    appearance: "dark",
    background: "#1f1f28",
    accent: "#7e9cd8",
    text: "#dcd7ba",
    builtin: true,
  },
];

describe("canForkSession eligibility gating", () => {
  it("allows forkable terminal agents (local and synced remote_machine_host)", () => {
    for (const tool of ["claude", "codex", "opencode", "antigravity", "Claude"]) {
      expect(canForkSession(makeSession({ tool, view: "terminal" }))).toBe(true);
    }
    expect(
      canForkSession(
        makeSession({
          tool: "claude",
          view: "terminal",
          ssh_host: "dev-vm",
          remote_machine_host: "dev-vm",
          remote_session_id: "r1",
        })
      )
    ).toBe(true);
  });

  it("rejects non-forkable terminal tools, unmanaged SSH sessions, trashed sessions, and null", () => {
    expect(canForkSession(null)).toBe(false);
    expect(canForkSession(undefined)).toBe(false);
    for (const tool of ["gemini", "cursor", "shell", "aider", "kimi"]) {
      expect(canForkSession(makeSession({ tool }))).toBe(false);
    }
    expect(
      canForkSession(makeSession({ tool: "claude", ssh_host: "prod-box" }))
    ).toBe(false);
    expect(
      canForkSession(
        makeSession({ tool: "antigravity", trashed_at: "2026-11-29T12:00:00Z" })
      )
    ).toBe(false);
  });

  it("gates structured sessions on both acp_can_fork and acp_session_id", () => {
    expect(
      canForkSession(
        makeSession({
          tool: "claude",
          view: "structured",
          acp_can_fork: true,
          acp_session_id: "acp-parent-1",
        })
      )
    ).toBe(true);
    expect(
      canForkSession(
        makeSession({
          tool: "claude",
          view: "structured",
          acp_can_fork: true,
          acp_session_id: null,
        })
      )
    ).toBe(false);
    expect(
      canForkSession(
        makeSession({
          tool: "claude",
          view: "structured",
          acp_can_fork: false,
          acp_session_id: "acp-parent-1",
        })
      )
    ).toBe(false);
  });
});

describe("CommandPalette Fork Session action", () => {
  afterEach(() => {
    cleanup();
  });

  function renderPalette(
    activeSession: GatoSession | null,
    opts?: { forkingSessionId?: string | null; onForkSession?: (id: string) => void }
  ) {
    const onClose = vi.fn();
    const onForkSession = opts?.onForkSession ?? vi.fn();
    render(
      <CommandPalette
        open={true}
        sessions={activeSession ? [activeSession] : []}
        selectedSessionId={activeSession?.id ?? null}
        activeSession={activeSession}
        profiles={[{ name: "main", is_default: true, description: null }]}
        selectedProfile="main"
        themes={THEMES}
        activeThemeName="kanagawa-wave"
        attentionCount={0}
        forkingSessionId={opts?.forkingSessionId ?? null}
        onClose={onClose}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onForkSession={onForkSession}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );
    return { onClose, onForkSession };
  }

  it("shows Fork Session for forkable active session and triggers callback", () => {
    const session = makeSession({ id: "sess-agy", tool: "antigravity" });
    const { onClose, onForkSession } = renderPalette(session);

    const btn = screen.getByText("Fork Session").closest("button");
    expect(btn).not.toBeNull();
    fireEvent.click(btn!);

    expect(onForkSession).toHaveBeenCalledWith("sess-agy");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("hides Fork Session for non-forkable or SSH active sessions", () => {
    renderPalette(makeSession({ id: "sess-gem", tool: "gemini" }));
    expect(screen.queryByText("Fork Session")).toBeNull();
    cleanup();

    renderPalette(makeSession({ id: "sess-ssh", tool: "claude", ssh_host: "host" }));
    expect(screen.queryByText("Fork Session")).toBeNull();
  });

  it("prevents duplicate trigger while a fork is already in flight", () => {
    const session = makeSession({ id: "sess-agy", tool: "antigravity" });
    const { onForkSession } = renderPalette(session, {
      forkingSessionId: "sess-agy",
    });

    const btn = screen.getByText("Forking Session…").closest("button");
    expect(btn).not.toBeNull();
    fireEvent.click(btn!);
    expect(onForkSession).not.toHaveBeenCalled();
  });
});

describe("WorkspaceSidebar context menu Fork gating", () => {
  afterEach(() => {
    cleanup();
  });

  function renderSidebar(
    sessions: GatoSession[],
    opts?: { forkingSessionId?: string | null; onForkSession?: (id: string) => void }
  ) {
    const onForkSession = opts?.onForkSession ?? vi.fn();
    render(
      <WorkspaceSidebar
        sessions={sessions}
        workspaceOrdering={[]}
        profiles={[{ name: "main", is_default: true, description: null }]}
        selectedProfile="main"
        onSelectProfile={vi.fn()}
        selectedSessionId={sessions[0]?.id ?? null}
        onSelectSession={vi.fn()}
        runningSinceById={{}}
        gitStatusBySessionId={{}}
        isMac={true}
        daemonRunning={true}
        isTauri={true}
        defaultSnoozeMinutes={30}
        deleteToTrash={true}
        configLoaded={true}
        initialInactiveCollapsed={false}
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
        forkingSessionId={opts?.forkingSessionId ?? null}
        onForkSession={onForkSession}
        onTrashSession={vi.fn()}
        onRestoreSession={vi.fn()}
        onDeleteSession={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );
    return { onForkSession };
  }

  it("shows Fork Session on right-click of forkable local and synced remote sessions and dispatches onForkSession", () => {
    const local = makeSession({ id: "sess-1", title: "aoe-app", tool: "antigravity" });
    const syncedRemote = makeSession({
      id: "remote::dev-vm::r1",
      title: "synced-claude",
      tool: "claude",
      ssh_host: "dev-vm",
      remote_machine_host: "dev-vm",
      remote_session_id: "r1",
    });
    const { onForkSession } = renderSidebar([local, syncedRemote]);

    fireEvent.contextMenu(screen.getByText("aoe-app"));
    const forkBtn = screen.getByRole("menuitem", { name: "Fork Session" });
    fireEvent.click(forkBtn);
    expect(onForkSession).toHaveBeenCalledWith("sess-1");

    fireEvent.contextMenu(screen.getByText("synced-claude"));
    const remoteForkBtn = screen.getByRole("menuitem", { name: "Fork Session" });
    fireEvent.click(remoteForkBtn);
    expect(onForkSession).toHaveBeenCalledWith("remote::dev-vm::r1");
  });

  it("omits Fork Session from right-click menu on gemini and unmanaged Remote SSH sessions", () => {
    const gemini = makeSession({ id: "sess-g", title: "gemini-run", tool: "gemini" });
    const ssh = makeSession({
      id: "sess-s",
      title: "remote-claude",
      tool: "claude",
      ssh_host: "dev-vm",
    });
    renderSidebar([gemini, ssh]);

    fireEvent.contextMenu(screen.getByText("gemini-run"));
    expect(screen.queryByRole("menuitem", { name: "Fork Session" })).toBeNull();

    fireEvent.contextMenu(screen.getByText("remote-claude"));
    expect(screen.queryByRole("menuitem", { name: "Fork Session" })).toBeNull();
  });
});
