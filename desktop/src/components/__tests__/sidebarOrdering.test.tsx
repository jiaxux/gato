import { act, cleanup, fireEvent, render, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { gatoIpc, type GatoSession, type RemoteMachineStatus } from "../../lib/ipc";
import {
  clearLocalSessionMetaHibernate,
  clearLocalSessionMetaOverridesForTests,
  getLocalSessionMetaOverride,
  resolveSessionMeta,
  restoreLocalSessionMetaOverride,
  setLocalSessionMetaOverride,
  type GatoSessionWithMeta,
} from "../../lib/ipcHub";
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
  getPeerChatReadSeq,
  getPeerChatReadSeqMap,
  getSidebarOrderSnapshot,
  markPeerChatChannelRead,
  pruneStaleSessionViews,
  reconcileWorkspaceStateWithDisk,
  removeSessionViewState,
  reorderStringList,
  resetWorkspaceStateCacheForTests,
  setSessionMuted,
  setSidebarGroupOrder,
  setSidebarSessionOrder,
} from "../../lib/workspaceState";
import { sessionEqual, useGatoStore } from "../../state/useGatoStore";
import { SessionContextModal } from "../modals/SessionContextModal";
import { WorkspaceSidebar, type WorkspaceSidebarProps } from "../WorkspaceSidebar";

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
  onSelectSession = vi.fn(),
  extraProps: Partial<WorkspaceSidebarProps> = {}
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
      {...extraProps}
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

