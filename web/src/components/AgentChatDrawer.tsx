import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { MessageSquare, RefreshCw, Reply, Send, X } from "lucide-react";
import {
  fetchChatMessages,
  fetchChatPeers,
  sendChatMessage,
  type ChatKind,
  type ChatMessage,
  type ChatPeerSummary,
} from "../lib/api";
import { useIsWideViewport } from "../hooks/useIsWideViewport";
import type { UseAgentChatUnreadResult } from "../hooks/useAgentChatUnread";
import { statusDotClass } from "../lib/statusDotClass";
import type { SessionResponse } from "../lib/types";
import { MobileAgentHub } from "./agent-chat/MobileAgentHub";

const POLL_INTERVAL_MS = 2500;
const MESSAGE_LIMIT = 50;
const MAX_RETAINED_MESSAGES = 250;
const BROADCAST_TARGET = "@all";

export interface AgentChatDrawerProps {
  onClose: () => void;
  activeSessionId?: string | null;
  focusedSessionId?: string | null;
  initialSessionId?: string | null;
  readOnly?: boolean;
  sessions?: SessionResponse[];
  onJumpToSession?: (sessionId: string) => void;
  unreadState?: UseAgentChatUnreadResult;
}

interface ReplyContext {
  seq: number;
  fromTitle: string;
  preview: string;
}

interface ComposerFeedback {
  tone: "success" | "error";
  text: string;
}

function mergeMessages(existing: ChatMessage[], incoming: ChatMessage[]): ChatMessage[] {
  if (incoming.length === 0) return existing;
  const bySeq = new Map<number, ChatMessage>();
  for (const msg of existing) bySeq.set(msg.seq, msg);
  for (const msg of incoming) bySeq.set(msg.seq, msg);
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > MAX_RETAINED_MESSAGES ? sorted.slice(-MAX_RETAINED_MESSAGES) : sorted;
}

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
    date.getFullYear() === now.getFullYear() && date.getMonth() === now.getMonth() && date.getDate() === now.getDate();
  return sameDay ? SAME_DAY_TIME_FMT.format(date) : OTHER_DAY_TIME_FMT.format(date);
}

function kindBadge(msg: ChatMessage): { label: string; className: string } | null {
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
        label: msg.to_group ? `@group:${msg.to_group}` : "all",
        className: "bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/30",
      };
    case "message":
      return null;
  }
}

const PEER_RAIL_PALETTE = [
  "border-l-accent-500",
  "border-l-sky-500",
  "border-l-violet-500",
  "border-l-emerald-500",
  "border-l-rose-500",
  "border-l-indigo-500",
  "border-l-cyan-500",
  "border-l-amber-500",
] as const;

function senderRailClass(fromId: string): string {
  if (fromId === "human") return "border-l-brand-500";
  let hash = 2166136261;
  for (let i = 0; i < fromId.length; i += 1) {
    hash ^= fromId.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return PEER_RAIL_PALETTE[(hash >>> 0) % PEER_RAIL_PALETTE.length]!;
}

interface ThreadIndex {
  rootBySeq: Map<number, number>;
  membersByRoot: Map<number, Set<number>>;
}

function buildThreadIndex(messages: ChatMessage[]): ThreadIndex {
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

type ChatBodyToken =
  | { kind: "text"; value: string }
  | { kind: "code"; value: string }
  | { kind: "command"; value: string }
  | { kind: "path"; value: string }
  | { kind: "mention"; value: string }
  | { kind: "ref"; value: string; seq: number };

// Negative lookbehind assertions anchor path, @mention, and #ref branches to
// valid left boundaries so the engine never backtracks quadratically across
// long alphanumeric/JWT/slash runs and never needs manual `lastIndex` rewinds.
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

function tokenizeMessageBody(body: string): ChatBodyToken[] {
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

const ChatMessageBody = memo(function ChatMessageBody({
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
            className="rounded border border-surface-700/60 bg-surface-800/80 px-1 py-0.5 font-mono text-[0.86em] text-accent-500"
          >
            {tok.value}
          </code>
        );
      case "command":
        return (
          <span
            key={index}
            data-chat-token="command"
            className="inline-flex items-baseline rounded border border-accent-500/35 bg-accent-500/12 px-1.5 py-0.5 font-mono text-[0.85em] font-medium text-accent-500"
          >
            {tok.value}
          </span>
        );
      case "path":
        return (
          <span
            key={index}
            data-chat-token="path"
            className="font-mono text-[0.88em] text-sky-500 underline decoration-sky-500/45 underline-offset-2"
          >
            {tok.value}
          </span>
        );
      case "mention":
        return (
          <span
            key={index}
            data-chat-token="mention"
            className="inline-flex items-baseline rounded-md border border-violet-500/35 bg-violet-500/14 px-1 py-0 font-mono text-[0.88em] font-medium text-violet-500"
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
            className="inline-flex items-baseline rounded border border-brand-500/40 bg-brand-500/15 px-1 py-0 font-mono text-[0.86em] font-semibold text-brand-500 transition-colors hover:border-brand-400/70 hover:bg-brand-500/25 cursor-pointer"
          >
            {tok.value}
          </button>
        );
    }
  });

  return <p className="mt-1.5 whitespace-pre-wrap break-words text-sm leading-relaxed text-text-primary">{nodes}</p>;
});

