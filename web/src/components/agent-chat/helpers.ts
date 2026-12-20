import type { ChatMessage, ChatPeerSummary } from "../../lib/api";
import { safeGetItem, safeSetItem } from "../../lib/safeStorage";
import type { SessionResponse } from "../../lib/types";
import type {
  ChannelSelection,
  ChannelUnreadComputation,
  ChatBodyToken,
  ComposerRoute,
  DisplayChatMessage,
  EnrichedPeer,
  GroupChannelSummary,
  MentionCandidate,
  ReplyContext,
  ThreadIndex,
  TimelineFeedEntry,
} from "./types";

export const MAX_RETAINED_MESSAGES = 250;
export const BROADCAST_TARGET = "@all";
export const CONSECUTIVE_GROUP_WINDOW_MS = 5 * 60 * 1000;
export const CHAT_READ_WATERMARKS_STORAGE_KEY = "gato.agent-chat.read-seq.v1";
export const AGENT_CHAT_READ_EVENT = "gato:agent-chat-read-changed";
export const AGENT_CHAT_MESSAGES_EVENT = "gato:agent-chat-messages-updated";

export function mergeMessages(existing: ChatMessage[], incoming: ChatMessage[]): ChatMessage[] {
  if (incoming.length === 0) return existing;
  const bySeq = new Map<number, ChatMessage>();
  for (const msg of existing) bySeq.set(msg.seq, msg);
  for (const msg of incoming) bySeq.set(msg.seq, msg);
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > MAX_RETAINED_MESSAGES ? sorted.slice(-MAX_RETAINED_MESSAGES) : sorted;
}

export function channelKeyFor(channel: ChannelSelection): string {
  switch (channel.kind) {
    case "all":
      return "all";
    case "dm":
      return `dm:${channel.peerId}`;
    case "group":
      return `group:${channel.groupName}`;
  }
}

export function normalizeChannelKey(channelId: string): string {
  const trimmed = channelId.trim();
  if (!trimmed || trimmed === "all" || trimmed === "#all-agents" || trimmed === "@all") {
    return "all";
  }
  if (trimmed.startsWith("dm:") || trimmed.startsWith("group:")) {
    return trimmed;
  }
  if (trimmed.startsWith("#")) {
    return `group:${trimmed.slice(1)}`;
  }
  return `dm:${trimmed}`;
}

export function loadReadSeqByChannel(): Record<string, number> {
  const raw = safeGetItem(CHAT_READ_WATERMARKS_STORAGE_KEY);
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, number> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === "number" && Number.isFinite(v) && v >= 0) {
        out[k] = Math.floor(v);
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function saveReadSeqByChannel(watermarks: Record<string, number>): void {
  safeSetItem(CHAT_READ_WATERMARKS_STORAGE_KEY, JSON.stringify(watermarks));
  if (typeof window !== "undefined") {
    window.dispatchEvent(
      new CustomEvent<Record<string, number>>(AGENT_CHAT_READ_EVENT, {
        detail: watermarks,
      }),
    );
  }
}

export function dispatchAgentChatMessages(messages: ChatMessage[], latestSeq: number): void {
  if (typeof window === "undefined" || messages.length === 0) return;
  window.dispatchEvent(
    new CustomEvent<{ messages: ChatMessage[]; latestSeq: number }>(AGENT_CHAT_MESSAGES_EVENT, {
      detail: { messages, latestSeq },
    }),
  );
}

export interface TouchScrollDismissState {
  startY: number | null;
  dismissed: boolean;
}

export function blurFocusedTextInput(): void {
  if (typeof document === "undefined") return;
  const active = document.activeElement;
  if (!(active instanceof HTMLElement)) return;
  const tag = active.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || active.isContentEditable) {
    active.blur();
  }
}

export function handleTouchDismissStart(state: TouchScrollDismissState, clientY: number | undefined): void {
  state.startY = typeof clientY === "number" ? clientY : null;
  state.dismissed = false;
}

