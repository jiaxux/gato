// A terminal agent's conversation as a chat feed (`GET /api/sessions/{id}/feed`),
// and the pure logic that lays it out like a messaging app: day dividers,
// consecutive messages grouped under one sender, a "new" line.

export interface FeedTool {
  name: string;
  /** What the call was about: a file name, a command's description, a query. */
  detail: string;
  failed: boolean;
}

export type FeedRole = "user" | "agent";

export type FeedItem =
  | { kind: "message"; role: FeedRole; text: string; ts: number | null }
  | { kind: "activity"; tools: FeedTool[]; ts: number | null }
  | { kind: "notice"; text: string; ts: number | null };

export interface FeedPage {
  /** The agent's own ID for the conversation; indexes restart when it changes. */
  conversation: string;
  /** Items in the whole feed. */
  total: number;
  /** Index of the first returned item. */
  start: number;
  items: FeedItem[];
  /** Answers the agent's permission prompt accepts; null when it has none. */
  permission: { allow_always: boolean } | null;
}

/** The part of a feed the client holds: `items[i]` is feed index `start + i`. */
export interface FeedState {
  conversation: string;
  start: number;
  total: number;
  items: FeedItem[];
  permission: FeedPage["permission"];
}

function sameItem(a: FeedItem, b: FeedItem): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** Fold a fetched page into the held feed. Unchanged items keep their object
 *  identity so memoized rows do not re-render on every poll. A page from
 *  another conversation, or one that does not connect to what is held,
 *  replaces it. */
export function mergeFeedPage(state: FeedState | null, page: FeedPage): FeedState {
  const fresh: FeedState = {
    conversation: page.conversation,
    start: page.start,
    total: page.total,
    items: page.items,
    permission: page.permission,
  };
  if (!state || state.conversation !== page.conversation) return fresh;
  const end = state.start + state.items.length;
  const pageEnd = page.start + page.items.length;
  // The feed shrank (the conversation was rewound) or the page lies beyond a gap.
  if (page.total < end || page.start > end || pageEnd < state.start) return fresh;

  const start = Math.min(state.start, page.start);
  const items: FeedItem[] = [];
  for (let index = start; index < Math.max(end, pageEnd); index++) {
    const held = index >= state.start && index < end ? state.items[index - state.start] : undefined;
    const fetched = index >= page.start && index < pageEnd ? page.items[index - page.start] : undefined;
    if (held && fetched) items.push(sameItem(held, fetched) ? held : fetched);
    else items.push((fetched ?? held)!);
  }
  const unchanged =
    start === state.start &&
    page.total === state.total &&
    items.length === state.items.length &&
    items.every((item, i) => item === state.items[i]) &&
    JSON.stringify(page.permission) === JSON.stringify(state.permission);
  if (unchanged) return state;
  return { ...fresh, start, items };
}

export type FeedRow =
  | { type: "day"; key: string; label: string }
  | { type: "unread"; key: string }
  | { type: "notice"; key: string; text: string }
  | {
      type: "message";
      key: string;
      role: FeedRole;
      text: string;
      ts: number | null;
      /** First of a run by this sender: shows the avatar, name and time. */
      head: boolean;
    }
  | { type: "activity"; key: string; tools: FeedTool[]; ts: number | null; head: boolean };

/** Messages this far apart start a new group even from the same sender. */
const GROUP_GAP_MS = 5 * 60 * 1000;

function dayKey(ts: number): string {
  const d = new Date(ts);
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

const DAY_SAME_YEAR_FORMAT = new Intl.DateTimeFormat(undefined, {
  weekday: "long",
  month: "long",
  day: "numeric",
});
const DAY_OTHER_YEAR_FORMAT = new Intl.DateTimeFormat(undefined, {
  weekday: "long",
  month: "long",
  day: "numeric",
  year: "numeric",
});
const TIME_FORMAT = new Intl.DateTimeFormat(undefined, {
  hour: "numeric",
  minute: "2-digit",
});

export function dayLabel(ts: number, now: number): string {
  const startOfDay = (t: number) => {
    const d = new Date(t);
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  };
  const days = Math.round((startOfDay(now) - startOfDay(ts)) / 86_400_000);
  if (days === 0) return "Today";
  if (days === 1) return "Yesterday";
  const sameYear = new Date(ts).getFullYear() === new Date(now).getFullYear();
  return (sameYear ? DAY_SAME_YEAR_FORMAT : DAY_OTHER_YEAR_FORMAT).format(ts);
}

export function timeLabel(ts: number): string {
  return TIME_FORMAT.format(ts);
}

/** Lay the held items out as rows.
 *  `unreadFrom` is the feed index of the first item the user has not seen. */
export function buildFeedRows(
  state: Pick<FeedState, "start" | "items">,
  now: number,
  unreadFrom: number | null = null,
): FeedRow[] {
  const rows: FeedRow[] = [];
  let lastDay: string | null = null;
  let lastSender: FeedRole | null = null;
  let lastTs: number | null = null;

  state.items.forEach((item, offset) => {
    const index = state.start + offset;
    if (item.ts != null) {
      const day = dayKey(item.ts);
      if (day !== lastDay) {
        rows.push({ type: "day", key: `day-${day}`, label: dayLabel(item.ts, now) });
        lastDay = day;
        lastSender = null;
      }
    }
    if (unreadFrom != null && index === unreadFrom && offset > 0) {
      rows.push({ type: "unread", key: "unread" });
      lastSender = null;
    }
    if (item.kind === "notice") {
      rows.push({ type: "notice", key: `i${index}`, text: item.text });
      lastSender = null;
      return;
    }
    const sender: FeedRole = item.kind === "message" ? item.role : "agent";
    const gap = item.ts != null && lastTs != null && item.ts - lastTs > GROUP_GAP_MS;
    const head = sender !== lastSender || gap;
    if (item.kind === "message") {
      rows.push({ type: "message", key: `i${index}`, role: item.role, text: item.text, ts: item.ts, head });
    } else {
      rows.push({ type: "activity", key: `i${index}`, tools: item.tools, ts: item.ts, head });
    }
    lastSender = sender;
    if (item.ts != null) lastTs = item.ts;
  });
  return rows;
}

/** `Read ×2 · Bash`: tool names in first-use order with repeat counts. */
export function summarizeTools(tools: FeedTool[]): string {
  const counts = new Map<string, number>();
  for (const tool of tools) counts.set(tool.name, (counts.get(tool.name) ?? 0) + 1);
  return [...counts].map(([name, count]) => (count > 1 ? `${name} ×${count}` : name)).join(" · ");
}

/** Compare a sent message with one read back from the transcript, where
 *  whitespace may have been normalized. */
export function sameMessageText(a: string, b: string): boolean {
  const normalize = (text: string) => text.replace(/\s+/g, " ").trim();
  return normalize(a) === normalize(b);
}
