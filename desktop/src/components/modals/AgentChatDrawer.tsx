import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  ChevronDown,
  ExternalLink,
  MessageSquare,
  RefreshCw,
  Reply,
  Send,
  Sparkles,
  X,
} from "lucide-react";
import {
  gatoIpc,
  type ChatKind,
  type ChatMessage,
  type ChatPeerSummary,
} from "../../lib/ipc";
import { getToolIconPath, type AgentChatDrawerProps } from "../../lib/uiTypes";

export const MAX_RETAINED_MESSAGES = 250;
const MESSAGE_LIMIT = 80;
const POLL_INTERVAL_MS = 3500;
const BROADCAST_TARGET = "@all";

interface ReplyContext {
  seq: number;
  fromTitle: string;
  preview: string;
}

interface ComposerFeedback {
  tone: "success" | "error";
  text: string;
}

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

function statusDotColor(status: string): string {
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

// Hoisted formatters avoid re-instantiating Intl.DateTimeFormat per card render.
const SAME_DAY_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

const OTHER_DAY_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

function formatTimestamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return sameDay
    ? SAME_DAY_TIME_FMT.format(date)
    : OTHER_DAY_TIME_FMT.format(date);
}

function kindBadge(msg: ChatMessage): { label: string; styleClass: string } | null {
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
        label: msg.to_group ? `@group:${msg.to_group}` : "all",
        styleClass:
          "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]",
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

export function senderRailClass(fromId: string): string {
  if (fromId === "human") return "border-l-[var(--gato-accent)]";
  let hash = 2166136261;
  for (let i = 0; i < fromId.length; i += 1) {
    hash ^= fromId.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return PEER_RAIL_PALETTE[(hash >>> 0) % PEER_RAIL_PALETTE.length]!;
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

export const ChatMessageBody = memo(function ChatMessageBody({
  body,
  onJumpToMessage,
}: {
  body: string;
  onJumpToMessage: (seq: number) => void;
}) {
  const tokens = useMemo(() => tokenizeMessageBody(body), [body]);
  const nodes: ReactNode[] = tokens.map((tok, index) => {
    switch (tok.kind) {
      case "text":
        return tok.value;
      case "code":
        return (
          <code
            key={index}
            data-chat-token="code"
            className="rounded-md border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.75)] px-1.5 py-0.5 font-mono text-[0.86em] text-[var(--gato-accent)]"
          >
            {tok.value}
          </code>
        );
      case "command":
        return (
          <span
            key={index}
            data-chat-token="command"
            className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-1.5 py-0.5 font-mono text-[0.85em] font-medium text-[var(--gato-accent)]"
          >
            {tok.value}
          </span>
        );
      case "path":
        return (
          <span
            key={index}
            data-chat-token="path"
            className="font-mono text-[0.88em] text-[var(--gato-fresh-idle)] underline decoration-[var(--gato-fresh-idle)]/45 underline-offset-2"
          >
            {tok.value}
          </span>
        );
      case "mention":
        return (
          <span
            key={index}
            data-chat-token="mention"
            className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-accent-rgb)/0.36)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1 py-0 font-mono text-[0.88em] font-medium text-[var(--gato-branch)]"
          >
            {tok.value}
          </span>
        );
      case "ref":
        return (
          <button
            key={index}
            type="button"
            data-chat-token="ref"
            data-chat-ref={tok.seq}
            onClick={(event) => {
              event.stopPropagation();
              onJumpToMessage(tok.seq);
            }}
            title={`Jump to #${tok.seq}`}
            aria-label={`Jump to message #${tok.seq}`}
            className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-waiting-rgb)/0.45)] bg-[rgb(var(--gato-waiting-rgb)/0.16)] px-1 py-0 font-mono text-[0.86em] font-semibold text-[var(--gato-waiting)] transition-colors hover:bg-[rgb(var(--gato-waiting-rgb)/0.28)] cursor-pointer"
          >
            {tok.value}
          </button>
        );
    }
  });

  return (
    <p className="mt-1.5 whitespace-pre-wrap break-words text-[13px] leading-relaxed text-[var(--gato-text)]">
      {nodes}
    </p>
  );
});

export type ThreadCardState = "idle" | "active" | "dimmed";

interface ChatMessageCardProps {
  msg: ChatMessage;
  threadState: ThreadCardState;
  isFocusCard: boolean;
  isPinned: boolean;
  canSelectSender: boolean;
  onRegisterRef: (seq: number, node: HTMLElement | null) => void;
  onHoverEnter: (seq: number) => void;
  onHoverLeave: (seq: number) => void;
  onCardClick: (seq: number) => void;
  onJumpToMessage: (seq: number) => void;
  onStartReply: (msg: ChatMessage) => void;
  onSelectSession: (id: string) => void;
}

