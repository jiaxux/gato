import { describe, expect, it } from "vitest";
import {
  buildFeedRows,
  dayLabel,
  mergeFeedPage,
  sameMessageText,
  summarizeTools,
  type FeedItem,
  type FeedPage,
  type FeedState,
} from "../chatFeed";

const MINUTE = 60_000;
const NOON = new Date(2026, 11, 14, 12, 0, 0).getTime();

function message(role: "user" | "agent", text: string, ts: number | null = null): FeedItem {
  return { kind: "message", role, text, ts };
}

function tools(...names: string[]): FeedItem {
  return { kind: "activity", ts: null, tools: names.map((name) => ({ name, detail: "", failed: false })) };
}

function page(start: number, items: FeedItem[], total = start + items.length, conversation = "c1"): FeedPage {
  return { conversation, total, start, items, permission: null };
}

describe("mergeFeedPage", () => {
  const held: FeedState = mergeFeedPage(null, page(10, [message("user", "a"), tools("Read")]));

  it("replaces the changed last item, appends new ones, and keeps the rest by identity", () => {
    const next = mergeFeedPage(held, page(11, [tools("Read", "Bash"), message("agent", "done")]));
    expect(next.start).toBe(10);
    expect(next.total).toBe(13);
    expect(next.items[0]).toBe(held.items[0]);
    expect(next.items[1]).toEqual(tools("Read", "Bash"));
    expect(next.items[2]).toEqual(message("agent", "done"));
  });

  it("returns the same state when a poll brings nothing new", () => {
    expect(mergeFeedPage(held, page(11, [tools("Read")]))).toBe(held);
  });

  it("prepends an older page", () => {
    const next = mergeFeedPage(held, page(8, [message("user", "x"), message("agent", "y")], held.total));
    expect(next.start).toBe(8);
    expect(next.items).toHaveLength(4);
    expect(next.items[2]).toBe(held.items[0]);
  });

  it("starts over for another conversation, a rewound feed, or a page beyond a gap", () => {
    const other = page(0, [message("user", "new")], 1, "c2");
    expect(mergeFeedPage(held, other).items).toEqual(other.items);
    const rewound = page(3, [message("user", "r")], 4);
    expect(mergeFeedPage(held, rewound).start).toBe(3);
    const gap = page(20, [message("user", "g")]);
    expect(mergeFeedPage(held, gap).start).toBe(20);
  });
});

describe("buildFeedRows", () => {
  it("groups consecutive items by sender and splits groups on a long pause", () => {
    const rows = buildFeedRows(
      {
        start: 0,
        items: [
          message("user", "hi", NOON),
          message("agent", "hello", NOON + 1000),
          tools("Read"),
          message("agent", "done", NOON + 2 * MINUTE),
          message("agent", "one more thing", NOON + 9 * MINUTE),
          message("user", "ok", NOON + 9 * MINUTE),
        ],
      },
      NOON,
    );
    expect(rows.map((row) => [row.type, "head" in row ? row.head : null])).toEqual([
      ["day", null],
      ["message", true],
      ["message", true],
      ["activity", false],
      ["message", false],
      ["message", true],
      ["message", true],
    ]);
  });

  it("adds day dividers, and notices and the unread line break up groups", () => {
    const yesterday = NOON - 24 * 60 * MINUTE;
    const rows = buildFeedRows(
      {
        start: 40,
        items: [
          message("agent", "old", yesterday),
          message("agent", "older still", yesterday + 1000),
          { kind: "notice", text: "You interrupted the agent.", ts: yesterday + 2000 },
          message("agent", "after notice", yesterday + 3000),
          message("agent", "today", NOON),
          message("agent", "unseen", NOON + 1000),
        ],
      },
      NOON,
      45,
    );
    expect(rows.map((row) => (row.type === "day" ? row.label : row.type === "message" ? row.head : row.type))).toEqual([
      "Yesterday",
      true,
      false,
      "notice",
      true,
      "Today",
      true,
      "unread",
      true,
    ]);
  });

  it("keeps items without a timestamp in the current group and shows no unread line at the very top", () => {
    const rows = buildFeedRows({ start: 5, items: [message("agent", "a"), message("agent", "b")] }, NOON, 5);
    expect(rows.map((row) => row.type)).toEqual(["message", "message"]);
    expect(rows.map((row) => row.key)).toEqual(["i5", "i6"]);
  });
});

describe("labels", () => {
  it("names today and yesterday and dates anything older", () => {
    expect(dayLabel(NOON - 5 * MINUTE, NOON)).toBe("Today");
    expect(dayLabel(NOON - 20 * 60 * MINUTE, NOON)).toBe("Yesterday");
    expect(dayLabel(new Date(2026, 10, 3, 9).getTime(), NOON)).toContain("3");
    expect(dayLabel(new Date(2025, 10, 3, 9).getTime(), NOON)).toContain("2025");
  });

  it("summarizes tools in first-use order with repeat counts", () => {
    expect(
      summarizeTools(
        tools("Read", "Bash", "Read", "Grep").kind === "activity"
          ? [
              { name: "Read", detail: "", failed: false },
              { name: "Bash", detail: "", failed: false },
              { name: "Read", detail: "", failed: false },
            ]
          : [],
      ),
    ).toBe("Read ×2 · Bash");
  });

  it("matches a sent message to its echo despite whitespace changes", () => {
    expect(sameMessageText("fix  it\nplease ", "fix it please")).toBe(true);
    expect(sameMessageText("fix it", "fix it now")).toBe(false);
  });
});
