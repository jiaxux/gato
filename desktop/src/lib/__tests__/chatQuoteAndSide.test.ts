import { beforeEach, describe, expect, it } from "vitest";
import {
  addOrDedupeQuote,
  buildSideQuestionContext,
  classifyChatQuoteShortcut,
  clearSideSessionState,
  createChatQuoteRef,
  formatMarkdownBlockquote,
  formatQuotedPrompt,
  loadSideSessionState,
  normalizeQuotedText,
  resetSideSessionMemoryForTests,
  saveSideSessionState,
  toSideHistoryTurns,
} from "../chatQuoteAndSide";
import {
  classifySlashInput,
  getFallbackSlashCommands,
} from "../slashCommands";
import type { ChatTimelineItem } from "../ipc";

describe("chatQuoteAndSide helpers", () => {
  beforeEach(() => {
    resetSideSessionMemoryForTests();
  });

  it("normalizes and formats single-line, multi-line, and multi-quote prompts cleanly", () => {
    expect(normalizeQuotedText("  line 1  \r\n\r\n\r\n  line 2  ")).toBe(
      "line 1\n\n  line 2",
    );
    expect(normalizeQuotedText("abcdef", 4)).toBe("abc…");

    expect(formatMarkdownBlockquote("first\n\nsecond")).toBe(
      "> first\n>\n> second",
    );

    const q1 = createChatQuoteRef("Why does foo retry?", "user")!;
    const q2 = createChatQuoteRef("Because backoff avoids thundering herd.", "assistant")!;
    expect(q1.sourceRole).toBe("user");
    expect(formatQuotedPrompt([q1], "Can we cap retries at 3?")).toBe(
      "> Why does foo retry?\n\nCan we cap retries at 3?",
    );
    expect(formatQuotedPrompt([q1, q2], "Explain both.")).toBe(
      "> Why does foo retry?\n\n> Because backoff avoids thundering herd.\n\nExplain both.",
    );
    expect(formatQuotedPrompt([q1], "   ")).toBe("> Why does foo retry?");
  });

  it("deduplicates identical quotes and enforces max cap", () => {
    const q1 = createChatQuoteRef("alpha", "assistant")!;
    const q1Dup = createChatQuoteRef("alpha", "assistant")!;
    const q2 = createChatQuoteRef("beta", "user")!;
    const q3 = createChatQuoteRef("gamma", "side")!;

    let list = addOrDedupeQuote([], q1, 2);
    list = addOrDedupeQuote(list, q1Dup, 2);
    expect(list).toHaveLength(1);
    expect(list[0]!.text).toBe("alpha");

    list = addOrDedupeQuote(list, q2, 2);
    list = addOrDedupeQuote(list, q3, 2);
    expect(list.map((q) => q.text)).toEqual(["beta", "gamma"]);
  });

  it("builds bounded side-question context skipping status dividers", () => {
    const items: ChatTimelineItem[] = [
      {
        id: "1",
        role: "status",
        markdown: "Compacted",
        thinking: null,
        toolCalls: [],
        timestamp: null,
        turnId: null,
        streaming: false,
      },
      {
        id: "2",
        role: "user",
        markdown: "Older question " + "x".repeat(400),
        thinking: null,
        toolCalls: [],
        timestamp: null,
        turnId: null,
        streaming: false,
      },
      {
        id: "3",
        role: "assistant",
        markdown: "Latest explanation about mutex locks.",
        thinking: null,
        toolCalls: [],
        timestamp: null,
        turnId: null,
        streaming: false,
      },
    ];

    const full = buildSideQuestionContext(items, 10_000);
    expect(full).not.toContain("Compacted");
    expect(full).toContain("User:\nOlder question");
    expect(full).toContain("Assistant:\nLatest explanation about mutex locks.");

    // Tight cap keeps the most recent turn
    const tight = buildSideQuestionContext(items, 120);
    expect(tight).toContain("Latest explanation about mutex locks.");
    expect(tight).not.toContain("Older question");
  });

  it("persists per-session side threads independently and filters unfinished turns from wire history", () => {
    saveSideSessionState("sess-a", {
      messages: [
        {
          id: "u1",
          role: "user",
          text: "What is X?",
          quotedText: "fn x()",
          timestamp: 1,
        },
        {
          id: "a1",
          role: "assistant",
          text: "X is a helper.",
          timestamp: 2,
        },
        {
          id: "a2",
          role: "assistant",
          text: "partial",
          streaming: true,
          timestamp: 3,
        },
        {
          id: "a3",
          role: "assistant",
          text: "",
          error: "boom",
          timestamp: 4,
        },
      ],
      pendingQuote: null,
      draft: "draft-a",
    });

    const loadedA = loadSideSessionState("sess-a");
    expect(loadedA.draft).toBe("draft-a");
    expect(loadedA.messages).toHaveLength(4);
    expect(loadSideSessionState("sess-b").messages).toHaveLength(0);

    const history = toSideHistoryTurns(loadedA.messages);
    expect(history).toEqual([
      { role: "user", content: "> fn x()\n\nWhat is X?" },
      { role: "assistant", content: "X is a helper." },
    ]);

    clearSideSessionState("sess-a");
    expect(loadSideSessionState("sess-a").messages).toHaveLength(0);
  });

  it("classifies Antigravity Quote & Side Question shortcuts without breaking Linux Vim Ctrl+L", () => {
    // macOS: Cmd+L -> quote, Cmd+E -> side_question; Ctrl+L stays null (Vim)
    expect(
      classifyChatQuoteShortcut(
        { key: "l", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true,
        false,
      ),
    ).toBe("quote");
    expect(
      classifyChatQuoteShortcut(
        { key: "e", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true,
        false,
      ),
    ).toBe("side_question");
    expect(
      classifyChatQuoteShortcut(
        { key: "l", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        true,
        true,
      ),
    ).toBeNull();

    // Linux/Windows: Ctrl+E always opens side question; Ctrl+Shift+L always quotes;
    // Ctrl+L quotes ONLY when chat text is actively selected!
    expect(
      classifyChatQuoteShortcut(
        { key: "e", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false,
        false,
      ),
    ).toBe("side_question");
    expect(
      classifyChatQuoteShortcut(
        { key: "l", metaKey: false, ctrlKey: true, altKey: false, shiftKey: true },
        false,
        false,
      ),
    ).toBe("quote");
    expect(
      classifyChatQuoteShortcut(
        { key: "l", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false,
        false,
      ),
    ).toBeNull();
    expect(
      classifyChatQuoteShortcut(
        { key: "l", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false,
        true,
      ),
    ).toBe("quote");
  });

  it("registers and classifies `/btw` as a local Side Question slash action across all agents", () => {
    const catalog = getFallbackSlashCommands("antigravity");
    expect(catalog.some((c) => c.command === "/btw")).toBe(true);

    const withArgs = classifySlashInput("/btw why is this read-only?", catalog);
    expect(withArgs.isSlash).toBe(true);
    expect(withArgs.localAction).toBe("side_question");
    expect(withArgs.args).toBe("why is this read-only?");

    const bare = classifySlashInput("/btw", catalog);
    expect(bare.isSlash).toBe(true);
    expect(bare.localAction).toBe("side_question");
    expect(bare.args).toBe("");
  });
});
