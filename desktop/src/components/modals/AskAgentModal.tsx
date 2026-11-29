import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { ArrowLeftRight, ArrowRight, Check, MessageSquare, RefreshCw, Send, X } from "lucide-react";
import { gatoIpc, type ChatPeerSummary } from "../../lib/ipc";
import { getToolIconPath, type AskAgentModalProps } from "../../lib/uiTypes";

interface PeerSeed {
  id: string;
  title: string;
  tool: string;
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
      return "bg-[var(--gato-accent)] shadow-[0_0_6px_rgb(var(--gato-accent-rgb)/0.55)]";
  }
}

const QUICK_STARTERS = [
  { id: "learn", label: "Learn", prefix: "ask this chat to learn " },
  { id: "review", label: "Review", prefix: "ask this chat to review " },
  { id: "sync", label: "Sync", prefix: "sync with this chat on " },
] as const;

export function AskAgentModal({
  open,
  sourceSession,
  sessions,
  profile,
  onClose,
  onOpenChatDrawer,
  onNotify,
}: AskAgentModalProps) {
  if (!open || !sourceSession) return null;
  return (
    <AskAgentModalInner
      sourceSession={sourceSession}
      sessions={sessions}
      profile={profile}
      onClose={onClose}
      onOpenChatDrawer={onOpenChatDrawer}
      onNotify={onNotify}
    />
  );
}

