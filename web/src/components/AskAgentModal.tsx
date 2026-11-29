import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Check, MessageSquare, RefreshCw, Send, X } from "lucide-react";
import { fetchChatPeers, instructAgentChat, type ChatPeerSummary } from "../lib/api";
import { reportInfo } from "../lib/toastBus";

export interface AskAgentSessionSeed {
  id: string;
  title: string;
  tool: string;
}

interface Props {
  /** Session the user right-clicked on. Starts as the asker (`from`),
   *  and flips to the target (`to`) when the user clicks Flip (`⇄`). */
  initialSession: AskAgentSessionSeed;
  onClose: () => void;
  /** Optional handoff to open the full AgentChatDrawer history log. */
  onOpenChatLog?: () => void;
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

export function AskAgentModal({ initialSession, onClose, onOpenChatLog }: Props) {
  const [peers, setPeers] = useState<ChatPeerSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refreshNonce, setRefreshNonce] = useState(0);

  const [selectedPeerId, setSelectedPeerId] = useState<string | null>(null);
  const [flipped, setFlipped] = useState(false);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);

  const inputRef = useRef<HTMLTextAreaElement>(null);
  const peerButtonRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    inputRef.current?.focus();
    return () => {
      mountedRef.current = false;
      previousFocusRef.current?.focus?.();
    };
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    let cancelled = false;

    void fetchChatPeers({ includeInactive: false, signal: controller.signal })
      .then((res) => {
        if (cancelled) return;
        setPeers(res.peers);
        setLoadError(null);
      })
      .catch((reason: unknown) => {
        if (cancelled || (reason as { name?: string }).name === "AbortError") return;
        setLoadError(reason instanceof Error ? reason.message : "Failed to load active sessions");
      })
      .finally(() => {
        if (!cancelled) {
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [refreshNonce]);

  const otherPeers = useMemo(() => peers.filter((peer) => peer.id !== initialSession.id), [peers, initialSession.id]);

  const selectedPeer = useMemo(() => {
    if (otherPeers.length === 0) return null;
    if (selectedPeerId) {
      const match = otherPeers.find((peer) => peer.id === selectedPeerId);
      if (match) return match;
    }
    return otherPeers[0] ?? null;
  }, [otherPeers, selectedPeerId]);

  const source: AskAgentSessionSeed | null = flipped
    ? selectedPeer
      ? { id: selectedPeer.id, title: selectedPeer.title, tool: selectedPeer.tool }
      : null
    : initialSession;

  const target: AskAgentSessionSeed | null = flipped
    ? initialSession
    : selectedPeer
      ? { id: selectedPeer.id, title: selectedPeer.title, tool: selectedPeer.tool }
      : null;

  const canSubmit = !sending && !!source && !!target && draft.trim().length > 0;

  const selectPeerByOffset = (delta: number) => {
    if (otherPeers.length === 0) return;
    const currentIndex = selectedPeer ? otherPeers.findIndex((p) => p.id === selectedPeer.id) : 0;
    const base = currentIndex >= 0 ? currentIndex : 0;
    const nextIndex = (base + delta + otherPeers.length) % otherPeers.length;
    const nextPeer = otherPeers[nextIndex];
    if (!nextPeer) return;
    setSelectedPeerId(nextPeer.id);
    setSubmitError(null);
    const button = peerButtonRefs.current.get(nextPeer.id);
    if (button && typeof button.scrollIntoView === "function") {
      button.scrollIntoView({ block: "nearest" });
    }
  };

  const handleSelectPeer = (peerId: string) => {
    setSelectedPeerId(peerId);
    setSubmitError(null);
    inputRef.current?.focus();
  };

  const handleFlip = () => {
    if (!selectedPeer || sending) return;
    setFlipped((prev) => !prev);
    setSubmitError(null);
    inputRef.current?.focus();
  };

  const handleRetryLoad = () => {
    setLoading(true);
    setLoadError(null);
    setRefreshNonce((n) => n + 1);
  };

  const handleSubmit = async () => {
    if (!canSubmit || !source || !target) return;
    const goal = draft.trim();
    if (!goal) return;

    setSending(true);
    setSubmitError(null);

    const result = await instructAgentChat({
      from: source.id,
      to: target.id,
      goal,
      revive: true,
    });

    if (!mountedRef.current) return;

    if (!result.ok) {
      setSending(false);
      setSubmitError(result.error ?? "Failed to send chat instruction");
      inputRef.current?.focus();
      return;
    }

    const seqSuffix = result.message?.seq ? ` (#${result.message.seq})` : "";
    reportInfo(`Told ${source.title} to ask ${target.title}${seqSuffix}`);
    onClose();
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (!sending) onClose();
      return;
    }
    if (event.key === "ArrowDown") {
      event.preventDefault();
      selectPeerByOffset(1);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      selectPeerByOffset(-1);
    }
  };

  const onInputKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.nativeEvent.isComposing) {
      if (event.metaKey || event.ctrlKey || !event.shiftKey) {
        event.preventDefault();
        void handleSubmit();
      }
    }
  };

  return (
    <div
      className="fixed inset-0 z-[90] flex items-center justify-center bg-black/45 px-3 animate-fade-in"
      onMouseDown={() => !sending && onClose()}
      data-testid="ask-agent-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="ask-agent-modal-title"
        data-local-keyboard-scope
        data-testid="ask-agent-modal"
        onKeyDown={onDialogKeyDown}
        onMouseDown={(event) => event.stopPropagation()}
        className="liquid-glass-surface w-[440px] max-w-[94vw] overflow-hidden rounded-2xl outline-none animate-liquid-glass-pop origin-center"
      >
        {/* Header */}
        <header className="liquid-glass-divider flex items-center justify-between gap-2 border-b px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <MessageSquare className="h-4 w-4 shrink-0 text-brand-400" aria-hidden="true" />
            <h2 id="ask-agent-modal-title" className="truncate font-mono text-sm font-semibold text-text-primary">
              Chat with agent
            </h2>
          </div>
          <button
            type="button"
            onClick={() => !sending && onClose()}
            disabled={sending}
            className="liquid-glass-item flex h-7 w-7 items-center justify-center rounded-lg text-text-muted cursor-pointer disabled:opacity-50"
            title="Close (Esc)"
            aria-label="Close"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* Direction header + 1-click Flip */}
        <div className="liquid-glass-divider liquid-glass-subsurface flex items-center gap-2 border-b px-4 py-2">
          <p
            data-testid="ask-agent-direction"
            className="min-w-0 flex-1 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-text-secondary"
          >
            <span className="text-text-dim">Tell</span>
            <span
              data-testid="ask-agent-source"
              className="liquid-glass-field inline-flex max-w-[140px] items-center gap-1 rounded-lg px-2 py-0.5 font-medium text-text-primary border border-surface-700/45"
              title={source ? `${source.title} (${source.tool})` : undefined}
            >
              <span className="truncate">{source?.title ?? "…"}</span>
            </span>
            <span className="text-text-dim" aria-hidden="true">
              →
            </span>
            <span className="text-text-dim">ask</span>
            <span
              data-testid="ask-agent-target"
              className="inline-flex max-w-[140px] items-center gap-1 rounded-lg bg-brand-600/18 px-2 py-0.5 font-medium text-brand-300 border border-brand-500/35"
              title={target ? `${target.title} (${target.tool})` : undefined}
            >
              <span className="truncate">{target?.title ?? "…"}</span>
            </span>
          </p>
          <button
            type="button"
            onClick={handleFlip}
            disabled={!selectedPeer || sending}
            data-testid="ask-agent-flip"
            title="Flip direction (swap who asks whom)"
            aria-label="Flip direction"
            className="liquid-glass-item liquid-glass-field inline-flex shrink-0 items-center gap-1 rounded-xl border border-surface-700/50 px-2.5 py-1 font-mono text-xs text-text-secondary hover:border-brand-500/50 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
          >
            <span aria-hidden="true">⇄</span>
            <span>Flip</span>
          </button>
        </div>

        {/* Body */}
        <div className="space-y-2.5 px-4 py-2.5">
          {/* Peer picker */}
          <div>
            <div className="mb-1 flex items-center justify-between">
              <span className="font-mono text-[11px] uppercase tracking-wider text-text-muted">
                {flipped ? "Session that will ask" : "Peer to ask"}
              </span>
              {!loading && otherPeers.length > 1 && (
                <span className="font-mono text-[10px] text-text-dim">↑/↓ to switch</span>
              )}
            </div>

            {loading ? (
              <div
                data-testid="ask-agent-peers-loading"
                className="liquid-glass-subsurface rounded-xl border border-surface-700/40 px-3 py-2.5 text-center text-xs text-text-muted"
              >
                Loading active peers…
              </div>
            ) : loadError ? (
              <div
                role="alert"
                data-testid="ask-agent-load-error"
                className="flex items-center justify-between gap-2 rounded-xl border border-status-error/30 bg-status-error/10 px-3 py-2 text-xs text-status-error"
              >
                <span className="min-w-0 truncate">{loadError}</span>
                <button
                  type="button"
                  onClick={handleRetryLoad}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 font-mono text-[11px] text-status-error hover:bg-status-error/15 cursor-pointer"
                >
                  <RefreshCw className="h-3 w-3" />
                  Retry
                </button>
              </div>
            ) : otherPeers.length === 0 ? (
              <div
                data-testid="ask-agent-no-peers"
                className="liquid-glass-subsurface rounded-xl border border-surface-700/40 px-3 py-2.5 text-center text-xs text-text-muted"
              >
                No other active sessions found in this profile.
              </div>
            ) : (
              <div
                role="listbox"
                aria-label={flipped ? "Select session that will ask" : "Select peer to ask"}
                data-testid="ask-agent-peer-list"
                className="liquid-glass-subsurface max-h-44 overflow-y-auto rounded-xl border border-surface-700/40 p-1 space-y-0.5"
              >
                {otherPeers.map((peer) => {
                  const isSelected = selectedPeer?.id === peer.id;
                  return (
                    <button
                      key={peer.id}
                      ref={(node) => {
                        if (node) peerButtonRefs.current.set(peer.id, node);
                        else peerButtonRefs.current.delete(peer.id);
                      }}
                      type="button"
                      role="option"
                      aria-selected={isSelected}
                      data-testid={`ask-agent-peer-${peer.id}`}
                      onClick={() => handleSelectPeer(peer.id)}
                      disabled={sending}
                      className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs cursor-pointer disabled:opacity-60 ${
                        isSelected
                          ? "bg-brand-600/20 text-text-primary ring-1 ring-inset ring-brand-500/45 transition-colors"
                          : "liquid-glass-item text-text-secondary"
                      }`}
                    >
                      <span
                        className={`h-2 w-2 shrink-0 rounded-full ${statusDotClass(peer.status)}`}
                        aria-hidden="true"
                      />
                      <span className="min-w-0 flex-1 truncate font-medium">{peer.title}</span>
                      <span className="liquid-glass-field shrink-0 rounded-md border border-surface-700/45 px-1.5 py-0.5 font-mono text-[10px] text-text-dim">
                        {peer.tool}
                      </span>
                      <span className="w-3.5 shrink-0 flex items-center justify-center text-brand-400">
                        {isSelected && <Check className="h-3.5 w-3.5" aria-hidden="true" />}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          {/* Prompt input */}
          <div>
            <label htmlFor="ask-agent-goal-input" className="sr-only">
              Instruction for agent chat
            </label>
            <textarea
              id="ask-agent-goal-input"
              ref={inputRef}
              value={draft}
              onChange={(event) => {
                setDraft(event.target.value);
                if (submitError) setSubmitError(null);
              }}
              onKeyDown={onInputKeyDown}
              rows={2}
              placeholder="e.g. ask this chat to learn how xxx works"
              disabled={sending}
              data-testid="ask-agent-input"
              className="liquid-glass-field w-full min-h-[52px] max-h-36 resize-y rounded-xl border border-surface-700/55 px-3 py-1.5 text-sm text-text-primary placeholder:text-text-dim outline-none transition-colors focus:border-brand-500 disabled:opacity-60"
            />
            {submitError && (
              <p role="alert" data-testid="ask-agent-error" className="mt-1.5 text-xs text-status-error">
                {submitError}
              </p>
            )}
          </div>
        </div>

        {/* Footer */}
        <footer className="liquid-glass-divider liquid-glass-subsurface flex items-center justify-between gap-2 border-t px-4 py-2">
          <div className="flex min-w-0 items-center gap-3">
            {onOpenChatLog && (
              <button
                type="button"
                onClick={onOpenChatLog}
                disabled={sending}
                data-testid="ask-agent-open-log"
                className="truncate font-mono text-[11px] text-text-muted underline-offset-2 transition-colors hover:text-brand-400 hover:underline cursor-pointer disabled:opacity-50"
              >
                Open chat log
              </button>
            )}
            <span className="hidden sm:inline font-mono text-[10px] text-text-dim">Enter to send · Esc</span>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={() => !sending && onClose()}
              disabled={sending}
              className="liquid-glass-item rounded-xl px-3 py-1.5 text-xs text-text-secondary cursor-pointer disabled:opacity-50"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => void handleSubmit()}
              disabled={!canSubmit}
              data-testid="ask-agent-submit"
              className="inline-flex items-center gap-1.5 rounded-xl bg-brand-600 px-3.5 py-1.5 text-xs font-semibold text-white shadow-sm transition-colors hover:bg-brand-500 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
            >
              <Send className="h-3.5 w-3.5" aria-hidden="true" />
              <span>{sending ? "Sending…" : "Send"}</span>
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}
