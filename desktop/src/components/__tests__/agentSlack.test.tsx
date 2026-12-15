// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  waitFor,
} from "@testing-library/react";

import { AgentChatDrawer } from "../modals/AgentChatDrawer";
import { RichMessageContent } from "../RichMessageContent";
import {
  buildGroupedTimelineEntries,
  resolveComposerRoute,
} from "../agent-chat/helpers";
import {
  gatoIpc,
  type ChatChangedEvent,
  type ChatMessage,
  type ChatPeerSummary,
  type GatoSession,
  type SendChatResponse,
} from "../../lib/ipc";
import { clearMediaResolveCache } from "../../lib/mediaUrl";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "peer-backend",
    title: "backend",
    project_path: "/repo/backend",
    artifact_dir: "/repo/backend/.artifacts",
    group_path: "",
    tool: "claude",
    status: "Running",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-14T10:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: "feat/slack-bus",
    main_repo_path: "/repo/backend",
    base_branch: "main",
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
    plan_summary: {
      current_step_title: "Running cargo test",
      completed: 2,
      total: 4,
    },
    chat_unread: 0,
    chat_active: true,
    ...overrides,
  };
}

const SESSION_BACKEND = makeSession({
  id: "peer-backend",
  title: "backend",
  tool: "claude",
  status: "Running",
  branch: "feat/api",
  plan_summary: {
    current_step_title: "Running cargo test",
    completed: 2,
    total: 4,
  },
});

const SESSION_FRONTEND = makeSession({
  id: "peer-frontend",
  title: "frontend",
  tool: "codex",
  status: "Idle",
  branch: "feat/ui",
  plan_summary: null,
  chat_active: false,
});

