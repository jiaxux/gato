import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { MessageSquare, RefreshCw, Reply, Send, X } from "lucide-react";
import {
  fetchChatMessages,
  fetchChatPeers,
  sendChatMessage,
  type ChatKind,
  type ChatMessage,
  type ChatPeerSummary,
} from "../lib/api";

const POLL_INTERVAL_MS = 2500;
const MESSAGE_LIMIT = 50;
const MAX_RETAINED_MESSAGES = 250;
const BROADCAST_TARGET = "@all";

interface Props {
  onClose: () => void;
  activeSessionId?: string | null;
  readOnly?: boolean;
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

function statusDotClass(status: string): string {
  switch (status.toLowerCase()) {
    case "running":
    case "active":
    case "starting":
      return "bg-status-running";
    case "waiting":
      return "bg-status-waiting";
    case "idle":
      return "bg-status-idle";
    case "error":
      return "bg-status-error";
    default:
      return "bg-text-dim";
  }
}

function formatTimestamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() && date.getMonth() === now.getMonth() && date.getDate() === now.getDate();
  if (sameDay) {
    return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  }
  return date.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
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

export function AgentChatDrawer({ onClose, activeSessionId = null, readOnly = false }: Props) {
  const [profile, setProfile] = useState<string | null>(null);
  const [peers, setPeers] = useState<ChatPeerSummary[]>([]);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [selectedPeerId, setSelectedPeerId] = useState<string | null>(null);
  const [refreshNonce, setRefreshNonce] = useState(0);

  const [composerTarget, setComposerTarget] = useState<string>(activeSessionId ?? BROADCAST_TARGET);
  const [composerKind, setComposerKind] = useState<"message" | "ask">("message");
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [feedback, setFeedback] = useState<ComposerFeedback | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);
  const feedRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const latestSeqRef = useRef(0);
  const stickToBottomRef = useRef(true);
  const peersFpRef = useRef("[]");
  const unmountControllerRef = useRef<AbortController | null>(null);

  const applyPeers = useCallback((nextPeers: ChatPeerSummary[]) => {
    const fp = JSON.stringify(nextPeers);
    if (fp === peersFpRef.current) return;
    peersFpRef.current = fp;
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
    setSelectedPeerId(peerId);
    setLoading(true);
    setLoadError(null);
    stickToBottomRef.current = true;
    if (!replyContext) {
      setComposerTarget(peerId ?? BROADCAST_TARGET);
    }
  };

  const handleStartReply = (msg: ChatMessage) => {
    if (readOnly) return;
    let targetId = effectiveTarget;
    if (msg.from_id && msg.from_id !== "human") {
      targetId = msg.from_id;
    } else if (msg.to_id) {
      targetId = msg.to_id;
    } else if (peers.length > 0 && targetId === BROADCAST_TARGET) {
      targetId = peers[0]!.id;
    }
    setReplyContext({
      seq: msg.seq,
      fromTitle: msg.from_title,
      preview: msg.body.length > 60 ? `${msg.body.slice(0, 57)}…` : msg.body,
    });
    setComposerTarget(targetId);
    setFeedback(null);
    textareaRef.current?.focus();
  };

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
        className="flex h-full w-full max-w-xl flex-col overflow-hidden border-l border-surface-700/60 bg-surface-900 shadow-2xl outline-none pb-[env(safe-area-inset-bottom)]"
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
            messages.map((msg) => {
              const badge = kindBadge(msg);
              return (
                <article
                  key={msg.seq}
                  className="rounded-lg border border-surface-700/60 bg-surface-850/70 px-3 py-2.5 transition-colors hover:border-surface-600/80"
                  data-testid={`chat-message-${msg.seq}`}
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
                    {badge && (
                      <span
                        className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] leading-none ${badge.className}`}
                      >
                        {badge.label}
                      </span>
                    )}
                    {!msg.delivered && (
                      <span className="rounded-full bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] leading-none text-text-dim">
                        inbox
                      </span>
                    )}
                    <span className="ml-auto flex items-center gap-2 shrink-0">
                      <time dateTime={msg.ts} title={msg.ts} className="font-mono text-[10px] text-text-dim">
                        {formatTimestamp(msg.ts)}
                      </time>
                      {!readOnly && (
                        <button
                          type="button"
                          onClick={() => handleStartReply(msg)}
                          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] text-text-muted transition-colors hover:bg-surface-700/70 hover:text-text-primary cursor-pointer"
                          aria-label={`Reply to #${msg.seq}`}
                        >
                          <Reply className="h-3 w-3" />
                          Reply
                        </button>
                      )}
                    </span>
                  </div>
                  <p className="mt-1.5 whitespace-pre-wrap break-words text-sm leading-relaxed text-text-primary">
                    {msg.body}
                  </p>
                </article>
              );
            })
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
                  className="min-h-[44px] max-h-36 flex-1 resize-y rounded-md border border-surface-700/60 bg-surface-900 px-3 py-2 text-sm text-text-primary placeholder:text-text-dim outline-none focus:border-brand-500 disabled:opacity-60"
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
                <span className="font-mono text-text-dim">⌘/Ctrl+Enter to send · Esc to close</span>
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