type ThreadCardState = "idle" | "active" | "dimmed";

const CARD_IDLE_CLASSES = ["border-surface-700/60", "bg-surface-850/70", "hover:border-surface-600/80"];
const CARD_DIMMED_CLASSES = ["border-surface-700/60", "bg-surface-850/70", "opacity-55"];
const CARD_ACTIVE_CLASSES = [
  "border-brand-500/50",
  "bg-surface-850/90",
  "ring-1",
  "ring-brand-500/30",
  "shadow-[0_0_12px_rgba(245,158,11,0.1)]",
];
const CARD_FOCUS_CLASSES = [
  "border-brand-400/75",
  "bg-surface-850",
  "ring-1",
  "ring-brand-400/50",
  "shadow-[0_0_16px_rgba(245,158,11,0.16)]",
];
const ALL_THREAD_CLASSES = Array.from(
  new Set([...CARD_IDLE_CLASSES, ...CARD_DIMMED_CLASSES, ...CARD_ACTIVE_CLASSES, ...CARD_FOCUS_CLASSES]),
);

function applyCardThreadState(node: HTMLElement, state: ThreadCardState, isFocus: boolean, isPinned: boolean) {
  node.dataset.threadState = state;
  if (isPinned) node.dataset.threadPinned = "true";
  else delete node.dataset.threadPinned;
  node.classList.remove(...ALL_THREAD_CLASSES);
  const nextClasses =
    state === "active"
      ? isFocus
        ? CARD_FOCUS_CLASSES
        : CARD_ACTIVE_CLASSES
      : state === "dimmed"
        ? CARD_DIMMED_CLASSES
        : CARD_IDLE_CLASSES;
  node.classList.add(...nextClasses);
}

interface ChatMessageCardProps {
  msg: ChatMessage;
  readOnly: boolean;
  onRegisterRef: (seq: number, node: HTMLElement | null) => void;
  onHoverEnter: (seq: number) => void;
  onHoverLeave: (seq: number) => void;
  onCardClick: (seq: number) => void;
  onJumpToMessage: (seq: number) => void;
  onStartReply: (msg: ChatMessage) => void;
}