const SAMPLE_PEERS: ChatPeerSummary[] = [
  {
    id: "peer-backend",
    title: "backend",
    tool: "claude",
    status: "Idle", // deliberately stale vs live SESSION_BACKEND ("Running")
    state: "live",
    group: "",
    path: "/repo/backend",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
  {
    id: "peer-frontend",
    title: "frontend",
    tool: "codex",
    status: "Idle",
    state: "live",
    group: "",
    path: "/repo/frontend",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
];

const SAMPLE_MESSAGES: ChatMessage[] = [
  {
    seq: 1,
    ts: "2026-12-14T10:00:00Z",
    from_id: "peer-backend",
    from_title: "backend",
    from_tool: "claude",
    to_id: "human",
    to_group: null,
    to_title: "user",
    reply_to: null,
    kind: "message",
    body: "API schema is ready — ping @frontend when UI lands.",
    delivered: true,
  },
  {
    seq: 2,
    ts: "2026-12-14T10:01:00Z",
    from_id: "peer-backend",
    from_title: "backend",
    from_tool: "claude",
    to_id: "human",
    to_group: null,
    to_title: "user",
    reply_to: null,
    kind: "message",
    body: "Also updated OpenAPI snapshots.",
    delivered: true,
  },
  {
    seq: 3,
    ts: "2026-12-14T10:02:00Z",
    from_id: "human",
    from_title: "user",
    from_tool: "web",
    to_id: null,
    to_group: null,
    to_title: "@all",
    reply_to: null,
    kind: "broadcast",
    body: "Standup check-in for everyone",
    delivered: true,
  },
  {
    seq: 4,
    ts: "2026-12-14T10:03:00Z",
    from_id: "peer-frontend",
    from_title: "frontend",
    from_tool: "codex",
    to_id: "peer-backend",
    to_group: null,
    to_title: "backend",
    reply_to: 1,
    kind: "reply",
    body: "Got it @backend, wiring up the client now.",
    delivered: true,
  },
];

describe("Native Slack-of-Agents UX (AgentChatDrawer + RichMessageContent)", () => {
  let chatChangedCb: ((ev: ChatChangedEvent) => void) | null = null;

  beforeEach(() => {
    chatChangedCb = null;
    vi.restoreAllMocks();
    vi.spyOn(gatoIpc, "listChatPeers").mockResolvedValue({
      profile: "default",
      peers: SAMPLE_PEERS,
    });
    vi.spyOn(gatoIpc, "listChatMessages").mockResolvedValue({
      profile: "default",
      messages: SAMPLE_MESSAGES,
      latest_seq: 4,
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

  it("renders docked workspace surface with zero modal scrim, instant session-seeded peers, and live presence sync", async () => {
    // Keep backend peers pending to verify ZERO cold flash on open
    vi.spyOn(gatoIpc, "listChatPeers").mockImplementation(
      () => new Promise(() => {}),
    );

    const { getByTestId, queryByTestId, rerender } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    const panel = getByTestId("agent-chat-drawer");
    expect(panel.getAttribute("data-docked")).toBe("true");
    expect(queryByTestId("agent-chat-backdrop")).toBeNull();
    expect(getByTestId("agent-chat-resize-handle")).toBeTruthy();

    // Immediately seeded from `sessions` without waiting for listChatPeers!
    expect(getByTestId("slack-dm-peer-backend")).toBeTruthy();
    expect(getByTestId("slack-dm-peer-frontend")).toBeTruthy();
    expect(getByTestId("agent-chat-peer-count").textContent).toContain(
      "2 active peers",
    );
    // Live presence footer shows running agent + plan_summary step immediately
    expect(getByTestId("agent-chat-presence-footer").textContent).toContain(
      "backend is working…",
    );
    expect(getByTestId("agent-chat-presence-footer").textContent).toContain(
      "Running cargo test",
    );

    // Real-time status sync from `sessions` prop (zero 7-second polling lag!)
    const waitingBackend = makeSession({
      ...SESSION_BACKEND,
      status: "Waiting",
      plan_summary: null,
    });
    rerender(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[waitingBackend, SESSION_FRONTEND]}
        activeSessionId={waitingBackend.id}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    expect(
      getByTestId("peer-status-dot-peer-backend").getAttribute(
        "data-peer-status",
      ),
    ).toBe("Waiting");
    // Open backend DM -> waiting presence banner updates instantly
    fireEvent.click(getByTestId("slack-dm-peer-backend"));
    expect(getByTestId("agent-chat-presence-footer").textContent).toContain(
      "backend is waiting for input",
    );
  });

  it("groups consecutive messages, renders human as You, supports 1-on-1 DM filtering, and clears unread badges cleanly", async () => {
    const onMarkChannelRead = vi.fn();
    const onUnreadSummaryChange = vi.fn();

    const { getByTestId, queryByTestId } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={null}
        chatVersion={0}
        readSeqByChannel={{ all: 4, "dm:peer-backend": 0, "dm:peer-frontend": 0 }}
        onMarkChannelRead={onMarkChannelRead}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
      expect(getByTestId("chat-message-2")).toBeTruthy();
      expect(getByTestId("chat-message-3")).toBeTruthy();
      expect(getByTestId("chat-message-4")).toBeTruthy();
    });

    // Consecutive-sender grouping: #1 starts a group, #2 continues it (same sender within 5m)
    expect(getByTestId("chat-message-1").getAttribute("data-group-start")).toBe(
      "true",
    );
    expect(getByTestId("chat-message-2").getAttribute("data-group-start")).toBe(
      "false",
    );
    expect(queryByTestId("chat-avatar-2")).toBeNull();
    expect(getByTestId("chat-avatar-1")).toBeTruthy();

    // Human message renders cleanly as "You" (never "[user web]" or "web")
    const humanCard = getByTestId("chat-message-3");
    expect(humanCard.textContent).toContain("You");
    expect(humanCard.textContent).not.toContain("[user web]");
    expect(humanCard.textContent).not.toContain("web");

    // Date divider rendered
    expect(getByTestId("chat-date-divider")).toBeTruthy();

    // Backend DM shows human unread badge (2 messages from backend)
    expect(getByTestId("channel-unread-dm-peer-backend").textContent).toBe("2");

    // onUnreadSummaryChange notified parent with live summary
    expect(onUnreadSummaryChange).toHaveBeenCalledWith(
      expect.objectContaining({ activePeers: 2 }),
    );

    // Click into backend DM -> marks read cleanly & hides unrelated broadcast #3
    fireEvent.click(getByTestId("slack-dm-peer-backend"));

    await waitFor(() => {
      expect(onMarkChannelRead).toHaveBeenCalledWith("dm:peer-backend", 4);
      expect(queryByTestId("channel-unread-dm-peer-backend")).toBeNull();
    });

    // Clean 1-on-1 DM filtering excludes unrelated @all broadcast #3 by default
    expect(queryByTestId("chat-message-3")).toBeNull();
    expect(getByTestId("chat-message-1")).toBeTruthy();

    // Toggling "+ #all" brings broadcasts into view on demand
    fireEvent.click(getByTestId("dm-broadcast-toggle"));
    await waitFor(() => {
      expect(getByTestId("chat-message-3")).toBeTruthy();
    });
  });

  it("supports @mention autocomplete (↑↓/Enter/Tab/Esc) and smart auto-routing in #all-agents and DMs", async () => {
    const sendSpy = vi.spyOn(gatoIpc, "sendChatMessage").mockResolvedValue({
      profile: "default",
      message: {
        seq: 10,
        ts: "2026-12-14T10:10:00Z",
        from_id: "human",
        from_title: "You",
        from_tool: "desktop",
        to_id: "peer-frontend",
        to_group: null,
        to_title: "frontend",
        reply_to: null,
        kind: "ask",
        body: "@frontend is the build green?",
        delivered: true,
      },
      delivery: { delivered: true, woke_waiter: false, note: null },
      recipients: null,
    });
    const onClose = vi.fn();

    const { getByLabelText, getByTestId, queryByTestId, getByRole } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={null}
        chatVersion={0}
        onClose={onClose}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
    });

    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;

    // Default route in #all-agents with no mention is Broadcast @all
    expect(getByTestId("composer-route-indicator").textContent).toContain(
      "Broadcast @all",
    );

    // Typing "@" opens the @ autocomplete popup
    fireEvent.change(textarea, {
      target: { value: "@", selectionStart: 1 },
    });
    expect(getByTestId("agent-chat-mention-popover")).toBeTruthy();
    expect(getByTestId("mention-option-backend")).toBeTruthy();
    expect(getByTestId("mention-option-frontend")).toBeTruthy();
    expect(getByTestId("mention-option-all")).toBeTruthy();

    // Escape closes the autocomplete popup WITHOUT closing the drawer
    fireEvent.keyDown(textarea, { key: "Escape" });
    expect(queryByTestId("agent-chat-mention-popover")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();

    // Clear and trigger again via quick "@" toolbar button, navigate with ArrowDown
    // to "frontend", press Enter to insert (does NOT send!)
    fireEvent.change(textarea, { target: { value: "", selectionStart: 0 } });
    fireEvent.click(getByRole("button", { name: "Mention an agent" }));
    expect(getByTestId("agent-chat-mention-popover")).toBeTruthy();
    fireEvent.keyDown(textarea, { key: "ArrowDown" });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(sendSpy).not.toHaveBeenCalled();
    expect(textarea.value).toBe("@frontend ");
    expect(queryByTestId("agent-chat-mention-popover")).toBeNull();

    // Live auto-routing indicator switches to `→ @frontend`
    expect(getByTestId("composer-route-indicator").textContent).toContain(
      "→@frontend",
    );

    // Finish typing and press Enter -> auto-routes directly to peer-frontend with kind: "ask"!
    fireEvent.change(textarea, {
      target: { value: "@frontend is the build green?", selectionStart: 29 },
    });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          to: "peer-frontend",
          kind: "ask",
          body: "@frontend is the build green?",
        }),
      );
    });

    // Switch mode toggle to Note -> sends kind: "message" inside a DM
    fireEvent.click(getByTestId("slack-dm-peer-backend"));
    fireEvent.click(getByRole("button", { name: "Note" }));
    fireEvent.change(textarea, {
      target: { value: "FYI deployed staging", selectionStart: 20 },
    });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          to: "peer-backend",
          kind: "message",
          body: "FYI deployed staging",
        }),
      );
    });

    // Back in #all-agents, no @mention broadcasts to @all
    fireEvent.click(getByTestId("slack-channel-all"));
    fireEvent.change(textarea, {
      target: { value: "Release cut at 5pm", selectionStart: 18 },
    });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          to: "@all",
          kind: "broadcast",
          body: "Release cut at 5pm",
        }),
      );
    });
  });

  it("renders optimistic messages immediately while keeping textarea enabled, reconciles on resolve, and supports inline retry on error", async () => {
    let resolveFirst!: (res: SendChatResponse) => void;
    let rejectSecond!: (err: Error) => void;

    const sendSpy = vi
      .spyOn(gatoIpc, "sendChatMessage")
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveFirst = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            rejectSecond = reject;
          }),
      )
      .mockResolvedValueOnce({
        profile: "default",
        message: {
          seq: 12,
          ts: "2026-12-14T10:12:00Z",
          from_id: "human",
          from_title: "You",
          from_tool: "desktop",
          to_id: null,
          to_group: null,
          to_title: "@all",
          reply_to: null,
          kind: "broadcast",
          body: "Second message",
          delivered: true,
        },
        delivery: null,
        recipients: [],
      });

    const { getByLabelText, getByTestId, getByRole, queryByTestId } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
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

    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "First optimistic msg" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // Immediately rendered in pending state AND textarea stays enabled & cleared!
    expect(textarea.disabled).toBe(false);
    expect(textarea.value).toBe("");
    const pendingRow = getByTestId("chat-message-pending-opt-1");
    expect(pendingRow.getAttribute("data-optimistic-status")).toBe("sending");
    expect(pendingRow.textContent).toContain("First optimistic msg");

    // User can keep typing and send a second message while first is still in flight!
    fireEvent.change(textarea, { target: { value: "Second message" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(getByTestId("chat-message-pending-opt-2")).toBeTruthy();

    // Resolve first -> reconciles pending row with server seq #11
    await act(async () => {
      resolveFirst({
        profile: "default",
        message: {
          seq: 11,
          ts: "2026-12-14T10:11:00Z",
          from_id: "human",
          from_title: "You",
          from_tool: "desktop",
          to_id: null,
          to_group: null,
          to_title: "@all",
          reply_to: null,
          kind: "broadcast",
          body: "First optimistic msg",
          delivered: true,
        },
        delivery: null,
        recipients: [],
      });
    });

    await waitFor(() => {
      expect(queryByTestId("chat-message-pending-opt-1")).toBeNull();
      expect(getByTestId("chat-message-11")).toBeTruthy();
    });

    // Reject second -> shows inline error + Retry button
    await act(async () => {
      rejectSecond(new Error("Daemon temporarily offline"));
    });

    await waitFor(() => {
      expect(
        getByTestId("chat-message-pending-opt-2").getAttribute(
          "data-optimistic-status",
        ),
      ).toBe("failed");
      expect(getByTestId("optimistic-failed-bar").textContent).toContain(
        "Daemon temporarily offline",
      );
    });

    // Click Retry -> re-sends and reconciles to #12!
    fireEvent.click(getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledTimes(3);
      expect(queryByTestId("chat-message-pending-opt-2")).toBeNull();
      expect(getByTestId("chat-message-12")).toBeTruthy();
    });
  });

  it("coalesces gato:chat-changed events arriving during an in-flight poll instead of dropping them", async () => {
    let resolveInFlight!: (val: {
      profile: string;
      messages: ChatMessage[];
      latest_seq: number;
    }) => void;

    const listSpy = vi
      .spyOn(gatoIpc, "listChatMessages")
      .mockResolvedValueOnce({
        profile: "default",
        messages: SAMPLE_MESSAGES,
        latest_seq: 4,
      })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveInFlight = resolve;
          }),
      )
      .mockResolvedValueOnce({
        profile: "default",
        messages: [
          {
            seq: 6,
            ts: "2026-12-14T10:06:00Z",
            from_id: "peer-backend",
            from_title: "backend",
            from_tool: "claude",
            to_id: "human",
            to_group: null,
            to_title: "You",
            reply_to: null,
            kind: "message",
            body: "Coalesced follow-up event",
            delivered: true,
          },
        ],
        latest_seq: 6,
      });

    const { getByTestId } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={null}
        chatVersion={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-message-4")).toBeTruthy();
    });

    // Event #1 starts an in-flight incremental refresh (call #2)
    expect(chatChangedCb).not.toBeNull();
    act(() => {
      chatChangedCb?.({ profile: "default" });
    });

    // Event #2 arrives WHILE call #2 is still in flight — must coalesce, NOT drop!
    act(() => {
      chatChangedCb?.({ profile: "default" });
    });
    expect(listSpy).toHaveBeenCalledTimes(2);

    // Resolve call #2 -> immediately triggers coalesced call #3 with sinceSeq: 5!
    await act(async () => {
      resolveInFlight({
        profile: "default",
        messages: [
          {
            seq: 5,
            ts: "2026-12-14T10:05:00Z",
            from_id: "peer-backend",
            from_title: "backend",
            from_tool: "claude",
            to_id: "human",
            to_group: null,
            to_title: "You",
            reply_to: null,
            kind: "message",
            body: "First event message",
            delivered: true,
          },
        ],
        latest_seq: 5,
      });
    });

    await waitFor(() => {
      expect(listSpy).toHaveBeenCalledTimes(3);
      expect(listSpy).toHaveBeenLastCalledWith(
        expect.objectContaining({ sinceSeq: 5 }),
      );
      expect(getByTestId("chat-message-5")).toBeTruthy();
      expect(getByTestId("chat-message-6")).toBeTruthy();
    });
  });

  it("supports clickable @mention pills, in-chat message search, and slide-in thread pane", async () => {
    const { container, getByRole, getByTestId, queryByTestId, getByLabelText } =
      render(
        <AgentChatDrawer
          open={true}
          docked={true}
          profile="default"
          sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
          activeSessionId={null}
          chatVersion={0}
          onClose={vi.fn()}
          onSelectSession={vi.fn()}
          onNotify={vi.fn()}
        />,
      );

    await waitFor(() => {
      expect(getByTestId("chat-message-1")).toBeTruthy();
      expect(getByTestId("thread-summary-1")).toBeTruthy();
    });

    // Open Thread detail pane via thread summary bar ("1 reply")
    fireEvent.click(getByTestId("thread-summary-1"));
    const threadPane = getByTestId("agent-chat-thread-pane");
    expect(threadPane.textContent).toContain("Thread");
    expect(threadPane.textContent).toContain("Got it @backend");
    fireEvent.click(getByRole("button", { name: "Close thread" }));
    expect(queryByTestId("agent-chat-thread-pane")).toBeNull();

    // In-chat search filters visible messages
    fireEvent.click(getByRole("button", { name: "Search chat messages" }));
    const searchInput = getByLabelText("Filter chat messages");
    fireEvent.change(searchInput, { target: { value: "OpenAPI" } });
    expect(getByTestId("agent-chat-search-count").textContent).toBe("1 match");
    expect(getByTestId("chat-message-2")).toBeTruthy();
    expect(queryByTestId("chat-message-1")).toBeNull();
    fireEvent.click(getByRole("button", { name: "Close search" }));
    expect(getByTestId("chat-message-1")).toBeTruthy();

    // Clicking @frontend mention token inside message #1 jumps directly to frontend DM!
    const mentionBtn = container.querySelector(
      'button[data-chat-token="mention"][data-chat-mention="@frontend"]',
    ) as HTMLButtonElement;
    expect(mentionBtn).toBeTruthy();
    fireEvent.click(mentionBtn);

    await waitFor(() => {
      expect(
        getByTestId("slack-dm-peer-frontend").getAttribute("aria-selected"),
      ).toBe("true");
    });

    // Shift+clicking a mention inserts it into the composer textarea
    const textarea = getByLabelText("Chat message") as HTMLTextAreaElement;
    const backendMentionBtn = container.querySelector(
      'button[data-chat-token="mention"][data-chat-mention="@backend"]',
    ) as HTMLButtonElement;
    expect(backendMentionBtn).toBeTruthy();
    fireEvent.click(backendMentionBtn, { shiftKey: true });
    expect(textarea.value).toContain("@backend ");
  });

  it("caches closed unread watcher by (profile, chatVersion), avoids redundant IPC on polls/session switches, and keys fingerprint by profile & open cycle", async () => {
    const onUnreadSummaryChange = vi.fn();
    const listMsgsSpy = vi.spyOn(gatoIpc, "listChatMessages");

    const { rerender } = render(
      <AgentChatDrawer
        open={false}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={null}
        chatVersion={1}
        readSeqByChannel={{ all: 0 }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(onUnreadSummaryChange).toHaveBeenCalledWith({
        totalUnread: 3, // messages #1, #2, #4 (human #3 excluded)
        activePeers: 2,
      });
    });
    expect(listMsgsSpy).toHaveBeenCalledTimes(1);

    // Routine 2.5s poll (new sessions array ref) & session switch do ZERO extra IPC!
    rerender(
      <AgentChatDrawer
        open={false}
        docked={true}
        profile="default"
        sessions={[{ ...SESSION_BACKEND }, { ...SESSION_FRONTEND }]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        readSeqByChannel={{ all: 0 }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    expect(listMsgsSpy).toHaveBeenCalledTimes(1);

    // Updating readSeqByChannel recomputes purely in memory with ZERO extra IPC!
    rerender(
      <AgentChatDrawer
        open={false}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        readSeqByChannel={{
          all: 10,
          [`dm:${SESSION_BACKEND.id}`]: 10,
          [`dm:${SESSION_FRONTEND.id}`]: 10,
        }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    expect(listMsgsSpy).toHaveBeenCalledTimes(1);
    expect(onUnreadSummaryChange).toHaveBeenLastCalledWith({
      totalUnread: 0,
      activePeers: 2,
    });

    // Switching profile A -> B -> A with identical counts re-emits instead of suppressing
    onUnreadSummaryChange.mockClear();
    rerender(
      <AgentChatDrawer
        open={false}
        docked={true}
        profile="work"
        sessions={[
          { ...SESSION_BACKEND, profile: "work" },
          { ...SESSION_FRONTEND, profile: "work" },
        ]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        readSeqByChannel={{
          all: 10,
          [`dm:${SESSION_BACKEND.id}`]: 10,
          [`dm:${SESSION_FRONTEND.id}`]: 10,
        }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    await waitFor(() => {
      expect(onUnreadSummaryChange).toHaveBeenCalledWith({
        totalUnread: 0,
        activePeers: 2,
      });
    });

    // Opening then closing resets fingerprint and re-emits cleanly
    onUnreadSummaryChange.mockClear();
    rerender(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="work"
        sessions={[
          { ...SESSION_BACKEND, profile: "work" },
          { ...SESSION_FRONTEND, profile: "work" },
        ]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        readSeqByChannel={{
          all: 10,
          [`dm:${SESSION_BACKEND.id}`]: 10,
          [`dm:${SESSION_FRONTEND.id}`]: 10,
        }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    onUnreadSummaryChange.mockClear();
    rerender(
      <AgentChatDrawer
        open={false}
        docked={true}
        profile="work"
        sessions={[
          { ...SESSION_BACKEND, profile: "work" },
          { ...SESSION_FRONTEND, profile: "work" },
        ]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        readSeqByChannel={{
          all: 10,
          [`dm:${SESSION_BACKEND.id}`]: 10,
          [`dm:${SESSION_FRONTEND.id}`]: 10,
        }}
        onUnreadSummaryChange={onUnreadSummaryChange}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    await waitFor(() => {
      expect(onUnreadSummaryChange).toHaveBeenCalledWith({
        totalUnread: 0,
        activePeers: 2,
      });
    });
  });

  it("cleans up docked resize window listeners on pointercancel and unmount", async () => {
    const addSpy = vi.spyOn(window, "addEventListener");
    const removeSpy = vi.spyOn(window, "removeEventListener");

    const { getByTestId, unmount } = render(
      <AgentChatDrawer
        open={true}
        docked={true}
        profile="default"
        sessions={[SESSION_BACKEND, SESSION_FRONTEND]}
        activeSessionId={SESSION_BACKEND.id}
        chatVersion={1}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    const handle = getByTestId("agent-chat-resize-handle");
    fireEvent.pointerDown(handle, { clientX: 600 });

    const addedEvents = addSpy.mock.calls.map((c) => c[0]);
    expect(addedEvents).toContain("pointermove");
    expect(addedEvents).toContain("pointerup");
    expect(addedEvents).toContain("pointercancel");

    // pointercancel removes all 3 listeners cleanly
    fireEvent(window, new Event("pointercancel"));
    const removedAfterCancel = removeSpy.mock.calls.map((c) => c[0]);
    expect(removedAfterCancel).toContain("pointermove");
    expect(removedAfterCancel).toContain("pointerup");
    expect(removedAfterCancel).toContain("pointercancel");

    // Starting another drag and unmounting cleans up without leaks
    removeSpy.mockClear();
    fireEvent.pointerDown(handle, { clientX: 600 });
    unmount();
    const removedAfterUnmount = removeSpy.mock.calls.map((c) => c[0]);
    expect(removedAfterUnmount).toContain("pointermove");
    expect(removedAfterUnmount).toContain("pointerup");
    expect(removedAfterUnmount).toContain("pointercancel");

    addSpy.mockRestore();
    removeSpy.mockRestore();
  });

  it("RichMessageContent renders clickable @mention buttons only when onMentionClick is provided", () => {
    const onMentionClick = vi.fn();
    const { container, rerender } = render(
      <RichMessageContent
        content="Ping @backend for review"
        chatTokens
        onMentionClick={onMentionClick}
      />,
    );

    const btn = container.querySelector(
      'button[data-chat-token="mention"]',
    ) as HTMLButtonElement;
    expect(btn).toBeTruthy();
    expect(btn.textContent).toBe("@backend");
    fireEvent.click(btn);
    expect(onMentionClick).toHaveBeenCalledWith("@backend", {
      shiftKey: false,
    });

    // Without onMentionClick -> remains non-interactive span
    rerender(<RichMessageContent content="Ping @backend for review" chatTokens />);
    expect(container.querySelector('button[data-chat-token="mention"]')).toBeNull();
    expect(container.querySelector('span[data-chat-token="mention"]')?.textContent).toBe(
      "@backend",
    );
  });

  it("pure helpers: multi-mention auto-routing and date-divider grouping", () => {
    const peers = [
      {
        ...SAMPLE_PEERS[0]!,
        branch: null,
        planSummary: null,
        swarmActive: false,
        chatActive: false,
        isLiveSession: true,
      },
      {
        ...SAMPLE_PEERS[1]!,
        branch: null,
        planSummary: null,
        swarmActive: false,
        chatActive: false,
        isLiveSession: true,
      },
    ];

    const multi = resolveComposerRoute({
      selectedChannel: { kind: "all" },
      draft: "@backend @frontend please sync schemas",
      peers,
      replyContext: null,
      replyTargetId: null,
      composerKind: "ask",
      forceBroadcast: false,
    });
    expect(multi.mode).toBe("direct");
    if (multi.mode === "direct") {
      expect(multi.targets.map((t) => t.id)).toEqual([
        "peer-backend",
        "peer-frontend",
      ]);
      expect(multi.autoRoutedFromMention).toBe(true);
    }

    const entries = buildGroupedTimelineEntries(
      [
        { ...SAMPLE_MESSAGES[0]!, ts: "2026-12-13T10:00:00Z" },
        { ...SAMPLE_MESSAGES[1]!, ts: "2026-12-14T10:00:00Z" },
      ],
      new Date("2026-12-14T12:00:00Z"),
    );
    const dividers = entries.filter((e) => e.kind === "date-divider");
    expect(dividers.map((d) => d.label)).toEqual(["Yesterday", "Today"]);
  });
});
