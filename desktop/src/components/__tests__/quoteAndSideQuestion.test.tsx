// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import {
  SessionChatPane,
  resetSessionChatDraftMemoryForTests,
  resetSessionChatScrollMemoryForTests,
  resetSessionChatThinkingMemoryForTests,
} from "../SessionChatPane";
import { resetSideSessionMemoryForTests } from "../../lib/chatQuoteAndSide";
import {
  gatoIpc,
  type GatoSession,
  type SessionChatTimeline,
  type SideQuestionEvent,
  type SideQuestionRequest,
} from "../../lib/ipc";

if (typeof globalThis.ResizeObserver === "undefined") {
  globalThis.ResizeObserver = class ResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-quote-1",
    title: "refactor-core",
    project_path: "/tmp/gato-demo",
    artifact_dir: "/tmp/artifacts",
    group_path: "",
    tool: "antigravity",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-13T10:00:00Z",
    last_accessed_at: "2026-12-13T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "main",
    main_repo_path: "/tmp/gato-demo",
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
    has_terminal: true,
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
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    ...overrides,
  };
}

function makeTimeline(
  overrides: Partial<SessionChatTimeline> = {},
): SessionChatTimeline {
  return {
    sessionId: "sess-quote-1",
    source: "jsonl",
    viewMode: "terminal",
    fingerprint: "fp-1",
    unchanged: false,
    items: [
      {
        id: "turn-u1",
        role: "user",
        markdown: "How does the mutex protect side questions?",
        thinking: null,
        toolCalls: [],
        timestamp: "2026-12-13T10:01:00Z",
        turnId: "t1",
        streaming: false,
      },
      {
        id: "turn-a1",
        role: "assistant",
        markdown:
          "Each active side question runs in its own process group so cancel kills cleanly.",
        thinking: null,
        toolCalls: [],
        timestamp: "2026-12-13T10:01:05Z",
        turnId: "t1",
        streaming: false,
      },
    ],
    canSendAcp: false,
    canCancel: false,
    agentRunning: false,
    artifactDir: "/tmp/artifacts",
    transcriptPath: "/tmp/transcript.jsonl",
    ...overrides,
  };
}