export const ChatMessageCard = memo(function ChatMessageCard({
  msg,
  threadState,
  isFocusCard,
  isPinned,
  canSelectSender,
  onRegisterRef,
  onHoverEnter,
  onHoverLeave,
  onCardClick,
  onJumpToMessage,
  onStartReply,
  onSelectSession,
}: ChatMessageCardProps) {
  const badge = kindBadge(msg);
  const railClass = senderRailClass(msg.from_id);
  const formattedTs = useMemo(() => formatTimestamp(msg.ts), [msg.ts]);
  const senderIcon = useMemo(() => getToolIconPath(msg.from_tool), [msg.from_tool]);
  const cardRef = useCallback(
    (node: HTMLElement | null) => {
      onRegisterRef(msg.seq, node);
    },
    [onRegisterRef, msg.seq],
  );
  const inActiveThread = threadState === "active";
  const isDimmed = threadState === "dimmed";

  return (
    <article
      ref={cardRef}
      onMouseEnter={() => onHoverEnter(msg.seq)}
      onMouseLeave={() => onHoverLeave(msg.seq)}
      onClick={() => onCardClick(msg.seq)}
      data-testid={`chat-message-${msg.seq}`}
      data-thread-state={threadState}
      data-thread-pinned={isPinned ? "true" : undefined}
      className={`rounded-xl border border-l-2 px-3 py-2.5 transition-[opacity,border-color,background-color,box-shadow] duration-150 ${railClass} ${
        inActiveThread
          ? isFocusCard
            ? "border-[rgb(var(--gato-accent-rgb)/0.75)] bg-[rgb(var(--gato-surface-rgb)/0.85)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.45)] shadow-[0_0_18px_rgb(var(--gato-accent-rgb)/0.16)]"
            : "border-[rgb(var(--gato-accent-rgb)/0.48)] bg-[rgb(var(--gato-surface-rgb)/0.78)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.25)]"
          : isDimmed
            ? "border-[rgb(var(--gato-border-rgb)/0.32)] bg-[rgb(var(--gato-surface-rgb)/0.45)] opacity-50"
            : "border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.56)] hover:border-[rgb(var(--gato-border-rgb)/0.65)]"
      }`}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        <span className="font-mono text-[11px] text-[var(--gato-hint)]">
          #{msg.seq}
        </span>
        {senderIcon && (
          <img
            src={senderIcon}
            alt=""
            className="h-3.5 w-3.5 shrink-0 rounded-sm object-contain"
          />
        )}
        {canSelectSender ? (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onSelectSession(msg.from_id);
            }}
            title={`Switch to session ${msg.from_title}`}
            className="max-w-[150px] truncate font-medium text-[var(--gato-text)] hover:text-[var(--gato-accent)] hover:underline cursor-pointer"
          >
            {msg.from_title}
          </button>
        ) : (
          <span
            className="max-w-[150px] truncate font-medium text-[var(--gato-text)]"
            title={msg.from_title}
          >
            {msg.from_title}
          </span>
        )}
        <span className="font-mono text-[10px] text-[var(--gato-hint)]">
          ({msg.from_tool})
        </span>
        <span className="text-[var(--gato-hint)]" aria-hidden="true">
          →
        </span>
        <span
          className="max-w-[150px] truncate text-[var(--gato-dimmed)]"
          title={msg.to_title}
        >
          {msg.to_title}
        </span>
        {badge &&
          (msg.kind === "reply" && msg.reply_to != null ? (
            <button
              type="button"
              onClick={(event) => {
                event.stopPropagation();
                onJumpToMessage(msg.reply_to!);
              }}
              data-testid={`chat-reply-jump-${msg.seq}`}
              title={`Jump to #${msg.reply_to}`}
              aria-label={`Jump to reply target #${msg.reply_to}`}
              className={`inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 font-mono text-[10px] leading-none transition-all hover:brightness-110 cursor-pointer ${badge.styleClass}`}
            >
              <span aria-hidden="true">↳</span>
              <span>{badge.label}</span>
            </button>
          ) : (
            <span
              className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] leading-none ${badge.styleClass}`}
            >
              {badge.label}
            </span>
          ))}
        {msg.kind !== "reply" && msg.reply_to != null && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onJumpToMessage(msg.reply_to!);
            }}
            data-testid={`chat-reply-jump-${msg.seq}`}
            title={`Jump to #${msg.reply_to}`}
            aria-label={`Jump to reply target #${msg.reply_to}`}
            className="inline-flex items-center gap-0.5 rounded-full bg-[rgb(var(--gato-running-rgb)/0.16)] px-1.5 py-0.5 font-mono text-[10px] leading-none text-[var(--gato-running)] ring-1 ring-[rgb(var(--gato-running-rgb)/0.34)] transition-all hover:brightness-110 cursor-pointer"
          >
            <span aria-hidden="true">↳</span>
            <span>#{msg.reply_to}</span>
          </button>
        )}
        {!msg.delivered && (
          <span className="rounded-full border border-[rgb(var(--gato-border-rgb)/0.4)] bg-[rgb(var(--gato-bg-rgb)/0.55)] px-1.5 py-0.5 font-mono text-[10px] leading-none text-[var(--gato-hint)]">
            inbox
          </span>
        )}
        <span className="ml-auto flex shrink-0 items-center gap-2">
          <time
            dateTime={msg.ts}
            title={msg.ts}
            className="font-mono text-[10px] text-[var(--gato-hint)]"
          >
            {formattedTs}
          </time>
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onStartReply(msg);
            }}
            className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.16)] hover:text-[var(--gato-text)] cursor-pointer"
            aria-label={`Reply to #${msg.seq}`}
          >
            <Reply className="h-3 w-3" />
            <span>Reply</span>
          </button>
        </span>
      </div>
      <ChatMessageBody body={msg.body} onJumpToMessage={onJumpToMessage} />
    </article>
  );
});

