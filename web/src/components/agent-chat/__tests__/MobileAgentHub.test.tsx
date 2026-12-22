// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";

const mockKeyboard = vi.hoisted(() => ({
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
    useMobileKeyboard: () => mockKeyboard,
  };
});

import { MobileAgentHub } from "../MobileAgentHub";
import { pairKeyFor } from "../helpers";
import { useAgentChatUnread } from "../../../hooks/useAgentChatUnread";
import type { ChatMessage, ChatPeerSummary } from "../../../lib/api";
import type { SessionResponse } from "../../../lib/types";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function makeSession(overrides: Partial<SessionResponse> = {}): SessionResponse {
  return {
    id: "sess-1",
    title: "benchmark_code",
    project_path: "/home/dev/bench",
    group_path: "research",
    tool: "antigravity",
    status: "Idle",
    yolo_mode: false,
    created_at: "2026-12-14T15:00:00Z",
    last_accessed_at: "2026-12-14T15:10:00Z",
    last_error: null,
    branch: "main",
    main_repo_path: "/home/dev/bench",
    is_sandboxed: false,
    has_terminal: true,
    profile: "main",
    workspace_repos: [],
    ...overrides,
  } as SessionResponse;
}

const LIVE_SESSIONS: SessionResponse[] = [
  makeSession({
    id: "1a4515460a3f4239",
    title: "benchmark_code",
    tool: "antigravity",
    status: "Idle",
    group_path: "research",
  }),
  makeSession({
    id: "6e5c944dc4664bee",
    title: "benchmark_code_paper",
    tool: "antigravity",
    status: "Running",
    group_path: "research",
  }),
  makeSession({ id: "f0695b6a3bba429a", title: "gato", tool: "claude", status: "Running", group_path: "core" }),
  makeSession({ id: "deadbeef00000001", title: "stale-worker", tool: "codex", status: "Error", group_path: "legacy" }),
];