export function handleTouchDismissMove(state: TouchScrollDismissState, clientY: number | undefined): void {
  if (state.startY === null || state.dismissed || typeof clientY !== "number") return;
  if (Math.abs(clientY - state.startY) > 12) {
    state.dismissed = true;
    blurFocusedTextInput();
  }
}

export function handleTouchDismissEnd(state: TouchScrollDismissState): void {
  state.startY = null;
  state.dismissed = false;
}

export function isWorkingStatus(status: string | undefined): boolean {
  if (!status) return false;
  const lower = status.toLowerCase();
  return lower === "running" || lower === "active" || lower === "starting";
}

export function isLiveSessionStatus(status: string | undefined): boolean {
  if (!status) return false;
  const lower = status.toLowerCase();
  return lower === "running" || lower === "active" || lower === "starting" || lower === "waiting" || lower === "idle";
}

export function isHumanMessage(msg: Pick<ChatMessage, "from_id">): boolean {
  return msg.from_id === "human";
}

export function formatSenderName(msg: Pick<ChatMessage, "from_id" | "from_title">): string {
  if (msg.from_id === "human") return "You";
  return msg.from_title || msg.from_id;
}

export function senderInitial(title: string, tool: string, fromId: string): string {
  if (fromId === "human") return "Y";
  const candidate = (title || tool || "A").trim();
  return candidate.length > 0 ? candidate[0]!.toUpperCase() : "A";
}

const COMPACT_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
});

const OTHER_DAY_SHORT_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
});

const OTHER_DAY_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

const DATE_DIVIDER_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  year: "numeric",
});

export function formatCompactTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  return COMPACT_TIME_FMT.format(date);
}

export function formatRelativeTimestamp(iso: string, nowMs = Date.now(), compact = false): string {
  const date = new Date(iso);
  const tsMs = date.getTime();
  if (Number.isNaN(tsMs)) return iso;

  const diffMs = nowMs - tsMs;
  if (diffMs >= -5000 && diffMs < 45_000) return compact ? "now" : "just now";
  if (diffMs >= 45_000 && diffMs < 60 * 60_000) {
    const mins = Math.max(1, Math.floor(diffMs / 60_000));
    return compact ? `${mins}m` : `${mins}m ago`;
  }
  if (diffMs >= 60 * 60_000 && diffMs < 6 * 60 * 60_000) {
    const hrs = Math.floor(diffMs / (60 * 60_000));
    return compact ? `${hrs}h` : `${hrs}h ago`;
  }

  const now = new Date(nowMs);
  const sameDay =
    date.getFullYear() === now.getFullYear() && date.getMonth() === now.getMonth() && date.getDate() === now.getDate();

  if (sameDay) return COMPACT_TIME_FMT.format(date);
  return compact ? OTHER_DAY_SHORT_FMT.format(date) : OTHER_DAY_TIME_FMT.format(date);
}

export function dayKeyForIso(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "unknown";
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

export function formatDateDividerLabel(iso: string, now = new Date()): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;

  const startOfDay = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const diffDays = Math.round((startOfDay(now) - startOfDay(date)) / (24 * 60 * 60 * 1000));
  if (diffDays === 0) return "Today";
  if (diffDays === 1) return "Yesterday";
  return DATE_DIVIDER_FMT.format(date);
}

export function kindBadge(msg: ChatMessage): { label: string; className: string } | null {
  switch (msg.kind) {
    case "ask":
      return {
        label: "ask",
        className: "bg-status-waiting/15 text-status-waiting ring-1 ring-status-waiting/30",
      };
    case "reply":
      return {
        label: msg.reply_to ? `reply #${msg.reply_to}` : "reply",
        className: "bg-status-running/15 text-status-running ring-1 ring-status-running/30",
      };
    case "broadcast":
      return {
        label: msg.to_group ? `#${msg.to_group}` : "broadcast",
        className: "bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/30",
      };
    case "message":
      return null;
  }
}

const PEER_AVATAR_PALETTE = [
  "bg-accent-500/15 text-accent-500 border-accent-500/35",
  "bg-sky-500/15 text-sky-400 border-sky-500/35",
  "bg-violet-500/15 text-violet-400 border-violet-500/35",
  "bg-emerald-500/15 text-emerald-400 border-emerald-500/35",
  "bg-rose-500/15 text-rose-400 border-rose-500/35",
  "bg-amber-500/15 text-amber-400 border-amber-500/35",
] as const;

