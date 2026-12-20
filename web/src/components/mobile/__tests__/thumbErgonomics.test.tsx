// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";

const mockKeyboardState = vi.hoisted(() => ({
  isMobile: true,
  keyboardOpen: false,
  keyboardHeight: 0,
  viewportHeight: 844,
  viewportOffsetTop: 0,
  iosPwaAccessoryOverlap: false,
}));

vi.mock("../../../hooks/useMobileKeyboard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../hooks/useMobileKeyboard")>();
  return {
    ...actual,
    useMobileKeyboard: () => mockKeyboardState,
  };
});

vi.mock("../../TerminalSessionStack", () => ({
  TerminalSessionStack: ({ active }: { active?: boolean }) => (
    <div data-testid="agent-terminal" data-active={String(active)} />
  ),
}));
vi.mock("../../PairedTerminal", () => ({
  PairedShellPane: ({ active }: { active?: boolean }) => (
    <div data-testid="paired-shell" data-active={String(active)} />
  ),
}));
vi.mock("../../diff/DiffFileList", () => ({
  DiffFileList: () => <div data-testid="diff-list" />,
}));
vi.mock("../../diff/DiffFileViewer", () => ({
  DiffFileViewer: () => <div data-testid="diff-viewer" />,
}));
vi.mock("../../diff/comments/CommentsBanner", () => ({
  CommentsBanner: () => <div data-testid="comments-banner" />,
}));
vi.mock("../../FilesPane", () => ({
  FilesPane: () => <div data-testid="files-pane" />,
}));
vi.mock("../../acp/StructuredView", () => ({
  StructuredView: () => <div data-testid="acp-view" />,
}));
vi.mock("../../../hooks/useSessionFeed", () => ({
  useSessionFeed: () => ({
    supported: true,
    feed: {
      conversation: "conv-1",
      total: 1,
      start: 0,
      items: [{ kind: "message" as const, role: "agent" as const, text: "Ready", ts: Date.now() }],
      permission: null,
    },
    offline: false,
    loadingOlder: false,
    loadOlder: vi.fn(),
    refresh: vi.fn(),
  }),
}));
vi.mock("../../acp/Markdown", () => ({
  Markdown: ({ text }: { text: string }) => <div>{text}</div>,
}));

import { MobileSwipeRow } from "../MobileSwipeRow";
import { MobileHomeView } from "../MobileHomeView";
import { MobileActivityView } from "../MobileActivityView";
import { ChatComposer } from "../../chat/ChatComposer";
import { MobileMainPane } from "../../MobileMainPane";
import type { SessionResponse } from "../../../lib/types";
import type { useDiffComments } from "../../../hooks/useDiffComments";

function makeSession(overrides: Partial<SessionResponse> = {}): SessionResponse {
  return {
    id: "sess-1",
    title: "Auth refactor",
    project_path: "/home/dev/repo",
    group_path: "dev",
    tool: "claude",
    status: "Running",
    yolo_mode: false,
    created_at: new Date().toISOString(),
    last_accessed_at: new Date().toISOString(),
    last_error: null,
    branch: "feat/auth",
    main_repo_path: "/home/dev/repo",
    is_sandboxed: false,
    has_terminal: true,
    profile: "default",
    workspace_repos: [],
    ...overrides,
  } as SessionResponse;
}

function makeDiffStore(): ReturnType<typeof useDiffComments> {
  return {
    count: 0,
    comments: [],
    introDraft: "",
    outroDraft: "",
    clearAfterSend: true,
    setIntroDraft: vi.fn(),
    setOutroDraft: vi.fn(),
    setClearAfterSend: vi.fn(),
    clearComments: vi.fn(),
  } as unknown as ReturnType<typeof useDiffComments>;
}

function swipeElement(el: Element, fromX: number, toX: number, fromY = 100, toY = 100) {
  fireEvent.touchStart(el, { touches: [{ clientX: fromX, clientY: fromY }] });
  const midX = (fromX + toX) / 2;
  const midY = (fromY + toY) / 2;
  fireEvent.touchMove(el, { touches: [{ clientX: midX, clientY: midY }] });
  fireEvent.touchMove(el, { touches: [{ clientX: toX, clientY: toY }] });
  fireEvent.touchEnd(el, { changedTouches: [{ clientX: toX, clientY: toY }] });
}

