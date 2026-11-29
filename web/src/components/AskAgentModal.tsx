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

function toolDotClass(tool: string | undefined): string {
  switch (tool?.toLowerCase()) {
    case "claude":
    case "claude-code":
      return "bg-amber-400 shadow-[0_0_6px_rgba(251,191,36,0.55)]";
    case "codex":
      return "bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.55)]";
    case "gemini":
    case "antigravity":
      return "bg-sky-400 shadow-[0_0_6px_rgba(56,189,248,0.55)]";
    case "opencode":
      return "bg-violet-400 shadow-[0_0_6px_rgba(167,139,250,0.55)]";
    case "cursor":
    case "aider":
      return "bg-rose-400 shadow-[0_0_6px_rgba(251,113,133,0.55)]";
    default:
      return "bg-accent-500 shadow-[0_0_6px_rgba(20,184,166,0.45)]";
  }
}

const QUICK_STARTERS = [
  { id: "learn", label: "Learn", prefix: "ask this chat to learn " },
  { id: "review", label: "Review", prefix: "ask this chat to review " },
  { id: "sync", label: "Sync", prefix: "sync with this chat on " },
] as const;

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

  const handleApplyStarter = (prefix: string) => {
    if (sending) return;
    setDraft(prefix);
    setSubmitError(null);
    const el = inputRef.current;
    if (el) {
      el.focus();
      const end = prefix.length;
      window.requestAnimationFrame(() => {
        const current = inputRef.current;
        if (current) {
          current.focus();
          current.setSelectionRange(end, end);
        }
      });
    }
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
    reportInfo(`Told ${source.title} to ask ${target.title}${seqSuffix}`, { tool: source.tool });
    onClose();
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (!sending) onClose();
      return;
    }
    if (!sending && event.altKey && !event.ctrlKey && !event.metaKey) {
      let digit: number | null = null;
      if (event.key >= "1" && event.key <= "9") {
        digit = Number(event.key);
      } else if (/^Digit[1-9]$/.test(event.code)) {
        digit = Number(event.code.slice(5));
      }
      if (digit !== null) {
        const peer = otherPeers[digit - 1];
        if (peer) {
          event.preventDefault();
          handleSelectPeer(peer.id);
          const button = peerButtonRefs.current.get(peer.id);
          if (button && typeof button.scrollIntoView === "function") {
            button.scrollIntoView({ block: "nearest" });
          }
        }
        return;
      }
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
          <div
            data-testid="ask-agent-direction"
            className="min-w-0 flex-1 flex flex-wrap items-center gap-1.5 text-xs text-text-secondary"
          >
            <span
              data-testid="ask-agent-source"
              className="liquid-glass-field inline-flex max-w-[148px] items-center gap-1.5 rounded-full border border-surface-700/50 px-2.5 py-0.5 font-medium text-text-primary"
              title={source ? `${source.title} (${source.tool})` : undefined}
            >
              <span
                data-testid="ask-agent-source-dot"
                data-tool={source?.tool}
                className={`h-2 w-2 shrink-0 rounded-full ${toolDotClass(source?.tool)}`}
                aria-hidden="true"
              />
              <span className="truncate">{source?.title ?? "…"}</span>
            </span>
            <span className="sr-only">asks</span>
            <span
              className="inline-flex shrink-0 items-center font-mono text-[10px] tracking-tighter text-brand-500 select-none"
              aria-hidden="true"
            >
              ━━▶
            </span>
            <span
              data-testid="ask-agent-target"
              className="inline-flex max-w-[148px] items-center gap-1.5 rounded-full border border-brand-500/40 bg-brand-600/18 px-2.5 py-0.5 font-medium text-brand-500 shadow-[0_0_10px_rgba(245,158,11,0.12)]"
              title={target ? `${target.title} (${target.tool})` : undefined}
            >
              <span
                data-testid="ask-agent-target-dot"
                data-tool={target?.tool}
                className={`h-2 w-2 shrink-0 rounded-full ${toolDotClass(target?.tool)}`}
                aria-hidden="true"
              />
              <span className="truncate">{target?.title ?? "…"}</span>
            </span>
          </div>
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
                <span className="font-mono text-[10px] text-text-dim">↑/↓ · Alt+1–9</span>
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
                {otherPeers.map((peer, index) => {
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
                      {index < 9 && (
                        <kbd
                          data-testid={`ask-agent-peer-hint-${index + 1}`}
                          aria-hidden="true"
                          className={`inline-flex h-4 min-w-[1rem] shrink-0 items-center justify-center rounded border px-1 font-mono text-[10px] leading-none ${
                            isSelected
                              ? "border-brand-500/45 bg-brand-500/15 text-brand-500"
                              : "border-surface-700/50 bg-surface-900/40 text-text-dim"
                          }`}
                        >
                          {index + 1}
                        </kbd>
                      )}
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
            <div className="mb-1.5 flex flex-wrap items-center gap-1.5" data-testid="ask-agent-starters">
              {QUICK_STARTERS.map((starter) => {
                const active = draft.startsWith(starter.prefix);
                return (
                  <button
                    key={starter.id}
                    type="button"
                    disabled={sending}
                    data-testid={`ask-agent-starter-${starter.id}`}
                    onClick={() => handleApplyStarter(starter.prefix)}
                    className={`inline-flex items-center rounded-full border px-2.5 py-0.5 font-mono text-[11px] font-medium transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-40 ${
                      active
                        ? "border-brand-500/50 bg-brand-500/18 text-brand-500"
                        : "liquid-glass-item liquid-glass-field border-surface-700/50 text-text-secondary hover:border-brand-500/40 hover:text-text-primary"
                    }`}
                  >
                    {starter.label}
                  </button>
                );
              })}
            </div>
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
