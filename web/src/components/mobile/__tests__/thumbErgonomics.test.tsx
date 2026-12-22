// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";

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
import { MobileBottomNav } from "../MobileBottomNav";
import { MobileHomeView } from "../MobileHomeView";
import { MobileChannelHeader } from "../MobileChannelHeader";
import { MobileActivityView } from "../MobileActivityView";
import { ChatComposer } from "../../chat/ChatComposer";
import { SessionActionsSheet } from "../../chat/SessionActionsSheet";
import { MobileMainPane } from "../../MobileMainPane";
import * as api from "../../../lib/api";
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

  it("groups federated remote sessions into collapsible per-machine sections with badges and machine search", () => {
    const localIdle = makeSession({
      id: "local-1",
      title: "Local repo work",
      status: "Idle",
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      branch: "main",
    });
    const remoteIdle = makeSession({
      id: "remote::p16::fb44b305731d43a2",
      title: "Remote trainer",
      status: "Idle",
      unread: true,
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      branch: "feat/gpu",
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      remote_session_id: "fb44b305731d43a2",
    });
    const rawSshIdle = makeSession({
      id: "ssh-1",
      title: "Legacy ssh box",
      status: "Idle",
      project_path: "/home/jixing/Code/other",
      main_repo_path: "/home/jixing/Code/other",
      ssh_host: "gpu-box",
    });

    render(
      <MobileHomeView
        sessions={[localIdle, remoteIdle, rawSshIdle]}
        activeSessionId={null}
        isOffline={false}
        onSelectSession={vi.fn()}
        onOpenSearch={vi.fn()}
        onNewSession={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenSessionActions={vi.fn()}
        onStartSession={vi.fn()}
      />,
    );

    // Federated remote session sits in its own collapsible per-machine section,
    // never colliding with the local agents-of-empire repo section.
    const remoteSection = screen.getByTestId("mobile-home-remote-machine-section");
    expect(remoteSection.getAttribute("data-remote-machine")).toBe("p16");
    expect(within(remoteSection).getByText("Remote trainer")).toBeTruthy();
    expect(within(remoteSection).queryByText("Local repo work")).toBeNull();
    // Remote machine section shows repo basename in subtitle and attention count.
    expect(within(remoteSection).getByText("agents-of-empire")).toBeTruthy();
    expect(within(remoteSection).getByTestId("mobile-home-remote-machine-attention").textContent).toBe("1");

    // Distinct badge pills: federated `p16` vs raw `ssh:gpu-box`.
    const remoteBadges = within(remoteSection).getAllByTestId("mobile-session-remote-badge");
    expect(remoteBadges).toHaveLength(1);
    expect(remoteBadges[0]!.textContent).toBe("p16");
    expect(within(remoteSection).queryByTestId("mobile-session-ssh-badge")).toBeNull();
    expect(screen.getByTestId("mobile-session-ssh-badge").textContent).toBe("ssh:gpu-box");

    // Collapsing the remote machine section hides its rows; expanding brings them back.
    const toggle = within(remoteSection).getByTestId("mobile-home-remote-machine-toggle");
    fireEvent.click(toggle);
    expect(within(remoteSection).queryByText("Remote trainer")).toBeNull();
    fireEvent.click(toggle);
    expect(within(remoteSection).getByText("Remote trainer")).toBeTruthy();

    // Searching by remote machine label filters to the p16 session.
    const search = screen.getByTestId("mobile-home-search");
    fireEvent.change(search, { target: { value: "p16" } });
    expect(screen.getByText("Remote trainer")).toBeTruthy();
    expect(screen.queryByText("Local repo work")).toBeNull();
    expect(screen.queryByText("Legacy ssh box")).toBeNull();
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

  it("enables photo upload and image paste for federated remote sessions while keeping raw SSH sessions blocked", async () => {
    // Raw SSH-tmux session with isSsh=true hides Photo upload button (both direct and in tray).
    const { rerender } = render(
      <ChatComposer
        sessionId="raw-ssh-1"
        placeholder="Message Claude"
        isSsh
        onSend={vi.fn()}
        canUseDiff
        onOpenDiff={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByTestId("chat-composer-plus"));
    expect(screen.queryByTestId("chat-composer-attach")).toBeNull();

    // Federated remote session (`remote::p16::...`) keeps Photo upload enabled even if isSsh=true.
    rerender(
      <ChatComposer
        sessionId="remote::p16::fb44b305731d43a2"
        placeholder="Message Claude"
        isSsh
        onSend={vi.fn()}
        canUseDiff
        onOpenDiff={vi.fn()}
      />,
    );
    expect(screen.getByTestId("chat-composer-attach")).toBeTruthy();
    // Preserve iOS PWA composer nesting invariant.
    const textarea = screen.getByTestId("chat-composer-input");
    expect(textarea.parentElement!.parentElement!.style.paddingBottom).toBeTruthy();

    // Standalone (no tray) also exposes direct attach for federated remote and hides for raw SSH.
    rerender(<ChatComposer sessionId="raw-ssh-1" placeholder="Reply" isSsh onSend={vi.fn()} />);
    expect(screen.queryByTestId("chat-composer-attach")).toBeNull();

    rerender(<ChatComposer sessionId="remote::p16::fb44b305731d43a2" placeholder="Reply" isSsh onSend={vi.fn()} />);
    expect(screen.getByTestId("chat-composer-attach")).toBeTruthy();

    // Image paste is blocked for raw SSH sessions and allowed for federated remote sessions.
    const pasteSpy = vi.spyOn(api, "pasteImage").mockResolvedValue("/tmp/p16-photo.png");
    try {
      const photo = new File([new Uint8Array([1, 2, 3])], "photo.png", { type: "image/png" });

      rerender(<ChatComposer sessionId="raw-ssh-1" placeholder="Reply" isSsh onSend={vi.fn()} />);
      fireEvent.paste(screen.getByTestId("chat-composer-input"), {
        clipboardData: { files: [photo] },
      });
      expect(pasteSpy).not.toHaveBeenCalled();

      rerender(<ChatComposer sessionId="remote::p16::fb44b305731d43a2" placeholder="Reply" isSsh onSend={vi.fn()} />);
      fireEvent.paste(screen.getByTestId("chat-composer-input"), {
        clipboardData: { files: [photo] },
      });
      await waitFor(() => {
        expect(pasteSpy).toHaveBeenCalledTimes(1);
        expect(screen.getByTestId("chat-composer-notice").textContent).toContain("Image attached");
      });
      expect(pasteSpy).toHaveBeenCalledWith("remote::p16::fb44b305731d43a2", photo);
    } finally {
      pasteSpy.mockRestore();
    }
  });
});

describe("Remote machine badges in MobileChannelHeader & SessionActionsSheet", () => {
  it("renders compact remote machine badge pill in MobileChannelHeader without pushing out action buttons", () => {
    const remoteSession = makeSession({
      id: "remote::p16::fb44b305731d43a2",
      title: "Very long federated session title that should truncate cleanly",
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      remote_session_id: "fb44b305731d43a2",
    });

    const { rerender } = render(
      <MobileChannelHeader
        session={remoteSession}
        backBadgeCount={3}
        rightPanelView="agent"
        mobileAgentView="chat"
        diffCount={4}
        canUseDiff
        onBack={vi.fn()}
        onSelectPanel={vi.fn()}
        onToggleAgentView={vi.fn()}
        onOpenActions={vi.fn()}
      />,
    );

    const header = screen.getByTestId("mobile-channel-header");
    expect(header.className).toContain("overflow-hidden");
    const badge = within(header).getByTestId("mobile-header-remote-badge");
    expect(badge.textContent).toBe("p16");
    // All right-hand action buttons stay mounted and intact.
    expect(within(header).getByTestId("mobile-header-diff")).toBeTruthy();
    expect(within(header).getByTestId("mobile-header-mode-toggle")).toBeTruthy();
    expect(within(header).getByTestId("mobile-header-actions")).toBeTruthy();

    // Local session does not render the remote badge.
    rerender(
      <MobileChannelHeader
        session={makeSession({ id: "local-1", title: "Local work" })}
        backBadgeCount={0}
        rightPanelView="agent"
        mobileAgentView="chat"
        diffCount={0}
        canUseDiff
        onBack={vi.fn()}
        onSelectPanel={vi.fn()}
        onToggleAgentView={vi.fn()}
        onOpenActions={vi.fn()}
      />,
    );
    expect(screen.queryByTestId("mobile-header-remote-badge")).toBeNull();
  });

  it("renders remote machine badge pill in SessionActionsSheet header for federated sessions only", () => {
    const remoteSession = makeSession({
      id: "remote::p16::fb44b305731d43a2",
      title: "GPU benchmark",
      remote_machine_host: "p16",
      remote_machine_label: "p16",
    });

    const { rerender } = render(
      <SessionActionsSheet open onClose={vi.fn()} session={remoteSession} onOpenDiff={vi.fn()} />,
    );
    expect(screen.getByTestId("session-actions-remote-badge").textContent).toBe("p16");

    rerender(
      <SessionActionsSheet
        open
        onClose={vi.fn()}
        session={makeSession({ id: "local-1", title: "Local" })}
        onOpenDiff={vi.fn()}
      />,
    );
    expect(screen.queryByTestId("session-actions-remote-badge")).toBeNull();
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

describe("Mobile Agent Chat discovery & 1-tap entry points", () => {
  it("labels MobileBottomNav Hub tab as Chats with Agent Chats / unread aria-label while preserving mobile-tab-hub testid", () => {
    const onSelectTab = vi.fn();
    const { rerender } = render(
      <MobileBottomNav
        activeTab="home"
        onSelectTab={onSelectTab}
        onOpenSearch={vi.fn()}
        hubUnreadCount={0}
        activityBadgeCount={0}
      />,
    );

    const chatsTab = screen.getByTestId("mobile-tab-hub");
    expect(chatsTab.textContent).toBe("Chats");
    expect(chatsTab.getAttribute("aria-label")).toBe("Agent Chats");
    expect(screen.queryByText("Hub")).toBeNull();

    fireEvent.click(chatsTab);
    expect(onSelectTab).toHaveBeenCalledWith("hub");

    rerender(
      <MobileBottomNav
        activeTab="hub"
        onSelectTab={onSelectTab}
        onOpenSearch={vi.fn()}
        hubUnreadCount={3}
        activityBadgeCount={0}
      />,
    );
    expect(screen.getByTestId("mobile-tab-hub").getAttribute("aria-label")).toBe("Chats, 3 unread");
    expect(screen.getByTestId("mobile-tab-hub-badge").textContent).toBe("3");
  });

  it("renames Hub copy to Chats / Agent Chats / Open Chats / Mark chats read in MobileActivityView", () => {
    const onOpenHub = vi.fn();
    const onMarkAllHubRead = vi.fn();
    render(
      <MobileActivityView
        sessions={[]}
        hubMessages={[
          {
            seq: 42,
            ts: new Date().toISOString(),
            from_id: "sess-a",
            from_title: "vision-racing",
            from_tool: "claude",
            to_id: "sess-b",
            to_group: null,
            to_title: "vision-racing-paper",
            reply_to: null,
            kind: "ask",
            body: "Can you verify the ablation table?",
            delivered: true,
          },
        ]}
        hubUnreadCount={2}
        onSelectSession={vi.fn()}
        onOpenHub={onOpenHub}
        onStartSession={vi.fn()}
        onMarkSessionRead={vi.fn()}
        onMarkAllHubRead={onMarkAllHubRead}
      />,
    );

    expect(screen.getByRole("tab", { name: /Chats/ })).toBeTruthy();
    expect(screen.getByText("Agent Chats")).toBeTruthy();
    expect(screen.queryByText("Agent Hub")).toBeNull();
    expect(screen.queryByText("Open Hub ›")).toBeNull();
    expect(screen.queryByText("Mark hub read")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Open Chats ›" }));
    expect(onOpenHub).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Mark chats read" }));
    expect(onMarkAllHubRead).toHaveBeenCalledTimes(1);
  });

  it("makes the ✦ N pill on MobileHomeView rows directly tappable without opening the session", () => {
    const onSelectSession = vi.fn();
    const onOpenAgentChat = vi.fn();
    const withChats = makeSession({ id: "vr-1", title: "vision-racing", status: "Running", chat_unread: 2 });
    const withoutChats = makeSession({ id: "vr-2", title: "clean-agent", status: "Running", chat_unread: 0 });

    render(
      <MobileHomeView
        sessions={[withChats, withoutChats]}
        activeSessionId={null}
        isOffline={false}
        onSelectSession={onSelectSession}
        onOpenSearch={vi.fn()}
        onNewSession={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenSessionActions={vi.fn()}
        onStartSession={vi.fn()}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );

    const pills = screen.getAllByTestId("mobile-session-chat-pill");
    expect(pills).toHaveLength(1);
    expect(pills[0]!.textContent).toBe("2");

    fireEvent.click(pills[0]!);
    expect(onOpenAgentChat).toHaveBeenCalledWith("vr-1");
    expect(onSelectSession).not.toHaveBeenCalled();

    const vrRow = screen
      .getAllByTestId("mobile-session-row")
      .find((el) => el.getAttribute("data-session-id") === "vr-1")!;
    fireEvent.click(within(vrRow).getByText("vision-racing"));
    expect(onSelectSession).toHaveBeenCalledWith("vr-1");
  });

  it("exposes Agent Chat tile with amber unread badge in ChatComposer `+` tray and preserves PWA nesting", () => {
    const onOpenAgentChat = vi.fn();
    const { rerender } = render(
      <ChatComposer
        sessionId="vr-1"
        placeholder="Message vision-racing"
        status="Idle"
        onSend={vi.fn()}
        chatUnreadCount={4}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );

    // Preserve iOS PWA composer nesting invariant.
    const textarea = screen.getByTestId("chat-composer-input");
    expect(textarea.parentElement!.parentElement!.style.paddingBottom).toBeTruthy();

    // Unread dot shows on `+` while tray is closed.
    expect(screen.getByTestId("chat-composer-plus-unread-dot")).toBeTruthy();

    fireEvent.click(screen.getByTestId("chat-composer-plus"));
    expect(screen.queryByTestId("chat-composer-plus-unread-dot")).toBeNull();
    const tile = screen.getByTestId("chat-tray-agent-chat");
    expect(tile.textContent).toContain("Agent Chat");
    expect(within(tile).getByTestId("chat-tray-agent-chat-badge").textContent).toBe("4");

    fireEvent.click(tile);
    expect(onOpenAgentChat).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("chat-composer-action-tray")).toBeNull();

    // When chatUnreadCount is 0, Agent Chat tile stays reachable without badge/dot.
    rerender(
      <ChatComposer
        sessionId="vr-1"
        placeholder="Message vision-racing"
        status="Idle"
        onSend={vi.fn()}
        chatUnreadCount={0}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );
    expect(screen.queryByTestId("chat-composer-plus-unread-dot")).toBeNull();
    fireEvent.click(screen.getByTestId("chat-composer-plus"));
    expect(screen.getByTestId("chat-tray-agent-chat")).toBeTruthy();
    expect(screen.queryByTestId("chat-tray-agent-chat-badge")).toBeNull();
  });

  it("renders compact tappable ✦ N pill in MobileChannelHeader when session has unread peer chats", () => {
    const onOpenAgentChat = vi.fn();
    const remoteWithChat = makeSession({
      id: "remote::p16::vr-1",
      title: "Very long vision-racing title that truncates inside 390px",
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      chat_unread: 3,
    });

    const { rerender } = render(
      <MobileChannelHeader
        session={remoteWithChat}
        backBadgeCount={2}
        rightPanelView="agent"
        mobileAgentView="chat"
        diffCount={5}
        canUseDiff
        onBack={vi.fn()}
        onSelectPanel={vi.fn()}
        onToggleAgentView={vi.fn()}
        onOpenActions={vi.fn()}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );

    const header = screen.getByTestId("mobile-channel-header");
    const chatPill = within(header).getByTestId("mobile-header-agent-chat");
    expect(chatPill.textContent).toBe("3");
    // Outer button is a transparent 44px touch target; visible amber pill stays compact (26px) on inner span.
    expect(chatPill.className).not.toContain("bg-status-waiting");
    const innerPill = chatPill.firstElementChild as HTMLElement;
    expect(innerPill.className).toContain("h-[26px]");
    expect(innerPill.className).toContain("rounded-full");
    expect(within(header).getByTestId("mobile-header-diff")).toBeTruthy();
    expect(within(header).getByTestId("mobile-header-mode-toggle")).toBeTruthy();
    expect(within(header).getByTestId("mobile-header-actions")).toBeTruthy();

    fireEvent.click(chatPill);
    expect(onOpenAgentChat).toHaveBeenCalledTimes(1);

    // Hidden when chat_unread is 0.
    rerender(
      <MobileChannelHeader
        session={makeSession({ id: "vr-2", title: "quiet-agent", chat_unread: 0 })}
        backBadgeCount={0}
        rightPanelView="agent"
        mobileAgentView="chat"
        diffCount={0}
        canUseDiff
        onBack={vi.fn()}
        onSelectPanel={vi.fn()}
        onToggleAgentView={vi.fn()}
        onOpenActions={vi.fn()}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );
    expect(screen.queryByTestId("mobile-header-agent-chat")).toBeNull();
  });

  it("renders Agent Chat row with unread badge in SessionActionsSheet and routes on click", () => {
    const onClose = vi.fn();
    const onOpenAgentChat = vi.fn();
    const session = makeSession({ id: "vr-1", title: "vision-racing", chat_unread: 2 });

    const { rerender } = render(
      <SessionActionsSheet open onClose={onClose} session={session} onOpenAgentChat={onOpenAgentChat} />,
    );

    const row = screen.getByTestId("session-action-agent-chat");
    expect(row.textContent).toContain("Agent Chat");
    expect(within(row).getByTestId("session-action-agent-chat-badge").textContent).toBe("2");

    fireEvent.click(row);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onOpenAgentChat).toHaveBeenCalledWith(session);

    // Without unread peer chats, row remains visible without a badge.
    rerender(
      <SessionActionsSheet
        open
        onClose={onClose}
        session={makeSession({ id: "vr-2", title: "quiet-agent", chat_unread: 0 })}
        onOpenAgentChat={onOpenAgentChat}
      />,
    );
    expect(screen.getByTestId("session-action-agent-chat")).toBeTruthy();
    expect(screen.queryByTestId("session-action-agent-chat-badge")).toBeNull();
  });
});
