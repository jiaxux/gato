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
  resolveChatFilePath,
  tokenizeMessageBody,
} from "../AgentChatDrawer";
import {
  gatoIpc,
  type ChatChangedEvent,
  type ChatMessage,
  type ChatPeerSummary,
  type GatoSession,
} from "../../../lib/ipc";
import { clearMediaResolveCache } from "../../../lib/mediaUrl";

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
    clearMediaResolveCache();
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

  it("renders GFM tables and inline image, PDF, and video cards inside chat messages and opens file chips externally", async () => {
    const openExternalSpy = vi
      .spyOn(gatoIpc, "openExternal")
      .mockResolvedValue(undefined);

    const richMessages: ChatMessage[] = [
      {
        seq: 10,
        ts: "2026-11-29T10:10:00Z",
        from_id: "peer-backend",
        from_title: "backend",
        from_tool: "claude",
        to_id: "peer-frontend",
        to_group: null,
        to_title: "frontend",
        reply_to: null,
        kind: "message",
        body: [
          "Benchmark summary (see src/bench.rs:18):",
          "",
          "| Stage | Latency | Status |",
          "| :--- | ---: | :---: |",
          "| Parse | 4.2ms | **OK** |",
          "| Render | 6.1ms | **OK** |",
          "",
          "![Flamegraph](/tmp/flame.png)",
          "",
          "./report.pdf",
          "",
          "/tmp/demo.mp4",
        ].join("\n"),
        delivered: true,
      },
    ];

    vi.spyOn(gatoIpc, "listChatMessages").mockResolvedValue({
      profile: "main",
      messages: richMessages,
      latest_seq: 10,
    });

    const { container, getByRole, getByTestId } = render(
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
      expect(getByTestId("chat-message-10")).toBeTruthy();
    });

    // GFM table rendered with sticky header, alignments, and Copy MD/CSV toolbar
    const tableCard = container.querySelector('[data-rich-table="true"]');
    expect(tableCard).toBeTruthy();
    expect(container.querySelectorAll("th")).toHaveLength(3);
    expect(getByRole("button", { name: "Copy table as Markdown" })).toBeTruthy();
    expect(getByRole("button", { name: "Copy table as CSV" })).toBeTruthy();

    // Inline image, PDF iframe, and HTML5 video rendered with gato-media:// URLs
    await waitFor(() => {
      expect(container.querySelector('[data-media-card="image"] img')).toBeTruthy();
      expect(container.querySelector('[data-media-card="pdf"] iframe')).toBeTruthy();
      expect(container.querySelector('[data-media-card="video"] video')).toBeTruthy();
    });

    expect(
      container
        .querySelector('[data-media-card="image"] img')
        ?.getAttribute("src"),
    ).toContain("gato-media://localhost/file?path=%2Ftmp%2Fflame.png");
    expect(
      container
        .querySelector('[data-media-card="pdf"] iframe')
        ?.getAttribute("src"),
    ).toContain("gato-media://localhost/file?path=.%2Freport.pdf");
    expect(
      container
        .querySelector('[data-media-card="video"] video')
        ?.getAttribute("src"),
    ).toContain("gato-media://localhost/file?path=%2Ftmp%2Fdemo.mp4");

    // Clicking workspace file chip opens resolved path against sender peer root
    const pathChip = container.querySelector(
      'button[data-chat-token="path"]',
    ) as HTMLButtonElement;
    expect(pathChip?.textContent).toBe("src/bench.rs:18");
    fireEvent.click(pathChip);
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/repo/backend/src/bench.rs",
      "finder",
    );
    expect(resolveChatFilePath("src/a.ts:12:4", "/repo/app")).toBe(
      "/repo/app/src/a.ts",
    );
  });

  it("toggles wide drawer mode, scrolls on #seq jump, and renders avatar fallback badges", async () => {
    const scrollSpy = vi.fn();

    const { container, getByRole, getByTestId } = render(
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
      expect(getByTestId("chat-message-3")).toBeTruthy();
    });

    // AI brand avatar for claude (#1) and clean "You" ("Y") badge for human (#3)
    expect(getByTestId("chat-avatar-1").querySelector("img")).toBeTruthy();
    expect(getByTestId("chat-avatar-3").textContent).toBe("Y");
    expect(getByTestId("chat-message-3").textContent).toContain("You");
    expect(getByTestId("chat-message-3").textContent).not.toContain("[user web]");

    // Wide drawer toggle (660px <-> 980px)
    const drawer = getByTestId("agent-chat-drawer");
    expect(drawer.getAttribute("data-drawer-wide")).toBe("false");
    fireEvent.click(getByRole("button", { name: "Expand drawer width" }));
    expect(drawer.getAttribute("data-drawer-wide")).toBe("true");
    expect(drawer.className).toContain("w-[min(94vw,980px)]");
    fireEvent.click(getByRole("button", { name: "Compact drawer width" }));
    expect(drawer.getAttribute("data-drawer-wide")).toBe("false");
    expect(drawer.className).toContain("w-[min(92vw,660px)]");

    // Clicking #1 jump button invokes scrollIntoView on target card #1
    const card1 = getByTestId("chat-message-1");
    card1.scrollIntoView = scrollSpy;
    const refBtn = container.querySelector(
      '[data-chat-token="ref"][data-chat-ref="1"]',
    ) as HTMLButtonElement;
    fireEvent.click(refBtn);
    expect(scrollSpy).toHaveBeenCalledWith({
      behavior: "smooth",
      block: "center",
    });
  });

  it("supports Enter to send, Shift+Enter for newline, and workspace file/media attachment picker", async () => {
    const activeSession = {
      id: "peer-backend",
      title: "backend",
      project_path: "/repo/backend",
      artifact_dir: "/repo/artifacts",
      tool: "claude",
      status: "Running",
    } as GatoSession;

    const listFilesSpy = vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/main.rs", "docs/report.pdf", "assets/chart.png"],
      truncated: false,
    });
    const sendSpy = vi.spyOn(gatoIpc, "sendChatMessage").mockResolvedValue({
      profile: "main",
      message: {
        seq: 6,
        ts: "2026-11-29T10:05:00Z",
        from_id: "human",
        from_title: "user",
        from_tool: "desktop",
        to_id: "peer-backend",
        to_group: null,
        to_title: "backend",
        reply_to: null,
        kind: "message",
        body: "Please check docs/report.pdf",
        delivered: true,
      },
      delivery: { delivered: true, woke_waiter: false, note: null },
      recipients: null,
    });

    const { getByLabelText, getByRole, getByTestId } = render(
      <AgentChatDrawer
        open={true}
        profile="main"
        sessions={[activeSession]}
        activeSessionId="peer-backend"
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
    });

    // Switch to the backend DM channel so sends target peer-backend directly
    fireEvent.click(getByRole("tab", { name: /backend/i }));

    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "Please check" } });

    // Shift+Enter does NOT send
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(sendSpy).not.toHaveBeenCalled();

    // Open Attach file/media popover -> lists workspace files and inserts selected path
    fireEvent.click(getByRole("button", { name: "Attach file or media path" }));
    await waitFor(() => {
      expect(listFilesSpy).toHaveBeenCalledWith("peer-backend");
      expect(getByTestId("agent-chat-attach-popover")).toBeTruthy();
    });

    fireEvent.click(getByRole("button", { name: /docs\/report\.pdf/i }));
    expect(textarea.value).toBe("Please check docs/report.pdf");

    // Plain Enter sends the message to peer-backend with default "ask" kind
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          to: "peer-backend",
          kind: "ask",
          body: "Please check docs/report.pdf",
        }),
      );
    });
  });
});
