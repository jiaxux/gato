import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GatoSession } from "../../lib/ipc";
import {
  getSidebarOrderSnapshot,
  pruneStaleSessionViews,
  reconcileWorkspaceStateWithDisk,
  removeSessionViewState,
  reorderStringList,
  resetWorkspaceStateCacheForTests,
  setSidebarGroupOrder,
  setSidebarSessionOrder,
} from "../../lib/workspaceState";
import { WorkspaceSidebar } from "../WorkspaceSidebar";

function makeSession(
  id: string,
  title: string,
  overrides: Partial<GatoSession> = {}
): GatoSession {
  return {
    id,
    title,
    project_path: "/workspace/gato",
    artifact_dir: "/workspace/gato/.gato",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:00:00Z",
    idle_entered_at: "2026-11-29T10:00:00Z",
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
    ...overrides,
  };
}

function renderSidebar(
  sessions: GatoSession[],
  onSelectSession = vi.fn()
) {
  return render(
    <WorkspaceSidebar
      sessions={sessions}
      workspaceOrdering={[]}
      profiles={[]}
      selectedProfile="all"
      onSelectProfile={vi.fn()}
      selectedSessionId={sessions[0]?.id ?? null}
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
}

function mockVerticalRects(elements: NodeListOf<HTMLElement>, rowHeight = 50) {
  elements.forEach((el, idx) => {
    const top = idx * rowHeight;
    vi.spyOn(el, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: top,
      top,
      bottom: top + rowHeight,
      left: 0,
      right: 240,
      width: 240,
      height: rowHeight,
      toJSON: () => ({}),
    } as DOMRect);
  });
}

function createMemoryStorage(): Storage {
  const data = new Map<string, string>();
  return {
    get length() {
      return data.size;
    },
    clear() {
      data.clear();
    },
    getItem(key: string) {
      return data.has(key) ? data.get(key)! : null;
    },
    key(index: number) {
      return Array.from(data.keys())[index] ?? null;
    },
    removeItem(key: string) {
      data.delete(key);
    },
    setItem(key: string, value: string) {
      data.set(key, String(value));
    },
  };
}