function swipeWindow(fromX: number, toX: number, y = 240) {
  fireEvent.touchStart(window, { touches: [{ clientX: fromX, clientY: y }] });
  fireEvent.touchMove(window, { touches: [{ clientX: (fromX + toX) / 2, clientY: y }] });
  fireEvent.touchMove(window, { touches: [{ clientX: toX, clientY: y }] });
  fireEvent.touchEnd(window, { changedTouches: [{ clientX: toX, clientY: y }] });
}

afterEach(() => {
  cleanup();
  mockKeyboardState.keyboardOpen = false;
  mockKeyboardState.keyboardHeight = 0;
  mockKeyboardState.viewportHeight = 844;
  mockKeyboardState.iosPwaAccessoryOverlap = false;
  Object.defineProperty(window, "innerWidth", { configurable: true, value: 390 });
});

describe("MobileSwipeRow", () => {
  it("reveals actions on swipe-left, fires callback, and snaps closed", () => {
    const onPin = vi.fn();
    const onArchive = vi.fn();
    render(
      <MobileSwipeRow
        testId="swipe-row"
        actions={[
          { id: "pin", label: "Pin", onAction: onPin, testId: "act-pin" },
          { id: "archive", label: "Archive", onAction: onArchive, testId: "act-archive" },
        ]}
      >
        <div data-testid="row-body">Session A</div>
      </MobileSwipeRow>,
    );

    const container = screen.getByTestId("swipe-row");
    const body = screen.getByTestId("row-body");
    expect(screen.queryByTestId("act-pin")).toBeNull();
    expect(container.getAttribute("data-no-swipe-drawer")).toBeNull();

    // Swipe left across the row to open tray.
    swipeElement(body, 280, 120);
    expect(container.getAttribute("data-swipe-open")).toBe("true");
    expect(container.getAttribute("data-no-swipe-drawer")).toBe("true");

    const pinBtn = screen.getByTestId("act-pin");
    fireEvent.click(pinBtn);
    expect(onPin).toHaveBeenCalledTimes(1);
    expect(container.getAttribute("data-swipe-open")).toBeNull();
  });

  it("ignores rightward drags while closed so MobileSwipeDrawer stays seamless", () => {
    render(
      <MobileSwipeRow testId="swipe-row" actions={[{ id: "pin", label: "Pin", onAction: vi.fn(), testId: "act-pin" }]}>
        <div data-testid="row-body">Session A</div>
      </MobileSwipeRow>,
    );

    const container = screen.getByTestId("swipe-row");
    const body = screen.getByTestId("row-body");
    swipeElement(body, 40, 220);

    expect(container.getAttribute("data-swipe-open")).toBeNull();
    expect(container.getAttribute("data-no-swipe-drawer")).toBeNull();
    expect(screen.queryByTestId("act-pin")).toBeNull();
  });

  it("cancels horizontal reveal on vertical scroll and auto-closes previous open row", () => {
    render(
      <div>
        <MobileSwipeRow testId="row-1" actions={[{ id: "pin", label: "Pin", onAction: vi.fn() }]}>
          <div data-testid="body-1">One</div>
        </MobileSwipeRow>
        <MobileSwipeRow testId="row-2" actions={[{ id: "pin", label: "Pin", onAction: vi.fn() }]}>
          <div data-testid="body-2">Two</div>
        </MobileSwipeRow>
      </div>,
    );

    // Vertical scroll on row 1 should not open actions.
    swipeElement(screen.getByTestId("body-1"), 200, 175, 100, 180);
    expect(screen.getByTestId("row-1").getAttribute("data-swipe-open")).toBeNull();

    // Open row 1, then open row 2 -> row 1 auto-closes.
    swipeElement(screen.getByTestId("body-1"), 260, 140);
    expect(screen.getByTestId("row-1").getAttribute("data-swipe-open")).toBe("true");
    swipeElement(screen.getByTestId("body-2"), 260, 140);
    expect(screen.getByTestId("row-2").getAttribute("data-swipe-open")).toBe("true");
    expect(screen.getByTestId("row-1").getAttribute("data-swipe-open")).toBeNull();
  });
});