export function hashSenderId(fromId: string): number {
  let hash = 2166136261;
  for (let i = 0; i < fromId.length; i += 1) {
    hash ^= fromId.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

export function senderAvatarToneClass(fromId: string): string {
  if (fromId === "human") {
    return "bg-brand-500/18 text-brand-400 border-brand-500/40";
  }
  return PEER_AVATAR_PALETTE[hashSenderId(fromId) % PEER_AVATAR_PALETTE.length]!;
}

export function buildThreadIndex(messages: ChatMessage[]): ThreadIndex {
  const bySeq = new Map<number, ChatMessage>();
  for (const m of messages) bySeq.set(m.seq, m);

  const rootBySeq = new Map<number, number>();
  const resolveRoot = (seq: number): number => {
    const cached = rootBySeq.get(seq);
    if (cached !== undefined) return cached;
    const seen = new Set<number>([seq]);
    let curSeq = seq;
    let cur = bySeq.get(curSeq);
    while (cur?.reply_to != null && !seen.has(cur.reply_to)) {
      const parentCached = rootBySeq.get(cur.reply_to);
      if (parentCached !== undefined) {
        curSeq = parentCached;
        break;
      }
      curSeq = cur.reply_to;
      seen.add(curSeq);
      cur = bySeq.get(curSeq);
    }
    for (const s of seen) rootBySeq.set(s, curSeq);
    return curSeq;
  };

  const membersByRoot = new Map<number, Set<number>>();
  for (const m of messages) {
    const rootSeq = resolveRoot(m.seq);
    let group = membersByRoot.get(rootSeq);
    if (!group) {
      group = new Set<number>([rootSeq]);
      membersByRoot.set(rootSeq, group);
    }
    group.add(m.seq);
  }

  return { rootBySeq, membersByRoot };
}

// Negative lookbehind assertions anchor path, @mention, and #ref branches to
// valid left boundaries so the engine runs in strictly linear time.
const MESSAGE_TOKEN_RE =
  /`([^`\n]+)`|(https?:\/\/[^\s<>"'`]+)|(\bgato\s+chat(?:\s+(?:send|ask|reply|instruct)\s+(?:@[a-zA-Z0-9_.:-]+|<[^>\n]+>|[a-zA-Z0-9_.:-]+)|\s+(?:peers|broadcast|history|wait|read|status|inbox|whoami|help)\b)?(?:\s+(?:--(?:from|to|peer|group|limit|timeout|kind|reply-to)\s+(?:@[a-zA-Z0-9_.:-]+|[a-zA-Z0-9_.:-]+)|--?[a-zA-Z0-9_-]+(?:=[^\s),;]+)?|"[^"\n]*"|'[^'\n]*'|<[^>\n]+>|\d+))*)|(?<![a-zA-Z0-9_@./-])((?:(?:\.{1,2}|~)\/|[a-zA-Z0-9_.-]+\/)[a-zA-Z0-9_./-]*\.[a-zA-Z][a-zA-Z0-9]{0,7}(?::\d+(?::\d+)?)?|\/(?:[a-zA-Z0-9_.-]+\/)+[a-zA-Z0-9_.-]+(?:\.[a-zA-Z][a-zA-Z0-9]{0,7})?(?::\d+(?::\d+)?)?)|(?<![a-zA-Z0-9._%+-])(@[a-zA-Z0-9][a-zA-Z0-9_.:-]*[a-zA-Z0-9_-]|@[a-zA-Z0-9])|(?<![a-zA-Z0-9_/&])#([1-9]\d{0,5})\b/g;

function pushTextToken(tokens: ChatBodyToken[], value: string) {
  if (!value) return;
  const last = tokens[tokens.length - 1];
  if (last && last.kind === "text") {
    last.value += value;
  } else {
    tokens.push({ kind: "text", value });
  }
}

export function tokenizeMessageBody(body: string): ChatBodyToken[] {
  const tokens: ChatBodyToken[] = [];
  MESSAGE_TOKEN_RE.lastIndex = 0;
  let cursor = 0;
  let match: RegExpExecArray | null;

  while ((match = MESSAGE_TOKEN_RE.exec(body)) !== null) {
    const start = match.index;
    const raw = match[0];

    const codeInner = match[1];
    const urlRaw = match[2];
    const cmdRaw = match[3];
    const pathRaw = match[4];
    const mentionRaw = match[5];
    const refDigits = match[6];

    if (urlRaw !== undefined) {
      pushTextToken(tokens, body.slice(cursor, start + raw.length));
      cursor = start + raw.length;
      continue;
    }

    if (start > cursor) {
      pushTextToken(tokens, body.slice(cursor, start));
    }

    if (codeInner !== undefined) {
      tokens.push({ kind: "code", value: codeInner });
    } else if (cmdRaw !== undefined) {
      tokens.push({ kind: "command", value: cmdRaw });
    } else if (pathRaw !== undefined) {
      tokens.push({ kind: "path", value: pathRaw });
    } else if (mentionRaw !== undefined) {
      tokens.push({ kind: "mention", value: mentionRaw });
    } else if (refDigits !== undefined) {
      tokens.push({ kind: "ref", value: raw, seq: Number(refDigits) });
    } else {
      pushTextToken(tokens, raw);
    }
    cursor = start + raw.length;
  }

  if (cursor < body.length) {
    pushTextToken(tokens, body.slice(cursor));
  }

  return tokens;
}

// ============================================================================
// Peer Seeding, Live Sync & Sorting
// ============================================================================

function statusSortRank(status: string): number {
  switch (status.toLowerCase()) {
    case "running":
    case "active":
    case "starting":
      return 0;
    case "waiting":
      return 1;
    case "idle":
      return 2;
    case "error":
      return 3;
    default:
      return 4;
  }
}

export function buildSeedPeersFromSessions(
  sessions: SessionResponse[],
  activeSessionId?: string | null,
): EnrichedPeer[] {
  return sessions
    .filter((s) => !s.archived_at && !s.trashed_at)
    .map((s) => ({
      id: s.id,
      title: s.title,
      tool: s.tool,
      status: s.status,
      state: isLiveSessionStatus(s.status) ? "live" : "inactive",
      group: s.group_path ?? "",
      path: s.project_path ?? "",
      is_self: s.id === activeSessionId,
      is_structured: s.view === "structured",
      unread: s.chat_unread ?? 0,
      branch: s.branch ?? null,
      planSummary: s.plan_summary ?? null,
      chatActive: Boolean(s.chat_active),
      isLiveSession: true,
    }));
}

export function sortEnrichedPeers(
  peers: readonly EnrichedPeer[],
  unreadByChannel?: Record<string, number>,
  latestSeqByPeer?: Map<string, number>,
): EnrichedPeer[] {
  return [...peers].sort((a, b) => {
    const unreadA = unreadByChannel?.[`dm:${a.id}`] ?? 0;
    const unreadB = unreadByChannel?.[`dm:${b.id}`] ?? 0;
    if (unreadA !== unreadB) return unreadB - unreadA;

    const seqA = latestSeqByPeer?.get(a.id) ?? 0;
    const seqB = latestSeqByPeer?.get(b.id) ?? 0;
    const liveA = a.state === "live" || isLiveSessionStatus(a.status);
    const liveB = b.state === "live" || isLiveSessionStatus(b.status);

    // Float live peers and chatted peers ahead of dormant/error sessions.
    const activeA = liveA || seqA > 0;
    const activeB = liveB || seqB > 0;
    if (activeA !== activeB) return activeA ? -1 : 1;

    const rankA = statusSortRank(a.status);
    const rankB = statusSortRank(b.status);
    if (rankA !== rankB) return rankA - rankB;

    if (seqA !== seqB) return seqB - seqA;

    return a.title.localeCompare(b.title);
  });
}

export function mergeLivePeers(
  sessions: SessionResponse[],
  backendPeers: ChatPeerSummary[],
  activeSessionId?: string | null,
  unreadByChannel?: Record<string, number>,
  latestSeqByPeer?: Map<string, number>,
): EnrichedPeer[] {
  const seeded = buildSeedPeersFromSessions(sessions, activeSessionId);
  const byId = new Map<string, EnrichedPeer>();

  for (const s of seeded) {
    byId.set(s.id, s);
  }

  for (const bp of backendPeers) {
    const existing = byId.get(bp.id);
    if (existing) {
      byId.set(bp.id, {
        ...bp,
        ...existing,
        state: bp.state || existing.state,
        unread: Math.max(existing.unread, bp.unread),
        group: existing.group || bp.group,
        path: existing.path || bp.path,
      });
    } else {
      byId.set(bp.id, {
        ...bp,
        branch: null,
        planSummary: null,
        chatActive: false,
        isLiveSession: false,
      });
    }
  }

  return sortEnrichedPeers(Array.from(byId.values()), unreadByChannel, latestSeqByPeer);
}

export function deriveGroupChannels(peers: EnrichedPeer[], messages: ChatMessage[]): GroupChannelSummary[] {
  const counts = new Map<string, number>();
  for (const peer of peers) {
    const g = peer.group?.trim();
    if (!g) continue;
    counts.set(g, (counts.get(g) ?? 0) + 1);
  }
  const msgGroups = new Set<string>();
  for (const msg of messages) {
    const g = msg.to_group?.trim();
    if (g) msgGroups.add(g);
  }

  const out: GroupChannelSummary[] = [];
  for (const [name, memberCount] of counts.entries()) {
    out.push({ name, memberCount });
  }
  for (const name of msgGroups) {
    if (!counts.has(name)) {
      out.push({ name, memberCount: 0 });
    }
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

// ============================================================================
// @Mention Parsing, Autocomplete & Smart Auto-Routing
// ============================================================================

export function peerHandleFor(peer: Pick<ChatPeerSummary, "title" | "id">): string {
  const trimmed = peer.title.trim();
  if (!trimmed) return peer.id;
  if (!/\s/.test(trimmed)) return trimmed;
  return trimmed.replace(/\s+/g, "-");
}

export function matchPeerByMention(rawMention: string, peers: EnrichedPeer[]): EnrichedPeer | null {
  const clean = rawMention.trim().replace(/^@/, "").toLowerCase();
  if (!clean || clean === "all") return null;

  for (const p of peers) {
    if (
      p.id.toLowerCase() === clean ||
      p.title.trim().toLowerCase() === clean ||
      peerHandleFor(p).toLowerCase() === clean
    ) {
      return p;
    }
  }
  const prefixMatches = peers.filter(
    (p) => p.title.trim().toLowerCase().startsWith(clean) || peerHandleFor(p).toLowerCase().startsWith(clean),
  );
  return prefixMatches.length === 1 ? prefixMatches[0]! : null;
}

const MENTION_SCAN_RE = /(?<![a-zA-Z0-9._%+-])@([a-zA-Z0-9][a-zA-Z0-9_.:-]*[a-zA-Z0-9_-]|[a-zA-Z0-9])/g;

export function extractMentionedPeers(
  text: string,
  peers: EnrichedPeer[],
): {
  mentionsAll: boolean;
  matchedPeers: EnrichedPeer[];
  mentionedGroups: string[];
} {
  let mentionsAll = false;
  const matchedPeers: EnrichedPeer[] = [];
  const seenPeerIds = new Set<string>();
  const mentionedGroups: string[] = [];
  const seenGroups = new Set<string>();

  MENTION_SCAN_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = MENTION_SCAN_RE.exec(text)) !== null) {
    const raw = match[1]!;
    const lower = raw.toLowerCase();
    if (lower === "all" || lower === "channel" || lower === "everyone") {
      mentionsAll = true;
      continue;
    }
    if (lower.startsWith("group:") && raw.length > 6) {
      const g = raw.slice(6);
      if (!seenGroups.has(g)) {
        seenGroups.add(g);
        mentionedGroups.push(g);
      }
      continue;
    }
    const peer = matchPeerByMention(raw, peers);
    if (peer && !seenPeerIds.has(peer.id)) {
      seenPeerIds.add(peer.id);
      matchedPeers.push(peer);
    }
  }

  return { mentionsAll, matchedPeers, mentionedGroups };
}

export function detectActiveMentionQuery(
  text: string,
  cursorPos: number,
): { start: number; end: number; query: string } | null {
  const clamped = Math.max(0, Math.min(cursorPos, text.length));
  const before = text.slice(0, clamped);
  const match = /(?:^|[\s([{"'])@([a-zA-Z0-9_.:-]*)$/.exec(before);
  if (!match) return null;
  const query = match[1] ?? "";
  const start = clamped - query.length - 1;
  return { start, end: clamped, query };
}

export function buildMentionCandidates(
  peers: EnrichedPeer[],
  groups: GroupChannelSummary[],
  query: string,
): MentionCandidate[] {
  const q = query.trim().toLowerCase();
  const candidates: MentionCandidate[] = [];

  for (const peer of peers) {
    const handle = peerHandleFor(peer);
    const haystack = `${peer.title} ${handle} ${peer.tool} ${peer.id}`.toLowerCase();
    if (!q || haystack.includes(q)) {
      candidates.push({
        id: `peer:${peer.id}`,
        handle,
        label: peer.title,
        kind: "peer",
        peerId: peer.id,
        tool: peer.tool,
        status: peer.status,
        subtitle: peer.planSummary?.current_step_title || peer.branch || peer.status,
      });
    }
  }

  if (!q || "all".includes(q) || "broadcast".includes(q)) {
    const liveCount = peers.filter((p) => p.state === "live").length;
    candidates.push({
      id: "all",
      handle: "all",
      label: "@all",
      kind: "all",
      subtitle: `Broadcast to ${liveCount} active agent${liveCount === 1 ? "" : "s"}`,
    });
  }

  for (const g of groups) {
    const handle = `group:${g.name}`;
    if (!q || handle.toLowerCase().includes(q) || g.name.toLowerCase().includes(q)) {
      candidates.push({
        id: `group:${g.name}`,
        handle,
        label: `#${g.name}`,
        kind: "group",
        subtitle: `${g.memberCount} agent${g.memberCount === 1 ? "" : "s"} in group`,
      });
    }
  }

  return candidates;
}

export function resolveComposerRoute(params: {
  selectedChannel: ChannelSelection;
  draft: string;
  peers: EnrichedPeer[];
  replyContext: ReplyContext | null;
  replyTargetId: string | null;
  composerKind: "ask" | "message";
  forceBroadcast: boolean;
}): ComposerRoute {
  const { selectedChannel, draft, peers, replyContext, replyTargetId, composerKind, forceBroadcast } = params;

  if (replyContext) {
    const targetPeer = replyTargetId ? peers.find((p) => p.id === replyTargetId) : undefined;
    const resolvedId =
      targetPeer?.id ?? replyTargetId ?? (replyContext.fromId !== "human" ? replyContext.fromId : (peers[0]?.id ?? ""));
    return {
      mode: "reply",
      targetId: resolvedId,
      targetTitle: targetPeer?.title ?? replyContext.fromTitle,
      replyTo: replyContext.seq,
    };
  }

  const parsed = extractMentionedPeers(draft, peers);

  if (selectedChannel.kind === "dm") {
    const dmPeer = peers.find((p) => p.id === selectedChannel.peerId);
    if (forceBroadcast) {
      return { mode: "broadcast", label: "#all-agents" };
    }
    return {
      mode: "direct",
      targets: [
        {
          id: selectedChannel.peerId,
          title: dmPeer?.title ?? selectedChannel.peerId,
          tool: dmPeer?.tool,
        },
      ],
      kind: composerKind,
      autoRoutedFromMention: false,
    };
  }

  if (selectedChannel.kind === "group") {
    if (!forceBroadcast && !parsed.mentionsAll && parsed.matchedPeers.length > 0) {
      return {
        mode: "direct",
        targets: parsed.matchedPeers.map((p) => ({
          id: p.id,
          title: p.title,
          tool: p.tool,
        })),
        kind: composerKind,
        autoRoutedFromMention: true,
      };
    }
    return {
      mode: "broadcast",
      groupName: selectedChannel.groupName,
      label: `#${selectedChannel.groupName}`,
    };
  }

  // `#all-agents` channel:
  if (!forceBroadcast && !parsed.mentionsAll) {
    if (parsed.matchedPeers.length > 0) {
      return {
        mode: "direct",
        targets: parsed.matchedPeers.map((p) => ({
          id: p.id,
          title: p.title,
          tool: p.tool,
        })),
        kind: composerKind,
        autoRoutedFromMention: true,
      };
    }
    if (parsed.mentionedGroups.length === 1) {
      const g = parsed.mentionedGroups[0]!;
      return { mode: "broadcast", groupName: g, label: `#${g}` };
    }
  }

  return { mode: "broadcast", label: "#all-agents" };
}

// ============================================================================
// Channel Filtering, Message Grouping & Human Unread Tracking
// ============================================================================

export function messageMatchesPeerDm(
  msg: ChatMessage,
  peerId: string,
  peer: EnrichedPeer | undefined,
  includeBroadcasts: boolean,
): boolean {
  if (msg.from_id === peerId || msg.to_id === peerId) {
    return true;
  }
  if (msg.kind === "broadcast" || msg.to_id == null) {
    if (includeBroadcasts) return true;
    if (peer) {
      const { matchedPeers } = extractMentionedPeers(msg.body, [peer]);
      if (matchedPeers.some((p) => p.id === peerId)) return true;
    }
    return false;
  }
  return false;
}

export function filterMessagesForChannel(
  messages: DisplayChatMessage[],
  channel: ChannelSelection,
  peers: EnrichedPeer[],
  includeBroadcastsInDm: boolean,
): DisplayChatMessage[] {
  if (channel.kind === "all") return messages;

  if (channel.kind === "dm") {
    const peer = peers.find((p) => p.id === channel.peerId);
    return messages.filter((m) => messageMatchesPeerDm(m, channel.peerId, peer, includeBroadcastsInDm));
  }

  const groupMemberIds = new Set(peers.filter((p) => p.group?.trim() === channel.groupName).map((p) => p.id));
  return messages.filter(
    (m) =>
      m.to_group === channel.groupName ||
      groupMemberIds.has(m.from_id) ||
      (m.to_id != null && groupMemberIds.has(m.to_id)),
  );
}

export function buildGroupedTimelineEntries(messages: DisplayChatMessage[], now = new Date()): TimelineFeedEntry[] {
  const entries: TimelineFeedEntry[] = [];
  let prevDayKey: string | null = null;
  let prevMsg: DisplayChatMessage | null = null;

  for (const msg of messages) {
    const dayKey = dayKeyForIso(msg.ts);
    if (dayKey !== prevDayKey) {
      entries.push({
        kind: "date-divider",
        key: `date-${dayKey}`,
        label: formatDateDividerLabel(msg.ts, now),
      });
      prevDayKey = dayKey;
      prevMsg = null;
    }

    const sameSender = prevMsg !== null && prevMsg.from_id === msg.from_id;
    const sameDestination =
      prevMsg !== null &&
      prevMsg.to_id === msg.to_id &&
      prevMsg.to_group === msg.to_group &&
      (prevMsg.kind === "broadcast") === (msg.kind === "broadcast");
    const withinWindow =
      prevMsg !== null &&
      Math.abs(new Date(msg.ts).getTime() - new Date(prevMsg.ts).getTime()) <= CONSECUTIVE_GROUP_WINDOW_MS;
    const canGroup =
      sameSender &&
      sameDestination &&
      withinWindow &&
      msg.reply_to == null &&
      prevMsg?.optimisticStatus !== "failed" &&
      msg.optimisticStatus !== "failed";

    entries.push({
      kind: "message",
      key: msg.clientId ?? `seq-${msg.seq}`,
      msg,
      isGroupStart: !canGroup,
    });
    prevMsg = msg;
  }

  return entries;
}

export function computeChannelUnreads(
  allMessages: ChatMessage[],
  peers: EnrichedPeer[],
  groups: GroupChannelSummary[],
  readSeqByChannel: Record<string, number>,
): ChannelUnreadComputation {
  const unreadByChannel: Record<string, number> = { all: 0 };
  const maxSeqByChannel: Record<string, number> = { all: 0 };
  const latestSnippetByPeer = new Map<string, string>();
  const latestTsByPeer = new Map<string, string>();
  const latestSeqByPeer = new Map<string, number>();
  const latestMessageByChannel = new Map<string, ChatMessage>();

  for (const peer of peers) {
    unreadByChannel[`dm:${peer.id}`] = 0;
    maxSeqByChannel[`dm:${peer.id}`] = 0;
  }
  for (const group of groups) {
    unreadByChannel[`group:${group.name}`] = 0;
    maxSeqByChannel[`group:${group.name}`] = 0;
  }

  const readAll = readSeqByChannel.all ?? 0;
  const distinctUnreadSeqs = new Set<number>();

  for (const msg of allMessages) {
    if (msg.seq <= 0) continue;

    if (msg.seq >= (maxSeqByChannel.all ?? 0)) {
      maxSeqByChannel.all = msg.seq;
      latestMessageByChannel.set("all", msg);
    }

    const fromHuman = isHumanMessage(msg);

    const involvedPeerIds = new Set<string>();
    if (msg.from_id && msg.from_id !== "human") involvedPeerIds.add(msg.from_id);
    if (msg.to_id && msg.to_id !== "human") involvedPeerIds.add(msg.to_id);

    let readViaDirectChannel = false;
    for (const pid of involvedPeerIds) {
      const dmKey = `dm:${pid}`;
      if (msg.seq >= (maxSeqByChannel[dmKey] ?? 0)) {
        maxSeqByChannel[dmKey] = msg.seq;
        latestMessageByChannel.set(dmKey, msg);
      }
      if (msg.seq >= (latestSeqByPeer.get(pid) ?? 0)) {
        latestSeqByPeer.set(pid, msg.seq);
        latestTsByPeer.set(pid, msg.ts);
        const cleanSnippet = msg.body.replace(/\s+/g, " ").trim();
        if (cleanSnippet) {
          latestSnippetByPeer.set(pid, cleanSnippet.length > 64 ? `${cleanSnippet.slice(0, 61)}…` : cleanSnippet);
        }
      }
      const dmRead = Math.max(readSeqByChannel[dmKey] ?? 0, readAll);
      if (!fromHuman && msg.from_id === pid) {
        if (msg.seq > dmRead) {
          unreadByChannel[dmKey] = (unreadByChannel[dmKey] ?? 0) + 1;
          distinctUnreadSeqs.add(msg.seq);
        } else if (msg.kind !== "broadcast") {
          readViaDirectChannel = true;
        }
      }
    }

    let readViaGroupChannel = false;
    if (msg.to_group) {
      const gKey = `group:${msg.to_group}`;
      if (msg.seq >= (maxSeqByChannel[gKey] ?? 0)) {
        maxSeqByChannel[gKey] = msg.seq;
        latestMessageByChannel.set(gKey, msg);
      }
      const gRead = Math.max(readSeqByChannel[gKey] ?? 0, readAll);
      if (!fromHuman) {
        if (msg.seq > gRead) {
          unreadByChannel[gKey] = (unreadByChannel[gKey] ?? 0) + 1;
          distinctUnreadSeqs.add(msg.seq);
        } else {
          readViaGroupChannel = true;
        }
      }
    }

    if (!fromHuman && msg.seq > readAll && !readViaDirectChannel && !readViaGroupChannel) {
      unreadByChannel.all = (unreadByChannel.all ?? 0) + 1;
      distinctUnreadSeqs.add(msg.seq);
    }
  }

  return {
    unreadByChannel,
    maxSeqByChannel,
    totalUnread: distinctUnreadSeqs.size,
    latestSnippetByPeer,
    latestTsByPeer,
    latestSeqByPeer,
    latestMessageByChannel,
  };
}
