// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

type ScrollListener = () => void;

interface MockTerminalInstance {
  options: Record<string, unknown>;
  unicode: { activeVersion: string };
  cols: number;
  rows: number;
  buffer: {
    active: {
      baseY: number;
      viewportY: number;
    };
  };
  scrollListeners: ScrollListener[];
  elementContainer: HTMLElement | null;
  viewportEl: HTMLDivElement | null;
  loadAddon: ReturnType<typeof vi.fn>;
  open: ReturnType<typeof vi.fn>;
  attachCustomKeyEventHandler: ReturnType<typeof vi.fn>;
  onData: ReturnType<typeof vi.fn>;
  onScroll: ReturnType<typeof vi.fn>;
  scrollToBottom: ReturnType<typeof vi.fn>;
  scrollToLine: ReturnType<typeof vi.fn>;
  writeln: ReturnType<typeof vi.fn>;
  write: ReturnType<typeof vi.fn>;
  reset: ReturnType<typeof vi.fn>;
  focus: ReturnType<typeof vi.fn>;
  refresh: ReturnType<typeof vi.fn>;
  clearTextureAtlas: ReturnType<typeof vi.fn>;
  dispose: ReturnType<typeof vi.fn>;
  emitScroll: () => void;
}

const mockTerminals: MockTerminalInstance[] = [];
let onFitBehavior: ((term: MockTerminalInstance) => void) | null = null;
const mockFitCalls: Array<ReturnType<typeof vi.fn>> = [];

vi.mock("@xterm/xterm", () => {
  class MockTerminal implements MockTerminalInstance {
    options: Record<string, unknown>;
    unicode = { activeVersion: "6" };
    cols = 100;
    rows = 30;
    buffer = {
      active: {
        baseY: 200,
        viewportY: 200,
      },
    };
    scrollListeners: ScrollListener[] = [];
    elementContainer: HTMLElement | null = null;
    viewportEl: HTMLDivElement | null = null;
    loadAddon = vi.fn();
    open = vi.fn((container: HTMLElement) => {
      this.elementContainer = container;
      const vp = document.createElement("div");
      vp.className = "xterm-viewport";
      Object.defineProperty(vp, "clientHeight", { value: 400, configurable: true });
      Object.defineProperty(vp, "scrollHeight", { value: 2400, configurable: true });
      vp.scrollTop = 2000;
      container.appendChild(vp);
      this.viewportEl = vp;
    });
    attachCustomKeyEventHandler = vi.fn();
    onData = vi.fn();
    onScroll = vi.fn((cb: ScrollListener) => {
      this.scrollListeners.push(cb);
      return {
        dispose: () => {
          const idx = this.scrollListeners.indexOf(cb);
          if (idx >= 0) this.scrollListeners.splice(idx, 1);
        },
      };
    });
    scrollToBottom = vi.fn(() => {
      this.buffer.active.viewportY = this.buffer.active.baseY;
      this.emitScroll();
    });
    scrollToLine = vi.fn((line: number) => {
      this.buffer.active.viewportY = Math.max(
        0,
        Math.min(this.buffer.active.baseY, line),
      );
      this.emitScroll();
    });
    writeln = vi.fn();
    write = vi.fn((_data: unknown, cb?: () => void) => {
      if (typeof cb === "function") cb();
    });
    reset = vi.fn(() => {
      this.buffer.active.baseY = 0;
      this.buffer.active.viewportY = 0;
    });
    focus = vi.fn();
    refresh = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();

    constructor(opts?: Record<string, unknown>) {
      this.options = { ...(opts ?? {}) };
      mockTerminals.push(this);
    }

    emitScroll() {
      for (const cb of [...this.scrollListeners]) {
        cb();
      }
    }
  }
  return { Terminal: MockTerminal };
});