const ChatMessageCard = memo(function ChatMessageCard({
  msg,
  readOnly,
  onRegisterRef,
  onHoverEnter,
  onHoverLeave,
  onCardClick,
  onJumpToMessage,
  onStartReply,
}: ChatMessageCardProps) {
  const badge = kindBadge(msg);
  const railClass = senderRailClass(msg.from_id);
  const formattedTs = useMemo(() => formatTimestamp(msg.ts), [msg.ts]);
  const cardRef = useCallback(
    (node: HTMLElement | null) => {
      onRegisterRef(msg.seq, node);
    },
    [onRegisterRef, msg.seq],
  );

  return (
    <article
      ref={cardRef}
      onMouseEnter={() => onHoverEnter(msg.seq)}
      onMouseLeave={() => onHoverLeave(msg.seq)}
      onClick={() => onCardClick(msg.seq)}
      data-testid={`chat-message-${msg.seq}`}
      data-thread-state="idle"
      className={`rounded-lg border border-l-2 px-3 py-2.5 transition-[opacity,border-color,background-color,box-shadow] duration-150 ${railClass} border-surface-700/60 bg-surface-850/70 hover:border-surface-600/80`}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        <span className="font-mono text-[11px] text-text-dim">#{msg.seq}</span>
        <span className="font-medium text-text-primary truncate max-w-[160px]" title={msg.from_title}>
          {msg.from_title}
        </span>
        <span className="font-mono text-[10px] text-text-dim">({msg.from_tool})</span>
        <span className="text-text-dim" aria-hidden="true">
          →
        </span>
        <span className="text-text-secondary truncate max-w-[160px]" title={msg.to_title}>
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
              className={`inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 font-mono text-[10px] leading-none transition-all hover:brightness-110 cursor-pointer ${badge.className}`}
            >
              <span aria-hidden="true">↳</span>
              <span>{badge.label}</span>
            </button>
          ) : (
            <span className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] leading-none ${badge.className}`}>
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
            className="inline-flex items-center gap-0.5 rounded-full bg-status-running/15 px-1.5 py-0.5 font-mono text-[10px] leading-none text-status-running ring-1 ring-status-running/30 transition-all hover:brightness-110 cursor-pointer"
          >
            <span aria-hidden="true">↳</span>
            <span>#{msg.reply_to}</span>
          </button>
        )}
        {!msg.delivered && (
          <span className="rounded-full bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] leading-none text-text-dim">
            inbox
          </span>
        )}
        <span className="ml-auto flex items-center gap-2 shrink-0">
          <time dateTime={msg.ts} title={msg.ts} className="font-mono text-[10px] text-text-dim">
            {formattedTs}
          </time>
          {!readOnly && (
            <button
              type="button"
              onClick={(event) => {
                event.stopPropagation();
                onStartReply(msg);
              }}
              className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] text-text-muted transition-colors hover:bg-surface-700/70 hover:text-text-primary cursor-pointer"
              aria-label={`Reply to #${msg.seq}`}
            >
              <Reply className="h-3 w-3" />
              Reply
            </button>
          )}
        </span>
      </div>
      <ChatMessageBody body={msg.body} onJumpToMessage={onJumpToMessage} />
    </article>
  );
});

export function AgentChatDrawer({
  onClose,
  activeSessionId = null,
  focusedSessionId = null,
  initialSessionId = null,
  readOnly = false,
  sessions = [],
  onJumpToSession,
  unreadState,
}: AgentChatDrawerProps) {
  const isWide = useIsWideViewport();
  const isNarrow = typeof window !== "undefined" && typeof window.matchMedia === "function" && !isWide;
  const resolvedFocusSessionId = focusedSessionId ?? initialSessionId ?? null;

  if (isNarrow) {
    return (
      <div
        className="fixed inset-x-0 z-[90] flex flex-col bg-surface-900 pt-[env(safe-area-inset-top)]"
        style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
        data-testid="agent-chat-backdrop"
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-label="Agent Chat"
          tabIndex={-1}
          onKeyDown={(event) => {
            event.stopPropagation();
            if (event.key === "Escape") {
              event.preventDefault();
              onClose();
            }
          }}
          data-local-keyboard-scope
          className="flex min-h-0 flex-1 flex-col overflow-hidden outline-none"
          data-testid="agent-chat-drawer"
        >
          <MobileAgentHub
            sessions={sessions}
            selectedSessionId={activeSessionId}
            focusSessionId={resolvedFocusSessionId}
            unreadState={unreadState}
            readOnly={readOnly}
            onClose={onClose}
            onJumpToSession={
              onJumpToSession
                ? (sessionId) => {
                    onJumpToSession(sessionId);
                    onClose();
                  }
                : undefined
            }
          />
        </div>
      </div>
    );
  }

  return (
    <DesktopAgentChatDrawer
      onClose={onClose}
      activeSessionId={activeSessionId}
      focusedSessionId={resolvedFocusSessionId}
      readOnly={readOnly}
    />
  );
}