describe("Antigravity-style Quote & Side Question in SessionChatPane", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    resetSessionChatDraftMemoryForTests();
    resetSessionChatScrollMemoryForTests();
    resetSessionChatThinkingMemoryForTests();
    resetSideSessionMemoryForTests();
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(makeTimeline());
  });

  afterEach(() => {
    cleanup();
    window.getSelection?.()?.removeAllRanges();
  });

  it("quotes both user questions and assistant replies into composer chips and sends formatted blockquotes", async () => {
    const sendSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ ok: true });

    const { getByLabelText, getByTestId, queryAllByTestId } = render(
      <SessionChatPane session={makeSession()} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(getByLabelText("Quote user message")).toBeTruthy();
      expect(getByLabelText("Quote assistant reply")).toBeTruthy();
    });

    // 1. Quote the user question
    fireEvent.click(getByLabelText("Quote user message"));
    const chipsAfterUser = queryAllByTestId("composer-quote-chip");
    expect(chipsAfterUser).toHaveLength(1);
    expect(chipsAfterUser[0]!.textContent).toContain("Quoted question");
    expect(chipsAfterUser[0]!.textContent).toContain(
      "How does the mutex protect side questions?",
    );

    // 2. Also quote the assistant reply, then remove it via Backspace on empty composer
    fireEvent.click(getByLabelText("Quote assistant reply"));
    expect(queryAllByTestId("composer-quote-chip")).toHaveLength(2);

    const composer = getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.keyDown(composer, { key: "Backspace" });
    expect(queryAllByTestId("composer-quote-chip")).toHaveLength(1);

    // 3. Type follow-up and submit -> sends clean Markdown blockquote + message
    fireEvent.change(composer, {
      target: { value: "Can we also add a timeout?" },
    });
    fireEvent.click(getByLabelText("Send message"));

    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledTimes(1);
    });
    expect(sendSpy).toHaveBeenCalledWith(
      "sess-quote-1",
      "> How does the mutex protect side questions?\n\nCan we also add a timeout?",
      true,
    );
    expect(queryAllByTestId("composer-quote-chip")).toHaveLength(0);
    expect(getByTestId("session-chat-pane")).toBeTruthy();
  });

  it("shows floating selection popover on highlighted chat text and supports Quote & Side Question", async () => {
    const { getByText, getByTestId, queryByTestId, queryAllByTestId } = render(
      <SessionChatPane session={makeSession()} onNotify={vi.fn()} />,
    );

    const replyTextEl = await waitFor(() =>
      getByText(/Each active side question runs in its own process group/i),
    );
    const textNode = replyTextEl.firstChild!;
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, 24);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);

    await act(async () => {
      fireEvent.mouseUp(replyTextEl);
      await new Promise((r) => setTimeout(r, 25));
    });

    await waitFor(() => {
      expect(getByTestId("selection-quote-popover")).toBeTruthy();
    });

    // Click "Side question" in the floating popover
    fireEvent.click(getByTestId("selection-popover-side-question"));

    await waitFor(() => {
      expect(getByTestId("side-question-panel")).toBeTruthy();
      expect(getByTestId("side-pending-quote-chip")).toBeTruthy();
    });
    expect(getByTestId("side-pending-quote-chip").textContent).toContain(
      "Each active side questio",
    );
    expect(queryByTestId("selection-quote-popover")).toBeNull();
    expect(queryAllByTestId("composer-quote-chip")).toHaveLength(0);
  });

  it("streams out-of-band Side Questions without touching main chat, supports follow-up, quote-to-main, cancel, and Retry without duplicate user turns", async () => {
    const sendMainSpy = vi.spyOn(gatoIpc, "sendSessionInput");
    const cancelSideSpy = vi
      .spyOn(gatoIpc, "cancelSideQuestion")
      .mockResolvedValue(true);

    const requests: SideQuestionRequest[] = [];
    let activeCb: ((ev: SideQuestionEvent) => void) | null = null;
    let callNum = 0;

    vi.spyOn(gatoIpc, "askSideQuestion").mockImplementation(
      async (req, onEvent) => {
        requests.push(req);
        callNum += 1;
        activeCb = onEvent;
        if (callNum === 1) {
          onEvent({
            event: "started",
            requestId: req.requestId,
            agent: "antigravity",
          });
          onEvent({
            event: "delta",
            requestId: req.requestId,
            text: "Process groups ensure ",
          });
          onEvent({
            event: "done",
            requestId: req.requestId,
            agent: "antigravity",
            fullText: "Process groups ensure zero orphaned child processes.",
          });
        } else if (callNum === 2) {
          onEvent({
            event: "started",
            requestId: req.requestId,
            agent: "antigravity",
          });
          onEvent({
            event: "error",
            requestId: req.requestId,
            message: "transient network hiccup",
          });
        } else if (callNum === 3) {
          onEvent({
            event: "started",
            requestId: req.requestId,
            agent: "antigravity",
          });
          onEvent({
            event: "done",
            requestId: req.requestId,
            agent: "antigravity",
            fullText: "Retried cleanly!",
          });
        } else {
          // 4th call: stays streaming so we can test Stop/Cancel
          onEvent({
            event: "started",
            requestId: req.requestId,
            agent: "antigravity",
          });
          await new Promise(() => {});
        }
      },
    );

    const {
      getByTestId,
      getByText,
      getByRole,
      queryAllByTestId,
    } = render(<SessionChatPane session={makeSession()} onNotify={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("chat-side-question-toggle")).toBeTruthy();
    });

    // Open side panel via toggle pill
    fireEvent.click(getByTestId("chat-side-question-toggle"));
    const sideInput = getByTestId("side-question-input") as HTMLTextAreaElement;

    // Turn 1: ask side question
    fireEvent.change(sideInput, { target: { value: "Why process groups?" } });
    fireEvent.keyDown(sideInput, { key: "Enter" });

    await waitFor(() => {
      expect(
        getByText("Process groups ensure zero orphaned child processes."),
      ).toBeTruthy();
    });
    expect(sendMainSpy).not.toHaveBeenCalled();
    expect(requests[0]!.contextSummary).toContain(
      "How does the mutex protect side questions?",
    );

    // Quote side answer back into main composer
    fireEvent.click(getByTestId("side-answer-quote-to-main"));
    const mainQuotes = queryAllByTestId("composer-quote-chip");
    expect(mainQuotes).toHaveLength(1);
    expect(mainQuotes[0]!.textContent).toContain("From side question");

    // Turn 2: fails with error -> Retry should NOT duplicate user message
    fireEvent.change(sideInput, { target: { value: "Any Linux caveat?" } });
    fireEvent.keyDown(sideInput, { key: "Enter" });
    await waitFor(() => {
      expect(getByText("transient network hiccup")).toBeTruthy();
    });
    expect(queryAllByTestId("side-question-user-msg")).toHaveLength(2);

    fireEvent.click(getByRole("button", { name: /Retry/i }));
    await waitFor(() => {
      expect(getByText("Retried cleanly!")).toBeTruthy();
    });
    // Still exactly 2 user bubbles (no duplicate from Retry!) and prior history had Turn 1
    expect(queryAllByTestId("side-question-user-msg")).toHaveLength(2);
    expect(requests[2]!.sideHistory).toEqual([
      { role: "user", content: "Why process groups?" },
      {
        role: "assistant",
        content: "Process groups ensure zero orphaned child processes.",
      },
    ]);

    // Turn 4: streaming + Stop cancels cleanly
    fireEvent.change(sideInput, { target: { value: "Long check" } });
    fireEvent.keyDown(sideInput, { key: "Enter" });
    await waitFor(() => {
      expect(getByTestId("side-question-stop")).toBeTruthy();
    });
    fireEvent.click(getByTestId("side-question-stop"));
    expect(cancelSideSpy).toHaveBeenCalledWith(requests[3]!.requestId);
    expect(activeCb).not.toBeNull();
  });

  it("handles `/btw <question>` locally with attached quotes and isolates side threads across session switches", async () => {
    const sendMainSpy = vi.spyOn(gatoIpc, "sendSessionInput");
    const sideRequests: SideQuestionRequest[] = [];
    vi.spyOn(gatoIpc, "askSideQuestion").mockImplementation(
      async (req, onEvent) => {
        sideRequests.push(req);
        onEvent({
          event: "done",
          requestId: req.requestId,
          agent: "claude",
          fullText: `Side answer for ${req.sessionId}: ${req.question}`,
        });
      },
    );

    const sessionA = makeSession({ id: "sess-A", title: "Session A" });
    const sessionB = makeSession({ id: "sess-B", title: "Session B" });

    const { getByLabelText, getByTestId, getByText, queryByText, rerender } =
      render(<SessionChatPane session={sessionA} onNotify={vi.fn()} />);

    await waitFor(() => {
      expect(getByLabelText("Quote user message")).toBeTruthy();
    });

    // Attach a quote and run `/btw quick check` in main composer
    fireEvent.click(getByLabelText("Quote user message"));
    const mainComposer = getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(mainComposer, { target: { value: "/btw quick check" } });
    fireEvent.keyDown(mainComposer, { key: "Enter" });

    await waitFor(() => {
      expect(getByTestId("side-question-panel")).toBeTruthy();
      expect(getByText("Side answer for sess-A: quick check")).toBeTruthy();
    });
    expect(sendMainSpy).not.toHaveBeenCalled();
    expect(sideRequests).toHaveLength(1);
    expect(sideRequests[0]!.quotedText).toContain(
      "How does the mutex protect side questions?",
    );

    // Switch to Session B: must show clean empty side thread (ZERO bleed from Session A!)
    rerender(<SessionChatPane session={sessionB} onNotify={vi.fn()} />);
    await waitFor(() => {
      expect(queryByText("Side answer for sess-A: quick check")).toBeNull();
      expect(getByText("Ask anything on the side")).toBeTruthy();
    });

    // Switch back to Session A: Session A's side thread is preserved intact!
    rerender(<SessionChatPane session={sessionA} onNotify={vi.fn()} />);
    await waitFor(() => {
      expect(getByText("Side answer for sess-A: quick check")).toBeTruthy();
    });
  });

  it("preserves DOM selection on mousedown, suppresses mid-drag jitter, and auto-dismisses on scroll, resize, and Escape", async () => {
    const {
      container,
      getByText,
      getByTestId,
      queryByTestId,
      queryAllByTestId,
    } = render(<SessionChatPane session={makeSession()} onNotify={vi.fn()} />);

    const replyTextEl = await waitFor(() =>
      getByText(/Each active side question runs in its own process group/i),
    );
    const viewport = container.querySelector(
      '[data-gato-chat-thread="true"]',
    ) as HTMLElement;
    expect(viewport).toBeTruthy();

    const selectReplySnippet = () => {
      const textNode = replyTextEl.firstChild!;
      const range = document.createRange();
      range.setStart(textNode, 0);
      range.setEnd(textNode, 24);
      const sel = window.getSelection()!;
      sel.removeAllRanges();
      sel.addRange(range);
    };

    // 1. Mid-drag suppression: mousedown + selectionchange MUST NOT flash popover before mouseup
    await act(async () => {
      fireEvent.mouseDown(replyTextEl);
      selectReplySnippet();
      document.dispatchEvent(new Event("selectionchange"));
      await new Promise((r) => setTimeout(r, 25));
    });
    expect(queryByTestId("selection-quote-popover")).toBeNull();

    // Releasing mouse reveals the sleek 2-action popover & marks viewport has-selection
    await act(async () => {
      fireEvent.mouseUp(replyTextEl);
      await new Promise((r) => setTimeout(r, 25));
    });
    await waitFor(() => {
      expect(getByTestId("selection-quote-popover")).toBeTruthy();
    });
    expect(viewport.getAttribute("data-has-selection")).toBe("true");
    expect(getByTestId("selection-popover-quote")).toBeTruthy();
    expect(getByTestId("selection-popover-side-question")).toBeTruthy();

    // 2. Mousedown on Quote & Ask buttons calls preventDefault() so DOM selection NEVER collapses
    const quoteBtn = getByTestId("selection-popover-quote");
    const askBtn = getByTestId("selection-popover-side-question");
    const quoteMouseDown = new MouseEvent("mousedown", {
      bubbles: true,
      cancelable: true,
    });
    quoteBtn.dispatchEvent(quoteMouseDown);
    expect(quoteMouseDown.defaultPrevented).toBe(true);
    expect(window.getSelection()?.isCollapsed).toBe(false);

    const askMouseDown = new MouseEvent("mousedown", {
      bubbles: true,
      cancelable: true,
    });
    askBtn.dispatchEvent(askMouseDown);
    expect(askMouseDown.defaultPrevented).toBe(true);

    // 3. Auto-dismiss on container scroll
    fireEvent.scroll(viewport);
    await waitFor(() => {
      expect(queryByTestId("selection-quote-popover")).toBeNull();
    });
    expect(viewport.getAttribute("data-has-selection")).toBeNull();

    // 4. Re-open and auto-dismiss on window resize
    await act(async () => {
      selectReplySnippet();
      fireEvent.mouseUp(replyTextEl);
      await new Promise((r) => setTimeout(r, 25));
    });
    await waitFor(() => {
      expect(getByTestId("selection-quote-popover")).toBeTruthy();
    });
    fireEvent(window, new Event("resize"));
    await waitFor(() => {
      expect(queryByTestId("selection-quote-popover")).toBeNull();
    });

    // 5. Re-open and auto-dismiss on Escape keydown (also clears DOM selection)
    await act(async () => {
      selectReplySnippet();
      fireEvent.mouseUp(replyTextEl);
      await new Promise((r) => setTimeout(r, 25));
    });
    await waitFor(() => {
      expect(getByTestId("selection-quote-popover")).toBeTruthy();
    });
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => {
      expect(queryByTestId("selection-quote-popover")).toBeNull();
    });
    expect(window.getSelection()?.rangeCount ?? 0).toBe(0);

    // 6. Re-open and click Quote -> attaches quote chip cleanly & clears popover
    await act(async () => {
      selectReplySnippet();
      fireEvent.mouseUp(replyTextEl);
      await new Promise((r) => setTimeout(r, 25));
    });
    await waitFor(() => {
      expect(getByTestId("selection-quote-popover")).toBeTruthy();
    });
    fireEvent.mouseDown(getByTestId("selection-popover-quote"));
    fireEvent.click(getByTestId("selection-popover-quote"));
    expect(queryByTestId("selection-quote-popover")).toBeNull();
    expect(queryAllByTestId("composer-quote-chip")).toHaveLength(1);
  });

  it("closes Side Question panel cleanly on window-level Escape even when focus is outside the textarea", async () => {
    const { getByTestId, queryByTestId } = render(
      <SessionChatPane session={makeSession()} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(getByTestId("chat-side-question-toggle")).toBeTruthy();
    });

    fireEvent.click(getByTestId("chat-side-question-toggle"));
    const panel = getByTestId("side-question-panel");
    expect(panel.textContent).toContain("Side Question");
    expect(panel.textContent).toContain("read-only");

    // Blur textarea so focus is NOT inside the side input, then press Esc at window level
    const sideInput = getByTestId("side-question-input") as HTMLTextAreaElement;
    sideInput.blur();
    fireEvent.keyDown(window, { key: "Escape" });

    await waitFor(() => {
      expect(queryByTestId("side-question-panel")).toBeNull();
    });
  });

  it("keeps per-turn hover action bars non-selectable so dragging across turns cannot quote button text", async () => {
    const { getAllByTestId } = render(
      <SessionChatPane session={makeSession()} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(getAllByTestId("turn-quote-btn")).toHaveLength(2);
    });

    for (const btn of getAllByTestId("turn-quote-btn")) {
      const strip = btn.closest('[data-no-quote-popover="true"]');
      expect(strip).toBeTruthy();
      expect(strip!.className).toContain("select-none");
    }
  });
});
