// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { IOS_PWA_ACCESSORY_BAR_PX } from "../../../hooks/useMobileKeyboard";
import { MOBILE_COMPOSER_RESTING_BOTTOM_PAD, mobileComposerBottomStyle } from "../../../lib/mobileComposerLayout";

const mockFeedState = vi.hoisted(() => ({
  supported: true as boolean | null,
  feed: {
    conversation: "conv-1",
    total: 2,
    start: 0,
    items: [
      { kind: "message" as const, role: "user" as const, text: "Hello", ts: 1_700_000_000_000 },
      { kind: "message" as const, role: "agent" as const, text: "Latest reply", ts: 1_700_000_005_000 },
    ],
    permission: null,
  },
  keyboard: {
    isMobile: true,
    keyboardOpen: false,
    keyboardHeight: 0,
    viewportHeight: 844,
    viewportOffsetTop: 0,
    iosPwaAccessoryOverlap: false,
  },
}));

vi.mock("../../../hooks/useSessionFeed", () => ({
  useSessionFeed: () => ({
    supported: mockFeedState.supported,
    feed: mockFeedState.feed,
    offline: false,
    loadingOlder: false,
    loadOlder: vi.fn(),
    refresh: vi.fn(),
  }),
}));

vi.mock("../../../hooks/useMobileKeyboard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../hooks/useMobileKeyboard")>();
  return {
    ...actual,
    useMobileKeyboard: () => mockFeedState.keyboard,
  };
});

vi.mock("../../acp/Markdown", () => ({
  Markdown: ({ text }: { text: string }) => <div>{text}</div>,
}));

import { ChatFeedView } from "../ChatFeedView";
import { MobileChatTimeline } from "../../agent-chat/MobileChatTimeline";
import type { SessionResponse } from "../../../lib/types";

afterEach(() => {
  cleanup();
  mockFeedState.keyboard = {
    isMobile: true,
    keyboardOpen: false,
    keyboardHeight: 0,
    viewportHeight: 844,
    viewportOffsetTop: 0,
    iosPwaAccessoryOverlap: false,
  };
});

function stubScrollerMetrics(
  el: HTMLElement,
  initial: { scrollHeight: number; clientHeight: number; scrollTop: number },
) {
  const { scrollHeight } = initial;
  let { clientHeight, scrollTop } = initial;
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => scrollHeight });
  Object.defineProperty(el, "clientHeight", { configurable: true, get: () => clientHeight });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => scrollTop,
    set: (v: number) => {
      scrollTop = Math.max(0, Math.min(v, Math.max(0, scrollHeight - clientHeight)));
    },
  });
  return {
    setClientHeight(h: number) {
      clientHeight = h;
    },
    setScrollTop(t: number) {
      scrollTop = t;
    },
    getMetrics: () => ({ scrollHeight, clientHeight, scrollTop, fromEnd: scrollHeight - scrollTop - clientHeight }),
  };
}

describe("iOS Standalone PWA mobileComposerBottomStyle", () => {
  it("uses snug home-indicator clearance when resting (keyboard closed)", () => {
    expect(
      mobileComposerBottomStyle({
        keyboardOpen: false,
        keyboardHeight: 0,
        manageKeyboardLift: false,
        rootLockedToVisualViewport: true,
        iosPwaAccessoryOverlap: false,
      }),
    ).toEqual({ paddingBottom: MOBILE_COMPOSER_RESTING_BOTTOM_PAD });
  });

  it("clears the floating iOS Standalone PWA accessory bar (< > ✓) when typing", () => {
    expect(
      mobileComposerBottomStyle({
        keyboardOpen: true,
        keyboardHeight: 0,
        manageKeyboardLift: false,
        rootLockedToVisualViewport: true,
        iosPwaAccessoryOverlap: true,
      }),
    ).toEqual({ paddingBottom: `${IOS_PWA_ACCESSORY_BAR_PX + 8}px` });
  });

  it("drops safe-area padding while keyboard is open (fixes 34px iOS PWA gap above keyboard)", () => {
    expect(
      mobileComposerBottomStyle({
        keyboardOpen: true,
        keyboardHeight: 0,
        rootLockedToVisualViewport: true,
        iosPwaAccessoryOverlap: false,
      }),
    ).toEqual({ paddingBottom: "0.5rem" });
  });

  it("never double-lifts when #root already tracks visualViewport", () => {
    expect(
      mobileComposerBottomStyle({
        keyboardOpen: true,
        keyboardHeight: 320,
        manageKeyboardLift: true,
        rootLockedToVisualViewport: true,
        iosPwaAccessoryOverlap: false,
      }),
    ).toEqual({ paddingBottom: "0.5rem" });
  });

  it("falls back to keyboardHeight lift only when #root is not visualViewport-locked", () => {
    expect(
      mobileComposerBottomStyle({
        keyboardOpen: true,
        keyboardHeight: 300,
        manageKeyboardLift: true,
        rootLockedToVisualViewport: false,
        iosPwaAccessoryOverlap: false,
      }),
    ).toEqual({ paddingBottom: "308px" });
  });
});