function AskAgentModalInner({
  sourceSession,
  sessions,
  profile,
  onClose,
  onOpenChatDrawer,
  onNotify,
}: Omit<AskAgentModalProps, "open" | "sourceSession"> & {
  sourceSession: NonNullable<AskAgentModalProps["sourceSession"]>;
}) {
  const effectiveProfile = profile || sourceSession.profile || undefined;

  // Immediate local fallback peers derived from live sessions so the dialog
  // feels zero-latency even before `listChatPeers` resolves.
  const fallbackPeers = useMemo<ChatPeerSummary[]>(
    () =>
      sessions
        .filter(
          (s) =>
            !s.archived_at &&
            !s.trashed_at &&
            (!effectiveProfile || !s.profile || s.profile === effectiveProfile),
        )
        .map((s) => ({
          id: s.id,
          title: s.title,
          tool: s.tool,
          status: s.status,
          state: "live",
          group: s.group_path,
          path: s.project_path,
          is_self: s.id === sourceSession.id,
          is_structured: s.view === "structured",
          unread: s.chat_unread,
        })),
    [sessions, effectiveProfile, sourceSession.id],
  );

  const [peers, setPeers] = useState<ChatPeerSummary[]>(fallbackPeers);
  const [loading, setLoading] = useState(fallbackPeers.length <= 1);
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
    let cancelled = false;

    void gatoIpc
      .listChatPeers(false, effectiveProfile)
      .then((res) => {
        if (cancelled) return;
        setPeers(res.peers);
        setLoadError(null);
      })
      .catch((reason: unknown) => {
        if (cancelled) return;
        if (fallbackPeers.length <= 1) {
          setLoadError(
            reason instanceof Error
              ? reason.message
              : "Failed to load active sessions",
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [effectiveProfile, refreshNonce, fallbackPeers.length]);

  const initialSeed: PeerSeed = useMemo(
    () => ({
      id: sourceSession.id,
      title: sourceSession.title,
      tool: sourceSession.tool,
    }),
    [sourceSession.id, sourceSession.title, sourceSession.tool],
  );

  const otherPeers = useMemo(
    () => peers.filter((peer) => peer.id !== sourceSession.id),
    [peers, sourceSession.id],
  );

  const selectedPeer = useMemo(() => {
    if (otherPeers.length === 0) return null;
    if (selectedPeerId) {
      const match = otherPeers.find((peer) => peer.id === selectedPeerId);
      if (match) return match;
    }
    return otherPeers[0] ?? null;
  }, [otherPeers, selectedPeerId]);

  const source: PeerSeed | null = flipped
    ? selectedPeer
      ? { id: selectedPeer.id, title: selectedPeer.title, tool: selectedPeer.tool }
      : null
    : initialSeed;

  const target: PeerSeed | null = flipped
    ? initialSeed
    : selectedPeer
      ? { id: selectedPeer.id, title: selectedPeer.title, tool: selectedPeer.tool }
      : null;

  const canSubmit = !sending && !!source && !!target && draft.trim().length > 0;

  const selectPeerByOffset = (delta: number) => {
    if (otherPeers.length === 0) return;
    const currentIndex = selectedPeer
      ? otherPeers.findIndex((p) => p.id === selectedPeer.id)
      : 0;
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

    try {
      const result = await gatoIpc.instructChatAgent({
        from: source.id,
        to: target.id,
        goal,
        revive: true,
        profile: effectiveProfile,
      });

      if (!mountedRef.current) return;
      const seqSuffix = result.message?.seq ? ` (#${result.message.seq})` : "";
      onNotify(
        `Told ${source.title} to ask ${target.title}${seqSuffix}`,
        "success",
        source.tool,
      );
      onClose();
    } catch (err) {
      if (!mountedRef.current) return;
      setSending(false);
      setSubmitError(
        err instanceof Error ? err.message : "Failed to send chat instruction",
      );
      inputRef.current?.focus();
    }
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (!sending) onClose();
      return;
    }
    // `Tab` flips direction smoothly without losing prompt focus.
    if (event.key === "Tab" && !event.shiftKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      handleFlip();
      return;
    }
    // `Alt+1..9` OR `Cmd+1..9` instant peer pick!
    if (!sending && (event.altKey || event.metaKey) && !event.ctrlKey) {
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

  const sourceIcon = getToolIconPath(source?.tool);
  const targetIcon = getToolIconPath(target?.tool);

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] px-3"
      onMouseDown={() => !sending && onClose()}
      data-testid="ask-agent-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="ask-agent-modal-title"
        data-testid="ask-agent-modal"
        onKeyDown={onDialogKeyDown}
        onMouseDown={(event) => event.stopPropagation()}
        className="liquid-glass-menu w-[460px] max-w-[94vw] overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex items-center justify-between gap-2 border-b border-[var(--glass-edge)] px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <MessageSquare
              className="h-4 w-4 shrink-0 text-[var(--gato-accent)]"
              aria-hidden="true"
            />
            <h2
              id="ask-agent-modal-title"
              className="truncate font-mono text-sm font-semibold text-[var(--gato-text)]"
            >
              Chat with agent
            </h2>
          </div>
          <button
            type="button"
            onClick={() => !sending && onClose()}
            disabled={sending}
            className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            title="Close (Esc)"
            aria-label="Close"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* Colored directional flow pill + Tab / ⇄ Flip */}
        <div className="flex items-center gap-2 border-b border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-4 py-2.5">
          <div
            data-testid="ask-agent-direction"
            className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 text-xs"
          >
            <span
              data-testid="ask-agent-source"
              className="liquid-glass-pill inline-flex max-w-[162px] items-center gap-1.5 rounded-full px-2.5 py-0.5 font-medium text-[var(--gato-text)]"
              title={source ? `${source.title} · ${source.tool}` : undefined}
            >
              <span
                data-testid="ask-agent-source-dot"
                data-tool={source?.tool}
                className={`h-2 w-2 shrink-0 rounded-full ${toolDotClass(source?.tool)}`}
                aria-hidden="true"
              />
              {sourceIcon && (
                <img
                  src={sourceIcon}
                  alt=""
                  className="h-3.5 w-3.5 shrink-0 rounded-[4px] object-contain"
                />
              )}
              <span className="truncate">{source?.title ?? "…"}</span>
              {source?.tool && (
                <span className="shrink-0 font-mono text-[10px] text-[var(--gato-hint)]">
                  · {source.tool}
                </span>
              )}
            </span>
            <span className="sr-only">asks</span>
            <ArrowRight
              className="h-3.5 w-3.5 shrink-0 text-[var(--gato-waiting)]"
              aria-hidden="true"
            />
            <span
              data-testid="ask-agent-target"
              className="inline-flex max-w-[162px] items-center gap-1.5 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2.5 py-0.5 font-medium text-[var(--gato-accent)] shadow-[0_0_12px_rgb(var(--gato-accent-rgb)/0.14)]"
              title={target ? `${target.title} · ${target.tool}` : undefined}
            >
              <span
                data-testid="ask-agent-target-dot"
                data-tool={target?.tool}
                className={`h-2 w-2 shrink-0 rounded-full ${toolDotClass(target?.tool)}`}
                aria-hidden="true"
              />
              {targetIcon && (
                <img
                  src={targetIcon}
                  alt=""
                  className="h-3.5 w-3.5 shrink-0 rounded-[4px] object-contain"
                />
              )}
              <span className="truncate">{target?.title ?? "…"}</span>
              {target?.tool && (
                <span className="shrink-0 font-mono text-[10px] opacity-75">
                  · {target.tool}
                </span>
              )}
            </span>
          </div>
          <button
            type="button"
            onClick={handleFlip}
            disabled={!selectedPeer || sending}
            data-testid="ask-agent-flip"
            title="Flip direction (Tab)"
            aria-label="Flip direction"
            className="liquid-glass-pill inline-flex shrink-0 items-center gap-1.5 rounded-xl px-2.5 py-1 font-mono text-xs text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
          >
            <ArrowLeftRight className="h-3 w-3 text-[var(--gato-dimmed)]" aria-hidden="true" />
            <span>Flip</span>
            <kbd className="gato-kbd ml-0.5 text-[9px]">Tab</kbd>
          </button>
        </div>

        {/* Body */}
        <div className="space-y-3 px-4 py-3">
          {/* Peer picker */}
          <div>
            <div className="mb-1.5 flex items-center justify-between">
              <span className="font-mono text-[11px] uppercase tracking-wider text-[var(--gato-dimmed)]">
                {flipped ? "Session that will ask" : "Peer to ask"}
              </span>
              {!loading && otherPeers.length > 1 && (
                <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                  ↑/↓ · ⌥/⌘+1–9
                </span>
              )}
            </div>

            {loading ? (
              <div
                data-testid="ask-agent-peers-loading"
                className="rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.45)] px-3 py-3 text-center text-xs text-[var(--gato-dimmed)]"
              >
                Loading active peers…
              </div>
            ) : loadError ? (
              <div
                role="alert"
                data-testid="ask-agent-load-error"
                className="flex items-center justify-between gap-2 rounded-xl border border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-3 py-2 text-xs text-[var(--gato-error)]"
              >
                <span className="min-w-0 truncate">{loadError}</span>
                <button
                  type="button"
                  onClick={handleRetryLoad}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 font-mono text-[11px] hover:bg-[rgb(var(--gato-error-rgb)/0.16)] cursor-pointer"
                >
                  <RefreshCw className="h-3 w-3" />
                  Retry
                </button>
              </div>
            ) : otherPeers.length === 0 ? (
              <div
                data-testid="ask-agent-no-peers"
                className="rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.45)] px-3 py-3 text-center text-xs text-[var(--gato-dimmed)]"
              >
                No other active sessions found in this profile.
              </div>
            ) : (
              <div
                role="listbox"
                aria-label={
                  flipped ? "Select session that will ask" : "Select peer to ask"
                }
                data-testid="ask-agent-peer-list"
                className="max-h-44 space-y-0.5 overflow-y-auto rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.45)] p-1"
              >
                {otherPeers.map((peer, index) => {
                  const isSelected = selectedPeer?.id === peer.id;
                  const iconPath = getToolIconPath(peer.tool);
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
                      className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer disabled:opacity-60 ${
                        isSelected
                          ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                          : "text-[var(--gato-dimmed)] hover:bg-[rgb(var(--gato-surface-rgb)/0.65)] hover:text-[var(--gato-text)]"
                      }`}
                    >
                      {index < 9 && (
                        <kbd
                          data-testid={`ask-agent-peer-hint-${index + 1}`}
                          aria-hidden="true"
                          className={`gato-kbd inline-flex h-4 min-w-[1rem] shrink-0 items-center justify-center px-1 leading-none ${
                            isSelected
                              ? "!border-[rgb(var(--gato-accent-rgb)/0.5)] !bg-[rgb(var(--gato-accent-rgb)/0.18)] !text-[var(--gato-accent)]"
                              : ""
                          }`}
                        >
                          {index + 1}
                        </kbd>
                      )}
                      <span
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{ backgroundColor: statusDotColor(peer.status) }}
                        aria-hidden="true"
                      />
                      {iconPath && (
                        <img
                          src={iconPath}
                          alt=""
                          className="h-3.5 w-3.5 shrink-0 rounded-sm object-contain"
                        />
                      )}
                      <span className="min-w-0 flex-1 truncate font-medium">
                        {peer.title}
                      </span>
                      <span className="shrink-0 rounded-md border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-hint)]">
                        {peer.tool}
                      </span>
                      <span className="flex w-3.5 shrink-0 items-center justify-center text-[var(--gato-accent)]">
                        {isSelected && (
                          <Check className="h-3.5 w-3.5" aria-hidden="true" />
                        )}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          {/* Starter chips + prompt input */}
          <div>
            <div
              className="mb-1.5 flex flex-wrap items-center gap-1.5"
              data-testid="ask-agent-starters"
            >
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
                        ? "border-[rgb(var(--gato-accent-rgb)/0.55)] bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]"
                        : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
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
              placeholder="e.g. ask this chat to learn how the auth flow works"
              disabled={sending}
              data-testid="ask-agent-input"
              className="min-h-[56px] max-h-36 w-full resize-y rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.72)] px-3 py-2 text-sm text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none transition-colors focus:border-[var(--gato-accent)] disabled:opacity-60"
            />
            {submitError && (
              <p
                role="alert"
                data-testid="ask-agent-error"
                className="mt-1.5 text-xs text-[var(--gato-error)]"
              >
                {submitError}
              </p>
            )}
          </div>
        </div>

        {/* Footer */}
        <footer className="flex items-center justify-between gap-2 border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.4)] px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-3">
            <button
              type="button"
              onClick={() => {
                onClose();
                onOpenChatDrawer();
              }}
              disabled={sending}
              data-testid="ask-agent-open-log"
              className="truncate font-mono text-[11px] text-[var(--gato-dimmed)] underline-offset-2 transition-colors hover:text-[var(--gato-accent)] hover:underline cursor-pointer disabled:opacity-50"
            >
              Open chat log
            </button>
            <span className="hidden items-center gap-1 font-mono text-[10px] text-[var(--gato-hint)] sm:inline-flex">
              <kbd className="gato-kbd">↵</kbd>
              <span>send</span>
              <span className="opacity-50">·</span>
              <kbd className="gato-kbd">Esc</kbd>
            </span>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={() => !sending && onClose()}
              disabled={sending}
              className="liquid-glass-pill rounded-xl px-3 py-1.5 text-xs text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => void handleSubmit()}
              disabled={!canSubmit}
              data-testid="ask-agent-submit"
              className="inline-flex items-center gap-1.5 rounded-xl bg-[var(--gato-accent)] px-3.5 py-1.5 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-all hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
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

export default AskAgentModal;