vi.mock("@xterm/addon-fit", () => {
  class MockFitAddon {
    fit = vi.fn(() => {
      const term = mockTerminals[mockTerminals.length - 1];
      if (term && onFitBehavior) {
        onFitBehavior(term);
      }
    });
    constructor() {
      mockFitCalls.push(this.fit);
    }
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

// Track controllable ResizeObserver instances so tests can simulate real window resizes
interface TrackedResizeObserver {
  callback: ResizeObserverCallback;
  targets: Set<Element>;
}
const activeResizeObservers: TrackedResizeObserver[] = [];

class ControllableResizeObserver {
  private entry: TrackedResizeObserver;
  constructor(cb: ResizeObserverCallback) {
    this.entry = { callback: cb, targets: new Set() };
    activeResizeObservers.push(this.entry);
  }
  observe(target: Element) {
    this.entry.targets.add(target);
  }
  unobserve(target: Element) {
    this.entry.targets.delete(target);
  }
  disconnect() {
    this.entry.targets.clear();
    const idx = activeResizeObservers.indexOf(this.entry);
    if (idx >= 0) activeResizeObservers.splice(idx, 1);
  }
}

globalThis.ResizeObserver =
  ControllableResizeObserver as unknown as typeof ResizeObserver;

function triggerResizeObserversFor(el: Element) {
  for (const obs of [...activeResizeObservers]) {
    if (obs.targets.has(el)) {
      obs.callback([], obs as unknown as ResizeObserver);
    }
  }
}

import {
  applyTerminalScrollState,
  captureTerminalScrollState,
  TerminalPane,
} from "../TerminalPane";
import {
  resetSessionChatScrollMemoryForTests,
  SessionChatPane,
} from "../SessionChatPane";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import { gatoIpc, type GatoSession, type SessionChatTimeline } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-scroll-1",
    title: "Scroll Session",
    project_path: "/tmp/scroll-project",
    artifact_dir: "/tmp/scroll-project/.gato",
    group_path: "",
    tool: "claude",
    status: "Running",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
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
    profile: "default",
    cleanup_defaults: {
      delete_worktree: false,
      delete_branch: false,
      delete_sandbox: false,
      delete_to_trash: false,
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

function makeTimeline(sessionId: string): SessionChatTimeline {
  return {
    sessionId,
    source: "claude_jsonl",
    viewMode: "terminal",
    canSendAcp: false,
    canCancel: false,
    agentRunning: false,
    fingerprint: `fp-${sessionId}`,
    unchanged: false,
    artifactDir: null,
    transcriptPath: "/tmp/transcript.jsonl",
    items: [
      {
        id: "m1",
        role: "user",
        timestamp: "2026-11-29T10:00:00Z",
        markdown: "First prompt in conversation",
        thinking: null,
        toolCalls: [],
        turnId: "t1",
        streaming: false,
      },
      {
        id: "m2",
        role: "assistant",
        timestamp: "2026-11-29T10:00:05Z",
        markdown: "Detailed assistant response with code and analysis.",
        thinking: null,
        toolCalls: [],
        turnId: "t1",
        streaming: false,
      },
    ],
  };
}

function setElementDims(
  el: HTMLElement,
  dims: { clientWidth?: number; clientHeight?: number; scrollHeight?: number },
) {
  if (dims.clientWidth !== undefined) {
    Object.defineProperty(el, "clientWidth", {
      value: dims.clientWidth,
      configurable: true,
    });
  }
  if (dims.clientHeight !== undefined) {
    Object.defineProperty(el, "clientHeight", {
      value: dims.clientHeight,
      configurable: true,
    });
  }
  if (dims.scrollHeight !== undefined) {
    Object.defineProperty(el, "scrollHeight", {
      value: dims.scrollHeight,
      configurable: true,
    });
  }
}

describe("Scroll position preservation across window resize and Agent <-> Chat switches", () => {
  beforeEach(() => {
    mockTerminals.length = 0;
    mockFitCalls.length = 0;
    activeResizeObservers.length = 0;
    onFitBehavior = null;
    resetSessionChatScrollMemoryForTests();
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("captureTerminalScrollState and applyTerminalScrollState preserve bottom pin and scrolled-up offsets", () => {
    const container = document.createElement("div");
    const vp = document.createElement("div");
    vp.className = "xterm-viewport";
    setElementDims(vp, { clientHeight: 400, scrollHeight: 2400 });
    vp.scrollTop = 0; // Simulate WebKit resetting scrollTop to 0
    container.appendChild(vp);

    const term = {
      buffer: { active: { baseY: 200, viewportY: 200 } },
      scrollToBottom: vi.fn(() => {
        term.buffer.active.viewportY = term.buffer.active.baseY;
      }),
      scrollToLine: vi.fn((line: number) => {
        term.buffer.active.viewportY = line;
      }),
    };

    const atBottomSnap = captureTerminalScrollState(term);
    expect(atBottomSnap).toEqual({ atBottom: true, linesFromBottom: 0 });

    // Simulate WebKit jump to top -> restore brings both buffer and DOM viewport back to bottom
    term.buffer.active.viewportY = 0;
    applyTerminalScrollState(term, container, atBottomSnap);
    expect(term.scrollToBottom).toHaveBeenCalledTimes(1);
    expect(term.buffer.active.viewportY).toBe(200);
    expect(vp.scrollTop).toBe(2400);

    // Scrolled up 60 lines from bottom -> reflow changes baseY to 240 -> restores line 180
    term.buffer.active.viewportY = 140;
    const scrolledUpSnap = captureTerminalScrollState(term);
    expect(scrolledUpSnap).toEqual({ atBottom: false, linesFromBottom: 60 });

    term.buffer.active.baseY = 240;
    term.buffer.active.viewportY = 0;
    vp.scrollTop = 0;
    applyTerminalScrollState(term, container, scrolledUpSnap);
    expect(term.scrollToLine).toHaveBeenCalledWith(180);
    expect(term.buffer.active.viewportY).toBe(180);
    expect(vp.scrollTop).toBeGreaterThan(1000);
  });

  it("TerminalPane keeps dialogue pinned to bottom across rapid window resize ticks even when WebKit/fit jumps viewportY to 0", () => {
    vi.useFakeTimers();
    const rafQueue: FrameRequestCallback[] = [];
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      rafQueue.push(cb);
      return rafQueue.length;
    });
    vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});

    const flushRafs = () => {
      let guard = 0;
      while (rafQueue.length > 0 && guard < 10) {
        const next = rafQueue.splice(0, rafQueue.length);
        for (const cb of next) cb(performance.now());
        guard += 1;
      }
    };

    render(
      <TerminalPane
        session={makeSession()}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />,
    );

    expect(mockTerminals.length).toBe(1);
    const term = mockTerminals[0];
    const container = term.elementContainer!;
    setElementDims(container, { clientWidth: 900, clientHeight: 600 });

    // Simulate WebKit/xterm reflow jumping viewportY & DOM scrollTop straight to 0 during fit()
    onFitBehavior = (t) => {
      t.cols = 88;
      t.rows = 26;
      t.buffer.active.baseY = 230;
      t.buffer.active.viewportY = 0;
      if (t.viewportEl) t.viewportEl.scrollTop = 0;
      t.emitScroll();
    };

    // Trigger rapid window drag ticks
    act(() => {
      triggerResizeObserversFor(container);
      vi.advanceTimersByTime(50);
      flushRafs();

      // Second drag tick immediately after: pre-drag latch must keep pinning to bottom
      triggerResizeObserversFor(container);
      vi.advanceTimersByTime(50);
      flushRafs();
    });

    expect(term.scrollToBottom).toHaveBeenCalled();
    expect(term.buffer.active.viewportY).toBe(230);
    expect(term.viewportEl?.scrollTop).toBe(2400);
  });

  it("TerminalPane preserves scroll position across Agent -> Chat -> Agent tab switches even when hidden WebKit resets scrollTop to 0", () => {
    vi.useFakeTimers();
    const rafQueue: FrameRequestCallback[] = [];
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      rafQueue.push(cb);
      return rafQueue.length;
    });
    vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});

    const flushRafs = () => {
      let guard = 0;
      while (rafQueue.length > 0 && guard < 10) {
        const next = rafQueue.splice(0, rafQueue.length);
        for (const cb of next) cb(performance.now());
        guard += 1;
      }
    };

    const session = makeSession({ id: "sess-tab-roundtrip" });
    const { rerender } = render(
      <TerminalPane
        session={session}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />,
    );

    const term = mockTerminals[0];
    const container = term.elementContainer!;
    setElementDims(container, { clientWidth: 900, clientHeight: 600 });

    // Flush any initial mount rAFs so scroll tracking is live
    act(() => {
      flushRafs();
    });

    // User is at bottom of 200-line dialogue on Agent tab
    term.buffer.active.baseY = 200;
    term.buffer.active.viewportY = 200;
    term.scrollToBottom.mockClear();
    mockFitCalls[0].mockClear();

    // Switch Agent -> Chat (`isActive` flips false)
    rerender(
      <TerminalPane
        session={session}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={false}
      />,
    );

    // Must NOT call fitAddon.fit() while hidden
    act(() => {
      flushRafs();
    });
    expect(mockFitCalls[0]).not.toHaveBeenCalled();

    // Simulate WebKit resetting `.xterm-viewport.scrollTop = 0` and firing onScroll while hidden!
    act(() => {
      term.buffer.active.viewportY = 0;
      if (term.viewportEl) term.viewportEl.scrollTop = 0;
      term.emitScroll();
    });

    // Switch Chat -> Agent (`isActive` flips back to true)
    rerender(
      <TerminalPane
        session={session}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />,
    );

    act(() => {
      flushRafs();
    });

    // Must restore cleanly to bottom rather than staying stranded at line 0!
    expect(term.scrollToBottom).toHaveBeenCalled();
    expect(term.buffer.active.viewportY).toBe(200);
    expect(term.viewportEl?.scrollTop).toBe(2400);

    // Now test user intentionally scrolled up 55 lines before switching Agent -> Chat -> Agent
    act(() => {
      term.buffer.active.viewportY = 145;
      term.emitScroll();
    });

    rerender(
      <TerminalPane
        session={session}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={false}
      />,
    );
    // WebKit resets viewportY to 0 while hidden
    act(() => {
      term.buffer.active.viewportY = 0;
      if (term.viewportEl) term.viewportEl.scrollTop = 0;
      term.emitScroll();
    });

    term.scrollToLine.mockClear();
    rerender(
      <TerminalPane
        session={session}
        paneKind="agent"
        theme={DEFAULT_THEME}
        isActive={true}
      />,
    );
    act(() => {
      flushRafs();
    });

    expect(term.scrollToLine).toHaveBeenCalledWith(145);
    expect(term.buffer.active.viewportY).toBe(145);
  });

  it("SessionChatPane keeps bottom pin on window resize and preserves scroll across Chat -> Agent -> Chat remounts", async () => {
    const session = makeSession({ id: "sess-chat-scroll" });
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline(session.id),
    );
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      cb(performance.now());
      return 1;
    });

    const { container, unmount } = render(
      <SessionChatPane
        session={session}
        theme={DEFAULT_THEME}
        isActive={true}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(container.textContent).toContain("Detailed assistant response");
    });

    const viewport = container.querySelector(".gato-chat-scroll") as HTMLDivElement;
    expect(viewport).toBeTruthy();

    // Seed initial at-bottom geometry
    setElementDims(viewport, {
      clientWidth: 700,
      clientHeight: 500,
      scrollHeight: 2000,
    });
    viewport.scrollTop = 1500;
    fireEvent.wheel(viewport);
    fireEvent.scroll(viewport);

    // Simulate window narrowing: height shrinks and text wraps taller (scrollHeight 2000 -> 3200)
    // Browser fires `scroll` BEFORE `ResizeObserver`!
    setElementDims(viewport, {
      clientWidth: 460,
      clientHeight: 400,
      scrollHeight: 3200,
    });
    // Wait > 250ms virtually or simulate non-user layout scroll via Date.now advance
    const nowSpy = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 1000);
    fireEvent.scroll(viewport);
    act(() => {
      triggerResizeObserversFor(viewport);
    });

    // Must stay pinned at bottom (scrollTop === 3200), NOT falsely unpinned!
    expect(viewport.scrollTop).toBe(3200);

    // Now user deliberately scrolls up (wheel + scroll to scrollTop = 900 -> distFromBottom = 1900)
    nowSpy.mockReturnValue(Date.now() + 1500);
    fireEvent.wheel(viewport);
    viewport.scrollTop = 900;
    fireEvent.scroll(viewport);

    // Resize window while scrolled up -> must preserve distFromBottom (1900) instead of drifting
    nowSpy.mockReturnValue(Date.now() + 2500);
    setElementDims(viewport, {
      clientWidth: 520,
      clientHeight: 350,
      scrollHeight: 3600,
    });
    act(() => {
      triggerResizeObserversFor(viewport);
    });
    expect(viewport.scrollTop).toBe(3600 - 350 - 1900);

    // Unmount (Chat -> Agent) and remount (Agent -> Chat): saved offset must restore cleanly
    unmount();

    const remounted = render(
      <SessionChatPane
        session={session}
        theme={DEFAULT_THEME}
        isActive={true}
        onNotify={vi.fn()}
      />,
    );
    await waitFor(() => {
      expect(remounted.container.textContent).toContain("Detailed assistant response");
    });
    const remountViewport = remounted.container.querySelector(
      ".gato-chat-scroll",
    ) as HTMLDivElement;
    setElementDims(remountViewport, {
      clientWidth: 520,
      clientHeight: 350,
      scrollHeight: 3600,
    });
    act(() => {
      triggerResizeObserversFor(remountViewport);
    });
    expect(remountViewport.scrollTop).toBe(3600 - 350 - 1900);
  });

  it("WorkspaceSidebar hides the top-left Rico logo and Gato brand label while preserving drag region and action buttons", () => {
    const { container } = render(
      <WorkspaceSidebar
        sessions={[makeSession()]}
        workspaceOrdering={[]}
        profiles={[{ name: "default", is_default: true, description: null }]}
        selectedProfile="default"
        onSelectProfile={vi.fn()}
        selectedSessionId="sess-scroll-1"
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
        forkingSessionId={null}
        onForkSession={vi.fn()}
        onTrashSession={vi.fn()}
        onRestoreSession={vi.fn()}
        onDeleteSession={vi.fn()}
        onOpenExternal={vi.fn()}
      />,
    );

    expect(container.querySelector('img[src="/icons/rico-icon.png"]')).toBeNull();
    expect(container.querySelector('img[alt="Gato"]')).toBeNull();
    const dragRegions = container.querySelectorAll("[data-tauri-drag-region]");
    expect(dragRegions.length).toBeGreaterThanOrEqual(1);
    expect(container.querySelector('button[aria-label="New Session"]')).toBeTruthy();
    expect(container.querySelector('button[aria-label="Hide sidebar"]')).toBeTruthy();
  });
});
