import type {
  ChatMessage,
  ChatPeerSummary,
  GatoSession,
} from "../../lib/ipc";
import { stripFileScheme } from "../../lib/mediaUrl";
import type {
  ChannelSelection,
  ComposerRoute,
  DisplayChatMessage,
  EnrichedPeer,
  GroupChannelSummary,
  MentionCandidate,
  ReplyContext,
  TimelineFeedEntry,
} from "./types";

export const MAX_RETAINED_MESSAGES = 250;
export const BROADCAST_TARGET = "@all";
export const CONSECUTIVE_GROUP_WINDOW_MS = 5 * 60 * 1000;

export function mergeMessages(
  existing: ChatMessage[],
  incoming: ChatMessage[],
): ChatMessage[] {
  if (incoming.length === 0) return existing;
  const bySeq = new Map<number, ChatMessage>();
  for (const msg of existing) bySeq.set(msg.seq, msg);
  for (const msg of incoming) bySeq.set(msg.seq, msg);
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > MAX_RETAINED_MESSAGES
    ? sorted.slice(-MAX_RETAINED_MESSAGES)
    : sorted;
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

export function statusDotColor(status: string): string {
  switch (status.toLowerCase()) {
    case "running":
    case "active":
    case "starting":
      return "var(--gato-running)";
    case "waiting":
      return "var(--gato-waiting)";
    case "idle":
      return "var(--gato-idle)";
    case "error":
      return "var(--gato-error)";
    default:
      return "var(--gato-dimmed)";
  }
}

export function isWorkingStatus(status: string | undefined): boolean {
  if (!status) return false;
  const lower = status.toLowerCase();
  return lower === "running" || lower === "active" || lower === "starting";
}

export function isHumanMessage(msg: Pick<ChatMessage, "from_id">): boolean {
  return msg.from_id === "human";
}

export function formatSenderName(
  msg: Pick<ChatMessage, "from_id" | "from_title">,
): string {
  if (msg.from_id === "human") return "You";
  return msg.from_title || msg.from_id;
}

export function senderInitial(
  title: string,
  tool: string,
  fromId: string,
): string {
  if (fromId === "human") return "Y";
  const candidate = (title || tool || "A").trim();
  return candidate.length > 0 ? candidate[0]!.toUpperCase() : "A";
}

const COMPACT_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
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

export function formatRelativeTimestamp(
  iso: string,
  nowMs = Date.now(),
): string {
  const date = new Date(iso);
  const tsMs = date.getTime();
  if (Number.isNaN(tsMs)) return iso;

  const diffMs = nowMs - tsMs;
  if (diffMs >= -5000 && diffMs < 45_000) return "just now";
  if (diffMs >= 45_000 && diffMs < 60 * 60_000) {
    return `${Math.floor(diffMs / 60_000)}m ago`;
  }
  if (diffMs >= 60 * 60_000 && diffMs < 6 * 60 * 60_000) {
    return `${Math.floor(diffMs / (60 * 60_000))}h ago`;
  }

  const now = new Date(nowMs);
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();

  return sameDay ? COMPACT_TIME_FMT.format(date) : OTHER_DAY_TIME_FMT.format(date);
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

  const startOfDay = (d: Date) =>
    new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const diffDays = Math.round(
    (startOfDay(now) - startOfDay(date)) / (24 * 60 * 60 * 1000),
  );
  if (diffDays === 0) return "Today";
  if (diffDays === 1) return "Yesterday";
  return DATE_DIVIDER_FMT.format(date);
}

export function kindBadge(
  msg: ChatMessage,
): { label: string; styleClass: string } | null {
  switch (msg.kind) {
    case "ask":
      return {
        label: "ask",
        styleClass:
          "bg-[rgb(var(--gato-waiting-rgb)/0.16)] text-[var(--gato-waiting)] ring-1 ring-[rgb(var(--gato-waiting-rgb)/0.34)]",
      };
    case "reply":
      return {
        label: msg.reply_to ? `reply #${msg.reply_to}` : "reply",
        styleClass:
          "bg-[rgb(var(--gato-running-rgb)/0.16)] text-[var(--gato-running)] ring-1 ring-[rgb(var(--gato-running-rgb)/0.34)]",
      };
    case "broadcast":
      return {
        label: msg.to_group ? `#${msg.to_group}` : "broadcast",
        styleClass:
          "bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.32)]",
      };
    case "message":
      return null;
  }
}

const PEER_RAIL_PALETTE = [
  "border-l-amber-400",
  "border-l-sky-400",
  "border-l-violet-400",
  "border-l-emerald-400",
  "border-l-rose-400",
  "border-l-indigo-400",
  "border-l-cyan-400",
  "border-l-teal-400",
] as const;

const PEER_AVATAR_PALETTE = [
  "bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)] border-[rgb(var(--gato-accent-rgb)/0.34)]",
  "bg-[rgb(var(--gato-running-rgb)/0.16)] text-[var(--gato-running)] border-[rgb(var(--gato-running-rgb)/0.34)]",
  "bg-[rgb(var(--gato-waiting-rgb)/0.16)] text-[var(--gato-waiting)] border-[rgb(var(--gato-waiting-rgb)/0.34)]",
] as const;

export function hashSenderId(fromId: string): number {
  let hash = 2166136261;
  for (let i = 0; i < fromId.length; i += 1) {
    hash ^= fromId.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

export function senderRailClass(fromId: string): string {
  if (fromId === "human") return "border-l-[var(--gato-accent)]";
  return PEER_RAIL_PALETTE[hashSenderId(fromId) % PEER_RAIL_PALETTE.length]!;
}

export function senderAvatarToneClass(fromId: string): string {
  if (fromId === "human") {
    return "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] border-[rgb(var(--gato-accent-rgb)/0.4)]";
  }
  return PEER_AVATAR_PALETTE[hashSenderId(fromId) % PEER_AVATAR_PALETTE.length]!;
}

export interface ThreadIndex {
  rootBySeq: Map<number, number>;
  membersByRoot: Map<number, Set<number>>;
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

export type ChatBodyToken =
  | { kind: "text"; value: string }
  | { kind: "code"; value: string }
  | { kind: "command"; value: string }
  | { kind: "path"; value: string }
  | { kind: "mention"; value: string }
  | { kind: "ref"; value: string; seq: number };

// Strictly O(N) ES2018 negative-lookbehind tokenizer: anchors path, @mention,
// and #ref branches to valid left boundaries so the regex engine never
// backtracks quadratically across long alphanumeric/JWT/slash runs.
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

/**
 * Resolve a workspace-relative or `:line(:col)`-suffixed chat path into an
 * openable local path (or pass through `http(s)://` URLs untouched).
 */
export function resolveChatFilePath(
  rawPath: string,
  sessionRoot?: string,
): string {
  const trimmed = rawPath.trim();
  if (!trimmed) return "";
  if (/^https?:\/\//i.test(trimmed)) return trimmed;

  const stripped = stripFileScheme(trimmed).replace(/:\d+(?::\d+)?$/, "");
  if (
    stripped.startsWith("/") ||
    stripped.startsWith("~/") ||
    /^[A-Za-z]:[\\/]/.test(stripped)
  ) {
    return stripped;
  }

  if (sessionRoot && sessionRoot.trim().length > 0) {
    const cleanRoot = sessionRoot.trim().replace(/[\\/]+$/, "");
    const cleanRel = stripped.replace(/^\.\//, "");
    return `${cleanRoot}/${cleanRel}`;
  }

  return stripped;
}

// ============================================================================
// Peer Seeding, Live Sync & Sorting (Zero Cold Flash, Zero 7s Lag)
// ============================================================================

function statusSortRank(status: string): number {
  switch (status.toLowerCase()) {
    case "running":
    case "active":
    case "starting":
      return 0;
    case "waiting":
      return 1;
    case "error":
      return 2;
    case "idle":
      return 3;
    default:
      return 4;
  }
}

export function buildSeedPeersFromSessions(
  sessions: GatoSession[],
  profile: string,
  activeSessionId: string | null,
): EnrichedPeer[] {
  const normalizedProfile =
    profile && profile !== "all" ? profile.trim() : "";

  return sessions
    .filter((s) => {
      if (s.archived_at || s.trashed_at) return false;
      if (normalizedProfile && s.profile && s.profile !== normalizedProfile) {
        return false;
      }
      return true;
    })
    .map((s) => ({
      id: s.id,
      title: s.title,
      tool: s.tool,
      status: s.status,
      state: "live",
      group: s.group_path ?? "",
      path: s.project_path ?? "",
      is_self: s.id === activeSessionId,
      is_structured: s.view === "structured",
      unread: s.chat_unread ?? 0,
      branch: s.branch ?? null,
      planSummary: s.plan_summary ?? null,
      swarmActive: Boolean(s.swarm_active),
      chatActive: Boolean(s.chat_active),
      artifactDir: s.artifact_dir || undefined,
      isLiveSession: true,
    }));
}

export function mergeLivePeers(
  sessions: GatoSession[],
  backendPeers: ChatPeerSummary[],
  profile: string,
  activeSessionId: string | null,
  unreadByChannel?: Record<string, number>,
  latestSeqByPeer?: Map<string, number>,
): EnrichedPeer[] {
  const seeded = buildSeedPeersFromSessions(sessions, profile, activeSessionId);
  const byId = new Map<string, EnrichedPeer>();

  for (const s of seeded) {
    byId.set(s.id, s);
  }

  for (const bp of backendPeers) {
    const existing = byId.get(bp.id);
    if (existing) {
      // Live session state ALWAYS wins for status, title, branch, plan_summary
      // so there is zero 7-second lag when an agent starts/finishes working.
      byId.set(bp.id, {
        ...bp,
        ...existing,
        unread: Math.max(existing.unread, bp.unread),
        group: existing.group || bp.group,
        path: existing.path || bp.path,
      });
    } else {
      byId.set(bp.id, {
        ...bp,
        branch: null,
        planSummary: null,
        swarmActive: false,
        chatActive: false,
        isLiveSession: false,
      });
    }
  }

  return Array.from(byId.values()).sort((a, b) => {
    const unreadA = unreadByChannel?.[`dm:${a.id}`] ?? 0;
    const unreadB = unreadByChannel?.[`dm:${b.id}`] ?? 0;
    if ((unreadA > 0) !== (unreadB > 0)) return unreadA > 0 ? -1 : 1;

    const rankA = statusSortRank(a.status);
    const rankB = statusSortRank(b.status);
    if (rankA !== rankB) return rankA - rankB;

    const seqA = latestSeqByPeer?.get(a.id) ?? 0;
    const seqB = latestSeqByPeer?.get(b.id) ?? 0;
    if (seqA !== seqB) return seqB - seqA;

    return a.title.localeCompare(b.title);
  });
}

export function deriveGroupChannels(
  peers: EnrichedPeer[],
  messages: ChatMessage[],
): GroupChannelSummary[] {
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
    if (memberCount >= 2 || msgGroups.has(name)) {
      out.push({ name, memberCount });
    }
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

export function matchPeerByMention(
  rawMention: string,
  peers: EnrichedPeer[],
): EnrichedPeer | null {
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
  // Prefix fallback when unique
  const prefixMatches = peers.filter(
    (p) =>
      p.title.trim().toLowerCase().startsWith(clean) ||
      peerHandleFor(p).toLowerCase().startsWith(clean),
  );
  return prefixMatches.length === 1 ? prefixMatches[0]! : null;
}

const MENTION_SCAN_RE =
  /(?<![a-zA-Z0-9._%+-])@([a-zA-Z0-9][a-zA-Z0-9_.:-]*[a-zA-Z0-9_-]|[a-zA-Z0-9])/g;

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
  const {
    selectedChannel,
    draft,
    peers,
    replyContext,
    replyTargetId,
    composerKind,
    forceBroadcast,
  } = params;

  if (replyContext) {
    const targetPeer = replyTargetId
      ? peers.find((p) => p.id === replyTargetId)
      : undefined;
    const resolvedId =
      targetPeer?.id ??
      replyTargetId ??
      (replyContext.fromId !== "human" ? replyContext.fromId : peers[0]?.id ?? "");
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
  // Unrelated broadcasts are excluded in clean 1-on-1 DM unless explicitly toggled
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
    return messages.filter((m) =>
      messageMatchesPeerDm(m, channel.peerId, peer, includeBroadcastsInDm),
    );
  }

  const groupMemberIds = new Set(
    peers
      .filter((p) => p.group?.trim() === channel.groupName)
      .map((p) => p.id),
  );
  return messages.filter(
    (m) =>
      m.to_group === channel.groupName ||
      groupMemberIds.has(m.from_id) ||
      (m.to_id != null && groupMemberIds.has(m.to_id)),
  );
}

export function buildGroupedTimelineEntries(
  messages: DisplayChatMessage[],
  now = new Date(),
): TimelineFeedEntry[] {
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
      Math.abs(new Date(msg.ts).getTime() - new Date(prevMsg.ts).getTime()) <=
        CONSECUTIVE_GROUP_WINDOW_MS;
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
): {
  unreadByChannel: Record<string, number>;
  maxSeqByChannel: Record<string, number>;
  totalUnread: number;
  latestSnippetByPeer: Map<string, string>;
  latestSeqByPeer: Map<string, number>;
} {
  const unreadByChannel: Record<string, number> = { all: 0 };
  const maxSeqByChannel: Record<string, number> = { all: 0 };
  const latestSnippetByPeer = new Map<string, string>();
  const latestSeqByPeer = new Map<string, number>();

  for (const peer of peers) {
    unreadByChannel[`dm:${peer.id}`] = 0;
    maxSeqByChannel[`dm:${peer.id}`] = 0;
  }
  for (const group of groups) {
    unreadByChannel[`group:${group.name}`] = 0;
    maxSeqByChannel[`group:${group.name}`] = 0;
  }

  const peerById = new Map(peers.map((p) => [p.id, p]));
  const readAll = readSeqByChannel.all ?? 0;
  const distinctUnreadSeqs = new Set<number>();

  for (const msg of allMessages) {
    if (msg.seq <= 0) continue; // ignore pending optimistic messages
    if (msg.seq > (maxSeqByChannel.all ?? 0)) {
      maxSeqByChannel.all = msg.seq;
    }

    const fromHuman = isHumanMessage(msg);
    const unreadInAll = !fromHuman && msg.seq > readAll;
    if (unreadInAll) {
      unreadByChannel.all = (unreadByChannel.all ?? 0) + 1;
    }

    // Track peer-specific DMs & snippets
    const involvedPeerIds = new Set<string>();
    if (msg.from_id && msg.from_id !== "human") involvedPeerIds.add(msg.from_id);
    if (msg.to_id && msg.to_id !== "human") involvedPeerIds.add(msg.to_id);

    let unreadInAnyDm = false;
    for (const pid of involvedPeerIds) {
      const dmKey = `dm:${pid}`;
      if (msg.seq > (maxSeqByChannel[dmKey] ?? 0)) {
        maxSeqByChannel[dmKey] = msg.seq;
      }
      if (msg.seq >= (latestSeqByPeer.get(pid) ?? 0)) {
        latestSeqByPeer.set(pid, msg.seq);
        const cleanSnippet = msg.body.replace(/\s+/g, " ").trim();
        if (cleanSnippet) {
          latestSnippetByPeer.set(
            pid,
            cleanSnippet.length > 48
              ? `${cleanSnippet.slice(0, 45)}…`
              : cleanSnippet,
          );
        }
      }
      const dmRead = readSeqByChannel[dmKey] ?? 0;
      // Count messages authored by this peer (or addressed to them from another agent)
      // that the human hasn't viewed yet in that DM.
      if (!fromHuman && msg.from_id === pid && msg.seq > dmRead) {
        unreadByChannel[dmKey] = (unreadByChannel[dmKey] ?? 0) + 1;
        unreadInAnyDm = true;
      }
    }

    if (msg.to_group) {
      const gKey = `group:${msg.to_group}`;
      if (msg.seq > (maxSeqByChannel[gKey] ?? 0)) {
        maxSeqByChannel[gKey] = msg.seq;
      }
      const gRead = readSeqByChannel[gKey] ?? 0;
      if (!fromHuman && msg.seq > gRead) {
        unreadByChannel[gKey] = (unreadByChannel[gKey] ?? 0) + 1;
      }
    }

    // A non-human message contributes to the global top-bar badge if it is unread
    // in `#all-agents` OR unread in its sender's DM channel (deduplicated by seq).
    if (!fromHuman) {
      const senderIsKnownPeer = peerById.has(msg.from_id);
      if (unreadInAll || (senderIsKnownPeer && unreadInAnyDm)) {
        // If user already read `#all-agents` past this seq, only count if the
        // message was directly addressed to human in a DM they haven't opened yet.
        const directToHuman = msg.to_id === "human" || msg.kind === "reply";
        if (unreadInAll || (directToHuman && unreadInAnyDm)) {
          distinctUnreadSeqs.add(msg.seq);
        }
      }
    }
  }

  return {
    unreadByChannel,
    maxSeqByChannel,
    totalUnread: distinctUnreadSeqs.size,
    latestSnippetByPeer,
    latestSeqByPeer,
  };
}