describe("WorkspaceSidebar draggable, non-jumping order", () => {
  let memStorage: Storage;

  beforeEach(() => {
    memStorage = createMemoryStorage();
    vi.stubGlobal("localStorage", memStorage);
    if (typeof window.PointerEvent === "undefined") {
      vi.stubGlobal("PointerEvent", window.MouseEvent);
    }
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("never reorders sessions or workspace groups on its own when status, attention, or activity timestamps change", () => {
    const initial = [
      makeSession("s1", "First Chat", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:00:00Z",
        status: "Idle",
      }),
      makeSession("s2", "Second Chat", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:05:00Z",
        status: "Idle",
      }),
      makeSession("s3", "Third Chat", {
        project_path: "/workspace/beta",
        created_at: "2026-11-29T09:10:00Z",
        status: "Idle",
      }),
    ];

    const { container, rerender } = renderSidebar(initial);

    const getOrder = () =>
      Array.from(container.querySelectorAll<HTMLElement>("[data-session-id]")).map(
        (el) => el.getAttribute("data-session-id")
      );
    const getGroups = () =>
      Array.from(container.querySelectorAll<HTMLElement>("[data-sidebar-group]")).map(
        (el) => el.getAttribute("data-sidebar-group")
      );

    expect(getOrder()).toEqual(["s1", "s2", "s3"]);
    expect(getGroups()).toEqual(["alpha", "beta"]);

    // Flip s3 to Error + Urgent + Unread + newer last_accessed_at and s2 to Waiting + Running
    const mutated = [
      makeSession("s1", "First Chat", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:00:00Z",
        last_accessed_at: "2026-11-29T09:00:00Z",
        status: "Idle",
      }),
      makeSession("s2", "Second Chat", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:05:00Z",
        last_accessed_at: "2026-11-29T12:30:00Z",
        status: "Waiting",
        unread: true,
        pinned_at: "2026-11-29T12:30:00Z",
      }),
      makeSession("s3", "Third Chat", {
        project_path: "/workspace/beta",
        created_at: "2026-11-29T09:10:00Z",
        last_accessed_at: "2026-11-29T13:00:00Z",
        status: "Error",
        urgent: true,
        unread: true,
      }),
    ];

    rerender(
      <WorkspaceSidebar
        sessions={mutated}
        workspaceOrdering={[]}
        profiles={[]}
        selectedProfile="all"
        onSelectProfile={vi.fn()}
        selectedSessionId="s1"
        onSelectSession={vi.fn()}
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

    expect(getOrder()).toEqual(["s1", "s2", "s3"]);
    expect(getGroups()).toEqual(["alpha", "beta"]);
  });

  it("reorders sessions via pointer drag, suppresses trailing click, and persists across remount", () => {
    const sessions = [
      makeSession("s1", "First", { created_at: "2026-11-29T09:00:00Z" }),
      makeSession("s2", "Second", { created_at: "2026-11-29T09:05:00Z" }),
      makeSession("s3", "Third", { created_at: "2026-11-29T09:10:00Z" }),
    ];
    const onSelect = vi.fn();

    const { container, unmount } = renderSidebar(sessions, onSelect);
    const cards = container.querySelectorAll<HTMLElement>("[data-session-id]");
    expect(Array.from(cards).map((c) => c.getAttribute("data-session-id"))).toEqual([
      "s1",
      "s2",
      "s3",
    ]);

    mockVerticalRects(cards, 50);

    // Drag s3 (top=100..150) above s1 (top=0..50, mid=25 -> clientY=8 => "before")
    fireEvent.pointerDown(cards[2]!, { button: 0, clientX: 80, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 8 });
    expect(container.querySelector('[data-testid="sidebar-drop-indicator"]')).not.toBeNull();
    fireEvent.pointerUp(window, { clientX: 80, clientY: 8 });
    // Trailing browser click after pointerUp must NOT trigger onSelectSession
    fireEvent.click(cards[2]!);
    expect(onSelect).not.toHaveBeenCalled();

    const afterOrder = Array.from(
      container.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((c) => c.getAttribute("data-session-id"));
    expect(afterOrder).toEqual(["s3", "s1", "s2"]);
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s3", "s1", "s2"]);

    // Survives cold unmount & remount (and fresh cache load from localStorage)
    unmount();
    resetWorkspaceStateCacheForTests();
    const { container: container2 } = renderSidebar(sessions, onSelect);
    const remountOrder = Array.from(
      container2.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((c) => c.getAttribute("data-session-id"));
    expect(remountOrder).toEqual(["s3", "s1", "s2"]);
  });

  it("reorders workspace groups by dragging a group header or single-session project card and persists across remount", () => {
    const sessions = [
      makeSession("a1", "Alpha Chat", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:00:00Z",
      }),
      makeSession("b1", "Beta Chat", {
        project_path: "/workspace/beta",
        created_at: "2026-11-29T09:05:00Z",
      }),
    ];

    const { container, unmount } = renderSidebar(sessions);
    const groupNodes = container.querySelectorAll<HTMLElement>("[data-sidebar-group]");
    expect(Array.from(groupNodes).map((g) => g.getAttribute("data-sidebar-group"))).toEqual([
      "alpha",
      "beta",
    ]);
    mockVerticalRects(groupNodes, 80);

    // Drag the lone card inside `beta` above `alpha` -> seamlessly reorders groups!
    const betaCard = container.querySelector<HTMLElement>('[data-session-id="b1"]')!;
    fireEvent.pointerDown(betaCard, { button: 0, clientX: 60, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 60, clientY: 10 });
    fireEvent.pointerUp(window, { clientX: 60, clientY: 10 });

    const reorderedGroups = Array.from(
      container.querySelectorAll<HTMLElement>("[data-sidebar-group]")
    ).map((g) => g.getAttribute("data-sidebar-group"));
    expect(reorderedGroups).toEqual(["beta", "alpha"]);
    expect(getSidebarOrderSnapshot().groupOrder.project).toEqual(["beta", "alpha"]);

    unmount();
    resetWorkspaceStateCacheForTests();
    const { container: container2 } = renderSidebar(sessions);
    const remountGroups = Array.from(
      container2.querySelectorAll<HTMLElement>("[data-sidebar-group]")
    ).map((g) => g.getAttribute("data-sidebar-group"));
    expect(remountGroups).toEqual(["beta", "alpha"]);
  });

  it("preserves off-screen IDs in reorderStringList, prunes deleted sessions, and reconciles disk order", () => {
    const merged = reorderStringList(
      ["a", "b", "c"],
      "c",
      "a",
      "before",
      ["a", "other-1", "b", "other-2", "c"]
    );
    expect(merged).toEqual(["c", "other-1", "a", "other-2", "b"]);

    setSidebarSessionOrder(["s3", "s1", "s2"]);
    setSidebarGroupOrder("project", ["beta", "alpha"]);

    removeSessionViewState("s1");
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s3", "s2"]);

    pruneStaleSessionViews(new Set(["s3"]), null);
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s3"]);

    // Verify cold-boot disk reconciliation restores saved order
    const diskJson = JSON.stringify({
      version: 1,
      chatDefaultMigrated: true,
      selectedSessionId: "s3",
      selectedProfile: "all",
      layout: {
        sidebarWidth: 276,
        sidebarCollapsed: false,
        chatDrawerOpen: false,
        chatDrawerWide: false,
        sidebarSessionOrder: ["s9", "s8"],
        sidebarGroupOrder: { project: ["zeta", "alpha"] },
      },
      defaultSplitOpen: false,
      defaultSplitRatio: 0.56,
      sessions: {},
    });
    localStorage.clear();
    resetWorkspaceStateCacheForTests();
    reconcileWorkspaceStateWithDisk(diskJson);
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s9", "s8"]);
    expect(getSidebarOrderSnapshot().groupOrder.project).toEqual(["zeta", "alpha"]);
  });
});
