// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  waitFor,
} from "@testing-library/react";

import {
  AgentChatDrawer,
  MAX_RETAINED_MESSAGES,
  buildThreadIndex,
  mergeMessages,
  tokenizeMessageBody,
} from "../AgentChatDrawer";
import {
  gatoIpc,
  type ChatChangedEvent,
  type ChatMessage,
  type ChatPeerSummary,
} from "../../../lib/ipc";

const PEERS: ChatPeerSummary[] = [
  {
    id: "peer-backend",
    title: "backend",
    tool: "claude",
    status: "Running",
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
    status: "Idle",
    state: "live",
    group: "web",
    path: "/repo/frontend",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
];

const THREAD_MESSAGES: ChatMessage[] = [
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
    body: "Check src/foo.rs:42 and run gato chat send @frontend --kind ask and `cargo test`",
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
    body: "Ack #1 — @backend <img src=x onerror=alert(1)>",
    delivered: true,
  },
  {
    seq: 3,
    ts: "2026-11-29T10:02:00Z",
    from_id: "human",
    from_title: "user",
    from_tool: "desktop",
    to_id: null,
    to_group: null,
    to_title: "@all",
    reply_to: null,
    kind: "broadcast",
    body: "Unrelated broadcast update",
    delivered: true,
  },
];

describe("tokenizeMessageBody (O(N) ES2018 negative-lookbehind tokenizer)", () => {
  it("tokenizes code, gato chat commands, file paths with lines, @mentions, and #refs", () => {
    const input =
      "Hey @backend see src/foo.rs:42 (`let x = 1;`) or run gato chat reply @frontend --reply-to 12 regarding #12.";
    const tokens = tokenizeMessageBody(input);

    expect(tokens).toContainEqual({ kind: "mention", value: "@backend" });
    expect(tokens).toContainEqual({ kind: "path", value: "src/foo.rs:42" });
    expect(tokens).toContainEqual({ kind: "code", value: "let x = 1;" });
    expect(tokens).toContainEqual({
      kind: "command",
      value: "gato chat reply @frontend --reply-to 12",
    });
    expect(tokens).toContainEqual({ kind: "ref", value: "#12", seq: 12 });
  });

  it("does not split URLs or email addresses into false paths, mentions, or refs", () => {
    const input =
      "Visit https://example.com/a/b.ts#99 or email alice@example.com for details.";
    const tokens = tokenizeMessageBody(input);
    expect(tokens).toEqual([{ kind: "text", value: input }]);
  });

  it("runs strictly in linear O(N) time on adversarial long JWT/alphanumeric/slash runs", () => {
    const jwtLike = `${"a".repeat(20_000)}.${"b".repeat(20_000)}.${"c".repeat(10_000)}`;
    const slashRun = "/segment".repeat(6_000);
    const start = performance.now();
    const t1 = tokenizeMessageBody(jwtLike);
    const t2 = tokenizeMessageBody(slashRun);
    const elapsedMs = performance.now() - start;

    expect(t1.length).toBeGreaterThan(0);
    expect(t2.length).toBeGreaterThan(0);
    expect(elapsedMs).toBeLessThan(250);
  });
});

describe("buildThreadIndex & mergeMessages", () => {
  it("resolves multi-hop reply chains and guards against cycles", () => {
    const chain: ChatMessage[] = [
      { ...THREAD_MESSAGES[0]!, seq: 10, reply_to: null },
      { ...THREAD_MESSAGES[1]!, seq: 11, reply_to: 10 },
      { ...THREAD_MESSAGES[1]!, seq: 12, reply_to: 11 },
      { ...THREAD_MESSAGES[2]!, seq: 20, reply_to: null },
      // Deliberate cycle between 30 and 31
      { ...THREAD_MESSAGES[1]!, seq: 30, reply_to: 31 },
      { ...THREAD_MESSAGES[1]!, seq: 31, reply_to: 30 },
    ];

    const index = buildThreadIndex(chain);
    expect(index.rootBySeq.get(10)).toBe(10);
    expect(index.rootBySeq.get(11)).toBe(10);
    expect(index.rootBySeq.get(12)).toBe(10);
    expect(Array.from(index.membersByRoot.get(10) ?? []).sort()).toEqual([
      10, 11, 12,
    ]);
    expect(Array.from(index.membersByRoot.get(20) ?? [])).toEqual([20]);
    expect(index.rootBySeq.has(30)).toBe(true);
    expect(index.rootBySeq.has(31)).toBe(true);
  });

  it("deduplicates by seq, sorts ascending, and enforces MAX_RETAINED_MESSAGES cap", () => {
    const bulk: ChatMessage[] = Array.from({ length: 300 }, (_, i) => ({
      ...THREAD_MESSAGES[0]!,
      seq: i + 1,
      body: `msg ${i + 1}`,
    }));
    const merged = mergeMessages(bulk.slice(0, 10), bulk);
    expect(merged).toHaveLength(MAX_RETAINED_MESSAGES);
    expect(merged[0]?.seq).toBe(300 - MAX_RETAINED_MESSAGES + 1);
    expect(merged[merged.length - 1]?.seq).toBe(300);
  });
});