describe("MobileHomeView one-handed thumb dock & swipe triage", () => {
  it("places New Session FAB and Attention Jump pill in the bottom thumb dock and hides them while typing", () => {
    const onNewSession = vi.fn();
    const onSelectSession = vi.fn();
    const waitingSession = makeSession({ id: "w1", title: "Deploy API", status: "Waiting" });
    const runningSession = makeSession({ id: "r1", title: "Lint fixes", status: "Running" });

    const { rerender } = render(
      <MobileHomeView
        sessions={[waitingSession, runningSession]}
        activeSessionId={null}
        isOffline={false}
        onSelectSession={onSelectSession}
        onOpenSearch={vi.fn()}
        onNewSession={onNewSession}
        onOpenSettings={vi.fn()}
        onOpenSessionActions={vi.fn()}
        onStartSession={vi.fn()}
      />,
    );

    const dock = screen.getByTestId("mobile-home-thumb-dock");
    const fab = within(dock).getByTestId("mobile-new-session-btn");
    const banner = within(dock).getByTestId("mobile-home-attention-banner");
    expect(within(banner).getByText("Jump")).toBeTruthy();

    // Header should no longer hold the `+` New Session button.
    const header = screen.getByRole("banner");
    expect(within(header).queryByTestId("mobile-new-session-btn")).toBeNull();

    fireEvent.click(fab);
    expect(onNewSession).toHaveBeenCalledTimes(1);

    fireEvent.click(banner);
    expect(onSelectSession).toHaveBeenCalledWith("w1");

    // Keyboard open hides the floating thumb dock so it never crowds search results.
    mockKeyboardState.keyboardOpen = true;
    rerender(
      <MobileHomeView
        sessions={[waitingSession, runningSession]}
        activeSessionId={null}
        isOffline={false}
        onSelectSession={onSelectSession}
        onOpenSearch={vi.fn()}
        onNewSession={onNewSession}
        onOpenSettings={vi.fn()}
        onOpenSessionActions={vi.fn()}
        onStartSession={vi.fn()}
      />,
    );
    expect(screen.queryByTestId("mobile-home-thumb-dock")).toBeNull();
  });

  it("reveals Pin, Unread, Stop, and Archive on row swipe-left", () => {
    const onPinSession = vi.fn();
    const onToggleUnread = vi.fn();
    const onStopSession = vi.fn();
    const onArchiveSession = vi.fn();
    const sess = makeSession({ id: "s1", title: "DB migration", status: "Running" });

    render(
      <MobileHomeView
        sessions={[sess]}
        activeSessionId={null}
        isOffline={false}
        onSelectSession={vi.fn()}
        onOpenSearch={vi.fn()}
        onNewSession={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenSessionActions={vi.fn()}
        onStartSession={vi.fn()}
        onPinSession={onPinSession}
        onToggleUnread={onToggleUnread}
        onStopSession={onStopSession}
        onArchiveSession={onArchiveSession}
      />,
    );

    const row = screen.getByTestId("mobile-session-row");
    swipeElement(row, 320, 60);

    fireEvent.click(screen.getByTestId("swipe-action-pin"));
    expect(onPinSession).toHaveBeenCalledWith(sess);

    swipeElement(row, 320, 60);
    fireEvent.click(screen.getByTestId("swipe-action-unread"));
    expect(onToggleUnread).toHaveBeenCalledWith(sess);

    swipeElement(row, 320, 60);
    fireEvent.click(screen.getByTestId("swipe-action-stop"));
    expect(onStopSession).toHaveBeenCalledWith(sess);

    swipeElement(row, 320, 60);
    fireEvent.click(screen.getByTestId("swipe-action-archive"));
    expect(onArchiveSession).toHaveBeenCalledWith(sess);
  });
});

describe("MobileActivityView thumb Next Waiting pill & swipe triage", () => {
  it("shows floating Next waiting pill and supports swipe-left Mark Read & Resume", () => {
    const onSelectSession = vi.fn();
    const onMarkSessionRead = vi.fn();
    const onStartSession = vi.fn();
    const waiting = makeSession({ id: "w1", title: "Approve PR", status: "Waiting" });
    const unread = makeSession({ id: "u1", title: "Finished build", status: "Idle", unread: true });
    const errored = makeSession({ id: "e1", title: "Crash fix", status: "Error", last_error: "exit 1" });

    const { rerender } = render(
      <MobileActivityView
        sessions={[waiting, unread, errored]}
        hubMessages={[]}
        hubUnreadCount={0}
        onSelectSession={onSelectSession}
        onOpenHub={vi.fn()}
        onStartSession={onStartSession}
        onMarkSessionRead={onMarkSessionRead}
        onMarkAllHubRead={vi.fn()}
      />,
    );

    const pill = screen.getByTestId("mobile-activity-next-waiting");
    expect(pill.textContent).toContain("Approve PR");
    fireEvent.click(pill);
    expect(onSelectSession).toHaveBeenCalledWith("w1");

    // Swipe unread row -> Mark read
    const unreadBtn = screen.getByText("Finished build");
    swipeElement(unreadBtn, 280, 120);
    fireEvent.click(screen.getByTestId("swipe-action-mark-read"));
    expect(onMarkSessionRead).toHaveBeenCalledWith("u1");

    // Swipe errored row -> Resume
    const errorBtn = screen.getByText("Crash fix");
    swipeElement(errorBtn, 280, 120);
    fireEvent.click(screen.getByTestId("swipe-action-resume"));
    expect(onStartSession).toHaveBeenCalledWith(errored);

    // Keyboard open hides floating pill
    mockKeyboardState.keyboardOpen = true;
    rerender(
      <MobileActivityView
        sessions={[waiting, unread, errored]}
        hubMessages={[]}
        hubUnreadCount={0}
        onSelectSession={onSelectSession}
        onOpenHub={vi.fn()}
        onStartSession={onStartSession}
        onMarkSessionRead={onMarkSessionRead}
        onMarkAllHubRead={vi.fn()}
      />,
    );
    expect(screen.queryByTestId("mobile-activity-next-waiting")).toBeNull();
  });
});

describe("ChatComposer thumb `+` action tray & Next-Attention hop chip", () => {
  it("opens action tray from `+`, wires every thumb tile, closes on textarea focus, and preserves composer nesting", () => {
    const onOpenDiff = vi.fn();
    const onOpenFiles = vi.fn();
    const onShowTerminal = vi.fn();
    const onOpenPairedTerminal = vi.fn();
    const onOpenSessionActions = vi.fn();
    const onOpenChannels = vi.fn();
    const onJumpToAttention = vi.fn();

    const { rerender } = render(
      <ChatComposer
        sessionId="s1"
        placeholder="Message Claude"
        status="Waiting"
        onSend={vi.fn()}
        canUseDiff
        diffCount={7}
        canUseTerminal
        onOpenDiff={onOpenDiff}
        onOpenFiles={onOpenFiles}
        onShowTerminal={onShowTerminal}
        onOpenPairedTerminal={onOpenPairedTerminal}
        onOpenSessionActions={onOpenSessionActions}
        onOpenChannels={onOpenChannels}
        nextAttentionSession={{ id: "s2", title: "Deploy check", waiting: true }}
        onJumpToAttention={onJumpToAttention}
      />,
    );

    // Invariant: textarea.parentElement.parentElement is the outer ChatComposer wrapper with paddingBottom.
    const textarea = screen.getByTestId("chat-composer-input");
    const outerWrapper = textarea.parentElement!.parentElement!;
    expect(outerWrapper.style.paddingBottom).toBeTruthy();

    // Resting: Next-Attention hop chip is visible and triggers callback.
    const nextChip = screen.getByTestId("chat-chip-next-attention");
    expect(nextChip.textContent).toContain("Deploy check");
    fireEvent.click(nextChip);
    expect(onJumpToAttention).toHaveBeenCalledTimes(1);

    // Open `+` tray
    const plusBtn = screen.getByTestId("chat-composer-plus");
    fireEvent.click(plusBtn);
    const tray = screen.getByTestId("chat-composer-action-tray");
    expect(within(tray).getByTestId("chat-composer-attach")).toBeTruthy();
    expect(within(tray).getByTestId("chat-tray-diff-badge").textContent).toBe("7");

    // Diff tile closes tray and fires callback
    fireEvent.click(within(tray).getByTestId("chat-tray-diff"));
    expect(onOpenDiff).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("chat-composer-action-tray")).toBeNull();

    // Reopen and exercise remaining tiles
    fireEvent.click(plusBtn);
    fireEvent.click(screen.getByTestId("chat-tray-files"));
    expect(onOpenFiles).toHaveBeenCalledTimes(1);

    fireEvent.click(plusBtn);
    fireEvent.click(screen.getByTestId("chat-tray-terminal"));
    expect(onShowTerminal).toHaveBeenCalledTimes(1);

    fireEvent.click(plusBtn);
    fireEvent.click(screen.getByTestId("chat-tray-shell"));
    expect(onOpenPairedTerminal).toHaveBeenCalledTimes(1);

    fireEvent.click(plusBtn);
    fireEvent.click(screen.getByTestId("chat-tray-actions"));
    expect(onOpenSessionActions).toHaveBeenCalledTimes(1);

    fireEvent.click(plusBtn);
    fireEvent.click(screen.getByTestId("chat-tray-channels"));
    expect(onOpenChannels).toHaveBeenCalledTimes(1);

    // Focusing textarea auto-closes open tray
    fireEvent.click(plusBtn);
    expect(screen.getByTestId("chat-composer-action-tray")).toBeTruthy();
    fireEvent.focus(textarea);
    expect(screen.queryByTestId("chat-composer-action-tray")).toBeNull();

    // Critical iOS PWA invariant: when keyboardOpen && text typed, chat-composer-chips unmounts completely.
    fireEvent.change(textarea, { target: { value: "Looks good!" } });
    mockKeyboardState.keyboardOpen = true;
    rerender(
      <ChatComposer
        sessionId="s1"
        placeholder="Message Claude"
        status="Waiting"
        onSend={vi.fn()}
        canUseDiff
        diffCount={7}
        canUseTerminal
        onOpenDiff={onOpenDiff}
        onOpenFiles={onOpenFiles}
        onShowTerminal={onShowTerminal}
        onOpenPairedTerminal={onOpenPairedTerminal}
        onOpenSessionActions={onOpenSessionActions}
        onOpenChannels={onOpenChannels}
        nextAttentionSession={{ id: "s2", title: "Deploy check", waiting: true }}
        onJumpToAttention={onJumpToAttention}
      />,
    );
    expect(screen.queryByTestId("chat-composer-chips")).toBeNull();
  });

  it("keeps direct attach trigger when rendered standalone without session callbacks", () => {
    render(<ChatComposer sessionId="s-standalone" placeholder="Reply" onSend={vi.fn()} />);
    expect(screen.queryByTestId("chat-composer-plus")).toBeNull();
    expect(screen.getByTestId("chat-composer-attach")).toBeTruthy();
  });
});