export function AgentChatDrawer({
  open,
  profile,
  sessions,
  activeSessionId,
  chatVersion,
  onClose,
  onSelectSession,
  onNotify,
}: AgentChatDrawerProps) {
  if (!open) return null;
  return (
    <AgentChatDrawerInner
      profile={profile}
      sessions={sessions}
      activeSessionId={activeSessionId}
      chatVersion={chatVersion}
      onClose={onClose}
      onSelectSession={onSelectSession}
      onNotify={onNotify}
    />
  );
}

function AgentChatDrawerInner({
  profile: initialProfile,
  sessions,
  activeSessionId,
  chatVersion,
  onClose,
  onSelectSession,
  onNotify,
}: Omit<AgentChatDrawerProps, "open">) {
  const [resolvedProfile, setResolvedProfile] = useState<string>(initialProfile);
  const [peers, setPeers] = useState<ChatPeerSummary[]>([]);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [selectedPeerId, setSelectedPeerId] = useState<string | null>(null);
  const [refreshNonce, setRefreshNonce] = useState(0);
  const [hoveredThreadSeq, setHoveredThreadSeq] = useState<number | null>(null);
  const [pinnedThreadSeq, setPinnedThreadSeq] = useState<number | null>(null);

  const [composerTarget, setComposerTarget] = useState<string>(
    activeSessionId ?? BROADCAST_TARGET,
  );
  const [composerKind, setComposerKind] = useState<"message" | "ask">("message");
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [feedback, setFeedback] = useState<ComposerFeedback | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);
  const feedRef = useRef<HTMLDivElement>(null);
  const messageRefs = useRef<Map<number, HTMLElement>>(new Map());
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const latestSeqRef = useRef(0);
  const stickToBottomRef = useRef(true);
  const peersFpRef = useRef("[]");
  const peersRef = useRef<ChatPeerSummary[]>([]);
  const pinnedThreadSeqRef = useRef<number | null>(null);
  const mountedRef = useRef(true);
  const pollInFlightRef = useRef(false);
  const filterEpochRef = useRef(0);
  const lastDirectChatEventAtRef = useRef(0);

  const liveSessionIds = useMemo(
    () => new Set(sessions.map((s) => s.id)),
    [sessions],
  );

  const applyPeers = useCallback((nextPeers: ChatPeerSummary[]) => {
    const fp = JSON.stringify(nextPeers);
    if (fp === peersFpRef.current) return;
    peersFpRef.current = fp;
    peersRef.current = nextPeers;
    setPeers(nextPeers);
  }, []);

  const scheduleScrollToBottom = useCallback(() => {
    window.requestAnimationFrame(() => {
      const el = feedRef.current;
      if (el && stickToBottomRef.current) {
        el.scrollTop = el.scrollHeight;
      }
    });
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    dialogRef.current?.focus();
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const runIncrementalRefresh = useCallback(
    async (includePeers = true) => {
      if (!mountedRef.current || pollInFlightRef.current) return;
      const epoch = filterEpochRef.current;
      pollInFlightRef.current = true;
      try {
        const msgPromise = gatoIpc.listChatMessages({
          peerId: selectedPeerId ?? undefined,
          sinceSeq: latestSeqRef.current > 0 ? latestSeqRef.current : undefined,
          limit: MESSAGE_LIMIT,
          profile: initialProfile || undefined,
        });
        const peersPromise = includePeers
          ? gatoIpc
              .listChatPeers(false, initialProfile || undefined)
              .catch(() => null)
          : Promise.resolve(null);

        const [msgsRes, peersRes] = await Promise.all([msgPromise, peersPromise]);
        if (!mountedRef.current || epoch !== filterEpochRef.current) return;

        if (msgsRes.latest_seq > latestSeqRef.current) {
          latestSeqRef.current = msgsRes.latest_seq;
        }
        if (msgsRes.messages.length > 0) {
          setMessages((prev) => mergeMessages(prev, msgsRes.messages));
          scheduleScrollToBottom();
        }
        if (peersRes) {
          applyPeers(peersRes.peers);
          if (peersRes.profile) setResolvedProfile(peersRes.profile);
        }
        setLoadError((cur) => (cur === null ? cur : null));
      } catch (err) {
        if (!mountedRef.current || epoch !== filterEpochRef.current) return;
        setLoadError(
          err instanceof Error ? err.message : "Failed to refresh agent chat",
        );
      } finally {
        if (epoch === filterEpochRef.current) {
          pollInFlightRef.current = false;
        }
      }
    },
    [selectedPeerId, initialProfile, applyPeers, scheduleScrollToBottom],
  );

  // Full load on open, profile change, peer filter change, or manual refresh +
  // live refresh on `gato:chat-changed` event + calm visibility-aware poll.
  useEffect(() => {
    let cancelled = false;
    const epoch = ++filterEpochRef.current;
    let tickCount = 0;
    let intervalId: number | null = null;
    let unlistenChat: (() => void) | null = null;
    latestSeqRef.current = 0;

    const isHidden = () =>
      typeof document !== "undefined" && document.visibilityState === "hidden";

    const loadInitial = async () => {
      pollInFlightRef.current = true;
      try {
        const [peersRes, msgsRes] = await Promise.all([
          gatoIpc.listChatPeers(false, initialProfile || undefined),
          gatoIpc.listChatMessages({
            peerId: selectedPeerId ?? undefined,
            limit: MESSAGE_LIMIT,
            profile: initialProfile || undefined,
          }),
        ]);
        if (cancelled || epoch !== filterEpochRef.current) return;
        setResolvedProfile(msgsRes.profile || peersRes.profile || initialProfile);
        applyPeers(peersRes.peers);
        setMessages(
          msgsRes.messages.length > MAX_RETAINED_MESSAGES
            ? msgsRes.messages.slice(-MAX_RETAINED_MESSAGES)
            : msgsRes.messages,
        );
        latestSeqRef.current = msgsRes.latest_seq;
        setLoadError(null);
        scheduleScrollToBottom();
      } catch (err) {
        if (cancelled || epoch !== filterEpochRef.current) return;
        setLoadError(
          err instanceof Error ? err.message : "Failed to load agent chat",
        );
      } finally {
        if (epoch === filterEpochRef.current) {
          pollInFlightRef.current = false;
        }
        if (!cancelled && epoch === filterEpochRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    };

    void loadInitial();

    // Subscribe directly to Tauri `gato:chat-changed` event for instant refresh.
    try {
      void gatoIpc
        .onChatChanged(() => {
          if (!cancelled) {
            lastDirectChatEventAtRef.current = Date.now();
            void runIncrementalRefresh(true);
          }
        })
        .then((unlisten) => {
          if (cancelled) {
            unlisten();
          } else {
            unlistenChat = unlisten;
          }
        })
        .catch(() => {
          // Non-Tauri preview or test environment.
        });
    } catch {
      // Ignore if Tauri runtime is unavailable.
    }

    const stopPolling = () => {
      if (intervalId !== null) {
        window.clearInterval(intervalId);
        intervalId = null;
      }
    };

    const startPolling = () => {
      if (intervalId !== null || cancelled || isHidden()) return;
      intervalId = window.setInterval(() => {
        if (isHidden()) {
          stopPolling();
          return;
        }
        tickCount += 1;
        void runIncrementalRefresh(tickCount % 2 === 0);
      }, POLL_INTERVAL_MS);
    };

    startPolling();

    const handleVisibilityChange = () => {
      if (cancelled) return;
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        void runIncrementalRefresh(true);
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      cancelled = true;
      filterEpochRef.current += 1;
      stopPolling();
      if (unlistenChat) unlistenChat();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
    };
  }, [
    selectedPeerId,
    initialProfile,
    refreshNonce,
    applyPeers,
    scheduleScrollToBottom,
    runIncrementalRefresh,
  ]);

  // Also refresh immediately whenever the parent store bumps `chatVersion`,
  // skipping when the direct `gato:chat-changed` listener just triggered a refresh.
  const initialChatVersionRef = useRef(chatVersion);
  useEffect(() => {
    if (chatVersion === initialChatVersionRef.current) return;
    initialChatVersionRef.current = chatVersion;
    if (Date.now() - lastDirectChatEventAtRef.current < 400) return;
    void runIncrementalRefresh(true);
  }, [chatVersion, runIncrementalRefresh]);

  const activePeerCount = useMemo(
    () => peers.filter((p) => p.state === "live").length,
    [peers],
  );

  const effectiveTarget = useMemo(() => {
    if (composerTarget === BROADCAST_TARGET) return BROADCAST_TARGET;
    if (peers.some((p) => p.id === composerTarget)) return composerTarget;
    if (replyContext) return composerTarget;
    return peers.length === 0 ? BROADCAST_TARGET : composerTarget;
  }, [composerTarget, peers, replyContext]);

  const targetKnownInPeers = useMemo(
    () =>
      effectiveTarget === BROADCAST_TARGET ||
      peers.some((p) => p.id === effectiveTarget),
    [effectiveTarget, peers],
  );

  const selectedTargetTitle = useMemo(() => {
    if (effectiveTarget === BROADCAST_TARGET) return "@all";
    const match = peers.find((p) => p.id === effectiveTarget);
    if (match) return match.title;
    if (replyContext) return replyContext.fromTitle;
    return effectiveTarget;
  }, [effectiveTarget, peers, replyContext]);

  const activeThreadSeq = pinnedThreadSeq ?? hoveredThreadSeq;
  const threadIndex = useMemo(() => buildThreadIndex(messages), [messages]);

  const activeThreadSet = useMemo(() => {
    if (activeThreadSeq === null) return null;
    const rootSeq =
      threadIndex.rootBySeq.get(activeThreadSeq) ?? activeThreadSeq;
    return (
      threadIndex.membersByRoot.get(rootSeq) ?? new Set<number>([activeThreadSeq])
    );
  }, [threadIndex, activeThreadSeq]);

  const handleRegisterMessageRef = useCallback(
    (seq: number, node: HTMLElement | null) => {
      if (node) messageRefs.current.set(seq, node);
      else messageRefs.current.delete(seq);
    },
    [],
  );

  const handleCardMouseEnter = useCallback((seq: number) => {
    if (pinnedThreadSeqRef.current !== null) return;
    setHoveredThreadSeq(seq);
  }, []);

  const handleCardMouseLeave = useCallback((seq: number) => {
    if (pinnedThreadSeqRef.current !== null) return;
    setHoveredThreadSeq((cur) => (cur === seq ? null : cur));
  }, []);

  const handleJumpToMessage = useCallback((seq: number) => {
    pinnedThreadSeqRef.current = seq;
    setPinnedThreadSeq(seq);
    setHoveredThreadSeq(null);
    const target = messageRefs.current.get(seq);
    if (target && typeof target.scrollIntoView === "function") {
      target.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, []);

  const handleCardClick = useCallback((seq: number) => {
    const selection =
      typeof window !== "undefined" ? window.getSelection()?.toString() : "";
    if (selection) return;
    const next = pinnedThreadSeqRef.current === seq ? null : seq;
    pinnedThreadSeqRef.current = next;
    setPinnedThreadSeq(next);
    setHoveredThreadSeq(null);
  }, []);

  const handleFeedScroll = () => {
    const el = feedRef.current;
    if (!el) return;
    stickToBottomRef.current =
      el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };

  const handleRefresh = () => {
    setRefreshing(true);
    setLoadError(null);
    setRefreshNonce((n) => n + 1);
  };

  const handleSelectPeerFilter = (peerId: string | null) => {
    if (peerId === selectedPeerId) return;
    setSelectedPeerId(peerId);
    pinnedThreadSeqRef.current = null;
    setPinnedThreadSeq(null);
    setHoveredThreadSeq(null);
    setLoading(true);
    setLoadError(null);
    stickToBottomRef.current = true;
    if (!replyContext) {
      setComposerTarget(peerId ?? BROADCAST_TARGET);
    }
  };

  const handleStartReply = useCallback((msg: ChatMessage) => {
    setReplyContext({
      seq: msg.seq,
      fromTitle: msg.from_title,
      preview: msg.body.length > 60 ? `${msg.body.slice(0, 57)}…` : msg.body,
    });
    setComposerTarget((prevTarget) => {
      if (msg.from_id && msg.from_id !== "human") {
        return msg.from_id;
      }
      if (msg.to_id) {
        return msg.to_id;
      }
      const currentPeers = peersRef.current;
      if (currentPeers.length > 0 && prevTarget === BROADCAST_TARGET) {
        return currentPeers[0]!.id;
      }
      return prevTarget;
    });
    setFeedback(null);
    textareaRef.current?.focus();
  }, []);

  const handleTargetChange = (nextTarget: string) => {
    setComposerTarget(nextTarget);
    if (nextTarget === BROADCAST_TARGET && replyContext) {
      setReplyContext(null);
    }
    setFeedback(null);
  };

  const handleSelectSession = useCallback(
    (id: string) => {
      onSelectSession(id);
    },
    [onSelectSession],
  );

  const handleSend = async () => {
    if (sending) return;
    const trimmed = draft.trim();
    if (!trimmed) return;

    setSending(true);
    setFeedback(null);

    const isReply = replyContext !== null;
    const isBroadcast = !isReply && effectiveTarget === BROADCAST_TARGET;
    const kind: ChatKind = isReply
      ? "reply"
      : isBroadcast
        ? "broadcast"
        : composerKind;

    try {
      const result = await gatoIpc.sendChatMessage({
        to: isBroadcast
          ? BROADCAST_TARGET
          : effectiveTarget === BROADCAST_TARGET
            ? undefined
            : effectiveTarget,
        body: trimmed,
        kind,
        reply_to: replyContext?.seq,
        deliver: true,
        revive: true,
        profile: initialProfile || undefined,
      });

      if (!mountedRef.current) return;
      setSending(false);
      setDraft("");
      setReplyContext(null);
      stickToBottomRef.current = true;

      if (result.message) {
        const created = result.message;
        if (created.seq > latestSeqRef.current) {
          latestSeqRef.current = created.seq;
        }
        const matchesCurrentFilter =
          selectedPeerId === null ||
          created.from_id === selectedPeerId ||
          created.to_id === selectedPeerId ||
          created.to_id == null;
        if (matchesCurrentFilter) {
          setMessages((prev) => mergeMessages(prev, [created]));
          scheduleScrollToBottom();
        }
      }

      if (result.recipients) {
        const deliveredCount = result.recipients.filter((r) => r.delivered).length;
        const total = result.recipients.length;
        const seqLabel = result.message ? `#${result.message.seq}` : "";
        const text =
          total === 0
            ? `Broadcast ${seqLabel} recorded (no active peers)`
            : `Broadcast ${seqLabel} delivered to ${deliveredCount}/${total} peer${total === 1 ? "" : "s"}`;
        setFeedback({ tone: "success", text });
        onNotify(text, "success");
      } else if (result.delivery) {
        const seqLabel = result.message ? `#${result.message.seq}` : "";
        const detail = result.delivery.woke_waiter
          ? "woke waiting peer"
          : result.delivery.note
            ? result.delivery.note
            : result.delivery.delivered
              ? "delivered"
              : "stored in inbox";
        setFeedback({ tone: "success", text: `Sent ${seqLabel} — ${detail}` });
      } else {
        setFeedback({ tone: "success", text: "Message sent" });
      }

      void gatoIpc
        .listChatPeers(false, initialProfile || undefined)
        .then((res) => {
          if (mountedRef.current) applyPeers(res.peers);
        })
        .catch(() => {});
    } catch (err) {
      if (!mountedRef.current) return;
      setSending(false);
      const msg =
        err instanceof Error ? err.message : "Failed to send chat message";
      setFeedback({ tone: "error", text: msg });
      onNotify(msg, "error");
    }
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (pinnedThreadSeqRef.current !== null) {
        pinnedThreadSeqRef.current = null;
        setPinnedThreadSeq(null);
        setHoveredThreadSeq(null);
        return;
      }
      onClose();
    }
  };

  const onTextareaKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      void handleSend();
    }
  };

  const composerPlaceholder = replyContext
    ? `Reply to #${replyContext.seq} (${selectedTargetTitle})…`
    : effectiveTarget === BROADCAST_TARGET
      ? "Broadcast to all active peers (@all)…"
      : composerKind === "ask"
        ? `Ask ${selectedTargetTitle}…`
        : `Message ${selectedTargetTitle}…`;

  return (
    <div
      className="fixed inset-0 z-[90] flex justify-end bg-[var(--glass-backdrop)]"
      onMouseDown={onClose}
      data-testid="agent-chat-backdrop"
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="agent-chat-title"
        tabIndex={-1}
        onKeyDown={onDialogKeyDown}
        onMouseDown={(event) => event.stopPropagation()}
        className="liquid-glass-menu my-2 mr-2 flex h-[calc(100%-16px)] w-full max-w-[560px] flex-col overflow-hidden rounded-2xl outline-none"
        data-testid="agent-chat-drawer"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center gap-2.5 border-b border-[var(--glass-edge)] px-4 py-3">
          <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.3)]">
            <Sparkles className="h-3.5 w-3.5" aria-hidden="true" />
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <h2
                id="agent-chat-title"
                className="truncate font-mono text-sm font-semibold text-[var(--gato-text)]"
              >
                Agent Chat
              </h2>
              {resolvedProfile && (
                <span className="liquid-glass-pill rounded-md px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
                  {resolvedProfile}
                </span>
              )}
              {pinnedThreadSeq !== null && (
                <button
                  type="button"
                  onClick={() => {
                    pinnedThreadSeqRef.current = null;
                    setPinnedThreadSeq(null);
                    setHoveredThreadSeq(null);
                  }}
                  className="inline-flex items-center gap-1 rounded-full bg-[rgb(var(--gato-accent-rgb)/0.18)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)] hover:bg-[rgb(var(--gato-accent-rgb)/0.28)] cursor-pointer"
                >
                  <span>Thread #{pinnedThreadSeq}</span>
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </div>
            <p
              className="text-xs text-[var(--gato-dimmed)]"
              data-testid="agent-chat-peer-count"
            >
              {loading && peers.length === 0
                ? "Loading peers…"
                : `${activePeerCount} active peer${activePeerCount === 1 ? "" : "s"}`}
            </p>
          </div>
          <button
            type="button"
            onClick={handleRefresh}
            disabled={refreshing}
            className="liquid-glass-pill flex h-8 w-8 items-center justify-center rounded-xl text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            title="Refresh chat"
            aria-label="Refresh chat"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          <button
            type="button"
            onClick={onClose}
            className="liquid-glass-pill flex h-8 w-8 items-center justify-center rounded-xl text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            title="Close Agent Chat (Esc)"
            aria-label="Close Agent Chat"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* Peer filter chips */}
        <div
          role="tablist"
          aria-label="Filter messages by peer"
          className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-4 py-2"
        >
          <button
            type="button"
            role="tab"
            aria-selected={selectedPeerId === null}
            onClick={() => handleSelectPeerFilter(null)}
            className={`shrink-0 rounded-full px-2.5 py-1 font-mono text-xs transition-colors cursor-pointer ${
              selectedPeerId === null
                ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
            }`}
          >
            All
          </button>
          {peers.map((peer) => {
            const active = selectedPeerId === peer.id;
            const iconPath = getToolIconPath(peer.tool);
            return (
              <div key={peer.id} className="flex shrink-0 items-center gap-0.5">
                <button
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => handleSelectPeerFilter(peer.id)}
                  title={`${peer.title} · ${peer.tool} · ${peer.status}`}
                  className={`flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1 text-xs transition-colors cursor-pointer ${
                    active
                      ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                      : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: statusDotColor(peer.status) }}
                  />
                  {iconPath && (
                    <img
                      src={iconPath}
                      alt=""
                      className="h-3.5 w-3.5 shrink-0 rounded-sm object-contain"
                    />
                  )}
                  <span className="max-w-[130px] truncate">{peer.title}</span>
                  <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                    {peer.tool}
                  </span>
                  {peer.unread > 0 && (
                    <span
                      className="rounded-full bg-[rgb(var(--gato-waiting-rgb)/0.24)] px-1.5 py-[2px] font-mono text-[10px] font-semibold text-[var(--gato-waiting)]"
                      aria-label={`${peer.unread} unread`}
                    >
                      {peer.unread}
                    </span>
                  )}
                </button>
                {active && liveSessionIds.has(peer.id) && (
                  <button
                    type="button"
                    onClick={() => handleSelectSession(peer.id)}
                    title={`Focus ${peer.title} in main stage`}
                    aria-label={`Focus ${peer.title}`}
                    className="flex h-6 w-6 items-center justify-center rounded-full text-[var(--gato-dimmed)] hover:bg-[rgb(var(--gato-accent-rgb)/0.16)] hover:text-[var(--gato-accent)] cursor-pointer"
                  >
                    <ExternalLink className="h-3 w-3" />
                  </button>
                )}
              </div>
            );
          })}
        </div>

        {/* Error banner */}
        {loadError && (
          <div
            role="alert"
            className="shrink-0 border-b border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-4 py-2 text-xs text-[var(--gato-error)]"
          >
            {loadError}
          </div>
        )}

        {/* Scrollable message feed */}
        <main
          ref={feedRef}
          onScroll={handleFeedScroll}
          onClick={(event) => {
            if (
              event.target === event.currentTarget &&
              pinnedThreadSeqRef.current !== null
            ) {
              pinnedThreadSeqRef.current = null;
              setPinnedThreadSeq(null);
              setHoveredThreadSeq(null);
            }
          }}
          className="min-h-0 flex-1 space-y-2.5 overflow-y-auto px-4 py-3"
          aria-label="Agent chat messages"
        >
          {loading && messages.length === 0 ? (
            <div className="py-12 text-center text-sm text-[var(--gato-dimmed)]">
              Loading chat history…
            </div>
          ) : messages.length === 0 ? (
            <div className="space-y-1.5 py-12 text-center">
              <MessageSquare className="mx-auto mb-2 h-7 w-7 text-[var(--gato-hint)] opacity-60" />
              <p className="text-sm text-[var(--gato-dimmed)]">
                {selectedPeerId
                  ? "No chat messages for this peer yet."
                  : "No agent chat messages yet."}
              </p>
              <p className="font-mono text-[11px] text-[var(--gato-hint)]">
                Send a message below or run{" "}
                <span className="text-[var(--gato-accent)]">
                  gato chat send &lt;peer&gt; &quot;...&quot;
                </span>
              </p>
            </div>
          ) : (
            messages.map((msg) => {
              const inActiveThread =
                activeThreadSet !== null && activeThreadSet.has(msg.seq);
              const threadState: ThreadCardState =
                activeThreadSet === null
                  ? "idle"
                  : inActiveThread
                    ? "active"
                    : "dimmed";
              return (
                <ChatMessageCard
                  key={msg.seq}
                  msg={msg}
                  threadState={threadState}
                  isFocusCard={activeThreadSeq === msg.seq}
                  isPinned={pinnedThreadSeq === msg.seq}
                  canSelectSender={liveSessionIds.has(msg.from_id)}
                  onRegisterRef={handleRegisterMessageRef}
                  onHoverEnter={handleCardMouseEnter}
                  onHoverLeave={handleCardMouseLeave}
                  onCardClick={handleCardClick}
                  onJumpToMessage={handleJumpToMessage}
                  onStartReply={handleStartReply}
                  onSelectSession={handleSelectSession}
                />
              );
            })
          )}
        </main>

        {/* Composer */}
        <footer className="shrink-0 border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.52)] px-4 py-3">
          <div className="space-y-2">
            <div className="flex flex-wrap items-center gap-2">
              <div className="relative min-w-0 flex-1">
                <select
                  aria-label="Target peer"
                  value={effectiveTarget}
                  onChange={(event) => handleTargetChange(event.target.value)}
                  className="w-full cursor-pointer appearance-none rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.72)] py-1.5 pr-7 pl-2.5 font-mono text-xs text-[var(--gato-text)] outline-none transition-colors focus:border-[var(--gato-accent)]"
                >
                  <option
                    value={BROADCAST_TARGET}
                    style={{
                      backgroundColor: "var(--gato-surface)",
                      color: "var(--gato-text)",
                    }}
                  >
                    @all (broadcast)
                  </option>
                  {!targetKnownInPeers && (
                    <option
                      value={effectiveTarget}
                      style={{
                        backgroundColor: "var(--gato-surface)",
                        color: "var(--gato-text)",
                      }}
                    >
                      {selectedTargetTitle}
                    </option>
                  )}
                  {peers.map((peer) => (
                    <option
                      key={peer.id}
                      value={peer.id}
                      style={{
                        backgroundColor: "var(--gato-surface)",
                        color: "var(--gato-text)",
                      }}
                    >
                      {peer.title} ({peer.tool} · {peer.status})
                    </option>
                  ))}
                </select>
                <ChevronDown className="pointer-events-none absolute top-1/2 right-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[var(--gato-dimmed)]" />
              </div>

              {replyContext ? (
                <span
                  className="inline-flex items-center gap-1.5 rounded-xl bg-[rgb(var(--gato-running-rgb)/0.16)] px-2.5 py-1 font-mono text-xs text-[var(--gato-running)] ring-1 ring-[rgb(var(--gato-running-rgb)/0.34)]"
                  title={replyContext.preview}
                  data-testid="agent-chat-reply-badge"
                >
                  <span>↳ Reply #{replyContext.seq}</span>
                  <button
                    type="button"
                    onClick={() => setReplyContext(null)}
                    className="rounded p-0.5 hover:bg-[rgb(var(--gato-running-rgb)/0.22)] cursor-pointer"
                    aria-label="Clear reply"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </span>
              ) : effectiveTarget === BROADCAST_TARGET ? (
                <span className="rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2.5 py-1 font-mono text-xs text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
                  Broadcast
                </span>
              ) : (
                <div
                  role="group"
                  aria-label="Message kind"
                  className="inline-flex rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.65)] p-0.5 font-mono text-xs"
                >
                  <button
                    type="button"
                    onClick={() => setComposerKind("message")}
                    aria-pressed={composerKind === "message"}
                    className={`rounded-lg px-2 py-0.5 transition-colors cursor-pointer ${
                      composerKind === "message"
                        ? "bg-[rgb(var(--gato-surface-rgb)/0.95)] text-[var(--gato-text)]"
                        : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    Message
                  </button>
                  <button
                    type="button"
                    onClick={() => setComposerKind("ask")}
                    aria-pressed={composerKind === "ask"}
                    className={`rounded-lg px-2 py-0.5 transition-colors cursor-pointer ${
                      composerKind === "ask"
                        ? "bg-[rgb(var(--gato-waiting-rgb)/0.22)] text-[var(--gato-waiting)]"
                        : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    Ask
                  </button>
                </div>
              )}
            </div>

            <div className="flex items-end gap-2">
              <textarea
                ref={textareaRef}
                value={draft}
                onChange={(event) => {
                  setDraft(event.target.value);
                  if (feedback?.tone === "error") setFeedback(null);
                }}
                onKeyDown={onTextareaKeyDown}
                rows={2}
                placeholder={composerPlaceholder}
                aria-label="Chat message"
                disabled={sending}
                className="min-h-[44px] max-h-36 flex-1 resize-y rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.72)] px-3 py-2 text-sm text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)] disabled:opacity-60"
              />
              <button
                type="button"
                onClick={() => void handleSend()}
                disabled={sending || !draft.trim()}
                className="inline-flex h-[44px] shrink-0 items-center gap-1.5 rounded-xl bg-[var(--gato-accent)] px-3.5 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                aria-label="Send message"
              >
                <Send className="h-3.5 w-3.5" />
                <span>{sending ? "Sending…" : "Send"}</span>
              </button>
            </div>

            <div className="flex items-center justify-between gap-2 text-[11px]">
              <span className="inline-flex items-center gap-1.5 font-mono text-[10px] text-[var(--gato-hint)]">
                <kbd className="gato-kbd">⌘↵</kbd>
                <span>send</span>
                <span className="opacity-50">·</span>
                <span>Click card to pin thread</span>
                <span className="opacity-50">·</span>
                <kbd className="gato-kbd">Esc</kbd>
              </span>
              {feedback && (
                <span
                  role={feedback.tone === "error" ? "alert" : "status"}
                  className={`truncate font-mono ${
                    feedback.tone === "error"
                      ? "text-[var(--gato-error)]"
                      : "text-[var(--gato-running)]"
                  }`}
                >
                  {feedback.text}
                </span>
              )}
            </div>
          </div>
        </footer>
      </div>
    </div>
  );
}

export default AgentChatDrawer;