describe("AgentChatDrawer component", () => {
  let chatChangedCb: ((ev: ChatChangedEvent) => void) | null = null;

  beforeEach(() => {
    chatChangedCb = null;
    vi.restoreAllMocks();
    vi.spyOn(gatoIpc, "listChatPeers").mockResolvedValue({
      profile: "main",
      peers: PEERS,
    });
    vi.spyOn(gatoIpc, "listChatMessages").mockResolvedValue({
      profile: "main",
      messages: THREAD_MESSAGES,
      latest_seq: 3,
    });
    vi.spyOn(gatoIpc, "onChatChanged").mockImplementation(async (cb) => {
      chatChangedCb = cb;
      return () => {
        chatChangedCb = null;
      };
    });
  });

  afterEach(() => {
    cleanup();
  });

  it("renders pure React token spans, highlights active thread on hover/click, and pins on #ref click", async () => {
    const { container, getByTestId } = render(
      <AgentChatDrawer
        open={true}
        profile="main"
        sessions={[]}
        activeSessionId={null}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
      expect(getByTestId("chat-message-2")).toBeTruthy();
      expect(getByTestId("chat-message-3")).toBeTruthy();
    });

    // Safe token rendering without innerHTML injection
    expect(
      container.querySelector('[data-chat-token="path"]')?.textContent,
    ).toBe("src/foo.rs:42");
    expect(
      container.querySelector('[data-chat-token="code"]')?.textContent,
    ).toBe("cargo test");
    expect(
      container.querySelector('[data-chat-token="command"]')?.textContent,
    ).toContain("gato chat send");
    expect(
      container.querySelector('[data-chat-token="mention"]')?.textContent,
    ).toBe("@backend");
    expect(container.querySelector("img[onerror]")).toBeNull();

    const card1 = getByTestId("chat-message-1");
    const card2 = getByTestId("chat-message-2");
    const card3 = getByTestId("chat-message-3");

    // Initial state: idle
    expect(card1.getAttribute("data-thread-state")).toBe("idle");
    expect(card3.getAttribute("data-thread-state")).toBe("idle");

    // Hovering #2 highlights thread {#1, #2} and dims unrelated #3
    fireEvent.mouseEnter(card2);
    expect(card1.getAttribute("data-thread-state")).toBe("active");
    expect(card2.getAttribute("data-thread-state")).toBe("active");
    expect(card3.getAttribute("data-thread-state")).toBe("dimmed");

    // Mouse leave restores idle
    fireEvent.mouseLeave(card2);
    expect(card1.getAttribute("data-thread-state")).toBe("idle");
    expect(card3.getAttribute("data-thread-state")).toBe("idle");

    // Clicking #1 ref button inside card #2 pins thread on #1
    const refButton = container.querySelector(
      '[data-chat-token="ref"][data-chat-ref="1"]',
    ) as HTMLButtonElement;
    expect(refButton).toBeTruthy();
    fireEvent.click(refButton);

    expect(card1.getAttribute("data-thread-pinned")).toBe("true");
    expect(card1.getAttribute("data-thread-state")).toBe("active");
    expect(card2.getAttribute("data-thread-state")).toBe("active");
    expect(card3.getAttribute("data-thread-state")).toBe("dimmed");

    // Hovering #3 does NOT steal focus while #1 is pinned
    fireEvent.mouseEnter(card3);
    expect(card1.getAttribute("data-thread-state")).toBe("active");
    expect(card3.getAttribute("data-thread-state")).toBe("dimmed");
  });

  it("supports 1-click reply and refreshes live on gato:chat-changed", async () => {
    const sendSpy = vi.spyOn(gatoIpc, "sendChatMessage").mockResolvedValue({
      profile: "main",
      message: {
        seq: 4,
        ts: "2026-11-29T10:03:00Z",
        from_id: "human",
        from_title: "user",
        from_tool: "desktop",
        to_id: "peer-backend",
        to_group: null,
        to_title: "backend",
        reply_to: 1,
        kind: "reply",
        body: "Looks great",
        delivered: true,
      },
      delivery: { delivered: true, woke_waiter: false, note: null },
      recipients: null,
    });

    const { getByLabelText, getByRole, getByTestId } = render(
      <AgentChatDrawer
        open={true}
        profile="main"
        sessions={[]}
        activeSessionId={null}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
    });

    // Click 1-click reply on #1
    fireEvent.click(getByRole("button", { name: "Reply to #1" }));
    expect(getByTestId("agent-chat-reply-badge").textContent).toContain(
      "Reply #1",
    );

    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "Looks great" } });
    fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true });

    await waitFor(() => {
      expect(getByTestId("chat-message-4")).toBeTruthy();
    });

    expect(sendSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        to: "peer-backend",
        body: "Looks great",
        kind: "reply",
        reply_to: 1,
        deliver: true,
        revive: true,
      }),
    );

    // Emit live `gato:chat-changed` event -> triggers incremental fetch
    const listSpy = vi.spyOn(gatoIpc, "listChatMessages").mockResolvedValue({
      profile: "main",
      messages: [
        {
          seq: 5,
          ts: "2026-11-29T10:04:00Z",
          from_id: "peer-backend",
          from_title: "backend",
          from_tool: "claude",
          to_id: "human",
          to_group: null,
          to_title: "user",
          reply_to: 4,
          kind: "reply",
          body: "Live pushed message",
          delivered: true,
        },
      ],
      latest_seq: 5,
    });

    expect(chatChangedCb).not.toBeNull();
    await act(async () => {
      chatChangedCb?.({ profile: "main" });
    });

    await waitFor(() => {
      expect(listSpy).toHaveBeenCalledWith(
        expect.objectContaining({ sinceSeq: 4 }),
      );
      expect(getByTestId("chat-message-5")).toBeTruthy();
    });
  });

  it("discards stale in-flight incremental refresh responses after switching peer filter", async () => {
    let resolveStaleRefresh!: (val: {
      profile: string;
      messages: ChatMessage[];
      latest_seq: number;
    }) => void;

    const listSpy = vi
      .spyOn(gatoIpc, "listChatMessages")
      .mockResolvedValueOnce({
        profile: "main",
        messages: THREAD_MESSAGES,
        latest_seq: 3,
      });

    const { getByRole, getByTestId, queryByTestId } = render(
      <AgentChatDrawer
        open={true}
        profile="main"
        sessions={[]}
        activeSessionId={null}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
    });

    // Queue an in-flight incremental refresh for "All" (peerId = undefined)
    listSpy.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStaleRefresh = resolve;
        }),
    );

    // Queue the fresh initial load for peer-frontend
    listSpy.mockResolvedValueOnce({
      profile: "main",
      messages: [
        {
          ...THREAD_MESSAGES[1]!,
          seq: 20,
          body: "Frontend-only message",
        },
      ],
      latest_seq: 20,
    });

    // Trigger incremental refresh on "All"
    expect(chatChangedCb).not.toBeNull();
    act(() => {
      chatChangedCb?.({ profile: "main" });
    });

    // Immediately switch peer filter to "frontend" before stale refresh resolves
    fireEvent.click(getByRole("tab", { name: /frontend/i }));

    await waitFor(() => {
      expect(getByTestId("chat-message-20")).toBeTruthy();
    });

    // Now resolve the stale "All" refresh with a wrong-peer message (#99)
    await act(async () => {
      resolveStaleRefresh({
        profile: "main",
        messages: [
          {
            ...THREAD_MESSAGES[0]!,
            seq: 99,
            body: "Stale message from previous peer filter",
          },
        ],
        latest_seq: 99,
      });
    });

    // Wrong-peer message #99 must be discarded, while #20 remains visible
    expect(queryByTestId("chat-message-99")).toBeNull();
    expect(getByTestId("chat-message-20")).toBeTruthy();
  });
});