describe("Sidebar Pinning, Group By dot removal, Smart Context Menu & Session Info", () => {
  let memStorage: Storage;

  beforeEach(() => {
    memStorage = createMemoryStorage();
    vi.stubGlobal("localStorage", memStorage);
    if (typeof window.PointerEvent === "undefined") {
      vi.stubGlobal("PointerEvent", window.MouseEvent);
    }
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    resetWorkspaceStateCacheForTests();
    clearLocalSessionMetaOverridesForTests();
  });

  it("omits the noisy always-on accent dot on the Group/Sort/Profile button across view modes", () => {
    const sessions = [makeSession("s1", "Alpha", { project_path: "/workspace/alpha" })];
    const view = renderSidebar(sessions, vi.fn(), {
      profiles: [
        { name: "main", is_default: true, description: null },
        { name: "work", is_default: false, description: null },
      ],
      selectedProfile: "work",
    });

    const viewBtn = view.getByRole("button", { name: "View and filter options" });
    expect(viewBtn.querySelector("span")).toBeNull();

    fireEvent.click(viewBtn);
    fireEvent.click(view.getByRole("button", { name: "Manual" }));
    fireEvent.click(view.getByRole("button", { name: "A–Z" }));
    expect(viewBtn.querySelector("span")).toBeNull();
  });

  it("anchors Pinned sessions (including pinned Stopped sessions) at the very top across ALL Group By & Sort By modes with prominent unpin badge", () => {
    const onSelect = vi.fn();
    const onPinSession = vi.fn();
    const sessions = [
      makeSession("a1", "Alpha Active", {
        project_path: "/org1/alpha",
        group_path: "Group A",
        created_at: "2026-11-29T09:00:00Z",
        last_accessed_at: "2026-11-29T12:00:00Z",
        status: "Running",
      }),
      makeSession("z1", "Zeta Pinned Active", {
        project_path: "/org2/zeta",
        group_path: "Group Z",
        created_at: "2026-11-29T09:10:00Z",
        last_accessed_at: "2026-11-29T09:15:00Z",
        status: "Idle",
        pinned_at: "2026-11-29T13:00:00Z",
      }),
      makeSession("z2", "Zeta Pinned Stopped", {
        project_path: "/org2/zeta",
        group_path: "Group Z",
        created_at: "2026-11-29T09:20:00Z",
        last_accessed_at: "2026-11-29T09:20:00Z",
        status: "Stopped",
        pinned_at: "2026-11-29T12:00:00Z",
      }),
    ];

    const view = renderSidebar(sessions, onSelect, {
      selectedSessionId: "a1",
      onPinSession,
    });

    const getOrder = () =>
      Array.from(
        view.container.querySelectorAll<HTMLElement>("[data-session-id]")
      ).map((el) => el.getAttribute("data-session-id"));

    // Pinned section exists at the top and surfaces BOTH pinned sessions (including Stopped z2!)
    const pinnedSection = view.getByTestId("sidebar-pinned-section");
    expect(pinnedSection).toBeTruthy();
    expect(getOrder()).toEqual(["z1", "z2", "a1"]);

    // Prominent 100%-opacity pin pill badge + left accent edge on unselected pinned card
    const pinBadge = view.getByTestId("session-pin-badge-z1");
    expect(pinBadge.getAttribute("title")).toBe("Pinned — click to unpin");
    expect(pinBadge.className).not.toContain("opacity-60");
    expect(view.getByTestId("session-pin-edge-z1")).toBeTruthy();

    // Clicking the pin pill unpins without selecting the card
    fireEvent.click(pinBadge);
    expect(onPinSession).toHaveBeenCalledWith("z1", false);
    expect(onSelect).not.toHaveBeenCalled();

    // Verify Pinned stays permanently at top across EVERY Group By and Sort By mode
    fireEvent.click(view.getByRole("button", { name: "View and filter options" }));
    for (const groupLabel of ["Project", "Manual", "Org"]) {
      fireEvent.click(view.getByRole("button", { name: groupLabel }));
      for (const sortLabel of ["Custom", "Attn", "New", "A–Z"]) {
        fireEvent.click(view.getByRole("button", { name: sortLabel }));
        const order = getOrder();
        expect(order.slice(0, 2).sort()).toEqual(["z1", "z2"]);
        expect(order[2]).toBe("a1");
      }
    }
  });

  it("supports drag-reordering among pinned cards while keeping Pinned anchored above workspace groups", () => {
    vi.useFakeTimers();
    const sessions = [
      makeSession("p1", "Pin One", {
        project_path: "/workspace/alpha",
        pinned_at: "2026-11-29T12:00:00Z",
        created_at: "2026-11-29T09:00:00Z",
      }),
      makeSession("p2", "Pin Two", {
        project_path: "/workspace/beta",
        pinned_at: "2026-11-29T11:00:00Z",
        created_at: "2026-11-29T09:05:00Z",
      }),
      makeSession("u1", "Unpinned Alpha", {
        project_path: "/workspace/alpha",
        created_at: "2026-11-29T09:10:00Z",
      }),
      makeSession("u2", "Unpinned Beta", {
        project_path: "/workspace/beta",
        created_at: "2026-11-29T09:15:00Z",
      }),
    ];

    const view = renderSidebar(sessions);
    // Pinned section is NOT a draggable workspace group target
    expect(
      view.getByTestId("sidebar-pinned-section").getAttribute("data-sidebar-group")
    ).toBeNull();

    const pinnedCards = view.container.querySelectorAll<HTMLElement>(
      '[data-drag-group="__pinned__"]'
    );
    expect(Array.from(pinnedCards).map((el) => el.getAttribute("data-session-id"))).toEqual([
      "p1",
      "p2",
    ]);
    mockVerticalRects(pinnedCards, 50);

    // Drag p2 above p1 inside Pinned
    fireEvent.pointerDown(pinnedCards[1]!, { button: 0, clientX: 60, clientY: 75 });
    fireEvent.pointerMove(window, { clientX: 60, clientY: 10 });
    fireEvent.pointerUp(window, { clientX: 60, clientY: 10 });
    act(() => {
      vi.advanceTimersByTime(180);
    });

    const afterOrder = Array.from(
      view.container.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((el) => el.getAttribute("data-session-id"));
    expect(afterOrder).toEqual(["p2", "p1", "u1", "u2"]);

    // Survives remount
    view.unmount();
    resetWorkspaceStateCacheForTests();
    const view2 = renderSidebar(sessions);
    const remountOrder = Array.from(
      view2.container.querySelectorAll<HTMLElement>("[data-session-id]")
    ).map((el) => el.getAttribute("data-session-id"));
    expect(remountOrder).toEqual(["p2", "p1", "u1", "u2"]);
  });

  it("renders smart-grouped 7-row active menu with flyout submenus, keyboard nav, slim shelf menus, delete confirmation, and CLI-only remote guards", () => {
    const onPinSession = vi.fn();
    const onOpenLazygitSession = vi.fn();
    const onOpenContext = vi.fn();
    const onOpenExternal = vi.fn();
    const onDeleteSession = vi.fn();
    const onStartSession = vi.fn();
    const onRestoreSession = vi.fn();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const cliMachines: RemoteMachineStatus[] = [
      {
        host: "cli-box",
        label: "CLI Box",
        auto_connect: true,
        status: "connected",
        mode: "cli",
        session_count: 1,
      },
    ];

    const sessions = [
      makeSession("s-active", "Active Session", {
        branch: "feat/polish",
        status: "Idle",
        project_path: "/workspace/gato",
      }),
      makeSession("s-archived", "Archived Session", {
        status: "Stopped",
        archived_at: "2026-11-29T10:00:00Z",
      }),
      makeSession("s-trashed", "Trashed Session", {
        status: "Stopped",
        trashed_at: "2026-11-29T10:00:00Z",
      }),
      makeSession("remote::cli-box::r1", "Remote CLI Session", {
        status: "Stopped",
        ssh_host: "cli-box",
        remote_machine_host: "cli-box",
        remote_session_id: "r1",
        project_path: "/srv/app",
      }),
    ];

    const view = renderSidebar(sessions, vi.fn(), {
      remoteMachines: cliMachines,
      unreadIndicatorEnabled: false,
      deleteToTrash: false,
      initialArchivedCollapsed: false,
      initialInactiveCollapsed: false,
      onPinSession,
      onOpenLazygitSession,
      onOpenContext,
      onOpenExternal,
      onDeleteSession,
      onStartSession,
      onRestoreSession,
    });

    // 1. Active card -> 7-row menu with subtitle, NO "New Session" or "Open Agent Chat"
    fireEvent.contextMenu(view.getByText("Active Session"));
    expect(view.getByTestId("ctx-menu-subtitle").textContent).toContain("feat/polish");
    expect(view.getByTestId("ctx-menu-subtitle").textContent).toContain("Idle");
    expect(view.queryByRole("menuitem", { name: "New Session" })).toBeNull();
    expect(view.queryByRole("menuitem", { name: "Open Agent Chat" })).toBeNull();
    expect(view.getByRole("menuitem", { name: "Pin to Top" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Rename…" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Fork Session" })).toBeTruthy();

    // Organize ▸ submenu: Mark Unread gated off when unreadIndicatorEnabled=false
    const organizeTrigger = view.getByRole("menuitem", { name: "Organize" });
    organizeTrigger.focus();
    fireEvent.keyDown(view.getByTestId("session-context-menu"), { key: "ArrowRight" });
    expect(view.getByTestId("ctx-submenu-organize")).toBeTruthy();
    expect(view.queryByRole("menuitem", { name: "Mark Unread" })).toBeNull();
    expect(view.getByRole("menuitem", { name: "Mute Notifications" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Snooze (60m)" })).toBeTruthy();

    // ArrowLeft closes submenu back to main menu
    fireEvent.keyDown(view.getByTestId("ctx-submenu-organize"), { key: "ArrowLeft" });
    expect(view.queryByTestId("ctx-submenu-organize")).toBeNull();

    // Open & Inspect ▸ submenu: Lazygit delegates to onOpenLazygitSession, Zed & Session Info & Output present
    fireEvent.click(view.getByRole("menuitem", { name: "Open & Inspect" }));
    expect(view.getByRole("menuitem", { name: "Zed" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Session Info & Output…" })).toBeTruthy();
    fireEvent.click(view.getByRole("menuitem", { name: "Open Lazygit" }));
    expect(onOpenLazygitSession).toHaveBeenCalledWith("s-active");

    // Copy Workspace Path copies local path
    fireEvent.contextMenu(view.getByText("Active Session"));
    fireEvent.click(view.getByRole("menuitem", { name: "Open & Inspect" }));
    fireEvent.click(view.getByRole("menuitem", { name: "Copy Workspace Path" }));
    expect(writeText).toHaveBeenCalledWith("/workspace/gato");

    // Set Status & Note… opens popover with fixed title "Session Status & Note"
    fireEvent.contextMenu(view.getByText("Active Session"));
    fireEvent.click(view.getByRole("menuitem", { name: "Organize" }));
    fireEvent.click(view.getByRole("menuitem", { name: "Set Status & Note…" }));
    expect(view.getByTestId("checkpoint-meta-popover").textContent).toContain(
      "Session Status & Note · Active Session"
    );
    fireEvent.keyDown(window, { key: "Escape" });

    // Delete Session… (deleteToTrash=false) requires confirmation before calling onDeleteSession
    fireEvent.contextMenu(view.getByText("Active Session"));
    fireEvent.click(view.getByRole("menuitem", { name: "Delete Session…" }));
    expect(onDeleteSession).not.toHaveBeenCalled();
    expect(view.getByTestId("confirm-delete-session-dialog")).toBeTruthy();
    fireEvent.click(view.getByTestId("confirm-delete-session-btn"));
    expect(onDeleteSession).toHaveBeenCalledWith("s-active", false);

    // 2. Archived card -> slim 5-row menu (no Organize / Session lifecycle submenus)
    fireEvent.contextMenu(view.getByText("Archived Session"));
    expect(view.getByRole("menuitem", { name: "Unarchive" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Pin to Top" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Open & Inspect" })).toBeTruthy();
    expect(view.queryByRole("menuitem", { name: "Organize" })).toBeNull();
    expect(view.queryByRole("menuitem", { name: "Session" })).toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });

    // 3. Trashed card -> slim 2-row menu (expand Trash shelf first)
    fireEvent.click(view.getByText("Trash"));
    fireEvent.contextMenu(view.getByText("Trashed Session"));
    expect(view.getByRole("menuitem", { name: "Restore from Trash" })).toBeTruthy();
    expect(view.getByRole("menuitem", { name: "Delete Permanently…" })).toBeTruthy();
    expect(view.queryByRole("menuitem", { name: "Rename…" })).toBeNull();
    fireEvent.click(view.getByRole("menuitem", { name: "Delete Permanently…" }));
    expect(view.getByTestId("confirm-delete-session-dialog")).toBeTruthy();
    fireEvent.click(view.getByTestId("confirm-delete-session-btn"));
    expect(onDeleteSession).toHaveBeenCalledWith("s-trashed", true);

    // 4. CLI-only remote machine disables daemon-only mutations with tooltip while keeping Start/Fork/Info enabled
    fireEvent.contextMenu(view.getByText("Remote CLI Session"));
    const pinBtn = view.getByRole("menuitem", { name: "Pin to Top" }) as HTMLButtonElement;
    expect(pinBtn.disabled).toBe(true);
    expect(pinBtn.title).toBe("Requires remote gato serve daemon");
    const forkBtn = view.getByRole("menuitem", { name: "Fork Session" }) as HTMLButtonElement;
    expect(forkBtn.disabled).toBe(false);
    fireEvent.click(view.getByRole("menuitem", { name: "Session" }));
    const startBtn = view.getByRole("menuitem", { name: "Start Session" }) as HTMLButtonElement;
    expect(startBtn.disabled).toBe(false);
    fireEvent.click(startBtn);
    expect(onStartSession).toHaveBeenCalledWith("remote::cli-box::r1");

    // 5. Window resize dismisses open menu
    fireEvent.contextMenu(view.getByText("Active Session"));
    expect(view.getByTestId("session-context-menu")).toBeTruthy();
    fireEvent(window, new Event("resize"));
    expect(view.queryByTestId("session-context-menu")).toBeNull();
  });

  it("SessionContextModal displays Session Info & Output, Zed chip, SSH host:path copy, and clean stopped empty state", async () => {
    const getOutputSpy = vi
      .spyOn(gatoIpc, "getSessionOutput")
      .mockRejectedValue(new Error("409 Conflict: session_not_running"));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    const onOpenExternal = vi.fn();
    const onNotify = vi.fn();

    // Local session: header, subtitle, Zed launcher chip, friendly stopped empty state
    const localSession = makeSession("s-local", "my-feature", {
      status: "Stopped",
      project_path: "/workspace/gato",
    });
    const view = render(
      <SessionContextModal
        open={true}
        session={localSession}
        onClose={vi.fn()}
        onOpenExternal={onOpenExternal}
        onNotify={onNotify}
      />
    );

    expect(view.getByText("Session Info & Output")).toBeTruthy();
    expect(view.getByText(/Session Details & Terminal Output/)).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: "Zed" }));
    expect(onOpenExternal).toHaveBeenCalledWith("/workspace/gato", "zed");

    await waitFor(() => {
      expect(view.getByTestId("session-output-stopped-empty")).toBeTruthy();
    });
    expect(view.queryByText(/session_not_running/)).toBeNull();
    view.unmount();

    // SSH session: copies ssh_host:project_path and omits local editor chips
    const sshSession = makeSession("s-ssh", "prod-debug", {
      status: "Stopped",
      ssh_host: "prod-vm",
      project_path: "/srv/gato",
    });
    const view2 = render(
      <SessionContextModal
        open={true}
        session={sshSession}
        onClose={vi.fn()}
        onOpenExternal={onOpenExternal}
        onNotify={onNotify}
      />
    );
    expect(view2.queryByRole("button", { name: "Zed" })).toBeNull();
    fireEvent.click(view2.getByTitle("Copy path"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("prod-vm:/srv/gato");
    });
    getOutputSpy.mockRestore();
  });

  it("persists monotonic peerChatReadSeqByChannel in workspaceState, merges disk max-seq, and tracks meta in sessionEqual & ipcHub", () => {
    // 1. workspaceState peer-chat human read cursors
    expect(getPeerChatReadSeq("all")).toBe(0);
    markPeerChatChannelRead("all", 12);
    markPeerChatChannelRead("dm:s1", 7);
    markPeerChatChannelRead("all", 5); // monotonic: never goes backwards
    expect(getPeerChatReadSeq("all")).toBe(12);
    expect(getPeerChatReadSeq("dm:s1")).toBe(7);
    expect(getPeerChatReadSeqMap()).toEqual({ all: 12, "dm:s1": 7 });

    // Survives reload & max-merges with disk mirror
    resetWorkspaceStateCacheForTests();
    expect(getPeerChatReadSeq("all")).toBe(12);
    reconcileWorkspaceStateWithDisk(
      JSON.stringify({
        version: 1,
        chatDefaultMigrated: true,
        selectedSessionId: null,
        selectedProfile: "all",
        layout: {
          sidebarWidth: 276,
          sidebarCollapsed: false,
          chatDrawerOpen: false,
          peerChatReadSeqByChannel: { all: 20, "dm:s1": 3, "dm:s2": 9 },
        },
        defaultSplitOpen: false,
        defaultSplitRatio: 0.56,
        sessions: {},
      })
    );
    expect(getPeerChatReadSeq("all")).toBe(20);
    expect(getPeerChatReadSeq("dm:s1")).toBe(7);
    expect(getPeerChatReadSeq("dm:s2")).toBe(9);

    // Pruning stale sessions drops deleted dm:<id> while keeping "all" and live DMs
    pruneStaleSessionViews(new Set(["s1"]), null);
    expect(getPeerChatReadSeq("all")).toBe(20);
    expect(getPeerChatReadSeq("dm:s1")).toBe(7);
    expect(getPeerChatReadSeq("dm:s2")).toBe(0);

    // 2. sessionEqual detects comment, workspace_status, and hibernated changes
    const base = makeSession("s-meta", "Meta") as GatoSessionWithMeta;
    const withComment: GatoSessionWithMeta = { ...base, comment: "Ready for review" };
    const withStatus: GatoSessionWithMeta = { ...base, workspace_status: "ready" };
    const withHibernated: GatoSessionWithMeta = { ...base, hibernated: true };
    expect(sessionEqual(base, { ...base })).toBe(true);
    expect(sessionEqual(base, withComment)).toBe(false);
    expect(sessionEqual(base, withStatus)).toBe(false);
    expect(sessionEqual(base, withHibernated)).toBe(false);

    // 3. ipcHub clearLocalSessionMetaHibernate & rollback
    setLocalSessionMetaOverride("s-meta", { comment: "Note", hibernated: true });
    const snap = getLocalSessionMetaOverride("s-meta");
    expect(resolveSessionMeta(base)).toEqual({
      comment: "Note",
      workspaceStatus: null,
      hibernated: true,
    });
    clearLocalSessionMetaHibernate("s-meta");
    expect(resolveSessionMeta(base)).toEqual({
      comment: "Note",
      workspaceStatus: null,
      hibernated: false,
    });
    restoreLocalSessionMetaOverride("s-meta", snap);
    expect(resolveSessionMeta(base).hibernated).toBe(true);
  });

  it("useGatoStore suppresses native notifications for muted sessions and wakes hibernated sessions on select", async () => {
    const tauriWindow = window as unknown as Record<string, unknown>;
    const hadTauri = "__TAURI_INTERNALS__" in tauriWindow;
    const prevTauri = tauriWindow.__TAURI_INTERNALS__;
    tauriWindow.__TAURI_INTERNALS__ = {};

    const sMuted = makeSession("s-muted", "Muted Worker", {
      status: "Running",
    });
    const sUnmuted = makeSession("s-unmuted", "Loud Worker", {
      status: "Running",
    });
    const sHibernated = {
      ...makeSession("s-hib", "Hibernated Worker", { status: "Stopped" }),
      hibernated: true,
    } as GatoSession;

    setSessionMuted("s-muted", true);

    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue({
      platform: "macos",
      app_dir: "/tmp/gato",
      daemon_url: "http://127.0.0.1:8787",
      gato_binary: "/usr/local/bin/gato",
      default_profile: "main",
      tmux_socket: null,
      daemon_running: true,
      daemon_error: null,
      active_theme: {
        name: "kanagawa-wave",
        appearance: "dark",
        background: "#1f1f28",
        border: "#54546d",
        text: "#dcd7ba",
        dimmed: "#727169",
        accent: "#7e9cd8",
        title: "#dcd7ba",
        running: "#98bb6c",
        waiting: "#e6c384",
        idle: "#727169",
        error: "#e46876",
        branch: "#957fb8",
        group: "#7aa89f",
        sandbox: "#7fb4ca",
        selection: "#2d4f67",
        session_selection: "#2d4f67",
        search: "#ffa066",
        hint: "#727169",
        diff_add: "#98bb6c",
        diff_delete: "#e46876",
        diff_header: "#7e9cd8",
        terminal_active: "#98bb6c",
        terminal_inactive: "#727169",
        fresh_idle: "#7aa89f",
        unread: "#e6c384",
      },
      available_themes: [],
      remote_ssh_tools: [],
      initial_profiles: [],
      initial_sessions: [sMuted, sUnmuted, sHibernated],
      initial_workspace_ordering: [],
      initial_resume_state: null,
      media_server_url: null,
      media_server_token: null,
      config: {
        snooze_duration_minutes: 60,
        delete_to_trash: true,
        inactive_section_collapsed: true,
        archived_section_collapsed: true,
        unread_indicator: true,
      },
    } as unknown as Awaited<ReturnType<typeof gatoIpc.bootstrap>>);
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "listRemoteMachines").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "saveDesktopResumeState").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onRemoteMachinesChanged").mockResolvedValue(() => {});

    const listSessionsSpy = vi
      .spyOn(gatoIpc, "listSessions")
      .mockResolvedValueOnce({
        sessions: [sMuted, sUnmuted, sHibernated],
        workspace_ordering: [],
      })
      .mockResolvedValueOnce({
        sessions: [
          { ...sMuted, status: "Waiting" },
          { ...sUnmuted, status: "Waiting" },
          sHibernated,
        ],
        workspace_ordering: [],
      });

    const notifySpy = vi
      .spyOn(gatoIpc, "sendNativeNotification")
      .mockResolvedValue(undefined);
    const startSpy = vi.spyOn(gatoIpc, "startSession").mockResolvedValue({
      ...sHibernated,
      status: "Idle",
      hibernated: false,
    } as GatoSession);

    try {
      const { result, unmount } = renderHook(() => useGatoStore());
      await waitFor(() => {
        expect(listSessionsSpy).toHaveBeenCalledTimes(1);
      });

      // Trigger next poll where BOTH s-muted and s-unmuted move Running -> Waiting
      await act(async () => {
        await result.current.refreshSessions();
      });

      expect(notifySpy).toHaveBeenCalledTimes(1);
      expect(notifySpy).toHaveBeenCalledWith(
        "Loud Worker is waiting for input",
        expect.any(String),
        "claude"
      );

      // Selecting hibernated session automatically wakes it via startSession and clears hibernated override
      act(() => {
        result.current.selectSession("s-hib");
      });
      await waitFor(() => {
        expect(startSpy).toHaveBeenCalledWith("s-hib");
      });
      await waitFor(() => {
        const updated = result.current.sessions.find((s) => s.id === "s-hib");
        expect(updated?.status).toBe("Idle");
        expect(resolveSessionMeta(updated!).hibernated).toBe(false);
      });

      unmount();
    } finally {
      if (hadTauri) {
        tauriWindow.__TAURI_INTERNALS__ = prevTauri;
      } else {
        delete tauriWindow.__TAURI_INTERNALS__;
      }
    }
  });
});