const BACKEND_PEERS: ChatPeerSummary[] = [
  {
    id: "1a4515460a3f4239",
    title: "benchmark_code",
    tool: "antigravity",
    status: "idle",
    state: "live",
    group: "research",
    path: "/repo/bench",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
  {
    id: "6e5c944dc4664bee",
    title: "benchmark_code_paper",
    tool: "antigravity",
    status: "running",
    state: "live",
    group: "research",
    path: "/repo/paper",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
  {
    id: "f0695b6a3bba429a",
    title: "gato",
    tool: "claude",
    status: "running",
    state: "live",
    group: "core",
    path: "/repo/gato",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
];

// Mirrors real user data: 2 agent-to-agent pairs (one with archived/offline participants `vision-racing`)
// plus `[chat with <peer>]` user kickoffs and ZERO `#all-agents` broadcasts.
const REALISTIC_PAIR_MESSAGES: ChatMessage[] = [
  {
    seq: 1,
    ts: "2026-12-14T15:08:54Z",
    from_id: "human",
    from_title: "user",
    from_tool: "tui",
    to_id: "1a4515460a3f4239",
    to_group: null,
    to_title: "benchmark_code",
    reply_to: null,
    kind: "message",
    body: "[chat with benchmark_code_paper] can you check the status of the paper writing",
    delivered: true,
  },
  {
    seq: 2,
    ts: "2026-12-14T15:09:02Z",
    from_id: "1a4515460a3f4239",
    from_title: "benchmark_code",
    from_tool: "antigravity",
    to_id: "6e5c944dc4664bee",
    to_group: null,
    to_title: "benchmark_code_paper",
    reply_to: null,
    kind: "ask",
    body: "Could you share the current status of the paper writing?",
    delivered: true,
  },
  {
    seq: 3,
    ts: "2026-12-14T15:09:48Z",
    from_id: "6e5c944dc4664bee",
    from_title: "benchmark_code_paper",
    from_tool: "antigravity",
    to_id: "1a4515460a3f4239",
    to_group: null,
    to_title: "benchmark_code",
    reply_to: 2,
    kind: "reply",
    body: "Paper repo live status: 5/6 tables Full, waiting on RQ6.",
    delivered: true,
  },
  {
    seq: 4,
    ts: "2026-12-17T08:45:50Z",
    from_id: "human",
    from_title: "user",
    from_tool: "tui",
    to_id: "ecd0da7d985244ca",
    to_group: null,
    to_title: "vision-racing",
    reply_to: null,
    kind: "message",
    body: "[chat with vision-racing-paper] what is the status of the paper",
    delivered: true,
  },
  {
    seq: 5,
    ts: "2026-12-17T08:46:25Z",
    from_id: "ecd0da7d985244ca",
    from_title: "vision-racing",
    from_tool: "antigravity",
    to_id: "876fe5308c9d407d",
    to_group: null,
    to_title: "vision-racing-paper",
    reply_to: null,
    kind: "ask",
    body: "What is the current status of the vision racing paper?",
    delivered: true,
  },
  {
    seq: 6,
    ts: "2026-12-17T08:47:29Z",
    from_id: "876fe5308c9d407d",
    from_title: "vision-racing-paper",
    from_tool: "antigravity",
    to_id: "ecd0da7d985244ca",
    to_group: null,
    to_title: "vision-racing",
    reply_to: 5,
    kind: "reply",
    body: "Status summary: 9 pages READY, 0 warnings.",
    delivered: true,
  },
  {
    seq: 7,
    ts: "2026-12-18T09:00:00Z",
    from_id: "human",
    from_title: "user",
    from_tool: "tui",
    to_id: "6e5c944dc4664bee",
    to_group: null,
    to_title: "benchmark_code_paper",
    reply_to: null,
    kind: "message",
    body: "[chat with benchmark_code] what is the status of the codebase",
    delivered: true,
  },
  {
    seq: 8,
    ts: "2026-12-18T09:00:30Z",
    from_id: "6e5c944dc4664bee",
    from_title: "benchmark_code_paper",
    from_tool: "antigravity",
    to_id: "1a4515460a3f4239",
    to_group: null,
    to_title: "benchmark_code",
    reply_to: null,
    kind: "ask",
    body: "What is the current status of the LaDBench codebase?",
    delivered: true,
  },
  {
    seq: 9,
    ts: "2026-12-18T09:01:00Z",
    from_id: "1a4515460a3f4239",
    from_title: "benchmark_code",
    from_tool: "antigravity",
    to_id: "6e5c944dc4664bee",
    to_group: null,
    to_title: "benchmark_code_paper",
    reply_to: 8,
    kind: "reply",
    body: "LaDBench codebase live status: RQ6 full run queued.",
    delivered: true,
  },
];

function mockChatFetch(messages: ChatMessage[], peers: ChatPeerSummary[] = BACKEND_PEERS) {
  const sentPayloads: Array<Record<string, unknown>> = [];
  const allMessages = [...messages];

  const spy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
    if (url.startsWith("/api/chat/peers")) {
      return jsonResponse({ profile: "main", peers });
    }
    if (url.startsWith("/api/chat/messages")) {
      const latestSeq = allMessages.reduce((m, cur) => (cur.seq > m ? cur.seq : m), 0);
      return jsonResponse({ profile: "main", messages: allMessages, latest_seq: latestSeq });
    }
    if (url === "/api/chat/send" && init?.method === "POST") {
      const payload = JSON.parse(String(init.body)) as Record<string, unknown>;
      sentPayloads.push(payload);
      const nextSeq = allMessages.reduce((m, cur) => (cur.seq > m ? cur.seq : m), 0) + 1;
      const toId = typeof payload.to === "string" && !payload.to.startsWith("@") ? payload.to : null;
      const targetPeer = peers.find((p) => p.id === toId);
      const created: ChatMessage = {
        seq: nextSeq,
        ts: "2026-12-18T10:00:00Z",
        from_id: "human",
        from_title: "You",
        from_tool: "web",
        to_id: toId,
        to_group: typeof payload.group === "string" ? payload.group : null,
        to_title: targetPeer?.title ?? String(payload.to ?? "#all-agents"),
        reply_to: typeof payload.reply_to === "number" ? payload.reply_to : null,
        kind: (payload.kind as ChatMessage["kind"]) ?? "ask",
        body: String(payload.body ?? ""),
        delivered: true,
      };
      allMessages.push(created);
      return jsonResponse({
        ok: true,
        profile: "main",
        message: created,
        delivery: { delivered: true, woke_waiter: false },
      });
    }
    return jsonResponse({ error: "not_found" }, 404);
  });

  return { spy, sentPayloads };
}

describe("MobileAgentHub redesign (1-to-1 pair conversations front & center)", () => {
  beforeEach(() => {
    window.localStorage.clear();
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("titles itself Agent Chat, defaults to Chats with pair rows (no #all-agents clutter), and isolates Channels & Agents", async () => {
    mockChatFetch(REALISTIC_PAIR_MESSAGES);

    render(<MobileAgentHub sessions={LIVE_SESSIONS} />);

    const benchPairKey = pairKeyFor("1a4515460a3f4239", "6e5c944dc4664bee");
    const visionPairKey = pairKeyFor("ecd0da7d985244ca", "876fe5308c9d407d");

    await waitFor(() => {
      expect(screen.getByTestId(`mobile-hub-pair-${benchPairKey}`)).toBeTruthy();
      expect(screen.getByTestId(`mobile-hub-pair-${visionPairKey}`)).toBeTruthy();
    });

    // Header says "Agent Chat" (not "Hub") and Chats tab is selected by default.
    expect(screen.getByRole("heading", { name: "Agent Chat" })).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-tab-chats").getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("mobile-hub-tab-agents").getAttribute("aria-selected")).toBe("false");
    expect(screen.getByTestId("mobile-hub-tab-channels").getAttribute("aria-selected")).toBe("false");

    // ZERO #all-agents or #group channel clutter on default Chats tab!
    expect(screen.queryByTestId("mobile-hub-channel-all")).toBeNull();
    expect(screen.queryByTestId("mobile-hub-group-research")).toBeNull();
    // ZERO false unread count on Channels tab when there are no broadcasts.
    expect(screen.queryByTestId("mobile-hub-tab-unread-channels")).toBeNull();
    // Chats tab shows 6 unread (4 benchmark + 2 vision-racing).
    expect(screen.getByTestId("mobile-hub-tab-unread-chats").textContent).toBe("6");

    // Offline/archived vision-racing pair STILL shows clean real agent names (not raw hex IDs).
    const visionRow = screen.getByTestId(`mobile-hub-pair-${visionPairKey}`);
    expect(visionRow.textContent).toContain("vision-racing");
    expect(visionRow.textContent).toContain("vision-racing-paper");
    expect(visionRow.textContent).toContain("Status summary: 9 pages READY");
    expect(screen.getByTestId(`mobile-hub-unread-${visionPairKey}`).textContent).toBe("2");

    // Benchmark pair row shows latest sender snippet, reply cue, and 4 unread.
    const benchRow = screen.getByTestId(`mobile-hub-pair-${benchPairKey}`);
    expect(benchRow.textContent).toContain("benchmark_code");
    expect(benchRow.textContent).toContain("benchmark_code_paper");
    expect(benchRow.textContent).toContain("LaDBench codebase live status");
    expect(screen.getByTestId(`mobile-hub-unread-${benchPairKey}`).textContent).toBe("4");

    // Compact "Start a chat" section is shown below active conversations.
    expect(screen.getByTestId("mobile-hub-start-chat")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-start-agent-f0695b6a3bba429a")).toBeTruthy();

    // Switching to Agents tab shows individual agents + collapsed Offline & Error section.
    fireEvent.click(screen.getByTestId("mobile-hub-tab-agents"));
    expect(screen.getByTestId("mobile-hub-agents-list")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-dm-1a4515460a3f4239")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-toggle-inactive").textContent).toContain("Offline & Error (1)");

    // Switching to Channels tab reveals #all-agents and #research channels on demand.
    fireEvent.click(screen.getByTestId("mobile-hub-tab-channels"));
    expect(screen.getByTestId("mobile-hub-channels-list")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-channel-all")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-group-research")).toBeTruthy();
  });

  it("opens pair timeline with dual header, jump-to-session picker, and 2-pill composer target toggle", async () => {
    const { sentPayloads } = mockChatFetch(REALISTIC_PAIR_MESSAGES);
    const onJumpToSession = vi.fn();

    render(<MobileAgentHub sessions={LIVE_SESSIONS} onJumpToSession={onJumpToSession} />);

    const benchPairKey = pairKeyFor("1a4515460a3f4239", "6e5c944dc4664bee");
    const benchRow = await screen.findByTestId(`mobile-hub-pair-${benchPairKey}`);
    fireEvent.click(benchRow);

    // Pair header renders PeerA ↔ PeerB and shows all 6 messages for this pair (and NONE from vision-racing).
    expect(screen.getByTestId("mobile-hub-pair-title").textContent).toContain("benchmark_code");
    expect(screen.getByTestId("mobile-hub-pair-title").textContent).toContain("benchmark_code_paper");
    expect(screen.getByTestId("mobile-chat-message-1")).toBeTruthy();
    expect(screen.getByTestId("mobile-chat-message-2")).toBeTruthy();
    expect(screen.getByTestId("mobile-chat-message-3")).toBeTruthy();
    expect(screen.getByTestId("mobile-chat-message-9")).toBeTruthy();
    expect(screen.queryByTestId("mobile-chat-message-5")).toBeNull();
    expect(screen.queryByTestId("mobile-chat-message-6")).toBeNull();

    // Quick jump trigger opens 1-tap bar for either live agent session.
    fireEvent.click(screen.getByTestId("mobile-hub-pair-jump-trigger"));
    expect(screen.getByTestId("mobile-hub-pair-jump-bar")).toBeTruthy();
    fireEvent.click(screen.getByTestId("mobile-hub-jump-6e5c944dc4664bee"));
    expect(onJumpToSession).toHaveBeenCalledWith("6e5c944dc4664bee");

    // 2-pill target switcher sits above the 16px composer (`To: benchmark_code | benchmark_code_paper`).
    expect(screen.getByTestId("mobile-pair-target-switcher")).toBeTruthy();
    const input = screen.getByTestId("mobile-chat-input") as HTMLTextAreaElement;
    expect(input.className).toContain("text-[16px]");

    // Toggle recipient to `benchmark_code_paper` and send a direct message.
    fireEvent.click(screen.getByTestId("mobile-pair-target-6e5c944dc4664bee"));
    expect(screen.getByTestId("mobile-pair-target-6e5c944dc4664bee").getAttribute("aria-pressed")).toBe("true");
    fireEvent.change(input, { target: { value: "Please run make check after RQ6" } });
    fireEvent.click(screen.getByTestId("mobile-chat-send"));

    await waitFor(() => {
      expect(sentPayloads).toHaveLength(1);
    });
    expect(sentPayloads[0]).toMatchObject({
      to: "6e5c944dc4664bee",
      body: "Please run make check after RQ6",
      kind: "ask",
    });

    // The newly sent message stays visible right inside the pair timeline!
    await waitFor(() => {
      expect(screen.getByText("Please run make check after RQ6")).toBeTruthy();
    });
  });

  it("auto-drills into the focused session's most recent pair (or DM when no pair exists) and clears focus on back", async () => {
    mockChatFetch(REALISTIC_PAIR_MESSAGES);
    const onClearFocusSession = vi.fn();

    // 1. Focus `benchmark_code` -> automatically opens `benchmark_code ↔ benchmark_code_paper` pair!
    const { rerender } = render(
      <MobileAgentHub
        sessions={LIVE_SESSIONS}
        focusSessionId="1a4515460a3f4239"
        onClearFocusSession={onClearFocusSession}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("mobile-agent-hub-channel")).toBeTruthy();
      expect(screen.getByTestId("mobile-hub-pair-title").textContent).toContain("benchmark_code_paper");
    });

    // Tapping Back returns to Chats directory and invokes `onClearFocusSession`.
    fireEvent.click(screen.getByTestId("mobile-hub-back"));
    expect(onClearFocusSession).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("mobile-agent-hub")).toBeTruthy();

    // 2. Focus `gato` (has NO pair conversation yet) -> automatically opens `dm:f0695b6a3bba429a`!
    rerender(
      <MobileAgentHub
        sessions={LIVE_SESSIONS}
        focusSessionId="f0695b6a3bba429a"
        onClearFocusSession={onClearFocusSession}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("mobile-agent-hub-channel")).toBeTruthy();
      expect(screen.getByTestId("mobile-hub-channel-header").textContent).toContain("gato");
    });
  });

  it("supports + New Chat bottom sheet for both Direct Chat and Agent Pair creation", async () => {
    mockChatFetch(REALISTIC_PAIR_MESSAGES);

    render(<MobileAgentHub sessions={LIVE_SESSIONS} />);

    await screen.findByTestId("mobile-hub-new-chat");
    fireEvent.click(screen.getByTestId("mobile-hub-new-chat"));
    expect(screen.getByTestId("mobile-hub-new-chat-sheet")).toBeTruthy();

    // Switch to Agent Pair mode, pick `gato` and `benchmark_code`, and verify pair timeline opens.
    fireEvent.click(screen.getByTestId("mobile-hub-new-chat-mode-pair"));
    fireEvent.click(screen.getByTestId("mobile-hub-picker-agent-f0695b6a3bba429a"));
    fireEvent.click(screen.getByTestId("mobile-hub-picker-agent-1a4515460a3f4239"));

    expect(screen.getByTestId("mobile-agent-hub-channel")).toBeTruthy();
    expect(screen.getByTestId("mobile-hub-pair-title").textContent).toContain("benchmark_code");
    expect(screen.getByTestId("mobile-hub-pair-title").textContent).toContain("gato");
  });

  it("tracks and clears pair, dm, and channel unreads accurately via useAgentChatUnread", async () => {
    const mixedMessages: ChatMessage[] = [
      ...REALISTIC_PAIR_MESSAGES,
      {
        seq: 10,
        ts: "2026-12-18T09:10:00Z",
        from_id: "f0695b6a3bba429a",
        from_title: "gato",
        from_tool: "claude",
        to_id: "human",
        to_group: null,
        to_title: "You",
        reply_to: null,
        kind: "ask",
        body: "Ready for review?",
        delivered: true,
      },
      {
        seq: 11,
        ts: "2026-12-18T09:12:00Z",
        from_id: "f0695b6a3bba429a",
        from_title: "gato",
        from_tool: "claude",
        to_id: null,
        to_group: "core",
        to_title: "#core",
        reply_to: null,
        kind: "broadcast",
        body: "Core group notice",
        delivered: true,
      },
    ];
    mockChatFetch(mixedMessages);

    const benchPairKey = pairKeyFor("1a4515460a3f4239", "6e5c944dc4664bee");
    const visionPairKey = pairKeyFor("ecd0da7d985244ca", "876fe5308c9d407d");

    const { result } = renderHook(() => useAgentChatUnread(true));

    await waitFor(() => {
      // 4 bench pair + 2 vision pair + 1 direct gato->human + 1 #core broadcast = 8 unread
      expect(result.current.unreadCount).toBe(8);
    });
    expect(result.current.unreadByChannel[benchPairKey]).toBe(4);
    expect(result.current.unreadByChannel[visionPairKey]).toBe(2);
    expect(result.current.unreadByChannel["dm:f0695b6a3bba429a"]).toBe(1);
    expect(result.current.unreadByChannel["group:core"]).toBe(1);

    // Mark benchmark pair read (using reverse ID order to verify canonicalization!)
    act(() => {
      result.current.markChannelRead("pair:6e5c944dc4664bee:1a4515460a3f4239");
    });
    expect(result.current.unreadByChannel[benchPairKey]).toBe(0);
    expect(result.current.unreadCount).toBe(4);

    // Mark vision pair read
    act(() => {
      result.current.markChannelRead(visionPairKey);
    });
    expect(result.current.unreadByChannel[visionPairKey]).toBe(0);
    expect(result.current.unreadCount).toBe(2);

    // Mark direct gato DM read
    act(() => {
      result.current.markChannelRead("dm:f0695b6a3bba429a");
    });
    expect(result.current.unreadByChannel["dm:f0695b6a3bba429a"]).toBe(0);
    expect(result.current.unreadCount).toBe(1);

    // Mark #core channel read using `channel:<name>` form
    act(() => {
      result.current.markChannelRead("channel:core");
    });
    expect(result.current.unreadByChannel["group:core"]).toBe(0);
    expect(result.current.unreadCount).toBe(0);
  });

  it("clears unread badge on the Chats tab and unreadState when opening a pair conversation, and surfaces direct You ↔ agent chats", async () => {
    const withDirectAsk: ChatMessage[] = [
      ...REALISTIC_PAIR_MESSAGES,
      {
        seq: 10,
        ts: "2026-12-18T09:15:00Z",
        from_id: "f0695b6a3bba429a",
        from_title: "gato",
        from_tool: "claude",
        to_id: "human",
        to_group: null,
        to_title: "You",
        reply_to: null,
        kind: "ask",
        body: "Should we deploy dev-release now?",
        delivered: true,
      },
    ];
    mockChatFetch(withDirectAsk);

    function Harness() {
      const unreadState = useAgentChatUnread(true);
      return (
        <div>
          <span data-testid="nav-badge">{unreadState.unreadCount}</span>
          <MobileAgentHub sessions={LIVE_SESSIONS} unreadState={unreadState} />
        </div>
      );
    }

    render(<Harness />);

    const benchPairKey = pairKeyFor("1a4515460a3f4239", "6e5c944dc4664bee");

    // 4 bench + 2 vision + 1 direct `You ↔ gato` = 7 unread in bottom nav badge.
    await waitFor(() => {
      expect(screen.getByTestId("nav-badge").textContent).toBe("7");
      expect(screen.getByTestId(`mobile-hub-pair-${benchPairKey}`)).toBeTruthy();
      expect(screen.getByTestId("mobile-hub-chat-dm-f0695b6a3bba429a")).toBeTruthy();
    });

    // Direct row displays `You ↔ gato` and latest snippet.
    const directRow = screen.getByTestId("mobile-hub-chat-dm-f0695b6a3bba429a");
    expect(directRow.textContent).toContain("You ↔ gato");
    expect(directRow.textContent).toContain("Should we deploy dev-release now?");

    // Open benchmark pair -> clears its 4 unread messages in both MobileAgentHub AND unreadState nav badge!
    fireEvent.click(screen.getByTestId(`mobile-hub-pair-${benchPairKey}`));
    await waitFor(() => {
      expect(screen.getByTestId("nav-badge").textContent).toBe("3");
    });

    // Navigate back -> Chats tab badge reflects remaining 3 unreads (2 vision + 1 gato).
    fireEvent.click(screen.getByTestId("mobile-hub-back"));
    await waitFor(() => {
      expect(screen.getByTestId("mobile-hub-tab-unread-chats").textContent).toBe("3");
      expect(screen.queryByTestId(`mobile-hub-unread-${benchPairKey}`)).toBeNull();
    });

    // Search filters Chats conversations cleanly.
    fireEvent.change(screen.getByTestId("mobile-hub-search"), { target: { value: "vision" } });
    expect(screen.queryByTestId(`mobile-hub-pair-${benchPairKey}`)).toBeNull();
    expect(screen.getByTestId(`mobile-hub-pair-${pairKeyFor("ecd0da7d985244ca", "876fe5308c9d407d")}`)).toBeTruthy();
  });

  it("counts only direct non-pair unreads on You ↔ agent rows (no double count with pair rows) and preserves git branch casing", async () => {
    const sessionsWithBranch: SessionResponse[] = [
      makeSession({
        id: "sess-a",
        title: "Auth middleware fix",
        tool: "claude",
        status: "Waiting",
        branch: "feat/mobile-slack-pwa",
      }),
      makeSession({
        id: "sess-b",
        title: "PWA touch drawer polish",
        tool: "claude",
        status: "Running",
        branch: "feat/swipe-drawer",
      }),
    ];
    const peersAB: ChatPeerSummary[] = [
      {
        id: "sess-a",
        title: "Auth middleware fix",
        tool: "claude",
        status: "waiting",
        state: "live",
        group: "mobile",
        path: "/repo",
        is_self: false,
        is_structured: false,
        unread: 0,
      },
      {
        id: "sess-b",
        title: "PWA touch drawer polish",
        tool: "claude",
        status: "running",
        state: "live",
        group: "mobile",
        path: "/repo",
        is_self: false,
        is_structured: false,
        unread: 0,
      },
    ];
    const msgs: ChatMessage[] = [
      {
        seq: 1,
        ts: "2026-12-18T09:00:00Z",
        from_id: "sess-a",
        from_title: "Auth middleware fix",
        from_tool: "claude",
        to_id: "sess-b",
        to_group: null,
        to_title: "PWA touch drawer polish",
        reply_to: null,
        kind: "reply",
        body: "Confirmed z-index",
        delivered: true,
      },
      {
        seq: 2,
        ts: "2026-12-18T09:05:00Z",
        from_id: "sess-a",
        from_title: "Auth middleware fix",
        from_tool: "claude",
        to_id: "human",
        to_group: null,
        to_title: "You",
        reply_to: null,
        kind: "ask",
        body: "Keep 30d cookies?",
        delivered: true,
      },
    ];
    mockChatFetch(msgs, peersAB);

    render(<MobileAgentHub sessions={sessionsWithBranch} />);

    const pairKey = pairKeyFor("sess-a", "sess-b");
    await waitFor(() => {
      expect(screen.getByTestId(`mobile-hub-pair-${pairKey}`)).toBeTruthy();
      expect(screen.getByTestId("mobile-hub-chat-dm-sess-a")).toBeTruthy();
    });

    // Chats tab badge is 2: 1 on pair row + 1 on direct `You ↔ Auth middleware fix` (NOT 2!).
    expect(screen.getByTestId("mobile-hub-tab-unread-chats").textContent).toBe("2");
    expect(screen.getByTestId(`mobile-hub-unread-${pairKey}`).textContent).toBe("1");
    expect(screen.getByTestId("mobile-hub-unread-dm-sess-a").textContent).toBe("1");

    // Start a chat branch label is monospace and NOT CSS-capitalized.
    const startRow = screen.getByTestId("mobile-hub-start-agent-sess-a");
    const branchEl = within(startRow).getByText("feat/mobile-slack-pwa");
    expect(branchEl.className).toContain("font-mono");
    expect(branchEl.className).not.toContain("capitalize");
    expect(branchEl.parentElement?.className).not.toContain("capitalize");

    // + New Chat picker branch label also avoids `capitalize`.
    fireEvent.click(screen.getByTestId("mobile-hub-new-chat"));
    const pickerRow = screen.getByTestId("mobile-hub-picker-agent-sess-a");
    const pickerBranchEl = within(pickerRow).getByText("feat/mobile-slack-pwa");
    expect(pickerBranchEl.className).toContain("font-mono");
    expect(pickerBranchEl.className).not.toContain("capitalize");
    expect(pickerBranchEl.parentElement?.className).not.toContain("capitalize");
    fireEvent.click(screen.getByLabelText("Close new chat picker"));

    // Agents tab keeps total per-agent unread = 2 (both pair #1 and direct #2).
    fireEvent.click(screen.getByTestId("mobile-hub-tab-agents"));
    expect(screen.getByTestId("mobile-hub-unread-dm-sess-a").textContent).toBe("2");
  });
});