describe("iOS keyboard-open scroll-pin preservation", () => {
  it("ChatFeedView keeps pinned to latest and hides Jump button when scroller shrinks on keyboard open", () => {
    const session = {
      id: "sess-1",
      title: "Auth fix",
      project_path: "/tmp/repo",
      group_path: "dev",
      tool: "claude",
      status: "Waiting",
      yolo_mode: false,
      created_at: new Date().toISOString(),
      last_accessed_at: null,
      last_error: null,
      branch: "main",
      main_repo_path: null,
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
    } as SessionResponse;

    const { rerender } = render(
      <ChatFeedView session={session} active onShowTerminal={vi.fn()} onUnsupported={vi.fn()} hideMobileHeader />,
    );

    const scroller = screen.getByTestId("chat-feed-scroller");
    const metrics = stubScrollerMetrics(scroller, { scrollHeight: 1400, clientHeight: 700, scrollTop: 700 });

    // Record baseline clientHeight at resting bottom.
    fireEvent.scroll(scroller);
    expect(screen.queryByTestId("chat-feed-jump")).toBeNull();

    // Keyboard opens: container shrinks 700 -> 272 and browser fires `scroll` BEFORE ResizeObserver.
    metrics.setClientHeight(272);
    fireEvent.scroll(scroller);
    expect(metrics.getMetrics().fromEnd).toBe(0);
    expect(screen.queryByTestId("chat-feed-jump")).toBeNull();

    // React keyboard state update also preserves pin.
    mockFeedState.keyboard = {
      ...mockFeedState.keyboard,
      keyboardOpen: true,
      viewportHeight: 450,
      iosPwaAccessoryOverlap: true,
    };
    act(() => {
      rerender(
        <ChatFeedView session={session} active onShowTerminal={vi.fn()} onUnsupported={vi.fn()} hideMobileHeader />,
      );
    });
    expect(metrics.getMetrics().fromEnd).toBe(0);
    expect(screen.queryByTestId("chat-feed-jump")).toBeNull();

    // Genuine user scroll-up at constant height still detaches and shows Jump button.
    metrics.setScrollTop(200);
    fireEvent.scroll(scroller);
    expect(screen.getByTestId("chat-feed-jump")).toBeTruthy();
  });

  it("MobileChatTimeline keeps pinned to bottom when scroller shrinks on keyboard open", () => {
    const messages = [
      {
        seq: 1,
        ts: new Date().toISOString(),
        from_id: "a1",
        from_title: "Agent",
        from_tool: "claude",
        to_id: null,
        to_group: null,
        to_title: "#all-agents",
        reply_to: null,
        kind: "broadcast" as const,
        body: "Hello hub",
        delivered: true,
      },
    ];

    render(
      <MobileChatTimeline
        channel={{ kind: "all" }}
        selectedDmPeer={null}
        selectedGroup={null}
        activePeerCount={1}
        otherUnreadCount={0}
        messages={messages}
        allMessagesBySeq={new Map(messages.map((m) => [m.seq, m]))}
        peersById={new Map()}
        liveSessionIds={new Set()}
        threadIndex={{
          rootBySeq: new Map(),
          membersByRoot: new Map(),
          replyCountByRoot: new Map(),
          participantsByRoot: new Map(),
        }}
        loading={false}
        refreshing={false}
        loadError={null}
        readOnly={false}
        onBack={vi.fn()}
        onRefresh={vi.fn()}
        onOpenThread={vi.fn()}
        onStartReply={vi.fn()}
        onMentionClick={vi.fn()}
        onRetryOptimistic={vi.fn()}
        onDismissOptimistic={vi.fn()}
      />,
    );

    const scroller = screen.getByTestId("mobile-hub-timeline");
    const metrics = stubScrollerMetrics(scroller, { scrollHeight: 1200, clientHeight: 680, scrollTop: 520 });

    fireEvent.scroll(scroller);
    expect(screen.queryByTestId("mobile-hub-jump-latest")).toBeNull();

    // Keyboard opens: container shrinks 680 -> 260 and browser fires scroll.
    metrics.setClientHeight(260);
    fireEvent.scroll(scroller);
    expect(metrics.getMetrics().fromEnd).toBe(0);
    expect(screen.queryByTestId("mobile-hub-jump-latest")).toBeNull();

    // Genuine user scroll-up still shows jump-to-bottom.
    metrics.setScrollTop(100);
    fireEvent.scroll(scroller);
    expect(screen.getByTestId("mobile-hub-jump-latest")).toBeTruthy();
  });
});
