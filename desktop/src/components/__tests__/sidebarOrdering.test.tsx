import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GatoSession } from "../../lib/ipc";
import {
  computeDraggedDestinationTop,
  computeDraggedSlotStride,
  computeDragTargetIndex,
  computeEdgeScrollVelocity,
  computeRubberBandX,
  computeSiblingTranslateY,
  computeVariableSiblingOffsets,
  type DragSlotMetric,
} from "../../lib/sidebarDragPhysics";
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

function mockVariableVerticalRects(
  elements: NodeListOf<HTMLElement>,
  heights: readonly number[],
  gap = 8
) {
  let cursor = 0;
  elements.forEach((el, idx) => {
    const height = heights[idx] ?? 50;
    const top = cursor;
    cursor += height + gap;
    vi.spyOn(el, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: top,
      top,
      bottom: top + height,
      left: 0,
      right: 240,
      width: 240,
      height,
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
    vi.useRealTimers();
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

  it("reorders sessions via smooth floating ghost + sibling translate3d glide, suppresses trailing click, and persists across remount", () => {
    vi.useFakeTimers();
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

    // Small movement (< 5px) must NOT activate drag ghost
    fireEvent.pointerDown(cards[2]!, { button: 0, clientX: 80, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 81, clientY: 118 });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();

    // Drag s3 (top=100..150) above s1 (top=0..50) -> floating ghost + recessed slot + sibling translate3d
    fireEvent.pointerMove(window, { clientX: 80, clientY: 8 });
    const ghost = document.querySelector<HTMLElement>('[data-testid="sidebar-drag-ghost"]');
    expect(ghost).not.toBeNull();
    expect(ghost?.getAttribute("data-drag-kind")).toBe("session");
    expect(ghost?.style.transform).toContain("translate3d(");
    expect(ghost?.style.transform).toContain("scale(1.02)");

    const dropSlot = container.querySelector('[data-testid="sidebar-drop-slot"]');
    expect(dropSlot).not.toBeNull();

    // Siblings s1 and s2 shift down by +50px; recessed slot s3 glides up by -100px
    expect(cards[0]!.style.transform).toBe("translate3d(0, 50px, 0)");
    expect(cards[1]!.style.transform).toBe("translate3d(0, 50px, 0)");
    expect(cards[2]!.style.transform).toBe("translate3d(0, -100px, 0)");

    // Release -> enters silky 150ms settle to scale(1), suppresses trailing click
    fireEvent.pointerUp(window, { clientX: 80, clientY: 8 });
    expect(ghost?.getAttribute("data-drag-settling")).toBe("true");
    expect(ghost?.style.transform).toBe("translate3d(0px, 0px, 0) scale(1)");

    // Trailing browser click after pointerUp must NOT trigger onSelectSession
    fireEvent.click(cards[2]!);
    expect(onSelect).not.toHaveBeenCalled();

    // Advance past 150ms drop settle -> commits order & clears ghost + sibling transforms cleanly
    act(() => {
      vi.advanceTimersByTime(180);
    });

    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();
    expect(container.querySelector('[data-testid="sidebar-drop-slot"]')).toBeNull();

    const afterCards = container.querySelectorAll<HTMLElement>("[data-session-id]");
    const afterOrder = Array.from(afterCards).map((c) => c.getAttribute("data-session-id"));
    expect(afterOrder).toEqual(["s3", "s1", "s2"]);
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s3", "s1", "s2"]);
    // Zero lingering inline transform after commit (prevents snap-back flash)
    afterCards.forEach((c) => expect(c.style.transform).toBe(""));

    // Survives cold unmount & remount (and fresh cache load from localStorage)
    unmount();
    resetWorkspaceStateCacheForTests();
    const { container: container2 } = renderSidebar(sessions, onSelect);
    const remountOrder = Array.from(
      container2.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((c) => c.getAttribute("data-session-id"));
    expect(remountOrder).toEqual(["s3", "s1", "s2"]);
  });

  it("cancels active drag cleanly on Escape or window blur without mutating order", () => {
    const sessions = [
      makeSession("s1", "First", { created_at: "2026-11-29T09:00:00Z" }),
      makeSession("s2", "Second", { created_at: "2026-11-29T09:05:00Z" }),
      makeSession("s3", "Third", { created_at: "2026-11-29T09:10:00Z" }),
    ];

    const { container } = renderSidebar(sessions);
    const cards = container.querySelectorAll<HTMLElement>("[data-session-id]");
    mockVerticalRects(cards, 50);

    // Start dragging s3 above s1, then press Escape
    fireEvent.pointerDown(cards[2]!, { button: 0, clientX: 80, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 8 });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).not.toBeNull();
    expect(cards[0]!.style.transform).toBe("translate3d(0, 50px, 0)");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();
    expect(container.querySelector('[data-testid="sidebar-drop-slot"]')).toBeNull();
    expect(cards[0]!.style.transform).toBe("");

    const orderAfterEscape = Array.from(
      container.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((c) => c.getAttribute("data-session-id"));
    expect(orderAfterEscape).toEqual(["s1", "s2", "s3"]);
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual([]);

    // Also verify window blur cancels cleanly
    fireEvent.pointerDown(cards[0]!, { button: 0, clientX: 80, clientY: 20 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 135 });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).not.toBeNull();
    fireEvent.blur(window);
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual([]);
  });

  it("commits synchronously on drop when prefers-reduced-motion: reduce is active", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn().mockImplementation((query: string) => ({
        matches: query.includes("prefers-reduced-motion"),
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      }))
    );

    const sessions = [
      makeSession("s1", "First", { created_at: "2026-11-29T09:00:00Z" }),
      makeSession("s2", "Second", { created_at: "2026-11-29T09:05:00Z" }),
    ];
    const { container } = renderSidebar(sessions);
    const cards = container.querySelectorAll<HTMLElement>("[data-session-id]");
    mockVerticalRects(cards, 50);

    fireEvent.pointerDown(cards[1]!, { button: 0, clientX: 50, clientY: 75 });
    fireEvent.pointerMove(window, { clientX: 50, clientY: 10 });
    fireEvent.pointerUp(window, { clientX: 50, clientY: 10 });

    // Immediate commit without needing settle timer
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();
    expect(getSidebarOrderSnapshot().sessionOrder).toEqual(["s2", "s1"]);
  });

  it("reorders workspace groups by dragging a single-session project card and persists across remount", () => {
    vi.useFakeTimers();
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

    const ghost = document.querySelector<HTMLElement>('[data-testid="sidebar-drag-ghost"]');
    expect(ghost).not.toBeNull();
    expect(ghost?.getAttribute("data-drag-kind")).toBe("group");
    expect(groupNodes[0]!.style.transform).toBe("translate3d(0, 80px, 0)");
    expect(groupNodes[1]!.style.transform).toBe("translate3d(0, -80px, 0)");

    fireEvent.pointerUp(window, { clientX: 60, clientY: 10 });
    act(() => {
      vi.advanceTimersByTime(180);
    });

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

  it("displaces mixed-height workspace groups by exact dragged stride with zero overlap and persists across remount", () => {
    vi.useFakeTimers();
    const sessions = [
      makeSession("a1", "Alpha 1", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:00:00Z",
      }),
      makeSession("a2", "Alpha 2", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:01:00Z",
      }),
      makeSession("a3", "Alpha 3", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:02:00Z",
      }),
      makeSession("b1", "Beta 1", {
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
    // Tall 3-session group (200px) + 8px gap + short 1-session group (72px)
    mockVariableVerticalRects(groupNodes, [200, 72], 8);

    const alphaHeader = groupNodes[0]!.querySelector<HTMLButtonElement>("button")!;
    // Grab alpha header at y=14 (top=0) and drag down past beta
    fireEvent.pointerDown(alphaHeader, { button: 0, clientX: 60, clientY: 14 });
    fireEvent.pointerMove(window, { clientX: 60, clientY: 76 });

    // Beta (initially top=208..280) shifts up by exact alpha stride -(200 + 8) = -208px -> lands at 0..72!
    // Alpha recessed slot (initially top=0..200) shifts down by +(72 + 8) = +80px -> lands at 80..280!
    expect(groupNodes[1]!.style.transform).toBe("translate3d(0, -208px, 0)");
    expect(groupNodes[0]!.style.transform).toBe("translate3d(0, 80px, 0)");

    fireEvent.pointerUp(window, { clientX: 60, clientY: 76 });
    act(() => {
      vi.advanceTimersByTime(180);
    });

    const reordered = Array.from(
      container.querySelectorAll<HTMLElement>("[data-sidebar-group]")
    ).map((g) => g.getAttribute("data-sidebar-group"));
    expect(reordered).toEqual(["beta", "alpha"]);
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

  it("keeps remote machine groups isolated from same-named local projects and identically short-named remote hosts", () => {
    const sessions = [
      makeSession("local-1", "Local Gato", {
        project_path: "/workspace/gato",
        created_at: "2026-11-29T09:00:00Z",
      }),
      makeSession("remote::user@gato.us.corp::r1", "Remote US", {
        project_path: "/home/user/repo",
        group_path: "gato",
        ssh_host: "user@gato.us.corp",
        remote_machine_host: "user@gato.us.corp",
        remote_session_id: "r1",
        created_at: "2026-11-29T09:05:00Z",
      }),
      makeSession("remote::user@gato.eu.corp::r2", "Remote EU", {
        project_path: "/home/user/repo",
        group_path: "gato",
        ssh_host: "user@gato.eu.corp",
        remote_machine_host: "user@gato.eu.corp",
        remote_session_id: "r2",
        created_at: "2026-11-29T09:10:00Z",
      }),
    ];

    const { container } = renderSidebar(sessions);
    const groupNodes = Array.from(
      container.querySelectorAll<HTMLElement>("[data-sidebar-group]")
    );
    expect(groupNodes.map((g) => g.getAttribute("data-sidebar-group"))).toEqual([
      "gato",
      "remote:user@gato.us.corp",
      "remote:user@gato.eu.corp",
    ]);

    // Local group must NOT display a remote-machine badge; each remote group shows its own host badge.
    expect(
      groupNodes[0]!.querySelector('[title^="Remote machine group"]')
    ).toBeNull();
    expect(
      groupNodes[1]!.querySelector('[title="Remote machine group (user@gato.us.corp)"]')
    ).not.toBeNull();
    expect(
      groupNodes[2]!.querySelector('[title="Remote machine group (user@gato.eu.corp)"]')
    ).not.toBeNull();

    // Collapsing the local "gato" group must NOT collapse either remote machine group
    const localHeader = groupNodes[0]!.querySelector<HTMLButtonElement>("button")!;
    fireEvent.click(localHeader);
    expect(container.querySelector('[data-session-id="local-1"]')).toBeNull();
    expect(
      container.querySelector('[data-session-id="remote::user@gato.us.corp::r1"]')
    ).not.toBeNull();
    expect(
      container.querySelector('[data-session-id="remote::user@gato.eu.corp::r2"]')
    ).not.toBeNull();
  });

  it("suppresses trailing click when mouse button is released after Escape-cancel, and cancels drag if dragged item disappears mid-drag", () => {
    vi.useFakeTimers();
    const sessions = [
      makeSession("s1", "First", { created_at: "2026-11-29T09:00:00Z" }),
      makeSession("s2", "Second", { created_at: "2026-11-29T09:05:00Z" }),
      makeSession("s3", "Third", { created_at: "2026-11-29T09:10:00Z" }),
    ];

    const onSelect = vi.fn();
    const { container, rerender } = renderSidebar(sessions, onSelect);
    const cards = container.querySelectorAll<HTMLElement>("[data-session-id]");
    mockVerticalRects(cards, 50);

    // Drag s3, press Escape while mouse button is STILL held, wait 500ms, then release & click
    fireEvent.pointerDown(cards[2]!, { button: 0, clientX: 80, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 8 });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).not.toBeNull();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();

    // Wait 500ms while button is still held — click suppression must STILL be armed!
    act(() => {
      vi.advanceTimersByTime(500);
    });
    fireEvent.pointerUp(window, { clientX: 80, clientY: 8 });
    fireEvent.click(cards[2]!);
    expect(onSelect).not.toHaveBeenCalled();

    // Subsequent fresh click after setTimeout(0) works normally
    act(() => {
      vi.advanceTimersByTime(10);
    });
    fireEvent.click(cards[1]!);
    expect(onSelect).toHaveBeenCalledWith("s2");

    // Start dragging s3, then remove s3 via rerender (simulating 2.5s background poll)
    fireEvent.pointerDown(cards[2]!, { button: 0, clientX: 80, clientY: 120 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 8 });
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).not.toBeNull();
    expect(document.body.classList.contains("gato-sidebar-dragging")).toBe(true);

    rerender(
      <WorkspaceSidebar
        sessions={sessions.slice(0, 2)}
        workspaceOrdering={[]}
        profiles={[{ name: "main", is_default: true, description: null }]}
        selectedProfile="all"
        onSelectProfile={vi.fn()}
        selectedSessionId="s1"
        onSelectSession={onSelect}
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
    expect(document.querySelector('[data-testid="sidebar-drag-ghost"]')).toBeNull();
    expect(document.body.classList.contains("gato-sidebar-dragging")).toBe(false);
  });
});

function makeSlots(heights: readonly number[], gap = 0): DragSlotMetric[] {
  let cursor = 0;
  return heights.map((height, idx) => {
    const top = cursor;
    const bottom = top + height;
    cursor = bottom + gap;
    return {
      id: `item-${idx}`,
      top,
      height,
      bottom,
      centerY: top + height / 2,
    };
  });
}

describe("sidebarDragPhysics pure geometry & spring layout helpers", () => {
  it("computes discrete target index with seam hysteresis and scrollDeltaY compensation", () => {
    // 3 uniform 50px slots: centers at 25, 75, 125; seams at 50 and 100
    const slots = makeSlots([50, 50, 50], 0);

    // Dragging item 2 upward: hovering inside [96, 104] around seam=100 never flickers
    expect(
      computeDragTargetIndex({
        slots,
        fromIndex: 2,
        currentIndex: 2,
        ghostCenterY: 98,
        scrollDeltaY: 0,
        hysteresisPx: 4,
      })
    ).toBe(2);

    // Crossing below 100 - 4 = 96 steps cleanly to slot 1
    expect(
      computeDragTargetIndex({
        slots,
        fromIndex: 2,
        currentIndex: 2,
        ghostCenterY: 95,
        scrollDeltaY: 0,
        hysteresisPx: 4,
      })
    ).toBe(1);

    // Now at slot 1, drifting slightly back to 102 stays locked at 1 (no seam flicker!)
    expect(
      computeDragTargetIndex({
        slots,
        fromIndex: 2,
        currentIndex: 1,
        ghostCenterY: 102,
        scrollDeltaY: 0,
        hysteresisPx: 4,
      })
    ).toBe(1);

    // Crossing past 100 + 4 = 104 returns to slot 2
    expect(
      computeDragTargetIndex({
        slots,
        fromIndex: 2,
        currentIndex: 1,
        ghostCenterY: 105,
        scrollDeltaY: 0,
        hysteresisPx: 4,
      })
    ).toBe(2);

    // With scrollDeltaY = +50 (scrolled down 50px), viewport ghostCenterY=75 maps to effectiveY=125 -> slot 2
    expect(
      computeDragTargetIndex({
        slots,
        fromIndex: 0,
        currentIndex: 1,
        ghostCenterY: 75,
        scrollDeltaY: 50,
        hysteresisPx: 4,
      })
    ).toBe(2);
  });

  it("computes exact strides and uniform sibling translateY offsets", () => {
    const spacedSlots = makeSlots([46, 46, 62], 2);
    expect(computeDraggedSlotStride(spacedSlots, 0)).toBe(48);
    expect(computeDraggedSlotStride(spacedSlots, 2)).toBe(64);
    expect(computeDraggedSlotStride(makeSlots([48], 0), 0)).toBe(52); // fallback height + 4

    // Moving down: 0 -> 2 with stride 50
    expect(computeSiblingTranslateY(0, 0, 2, 50)).toBe(100);
    expect(computeSiblingTranslateY(1, 0, 2, 50)).toBe(-50);
    expect(computeSiblingTranslateY(2, 0, 2, 50)).toBe(-50);
    expect(computeSiblingTranslateY(3, 0, 2, 50)).toBe(0);

    // Moving up: 2 -> 0 with stride 50
    expect(computeSiblingTranslateY(0, 2, 0, 50)).toBe(50);
    expect(computeSiblingTranslateY(1, 2, 0, 50)).toBe(50);
    expect(computeSiblingTranslateY(2, 2, 0, 50)).toBe(-100);
  });

  it("computes pixel-exact non-overlapping variable offsets for mixed-height groups", () => {
    // Tall 4-session group (200px), short 1-session group (40px), medium group (100px), 8px gap
    // Initial: [0..200], [208..248], [256..356]
    const slots = makeSlots([200, 40, 100], 8);

    // Drag tall group (0) past short group (1) and medium group (2) -> targetIndex = 2
    const downOffsets = computeVariableSiblingOffsets(slots, 0, 2);
    expect(downOffsets).toEqual([156, -208, -208]);

    // Verify ZERO overlap and exact 8px gaps in visual final order [1, 2, 0]:
    const visualAfterDown = [
      { top: slots[1]!.top + downOffsets[1]!, bottom: slots[1]!.bottom + downOffsets[1]! },
      { top: slots[2]!.top + downOffsets[2]!, bottom: slots[2]!.bottom + downOffsets[2]! },
      { top: slots[0]!.top + downOffsets[0]!, bottom: slots[0]!.bottom + downOffsets[0]! },
    ];
    expect(visualAfterDown).toEqual([
      { top: 0, bottom: 40 },
      { top: 48, bottom: 148 },
      { top: 156, bottom: 356 },
    ]);
    expect(computeDraggedDestinationTop(slots, 0, 2)).toBe(156);

    // Drag short group (1, h=40, stride=48) above tall group (0, h=200) -> targetIndex = 0
    const upOffsets = computeVariableSiblingOffsets(slots, 1, 0);
    expect(upOffsets).toEqual([48, -208, 0]);
    const visualAfterUp = [
      { top: slots[1]!.top + upOffsets[1]!, bottom: slots[1]!.bottom + upOffsets[1]! },
      { top: slots[0]!.top + upOffsets[0]!, bottom: slots[0]!.bottom + upOffsets[0]! },
      { top: slots[2]!.top + upOffsets[2]!, bottom: slots[2]!.bottom + upOffsets[2]! },
    ];
    expect(visualAfterUp).toEqual([
      { top: 0, bottom: 40 },
      { top: 48, bottom: 248 },
      { top: 256, bottom: 356 },
    ]);
  });

  it("computes smooth edge auto-scroll velocity and horizontal rubber-band damping", () => {
    // Container viewport: top=100, bottom=500, zone=40, max=12
    expect(computeEdgeScrollVelocity(300, 100, 500, 40, 12)).toBe(0);
    expect(computeEdgeScrollVelocity(140, 100, 500, 40, 12)).toBe(0);
    expect(computeEdgeScrollVelocity(460, 100, 500, 40, 12)).toBe(0);

    // Top zone quadratic ease-in (negative)
    const topMid = computeEdgeScrollVelocity(120, 100, 500, 40, 12);
    const topEdge = computeEdgeScrollVelocity(100, 100, 500, 40, 12);
    const topPast = computeEdgeScrollVelocity(60, 100, 500, 40, 12);
    expect(topMid).toBeCloseTo(-3, 5);
    expect(topEdge).toBe(-12);
    expect(topPast).toBe(-12);

    // Bottom zone quadratic ease-in (positive)
    const botMid = computeEdgeScrollVelocity(480, 100, 500, 40, 12);
    const botEdge = computeEdgeScrollVelocity(500, 100, 500, 40, 12);
    expect(botMid).toBeCloseTo(3, 5);
    expect(botEdge).toBe(12);

    // Rubber-band X: symmetric, monotonic, asymptotically bounded by maxPx=10
    expect(computeRubberBandX(0, 10)).toBe(0);
    const small = computeRubberBandX(10, 10);
    const medium = computeRubberBandX(50, 10);
    const large = computeRubberBandX(500, 10);
    expect(small).toBeGreaterThan(0);
    expect(medium).toBeGreaterThan(small);
    expect(large).toBeGreaterThan(medium);
    expect(large).toBeLessThan(10);
    expect(computeRubberBandX(-50, 10)).toBeCloseTo(-medium, 6);
  });
});
