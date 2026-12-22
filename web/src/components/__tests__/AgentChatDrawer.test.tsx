// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { AgentChatDrawer } from "../AgentChatDrawer";
import { TopBar } from "../TopBar";
import { useCommandActions } from "../../hooks/useCommandActions";
import { renderHook } from "@testing-library/react";
import type { ChatMessage, ChatPeerSummary } from "../../lib/api";

const PEERS: ChatPeerSummary[] = [
  {
    id: "peer-backend",
    title: "backend",
    tool: "claude",
    status: "running",
    state: "live",
    group: "api",
    path: "/repo/backend",
    is_self: false,
    is_structured: false,
    unread: 2,
  },
  {
    id: "peer-frontend",
    title: "frontend",
    tool: "codex",
    status: "idle",
    state: "live",
    group: "web",
    path: "/repo/frontend",
    is_self: false,
    is_structured: true,
    unread: 0,
  },
];

const INITIAL_MESSAGES: ChatMessage[] = [
  {
    seq: 1,
    ts: "2026-11-29T10:00:00Z",
    from_id: "peer-backend",
    from_title: "backend",
    from_tool: "claude",
    to_id: "peer-frontend",
    to_group: null,
    to_title: "frontend",
    reply_to: null,
    kind: "ask",
    body: "Which API port are you using?",
    delivered: true,
  },
  {
    seq: 2,
    ts: "2026-11-29T10:01:00Z",
    from_id: "peer-frontend",
    from_title: "frontend",
    from_tool: "codex",
    to_id: "peer-backend",
    to_group: null,
    to_title: "backend",
    reply_to: 1,
    kind: "reply",
    body: "Port 8081.",
    delivered: true,
  },
];

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("AgentChatDrawer", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("loads peers and messages, supports peer filtering, 1-click reply, and sending", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      if (url.startsWith("/api/chat/messages")) {
        return jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 });
      }
      if (url === "/api/chat/send" && init?.method === "POST") {
        const sent = JSON.parse(String(init.body)) as {
          to?: string;
          body: string;
          kind?: string;
          reply_to?: number;
        };
        return jsonResponse({
          profile: "main",
          message: {
            seq: 3,
            ts: "2026-11-29T10:02:00Z",
            from_id: "human",
            from_title: "user",
            from_tool: "web",
            to_id: sent.to ?? "peer-backend",
            to_title: "backend",
            reply_to: sent.reply_to ?? null,
            kind: sent.kind ?? "reply",
            body: sent.body,
            delivered: true,
          },
          delivery: { delivered: true, woke_waiter: false },
        });
      }
      return jsonResponse({ error: "not_found" }, 404);
    });

    const onClose = vi.fn();
    const { getByTestId, getByRole, getByLabelText, getByText, queryByTestId } = render(
      <AgentChatDrawer onClose={onClose} />,
    );

    await waitFor(() => {
      expect(getByTestId("agent-chat-peer-count").textContent).toBe("2 active peers");
      expect(getByTestId("chat-message-1")).toBeTruthy();
      expect(getByTestId("chat-message-2")).toBeTruthy();
    });

    // Unread count chip renders on backend peer.
    expect(getByLabelText("2 unread")).toBeTruthy();
    expect(getByText("ask")).toBeTruthy();
    expect(getByText("reply #1")).toBeTruthy();

    // 1-click Reply pre-fills reply_to #1 and targets backend.
    fireEvent.click(getByRole("button", { name: "Reply to #1" }));
    expect(getByTestId("agent-chat-reply-badge").textContent).toContain("Reply #1");
    expect((getByLabelText("Target peer") as HTMLSelectElement).value).toBe("peer-backend");

    // Send reply via Ctrl+Enter.
    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "Confirmed 8081" } });
    fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true });

    await waitFor(() => {
      expect(getByTestId("chat-message-3")).toBeTruthy();
      expect(getByText("Confirmed 8081")).toBeTruthy();
      expect(queryByTestId("agent-chat-reply-badge")).toBeNull();
    });

    // Verify POST payload carried reply_to + target peer.
    const sendCall = fetchMock.mock.calls.find(([u]) => String(u) === "/api/chat/send");
    expect(sendCall).toBeDefined();
    const payload = JSON.parse(String(sendCall?.[1]?.body));
    expect(payload).toMatchObject({
      to: "peer-backend",
      body: "Confirmed 8081",
      kind: "reply",
      reply_to: 1,
      deliver: true,
      revive: true,
    });

    // Escape closes the drawer.
    fireEvent.keyDown(getByTestId("agent-chat-drawer"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("hides composer and reply buttons in read-only mode", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 });
    });

    const { getByTestId, queryByLabelText, queryByRole } = render(<AgentChatDrawer onClose={vi.fn()} readOnly />);

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
    });

    expect(getByTestId("agent-chat-readonly")).toBeTruthy();
    expect(queryByLabelText("Chat message")).toBeNull();
    expect(queryByRole("button", { name: "Reply to #1" })).toBeNull();
  });

  it("polls incrementally with since_seq only while mounted and stops on unmount", async () => {
    vi.useFakeTimers();
    const messageUrls: string[] = [];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      messageUrls.push(url);
      if (url.includes("since_seq=2")) {
        return jsonResponse({
          profile: "main",
          messages: [
            {
              seq: 3,
              ts: "2026-11-29T10:03:00Z",
              from_id: "peer-backend",
              from_title: "backend",
              from_tool: "claude",
              to_id: null,
              to_group: null,
              to_title: "@all",
              reply_to: null,
              kind: "broadcast",
              body: "Build passed",
              delivered: true,
            },
          ],
          latest_seq: 3,
        });
      }
      return jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 });
    });

    const { getByTestId, unmount } = render(<AgentChatDrawer onClose={vi.fn()} />);

    // Flush initial load microtasks.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(messageUrls).toHaveLength(1);
    expect(messageUrls[0]).not.toContain("since_seq=");

    // Advance one poll tick (2.5s) -> sends since_seq=2 and appends #3.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    expect(messageUrls).toHaveLength(2);
    expect(messageUrls[1]).toContain("since_seq=2");
    expect(getByTestId("chat-message-3")).toBeTruthy();

    // Unmount -> zero further polling when closed.
    const countBeforeUnmount = messageUrls.length;
    unmount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(messageUrls).toHaveLength(countBeforeUnmount);
  });

  it("pauses polling while document.visibilityState is hidden and runs a catch-up poll on visible", async () => {
    vi.useFakeTimers();
    const originalDescriptor = Object.getOwnPropertyDescriptor(document, "visibilityState");
    const setVisibility = (state: DocumentVisibilityState) => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => state,
      });
    };

    try {
      setVisibility("visible");
      const messageUrls: string[] = [];
      let peerFetches = 0;

      vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
        const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
        if (url.startsWith("/api/chat/peers")) {
          peerFetches += 1;
          return jsonResponse({ profile: "main", peers: PEERS });
        }
        messageUrls.push(url);
        if (url.includes("since_seq=2")) {
          return jsonResponse({
            profile: "main",
            messages: [
              {
                seq: 3,
                ts: "2026-11-29T10:04:00Z",
                from_id: "peer-backend",
                from_title: "backend",
                from_tool: "claude",
                to_id: null,
                to_group: null,
                to_title: "@all",
                reply_to: null,
                kind: "broadcast",
                body: "Resumed update",
                delivered: true,
              },
            ],
            latest_seq: 3,
          });
        }
        return jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 });
      });

      const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

      await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(messageUrls).toHaveLength(1);
      expect(peerFetches).toBe(1);

      // Hide tab -> polling stops completely (0 fetches over 10s).
      act(() => {
        setVisibility("hidden");
        document.dispatchEvent(new Event("visibilitychange"));
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10000);
      });
      expect(messageUrls).toHaveLength(1);
      expect(peerFetches).toBe(1);

      // Show tab -> single immediate catch-up poll runs with since_seq=2.
      await act(async () => {
        setVisibility("visible");
        document.dispatchEvent(new Event("visibilitychange"));
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(messageUrls).toHaveLength(2);
      expect(messageUrls[1]).toContain("since_seq=2");
      expect(getByTestId("chat-message-3")).toBeTruthy();
    } finally {
      if (originalDescriptor) {
        Object.defineProperty(document, "visibilityState", originalDescriptor);
      } else {
        delete (document as { visibilityState?: DocumentVisibilityState }).visibilityState;
      }
    }
  });

  it("caps retained in-memory messages at 250 across incremental polls", async () => {
    vi.useFakeTimers();

    const makeBatch = (startSeq: number, count: number): ChatMessage[] =>
      Array.from({ length: count }, (_, idx) => {
        const seq = startSeq + idx;
        return {
          seq,
          ts: "2026-11-29T10:00:00Z",
          from_id: "peer-backend",
          from_title: "backend",
          from_tool: "claude",
          to_id: "peer-frontend",
          to_group: null,
          to_title: "frontend",
          reply_to: null,
          kind: "message",
          body: `msg ${seq}`,
          delivered: true,
        };
      });

    let batchIndex = 0;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      const startSeq = batchIndex * 50 + 1;
      batchIndex += 1;
      const batch = makeBatch(startSeq, 50);
      return jsonResponse({
        profile: "main",
        messages: batch,
        latest_seq: startSeq + 49,
      });
    });

    const { container, getByTestId, queryByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

    // Initial 50 messages (1..50).
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(container.querySelectorAll("article")).toHaveLength(50);

    // Five incremental polls -> 300 total messages received, capped to newest 250 (51..300).
    for (let i = 0; i < 5; i += 1) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2500);
      });
    }

    expect(container.querySelectorAll("article")).toHaveLength(250);
    expect(queryByTestId("chat-message-1")).toBeNull();
    expect(queryByTestId("chat-message-50")).toBeNull();
    expect(getByTestId("chat-message-51")).toBeTruthy();
    expect(getByTestId("chat-message-300")).toBeTruthy();
  });

  it("does not overlap a poll tick while loadInitial is still in flight", async () => {
    vi.useFakeTimers();
    let resolveInitialMessages!: (res: Response) => void;
    const messageUrls: string[] = [];

    vi.spyOn(globalThis, "fetch").mockImplementation((input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return Promise.resolve(jsonResponse({ profile: "main", peers: PEERS }));
      }
      messageUrls.push(url);
      if (messageUrls.length === 1) {
        return new Promise<Response>((resolve) => {
          resolveInitialMessages = resolve;
        });
      }
      return Promise.resolve(jsonResponse({ profile: "main", messages: [], latest_seq: 2 }));
    });

    render(<AgentChatDrawer onClose={vi.fn()} />);

    // Advance past two poll intervals while loadInitial is still pending.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6000);
    });
    expect(messageUrls).toHaveLength(1);

    // Once loadInitial settles, subsequent ticks resume normally with since_seq=2.
    await act(async () => {
      resolveInitialMessages(jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 }));
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    expect(messageUrls).toHaveLength(2);
    expect(messageUrls[1]).toContain("since_seq=2");
  });

  it("wires Agent Chat into TopBar overflow menu and command palette", () => {
    const onOpenAgentChat = vi.fn();
    const { getByRole } = render(
      <TopBar
        activeWorkspace={undefined}
        activeSession={null}
        onToggleSidebar={vi.fn()}
        onOpenPalette={vi.fn()}
        onToggleDiff={vi.fn()}
        paneIds={[]}
        paneDescriptor={(id) => ({ title: id, icon: (() => null) as never })}
        isPaneOpen={() => false}
        onTogglePane={vi.fn()}
        onOpenHelp={vi.fn()}
        onOpenAgentChat={onOpenAgentChat}
        onOpenAbout={vi.fn()}
        onStartTutorial={vi.fn()}
        onLogout={vi.fn()}
        loginRequired={false}
        isOffline={false}
        isDevBuild={false}
        onOpenTips={vi.fn()}
        onGoDashboard={vi.fn()}
        sidebarColumnVisible={false}
        rightColumnVisible={false}
      />,
    );

    fireEvent.click(getByRole("button", { name: "More options" }));
    fireEvent.click(getByRole("menuitem", { name: "Agent Chat" }));
    expect(onOpenAgentChat).toHaveBeenCalledTimes(1);

    const onPaletteOpen = vi.fn();
    const { result } = renderHook(() =>
      useCommandActions({
        sessions: [],
        activeSessionId: null,
        activeSession: null,
        loginRequired: false,
        hasActiveSession: false,
        readOnly: false,
        onNewSession: vi.fn(),
        onNewScratch: vi.fn(),
        onSelectSession: vi.fn(),
        onJumpToAttention: vi.fn(),
        hasAttentionSession: false,
        onSessionStateAction: vi.fn(),
        onToggleDiff: vi.fn(),
        onOpenAgentChat: onPaletteOpen,
        onOpenSettings: vi.fn(),
        onOpenHelp: vi.fn(),
        onOpenAbout: vi.fn(),
        onGoDashboard: vi.fn(),
        onToggleSidebar: vi.fn(),
        onLogout: vi.fn(),
      }),
    );

    const action = result.current.find((a) => a.id === "action:agent-chat");
    expect(action).toBeDefined();
    expect(action?.title).toBe("Open agent chat");
    action?.perform();
    expect(onPaletteOpen).toHaveBeenCalledTimes(1);
  });

  it("highlights inline code, gato chat commands, paths, @mentions, and clickable #refs safely as React elements", async () => {
    const richMessages: ChatMessage[] = [
      {
        seq: 1,
        ts: "2026-11-29T10:00:00Z",
        from_id: "peer-backend",
        from_title: "backend",
        from_tool: "claude",
        to_id: "peer-frontend",
        to_group: null,
        to_title: "frontend",
        reply_to: null,
        kind: "ask",
        body: "Initial question on port 8081",
        delivered: true,
      },
      {
        seq: 2,
        ts: "2026-11-29T10:01:00Z",
        from_id: "human",
        from_title: "user",
        from_tool: "web",
        to_id: "peer-backend",
        to_group: null,
        to_title: "backend",
        reply_to: null,
        kind: "message",
        body: 'Check `parse_args()` in src/foo/bar.rs:42 and web/src/App.tsx for @backend about #1; run gato chat reply 1 "fixed" (ignore alice@example.com, https://example.com/a/b.ts#9, and <img src=x onerror=alert(1)>).',
        delivered: true,
      },
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ profile: "main", messages: richMessages, latest_seq: 2 });
    });

    const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("chat-message-2")).toBeTruthy();
    });

    const msg1 = getByTestId("chat-message-1");
    const msg2 = getByTestId("chat-message-2");

    // Inline code token
    const codeTokens = msg2.querySelectorAll('[data-chat-token="code"]');
    expect(Array.from(codeTokens).map((el) => el.textContent)).toEqual(["parse_args()"]);

    // File path tokens (URL path must NOT be tokenized)
    const pathTokens = msg2.querySelectorAll('[data-chat-token="path"]');
    expect(Array.from(pathTokens).map((el) => el.textContent)).toEqual(["src/foo/bar.rs:42", "web/src/App.tsx"]);

    // @mention token (email must NOT be tokenized)
    const mentionTokens = msg2.querySelectorAll('[data-chat-token="mention"]');
    expect(Array.from(mentionTokens).map((el) => el.textContent)).toEqual(["@backend"]);

    // gato chat command chip
    const commandTokens = msg2.querySelectorAll('[data-chat-token="command"]');
    expect(Array.from(commandTokens).map((el) => el.textContent)).toEqual(['gato chat reply 1 "fixed"']);

    // Clickable #1 ref (URL anchor #9 must NOT be tokenized)
    const refTokens = msg2.querySelectorAll('[data-chat-token="ref"]');
    expect(Array.from(refTokens).map((el) => el.textContent)).toEqual(["#1"]);

    // Pure React rendering — raw HTML strings are never injected as DOM elements.
    expect(msg2.querySelector("img")).toBeNull();
    expect(msg2.textContent).toContain("<img src=x onerror=alert(1)>");

    // Distinct deterministic left accent rails (human gets brand rail; peer gets border-l-2 rail).
    expect(msg1.className).toContain("border-l-2");
    expect(msg2.className).toContain("border-l-2");
    expect(msg2.className).toContain("border-l-brand-500");

    // Clicking the inline #1 ref scrolls to #1 and pins/highlights its thread.
    const scrollSpy = vi.fn();
    msg1.scrollIntoView = scrollSpy;
    fireEvent.click(refTokens[0]!);
    expect(scrollSpy).toHaveBeenCalledWith({ behavior: "smooth", block: "center" });
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-state")).toBe("dimmed");
    expect(msg2.className).toContain("opacity-55");
  });

  it("highlights active threads on hover/click, dims unrelated cards, and jumps via reply badge", async () => {
    const threadedMessages: ChatMessage[] = [
      ...INITIAL_MESSAGES,
      {
        seq: 3,
        ts: "2026-11-29T10:02:00Z",
        from_id: "peer-backend",
        from_title: "backend",
        from_tool: "claude",
        to_id: "peer-frontend",
        to_group: null,
        to_title: "frontend",
        reply_to: 2,
        kind: "reply",
        body: "Thanks, connecting now.",
        delivered: true,
      },
      {
        seq: 4,
        ts: "2026-11-29T10:03:00Z",
        from_id: "peer-frontend",
        from_title: "frontend",
        from_tool: "codex",
        to_id: null,
        to_group: null,
        to_title: "@all",
        reply_to: null,
        kind: "broadcast",
        body: "Unrelated deployment note.",
        delivered: true,
      },
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ profile: "main", messages: threadedMessages, latest_seq: 4 });
    });

    const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("chat-message-4")).toBeTruthy();
    });

    const msg1 = getByTestId("chat-message-1");
    const msg2 = getByTestId("chat-message-2");
    const msg3 = getByTestId("chat-message-3");
    const msg4 = getByTestId("chat-message-4");

    // Hovering #1 highlights #1, #2, #3 (connected reply chain) and dims unrelated #4.
    fireEvent.mouseEnter(msg1);
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-state")).toBe("active");
    expect(msg3.getAttribute("data-thread-state")).toBe("active");
    expect(msg4.getAttribute("data-thread-state")).toBe("dimmed");
    expect(msg4.className).toContain("opacity-55");

    // Mouse leave clears temporary hover highlight.
    fireEvent.mouseLeave(msg1);
    expect(msg1.getAttribute("data-thread-state")).toBe("idle");
    expect(msg4.getAttribute("data-thread-state")).toBe("idle");

    // Clicking #2 pins the thread so mouse leave keeps it highlighted; clicking again unpins.
    fireEvent.click(msg2);
    fireEvent.mouseLeave(msg2);
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-pinned")).toBe("true");
    expect(msg3.getAttribute("data-thread-state")).toBe("active");
    expect(msg4.getAttribute("data-thread-state")).toBe("dimmed");

    fireEvent.click(msg2);
    expect(msg2.getAttribute("data-thread-pinned")).toBeNull();
    expect(msg4.getAttribute("data-thread-state")).toBe("idle");

    // Clicking the reply badge on #2 scrolls smoothly to #1 and highlights the thread.
    const scrollSpy = vi.fn();
    msg1.scrollIntoView = scrollSpy;
    fireEvent.click(getByTestId("chat-reply-jump-2"));
    expect(scrollSpy).toHaveBeenCalledWith({ behavior: "smooth", block: "center" });
    expect(msg1.getAttribute("data-thread-pinned")).toBe("true");
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-state")).toBe("active");
    expect(msg4.getAttribute("data-thread-state")).toBe("dimmed");
  });

  it("tokenizes pathological 60 KB alphanumeric, slash, and unclosed-backtick bodies in linear time", async () => {
    const pathologicalBody = [
      "a".repeat(60_000),
      `a${"/b".repeat(5_000)}`,
      `\`${"x".repeat(10_000)}`,
      "See src/app.ts for @backend about #1.",
    ].join("\n");

    const heavyMessages: ChatMessage[] = [
      INITIAL_MESSAGES[0]!,
      {
        ...INITIAL_MESSAGES[1]!,
        seq: 2,
        reply_to: null,
        kind: "message",
        body: pathologicalBody,
      },
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ profile: "main", messages: heavyMessages, latest_seq: 2 });
    });

    const t0 = performance.now();
    const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("chat-message-2")).toBeTruthy();
    });
    const elapsedMs = performance.now() - t0;

    // Linear tokenization finishes in a few ms (previously >1,500 ms due to O(N²) backtracking).
    expect(elapsedMs).toBeLessThan(1000);

    const msg2 = getByTestId("chat-message-2");
    expect(Array.from(msg2.querySelectorAll('[data-chat-token="path"]')).map((el) => el.textContent)).toEqual([
      "src/app.ts",
    ]);
    expect(Array.from(msg2.querySelectorAll('[data-chat-token="mention"]')).map((el) => el.textContent)).toEqual([
      "@backend",
    ]);
    expect(Array.from(msg2.querySelectorAll('[data-chat-token="ref"]')).map((el) => el.textContent)).toEqual(["#1"]);
  });

  it("ignores card hover while a thread is pinned and clears cleanly on unpin", async () => {
    const threadedMessages: ChatMessage[] = [
      ...INITIAL_MESSAGES,
      {
        seq: 3,
        ts: "2026-11-29T10:02:00Z",
        from_id: "peer-frontend",
        from_title: "frontend",
        from_tool: "codex",
        to_id: null,
        to_group: null,
        to_title: "@all",
        reply_to: null,
        kind: "broadcast",
        body: "Unrelated note.",
        delivered: true,
      },
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ profile: "main", messages: threadedMessages, latest_seq: 3 });
    });

    const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("chat-message-3")).toBeTruthy();
    });

    const msg1 = getByTestId("chat-message-1");
    const msg2 = getByTestId("chat-message-2");
    const msg3 = getByTestId("chat-message-3");

    // Hover #1, then click #2 to pin thread {1, 2}.
    fireEvent.mouseEnter(msg1);
    fireEvent.click(msg2);
    expect(msg2.getAttribute("data-thread-pinned")).toBe("true");
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-state")).toBe("active");
    expect(msg3.getAttribute("data-thread-state")).toBe("dimmed");

    // Hovering unrelated #3 while #2 is pinned must not disturb the pinned highlight.
    fireEvent.mouseEnter(msg3);
    expect(msg2.getAttribute("data-thread-pinned")).toBe("true");
    expect(msg1.getAttribute("data-thread-state")).toBe("active");
    expect(msg2.getAttribute("data-thread-state")).toBe("active");
    expect(msg3.getAttribute("data-thread-state")).toBe("dimmed");

    // Unpinning #2 returns all cards cleanly to idle (no stale hover on #1 or #3).
    fireEvent.click(msg2);
    expect(msg2.getAttribute("data-thread-pinned")).toBeNull();
    expect(msg1.getAttribute("data-thread-state")).toBe("idle");
    expect(msg2.getAttribute("data-thread-state")).toBe("idle");
    expect(msg3.getAttribute("data-thread-state")).toBe("idle");
  });

  it("clears old messages on peer filter switch and ignores in-flight send results for a previous peer filter", async () => {
    let resolveSend!: (res: Response) => void;
    const frontendMsg: ChatMessage = {
      seq: 5,
      ts: "2026-11-29T10:05:00Z",
      from_id: "peer-frontend",
      from_title: "frontend",
      from_tool: "codex",
      to_id: "human",
      to_group: null,
      to_title: "You",
      reply_to: null,
      kind: "message",
      body: "Frontend-only message",
      delivered: true,
    };
    const backendOnlySent: ChatMessage = {
      seq: 99,
      ts: "2026-11-29T10:06:00Z",
      from_id: "human",
      from_title: "You",
      from_tool: "human",
      to_id: "peer-backend",
      to_group: null,
      to_title: "backend",
      reply_to: null,
      kind: "message",
      body: "Backend-only inflight message",
      delivered: true,
    };

    vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.startsWith("/api/chat/peers")) {
        return Promise.resolve(jsonResponse({ profile: "main", peers: PEERS }));
      }
      if (url === "/api/chat/send" && init?.method === "POST") {
        return new Promise<Response>((resolve) => {
          resolveSend = resolve;
        });
      }
      if (url.includes("peer_id=peer-frontend")) {
        return Promise.resolve(jsonResponse({ profile: "main", messages: [frontendMsg], latest_seq: 5 }));
      }
      return Promise.resolve(jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 }));
    });

    const { getByRole, getByPlaceholderText, queryByText, findByText } = render(
      <AgentChatDrawer onClose={vi.fn()} activeSessionId="peer-backend" />,
    );

    await findByText("Which API port are you using?");

    // Start sending a message to peer-backend while staying on the All tab.
    const textarea = getByPlaceholderText(/Message backend/i);
    fireEvent.change(textarea, { target: { value: "Backend-only inflight message" } });
    fireEvent.keyDown(textarea, { key: "Enter", metaKey: true });

    // Switch peer filter to peer-frontend before POST /api/chat/send resolves.
    fireEvent.click(getByRole("tab", { name: /frontend/i }));
    await findByText("Frontend-only message");
    expect(queryByText("Which API port are you using?")).toBeNull();

    // Now the earlier send to peer-backend resolves: it must NOT appear in peer-frontend's feed.
    resolveSend(
      jsonResponse({ ok: true, message: backendOnlySent, delivery: { delivered: true, woke_waiter: false } }),
    );
    await waitFor(() => {
      expect(queryByText(/Sent #99/)).toBeTruthy();
    });
    expect(queryByText("Backend-only inflight message")).toBeNull();
  });

  it("passes focusedSessionId to MobileAgentHub on narrow viewports to auto-open that session's peer chat", async () => {
    const origMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));

    try {
      vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
        const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
        if (url.startsWith("/api/chat/peers")) {
          return jsonResponse({ profile: "main", peers: PEERS });
        }
        return jsonResponse({ profile: "main", messages: INITIAL_MESSAGES, latest_seq: 2 });
      });

      const { getByTestId } = render(<AgentChatDrawer onClose={vi.fn()} focusedSessionId="peer-backend" />);

      const backdrop = getByTestId("agent-chat-backdrop");
      expect(backdrop.className).toContain("inset-x-0");
      expect(backdrop.className).not.toContain("inset-0");
      expect(backdrop.style.top).toBe("var(--mobile-vv-top, 0px)");
      expect(backdrop.style.height).toBe("var(--mobile-vv-height, 100%)");

      await waitFor(() => {
        expect(getByTestId("mobile-agent-hub-channel")).toBeTruthy();
        expect(getByTestId("mobile-hub-pair-title").textContent).toContain("backend");
        expect(getByTestId("mobile-hub-pair-title").textContent).toContain("frontend");
      });
    } finally {
      window.matchMedia = origMatchMedia;
    }
  });
});