describe("MobileMainPane thumb back pill & edge-swipe navigation", () => {
  function renderMainPane(overrides: Partial<Parameters<typeof MobileMainPane>[0]> = {}) {
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 390 });
    const onBackToAgent = vi.fn();
    const onCloseFile = vi.fn();
    const onSelectPanel = vi.fn();
    const onMobileAgentViewChange = vi.fn();
    const sess = makeSession();
    const props: Parameters<typeof MobileMainPane>[0] = {
      view: "diff",
      pluginPanes: [],
      onBackToAgent,
      pairedMounted: true,
      activeSession: sess,
      activeSessionId: sess.id,
      sessions: [sess],
      webSettings: { persistentTerminals: false, maxPersistentTerminals: 3 },
      selectedFilePath: null,
      selectedRepoName: undefined,
      selectedFileLine: undefined,
      revision: 0,
      diffFiles: [],
      perRepoBases: [],
      warning: null,
      diffFilesLoading: false,
      onSelectFile: vi.fn(),
      onOpenFileRef: vi.fn(),
      onCloseFile,
      onDiffRefresh: vi.fn(),
      commentsEnabled: false,
      commentSendEnabled: false,
      commentSendDisabledReason: "",
      diffComments: makeDiffStore(),
      commentsIsMultiRepo: false,
      sendDialogOpen: false,
      onOpenSendDialog: vi.fn(),
      onCloseSendDialog: vi.fn(),
      onClearSelectedFile: vi.fn(),
      hideMobileHeader: true,
      mobileAgentView: "chat",
      onMobileAgentViewChange,
      onSelectPanel,
      canUseDiff: true,
      canUseTerminal: true,
      ...overrides,
    };
    const utils = render(<MobileMainPane {...props} />);
    return { ...utils, props, onBackToAgent, onCloseFile, onSelectPanel, onMobileAgentViewChange };
  }

  it("renders floating bottom thumb return pill in Diff/Files/Paired without rendering mobile-back-to-agent", () => {
    const { onBackToAgent, onCloseFile, rerender, props } = renderMainPane({
      view: "diff",
      selectedFilePath: "src/app.ts",
    });

    expect(screen.queryByTestId("mobile-back-to-agent")).toBeNull();
    const backToDiff = screen.getByTestId("mobile-thumb-back-to-chat");
    expect(backToDiff.textContent).toContain("Diff");
    fireEvent.click(backToDiff);
    expect(onCloseFile).toHaveBeenCalledTimes(1);

    // Without selectedFilePath, pill returns to Chat.
    rerender(<MobileMainPane {...props} view="diff" selectedFilePath={null} />);
    const backToChat = screen.getByTestId("mobile-thumb-back-to-chat");
    expect(backToChat.textContent).toContain("Chat");
    fireEvent.click(backToChat);
    expect(onBackToAgent).toHaveBeenCalledTimes(1);

    // Keyboard open hides floating pill.
    mockKeyboardState.keyboardOpen = true;
    rerender(<MobileMainPane {...props} view="paired" selectedFilePath={null} />);
    expect(screen.queryByTestId("mobile-thumb-back-to-chat")).toBeNull();
  });

  it("supports left-edge swipe-right back from Diff file -> Diff list -> Chat and right-edge swipe-left Chat -> Diff", () => {
    const { onBackToAgent, onCloseFile, onSelectPanel, rerender, props } = renderMainPane({
      view: "diff",
      selectedFilePath: "src/app.ts",
    });

    // Left-edge swipe-right in Diff file viewer closes file first.
    swipeWindow(10, 120);
    expect(onCloseFile).toHaveBeenCalledTimes(1);
    expect(onBackToAgent).not.toHaveBeenCalled();

    // Left-edge swipe-right in Diff list returns to Chat.
    rerender(<MobileMainPane {...props} view="diff" selectedFilePath={null} />);
    swipeWindow(10, 120);
    expect(onBackToAgent).toHaveBeenCalledTimes(1);

    // Right-edge swipe-left in Chat opens Diff directly.
    rerender(<MobileMainPane {...props} view="agent" mobileAgentView="chat" />);
    swipeWindow(382, 260);
    expect(onSelectPanel).toHaveBeenCalledWith("diff");
  });

  it("supports bottom thumb Chat pill and left-edge swipe-right in Terminal mode", () => {
    const { onMobileAgentViewChange } = renderMainPane({
      view: "agent",
      mobileAgentView: "terminal",
    });

    const pill = screen.getByTestId("mobile-thumb-back-to-chat");
    fireEvent.click(pill);
    expect(onMobileAgentViewChange).toHaveBeenCalledWith("chat");

    swipeWindow(12, 120);
    expect(onMobileAgentViewChange).toHaveBeenCalledTimes(2);
  });
});