function DesktopAgentChatDrawer({
  onClose,
  activeSessionId = null,
  focusedSessionId = null,
  readOnly = false,
}: AgentChatDrawerProps) {
  const [profile, setProfile] = useState<string | null>(null);
  const [peers, setPeers] = useState<ChatPeerSummary[]>([]);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [selectedPeerId, setSelectedPeerId] = useState<string | null>(focusedSessionId ?? null);
  const [refreshNonce, setRefreshNonce] = useState(0);

  const [composerTarget, setComposerTarget] = useState<string>(focusedSessionId ?? activeSessionId ?? BROADCAST_TARGET);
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
  const selectedPeerIdRef = useRef<string | null>(null);
  const hoveredThreadSeqRef = useRef<number | null>(null);
  const pinnedThreadSeqRef = useRef<number | null>(null);
  const threadIndexRef = useRef<ThreadIndex>({ rootBySeq: new Map(), membersByRoot: new Map() });
  const unmountControllerRef = useRef<AbortController | null>(null);

  useEffect(() => {
    selectedPeerIdRef.current = selectedPeerId;
  }, [selectedPeerId]);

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
    dialogRef.current?.focus();
    const controller = new AbortController();
    unmountControllerRef.current = controller;
    return () => {
      controller.abort();
      unmountControllerRef.current = null;
    };
  }, []);

  // Load peers + messages on open/filter change/manual refresh, and poll
  // `GET /api/chat/messages?since_seq=...` every ~2.5s strictly while mounted
  // and visible (pausing on `document.visibilityState === "hidden"`).
  useEffect(() => {
    const controller = new AbortController();
    let cancelled = false;
    let pollInFlight = false;
    let tickCount = 0;
    let intervalId: number | null = null;
    latestSeqRef.current = 0;

    const isHidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";

    const runPoll = () => {
      if (cancelled || pollInFlight || isHidden()) return;
      pollInFlight = true;
      tickCount += 1;
      const shouldRefreshPeers = tickCount % 2 === 0;

      const msgPromise = fetchChatMessages({
        peerId: selectedPeerId,
        sinceSeq: latestSeqRef.current,
        limit: MESSAGE_LIMIT,
        signal: controller.signal,
      });
      const peersPromise = shouldRefreshPeers
        ? fetchChatPeers({ signal: controller.signal }).catch(() => null)
        : Promise.resolve(null);

      void Promise.all([msgPromise, peersPromise])
        .then(([msgsRes, peersRes]) => {
          if (cancelled) return;
          if (msgsRes.latest_seq > latestSeqRef.current) {
            latestSeqRef.current = msgsRes.latest_seq;
          }
          if (msgsRes.messages.length > 0) {
            setMessages((prev) => mergeMessages(prev, msgsRes.messages));
            scheduleScrollToBottom();
          }
          if (peersRes) {
            applyPeers(peersRes.peers);
            setProfile((current) => current ?? peersRes.profile);
          }
          setLoadError((current) => (current === null ? current : null));
        })
        .catch((reason: unknown) => {
          if (cancelled || (reason as { name?: string }).name === "AbortError") return;
          setLoadError(reason instanceof Error ? reason.message : "Failed to refresh agent chat");
        })
        .finally(() => {
          pollInFlight = false;
        });
    };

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
        runPoll();
      }, POLL_INTERVAL_MS);
    };

    const loadInitial = async () => {
      pollInFlight = true;
      try {
        const [peersRes, msgsRes] = await Promise.all([
          fetchChatPeers({ signal: controller.signal }),
          fetchChatMessages({
            peerId: selectedPeerId,
            limit: MESSAGE_LIMIT,
            signal: controller.signal,
          }),
        ]);
        if (cancelled) return;
        setProfile(msgsRes.profile || peersRes.profile);
        applyPeers(peersRes.peers);
        setMessages(
          msgsRes.messages.length > MAX_RETAINED_MESSAGES
            ? msgsRes.messages.slice(-MAX_RETAINED_MESSAGES)
            : msgsRes.messages,
        );
        latestSeqRef.current = msgsRes.latest_seq;
        setLoadError(null);
        scheduleScrollToBottom();
      } catch (reason: unknown) {
        if (cancelled || (reason as { name?: string }).name === "AbortError") return;
        setLoadError(reason instanceof Error ? reason.message : "Failed to load agent chat");
      } finally {
        pollInFlight = false;
        if (!cancelled) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    };

    void loadInitial();
    startPolling();

    const handleVisibilityChange = () => {
      if (cancelled) return;
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        runPoll();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      cancelled = true;
      stopPolling();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
      controller.abort();
    };
  }, [selectedPeerId, refreshNonce, applyPeers, scheduleScrollToBottom]);

  const activePeerCount = useMemo(() => peers.filter((p) => p.state === "live").length, [peers]);

  const effectiveTarget = useMemo(() => {
    if (composerTarget === BROADCAST_TARGET) return BROADCAST_TARGET;
    if (peers.some((p) => p.id === composerTarget)) return composerTarget;
    if (replyContext) return composerTarget;
    return peers.length === 0 ? BROADCAST_TARGET : composerTarget;
  }, [composerTarget, peers, replyContext]);

  const targetKnownInPeers = useMemo(
    () => effectiveTarget === BROADCAST_TARGET || peers.some((p) => p.id === effectiveTarget),
    [effectiveTarget, peers],
  );

  const selectedTargetTitle = useMemo(() => {
    if (effectiveTarget === BROADCAST_TARGET) return "@all";
    const match = peers.find((p) => p.id === effectiveTarget);
    if (match) return match.title;
    if (replyContext) return replyContext.fromTitle;
    return effectiveTarget;
  }, [effectiveTarget, peers, replyContext]);

  const threadIndex = useMemo(() => buildThreadIndex(messages), [messages]);

  const syncThreadHighlights = useCallback(() => {
    const pinnedSeq = pinnedThreadSeqRef.current;
    const activeSeq = pinnedSeq ?? hoveredThreadSeqRef.current;
    const index = threadIndexRef.current;
    let activeSet: Set<number> | null = null;
    if (activeSeq !== null) {
      const rootSeq = index.rootBySeq.get(activeSeq) ?? activeSeq;
      activeSet = index.membersByRoot.get(rootSeq) ?? new Set<number>([activeSeq]);
    }
    for (const [seq, node] of messageRefs.current.entries()) {
      const state: ThreadCardState = activeSet === null ? "idle" : activeSet.has(seq) ? "active" : "dimmed";
      applyCardThreadState(node, state, activeSeq === seq, pinnedSeq === seq);
    }
  }, []);

  useLayoutEffect(() => {
    threadIndexRef.current = threadIndex;
    syncThreadHighlights();
  }, [threadIndex, readOnly, syncThreadHighlights]);

  const handleRegisterMessageRef = useCallback((seq: number, node: HTMLElement | null) => {
    if (node) messageRefs.current.set(seq, node);
    else messageRefs.current.delete(seq);
  }, []);

  const handleCardMouseEnter = useCallback(
    (seq: number) => {
      if (pinnedThreadSeqRef.current !== null) return;
      if (hoveredThreadSeqRef.current === seq) return;
      hoveredThreadSeqRef.current = seq;
      syncThreadHighlights();
    },
    [syncThreadHighlights],
  );

  const handleCardMouseLeave = useCallback(
    (seq: number) => {
      if (pinnedThreadSeqRef.current !== null) return;
      if (hoveredThreadSeqRef.current !== seq) return;
      hoveredThreadSeqRef.current = null;
      syncThreadHighlights();
    },
    [syncThreadHighlights],
  );

  const handleJumpToMessage = useCallback(
    (seq: number) => {
      pinnedThreadSeqRef.current = seq;
      hoveredThreadSeqRef.current = null;
      syncThreadHighlights();
      const target = messageRefs.current.get(seq);
      if (target && typeof target.scrollIntoView === "function") {
        target.scrollIntoView({ behavior: "smooth", block: "center" });
      }
    },
    [syncThreadHighlights],
  );

  const handleCardClick = useCallback(
    (seq: number) => {
      const selection = typeof window !== "undefined" ? window.getSelection()?.toString() : "";
      if (selection) return;
      const next = pinnedThreadSeqRef.current === seq ? null : seq;
      pinnedThreadSeqRef.current = next;
      hoveredThreadSeqRef.current = null;
      syncThreadHighlights();
    },
    [syncThreadHighlights],
  );

  const handleFeedScroll = () => {
    const el = feedRef.current;
    if (!el) return;
    stickToBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };

  const handleRefresh = () => {
    setRefreshing(true);
    setLoadError(null);
    setRefreshNonce((n) => n + 1);
  };

  const handleSelectPeerFilter = (peerId: string | null) => {
    if (peerId === selectedPeerId) return;
    selectedPeerIdRef.current = peerId;
    latestSeqRef.current = 0;
    setSelectedPeerId(peerId);
    setMessages([]);
    pinnedThreadSeqRef.current = null;
    hoveredThreadSeqRef.current = null;
    syncThreadHighlights();
    setLoading(true);
    setLoadError(null);
    stickToBottomRef.current = true;
    if (!replyContext) {
      setComposerTarget(peerId ?? BROADCAST_TARGET);
    }
  };

  const handleStartReply = useCallback(
    (msg: ChatMessage) => {
      if (readOnly) return;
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
    },
    [readOnly],
  );

  const handleTargetChange = (nextTarget: string) => {
    setComposerTarget(nextTarget);
    if (nextTarget === BROADCAST_TARGET && replyContext) {
      setReplyContext(null);
    }
    setFeedback(null);
  };

  const handleSend = async () => {
    if (readOnly || sending) return;
    const trimmed = draft.trim();
    if (!trimmed) return;

    setSending(true);
    setFeedback(null);

    const isReply = replyContext !== null;
    const isBroadcast = !isReply && effectiveTarget === BROADCAST_TARGET;
    const kind: ChatKind = isReply ? "reply" : isBroadcast ? "broadcast" : composerKind;

    const unmountSignal = unmountControllerRef.current?.signal;
    const result = await sendChatMessage({
      to: isBroadcast ? BROADCAST_TARGET : effectiveTarget === BROADCAST_TARGET ? undefined : effectiveTarget,
      body: trimmed,
      kind,
      reply_to: replyContext?.seq,
      deliver: true,
      revive: true,
    });

    if (unmountSignal?.aborted) return;

    setSending(false);

    if (!result.ok) {
      setFeedback({ tone: "error", text: result.error ?? "Failed to send message" });
      return;
    }

    setDraft("");
    setReplyContext(null);
    stickToBottomRef.current = true;

    if (result.message) {
      const created = result.message;
      const currentPeerId = selectedPeerIdRef.current;
      const matchesCurrentFilter =
        currentPeerId === null ||
        created.from_id === currentPeerId ||
        created.to_id === currentPeerId ||
        created.to_id == null;
      if (matchesCurrentFilter) {
        if (created.seq > latestSeqRef.current) {
          latestSeqRef.current = created.seq;
        }
        setMessages((prev) => mergeMessages(prev, [created]));
        scheduleScrollToBottom();
      }
    }

    if (result.recipients) {
      const deliveredCount = result.recipients.filter((r) => r.delivered).length;
      const total = result.recipients.length;
      const seqLabel = result.message ? `#${result.message.seq}` : "";
      setFeedback({
        tone: "success",
        text:
          total === 0
            ? `Broadcast ${seqLabel} recorded (no active peers)`
            : `Broadcast ${seqLabel} delivered to ${deliveredCount}/${total} peer${total === 1 ? "" : "s"}`,
      });
    } else if (result.delivery) {
      const seqLabel = result.message ? `#${result.message.seq}` : "";
      const detail = result.delivery.woke_waiter
        ? "woke waiting peer"
        : result.delivery.note
          ? result.delivery.note
          : result.delivery.delivered
            ? "delivered"
            : "stored in inbox";
      setFeedback({
        tone: "success",
        text: `Sent ${seqLabel} — ${detail}`,
      });
    } else {
      setFeedback({ tone: "success", text: "Message sent" });
    }

    // Refresh peer list in the background to update unread/status indicators.
    if (!unmountSignal?.aborted) {
      void fetchChatPeers({ signal: unmountSignal })
        .then((res) => {
          if (!unmountSignal?.aborted) applyPeers(res.peers);
        })
        .catch(() => {});
    }
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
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
      ? "Broadcast to all active peers…"
      : composerKind === "ask"
        ? `Ask ${selectedTargetTitle}…`
        : `Message ${selectedTargetTitle}…`;

  return (
    <div
      className="fixed inset-0 z-[90] flex justify-end bg-black/55"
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
        data-local-keyboard-scope
        onMouseDown={(event) => event.stopPropagation()}
        className="flex h-full w-full max-w-xl flex-col overflow-hidden border-l border-surface-700/60 bg-surface-900 shadow-2xl outline-none pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]"
        data-testid="agent-chat-drawer"
      >
        {/* Header */}
        <header className="flex items-center gap-2.5 border-b border-surface-700/60 px-4 py-3 shrink-0">
          <MessageSquare className="h-4 w-4 text-brand-400 shrink-0" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <h2 id="agent-chat-title" className="font-mono text-sm font-semibold text-text-primary truncate">
                Agent Chat
              </h2>
              {profile && (
                <span className="rounded bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] text-text-dim border border-surface-700/60">
                  {profile}
                </span>
              )}
            </div>
            <p className="text-xs text-text-muted" data-testid="agent-chat-peer-count">
              {loading && peers.length === 0
                ? "Loading peers…"
                : `${activePeerCount} active peer${activePeerCount === 1 ? "" : "s"}`}
            </p>
          </div>
          <button
            type="button"
            onClick={handleRefresh}
            disabled={refreshing}
            className="flex h-8 w-8 items-center justify-center rounded-md text-text-muted transition-colors hover:bg-surface-800 hover:text-text-primary cursor-pointer disabled:opacity-50"
            title="Refresh chat"
            aria-label="Refresh chat"
          >
            <RefreshCw className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          <button
            type="button"
            onClick={onClose}
            className="flex h-8 w-8 items-center justify-center rounded-md text-text-muted transition-colors hover:bg-surface-800 hover:text-text-primary cursor-pointer"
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
          className="flex items-center gap-1.5 overflow-x-auto border-b border-surface-700/60 bg-surface-850/60 px-4 py-2 shrink-0"
        >
          <button
            type="button"
            role="tab"
            aria-selected={selectedPeerId === null}
            onClick={() => handleSelectPeerFilter(null)}
            className={`shrink-0 rounded-full px-2.5 py-1 font-mono text-xs transition-colors cursor-pointer ${
              selectedPeerId === null
                ? "bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/40"
                : "bg-surface-800 text-text-secondary hover:bg-surface-700/60 hover:text-text-primary"
            }`}
          >
            All
          </button>
          {peers.map((peer) => {
            const active = selectedPeerId === peer.id;
            return (
              <button
                key={peer.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => handleSelectPeerFilter(peer.id)}
                title={`${peer.title} · ${peer.tool} · ${peer.status}`}
                className={`flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1 text-xs transition-colors cursor-pointer ${
                  active
                    ? "bg-brand-600/20 text-text-primary ring-1 ring-brand-500/40"
                    : "bg-surface-800 text-text-secondary hover:bg-surface-700/60 hover:text-text-primary"
                }`}
              >
                <span className={`h-1.5 w-1.5 rounded-full shrink-0 ${statusDotClass(peer.status)}`} />
                <span className="max-w-[140px] truncate">{peer.title}</span>
                <span className="font-mono text-[10px] text-text-dim">{peer.tool}</span>
                {peer.unread > 0 && (
                  <span
                    className="rounded-full bg-brand-600/25 px-1.5 py-0.2 font-mono text-[10px] font-semibold text-brand-400"
                    aria-label={`${peer.unread} unread`}
                  >
                    {peer.unread}
                  </span>
                )}
              </button>
            );
          })}
        </div>

        {/* Error banner */}
        {loadError && (
          <div className="border-b border-status-error/30 bg-status-error/10 px-4 py-2 text-xs text-status-error shrink-0">
            {loadError}
          </div>
        )}

        {/* Scrollable message feed */}
        <main
          ref={feedRef}
          onScroll={handleFeedScroll}
          onClick={(event) => {
            if (event.target === event.currentTarget && pinnedThreadSeqRef.current !== null) {
              pinnedThreadSeqRef.current = null;
              hoveredThreadSeqRef.current = null;
              syncThreadHighlights();
            }
          }}
          className="min-h-0 flex-1 overflow-y-auto px-4 py-3 space-y-2.5"
          aria-label="Agent chat messages"
        >
          {loading && messages.length === 0 ? (
            <p className="py-12 text-center text-sm text-text-muted">Loading chat history…</p>
          ) : messages.length === 0 ? (
            <div className="py-12 text-center space-y-1.5">
              <p className="text-sm text-text-muted">
                {selectedPeerId ? "No chat messages for this peer yet." : "No agent chat messages yet."}
              </p>
              <p className="font-mono text-[11px] text-text-dim">
                Send a message below or run{" "}
                <span className="text-text-secondary">gato chat send &lt;peer&gt; &quot;...&quot;</span>
              </p>
            </div>
          ) : (
            messages.map((msg) => (
              <ChatMessageCard
                key={msg.seq}
                msg={msg}
                readOnly={readOnly}
                onRegisterRef={handleRegisterMessageRef}
                onHoverEnter={handleCardMouseEnter}
                onHoverLeave={handleCardMouseLeave}
                onCardClick={handleCardClick}
                onJumpToMessage={handleJumpToMessage}
                onStartReply={handleStartReply}
              />
            ))
          )}
        </main>

        {/* Composer */}
        <footer className="border-t border-surface-700/60 bg-surface-850/80 px-4 py-3 shrink-0">
          {readOnly ? (
            <p className="text-center font-mono text-xs text-text-muted" data-testid="agent-chat-readonly">
              Read-only mode — sending messages is disabled.
            </p>
          ) : (
            <div className="space-y-2">
              <div className="flex flex-wrap items-center gap-2">
                <select
                  aria-label="Target peer"
                  value={effectiveTarget}
                  onChange={(event) => handleTargetChange(event.target.value)}
                  className="min-w-0 flex-1 rounded-md border border-surface-700/60 bg-surface-900 px-2.5 py-1.5 font-mono text-xs text-text-primary outline-none focus:border-brand-500"
                >
                  <option value={BROADCAST_TARGET}>@all (broadcast)</option>
                  {!targetKnownInPeers && <option value={effectiveTarget}>{selectedTargetTitle}</option>}
                  {peers.map((peer) => (
                    <option key={peer.id} value={peer.id}>
                      {peer.title} ({peer.tool} · {peer.status})
                    </option>
                  ))}
                </select>

                {replyContext ? (
                  <span
                    className="inline-flex items-center gap-1.5 rounded-md bg-status-running/15 px-2 py-1 font-mono text-xs text-status-running ring-1 ring-status-running/30"
                    title={replyContext.preview}
                    data-testid="agent-chat-reply-badge"
                  >
                    <span>Reply #{replyContext.seq}</span>
                    <button
                      type="button"
                      onClick={() => setReplyContext(null)}
                      className="rounded p-0.5 hover:bg-status-running/20 cursor-pointer"
                      aria-label="Clear reply"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </span>
                ) : effectiveTarget === BROADCAST_TARGET ? (
                  <span className="rounded-md bg-brand-600/15 px-2 py-1 font-mono text-xs text-brand-400 ring-1 ring-brand-500/30">
                    Broadcast
                  </span>
                ) : (
                  <div
                    role="group"
                    aria-label="Message kind"
                    className="inline-flex rounded-md border border-surface-700/60 bg-surface-900 p-0.5 font-mono text-xs"
                  >
                    <button
                      type="button"
                      onClick={() => setComposerKind("message")}
                      aria-pressed={composerKind === "message"}
                      className={`rounded px-2 py-0.5 transition-colors cursor-pointer ${
                        composerKind === "message"
                          ? "bg-surface-700 text-text-primary"
                          : "text-text-muted hover:text-text-secondary"
                      }`}
                    >
                      Message
                    </button>
                    <button
                      type="button"
                      onClick={() => setComposerKind("ask")}
                      aria-pressed={composerKind === "ask"}
                      className={`rounded px-2 py-0.5 transition-colors cursor-pointer ${
                        composerKind === "ask"
                          ? "bg-status-waiting/20 text-status-waiting"
                          : "text-text-muted hover:text-text-secondary"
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
                  className="min-h-[44px] max-h-36 flex-1 resize-y rounded-md border border-surface-700/60 bg-surface-900 px-3 py-2 text-[16px] md:text-sm text-text-primary placeholder:text-text-dim outline-none focus:border-brand-500 disabled:opacity-60"
                />
                <button
                  type="button"
                  onClick={() => void handleSend()}
                  disabled={sending || !draft.trim()}
                  className="inline-flex h-[44px] shrink-0 items-center gap-1.5 rounded-md bg-brand-600 px-3.5 text-xs font-semibold text-white transition-colors hover:bg-brand-500 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                  aria-label="Send message"
                >
                  <Send className="h-3.5 w-3.5" />
                  <span>{sending ? "Sending…" : "Send"}</span>
                </button>
              </div>

              <div className="flex items-center justify-between gap-2 text-[11px]">
                <span className="hidden md:inline font-mono text-text-dim">⌘/Ctrl+Enter to send · Esc to close</span>
                {feedback && (
                  <span
                    role={feedback.tone === "error" ? "alert" : "status"}
                    className={`truncate font-mono ${
                      feedback.tone === "error" ? "text-status-error" : "text-status-running"
                    }`}
                  >
                    {feedback.text}
                  </span>
                )}
              </div>
            </div>
          )}
        </footer>
      </div>
    </div>
  );
}
