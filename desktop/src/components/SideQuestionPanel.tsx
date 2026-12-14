/**
 * Antigravity-style Side Question panel (`⌘E` / `Ctrl+E` / `/btw`) for Gato
 * Desktop Chat.
 *
 * Lets the user ask quick clarifying or exploratory side questions scoped to
 * the active session's conversation context & workspace WITHOUT interrupting,
 * stalling, or cluttering the main agent thread:
 * - Leaf-isolated streaming & rAF-batched delta flushing so live side tokens
 *   never re-render the main chat timeline.
 * - Multi-turn side Q&A history persisted per session (bounded LRU memory).
 * - Removable quote excerpt chip when opened from highlighted text or a message.
 * - 1-click "Quote in main chat" & "Copy" on any side answer.
 * - Strictly solid opaque surfaces (zero transparency / zero backdrop-filter).
 */

import React, {
  memo,
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import {
  AlertCircle,
  ArrowUp,
  Check,
  Copy,
  Loader2,
  MessageSquarePlus,
  Quote,
  RotateCcw,
  Square,
  Trash2,
  X,
} from "lucide-react";
import {
  gatoIpc,
  type ChatTimelineItem,
  type GatoSession,
  type SideQuestionEvent,
} from "../lib/ipc";
import type { LocalMediaInfo } from "../lib/mediaUrl";
import {
  buildSideQuestionContext,
  clearSideSessionState,
  createChatQuoteRef,
  formatQuoteSourceLabel,
  loadSideSessionState,
  peekSideSessionState,
  saveSideSessionState,
  toSideHistoryTurns,
  type ChatQuoteRef,
  type SideQuestionMessage,
} from "../lib/chatQuoteAndSide";
import { RichMessageContent } from "./RichMessageContent";

export interface SideQuestionCommandTrigger {
  id: number;
  sessionId?: string;
  quote?: ChatQuoteRef | null;
  initialQuestion?: string | null;
  autoSubmit?: boolean;
}

export interface SideQuestionPanelProps {
  open: boolean;
  session: GatoSession;
  /** Latest main timeline items used as read-only background context. */
  contextItems: readonly ChatTimelineItem[];
  artifactDir?: string | null;
  sshHost?: string | null;
  compact?: boolean;
  isMac?: boolean;
  /** Optional imperative trigger from selection popover, message button, `⌘E`, or `/btw`. */
  pendingCommand?: SideQuestionCommandTrigger | null;
  onClose: () => void;
  /** Inject a quote back into the main session composer. */
  onQuoteToMain: (quote: ChatQuoteRef) => void;
  onOpenFile?: (path: string) => void;
  onNotify: (message: string, tone?: "info" | "success" | "error") => void;
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
  /** Notify parent whether this session has saved side-question turns (for badge). */
  onMessageCountChange?: (sessionId: string, count: number) => void;
}

function formatAgentDisplay(agent: string | null | undefined): string {
  const lower = (agent ?? "").trim().toLowerCase();
  if (!lower) return "Assistant";
  if (lower === "antigravity" || lower === "agy") return "Antigravity";
  if (lower === "claude" || lower === "claude-code") return "Claude";
  if (lower === "codex") return "Codex";
  if (lower === "gemini") return "Gemini";
  if (lower === "opencode") return "OpenCode";
  if (lower === "copilot") return "Copilot";
  if (lower === "kimi") return "Kimi";
  return lower.charAt(0).toUpperCase() + lower.slice(1);
}

async function copyPlainText(text: string): Promise<boolean> {
  try {
    if (navigator?.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

let sideMsgSeq = 0;
function nextSideId(prefix: string): string {
  sideMsgSeq += 1;
  return `${prefix}-${Date.now()}-${sideMsgSeq}`;
}

export const SideQuestionPanel: React.FC<SideQuestionPanelProps> = memo(
  function SideQuestionPanel({
    open,
    session,
    contextItems,
    artifactDir,
    sshHost,
    compact = false,
    isMac = true,
    pendingCommand = null,
    onClose,
    onQuoteToMain,
    onOpenFile,
    onNotify,
    resolveMedia,
    onMessageCountChange,
  }) {
    const [stateSessionId, setStateSessionId] = useState<string>(session.id);
    const [messages, setMessages] = useState<SideQuestionMessage[]>(
      () => loadSideSessionState(session.id).messages,
    );
    const [pendingQuote, setPendingQuote] = useState<ChatQuoteRef | null>(
      () => loadSideSessionState(session.id).pendingQuote,
    );
    const [draft, setDraft] = useState<string>(
      () => loadSideSessionState(session.id).draft,
    );
    const [streamingRequestId, setStreamingRequestId] = useState<string | null>(
      null,
    );
    const [activeAgent, setActiveAgent] = useState<string | null>(null);
    const [copiedId, setCopiedId] = useState<string | null>(null);

    const mountedRef = useRef(true);
    const sessionIdRef = useRef(session.id);
    sessionIdRef.current = session.id;
    const contextItemsRef = useRef(contextItems);
    contextItemsRef.current = contextItems;
    const messagesRef = useRef(messages);
    messagesRef.current = messages;
    const pendingQuoteRef = useRef(pendingQuote);
    pendingQuoteRef.current = pendingQuote;
    const draftRef = useRef(draft);
    draftRef.current = draft;
    const activeRequestIdRef = useRef<string | null>(null);
    const activeAssistantMsgIdRef = useRef<string | null>(null);
    const pendingDeltaRef = useRef<string>("");
    const deltaRafRef = useRef<number | null>(null);
    const lastCommandIdRef = useRef<number>(0);

    const inputRef = useRef<HTMLTextAreaElement | null>(null);
    const scrollRef = useRef<HTMLDivElement | null>(null);
    const stickToBottomRef = useRef(true);
    const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    const flushPendingDelta = useCallback(() => {
      deltaRafRef.current = null;
      const chunk = pendingDeltaRef.current;
      const targetMsgId = activeAssistantMsgIdRef.current;
      if (!chunk || !targetMsgId || !mountedRef.current) return;
      pendingDeltaRef.current = "";
      setMessages((prev) => {
        const next = prev.map((m) =>
          m.id === targetMsgId ? { ...m, text: m.text + chunk } : m,
        );
        messagesRef.current = next;
        return next;
      });
    }, []);

    const cancelActiveStream = useCallback(
      (notifyCancel = false) => {
        const reqId = activeRequestIdRef.current;
        if (!reqId) return;
        activeRequestIdRef.current = null;
        pendingDeltaRef.current = "";
        if (
          deltaRafRef.current !== null &&
          typeof window !== "undefined" &&
          typeof window.cancelAnimationFrame === "function"
        ) {
          window.cancelAnimationFrame(deltaRafRef.current);
          deltaRafRef.current = null;
        }
        setStreamingRequestId(null);
        const assistantId = activeAssistantMsgIdRef.current;
        activeAssistantMsgIdRef.current = null;
        if (assistantId) {
          setMessages((prev) => {
            const next = prev.map((m) =>
              m.id === assistantId
                ? { ...m, streaming: false, cancelled: true }
                : m,
            );
            messagesRef.current = next;
            saveSideSessionState(sessionIdRef.current, {
              messages: next,
              pendingQuote: pendingQuoteRef.current,
              draft: draftRef.current,
            });
            return next;
          });
        }
        if (typeof gatoIpc.cancelSideQuestion === "function") {
          void gatoIpc.cancelSideQuestion(reqId).catch(() => {});
        }
        if (notifyCancel) {
          onNotify("Stopped side question", "info");
        }
      },
      [onNotify],
    );

    // Cleanup on unmount
    useEffect(() => {
      mountedRef.current = true;
      return () => {
        mountedRef.current = false;
        if (copyTimerRef.current) {
          clearTimeout(copyTimerRef.current);
          copyTimerRef.current = null;
        }
        if (
          deltaRafRef.current !== null &&
          typeof window !== "undefined" &&
          typeof window.cancelAnimationFrame === "function"
        ) {
          window.cancelAnimationFrame(deltaRafRef.current);
          deltaRafRef.current = null;
        }
        const reqId = activeRequestIdRef.current;
        if (reqId && typeof gatoIpc.cancelSideQuestion === "function") {
          activeRequestIdRef.current = null;
          void gatoIpc.cancelSideQuestion(reqId).catch(() => {});
        }
      };
    }, []);

    // Hydrate per-session side thread when switching sessions.
    // Track `hydratedSessionIdRef` so the persist effect below NEVER writes
    // outgoing session A's stale React state into incoming session B's slot!
    const prevSessionIdRef = useRef(session.id);
    const hydratedSessionIdRef = useRef(session.id);

    useEffect(() => {
      if (prevSessionIdRef.current === session.id) {
        hydratedSessionIdRef.current = session.id;
        return;
      }
      // Persist outgoing session state before switching
      saveSideSessionState(prevSessionIdRef.current, {
        messages: messagesRef.current,
        pendingQuote: pendingQuoteRef.current,
        draft: draftRef.current,
      });
      if (activeRequestIdRef.current) {
        const oldReq = activeRequestIdRef.current;
        activeRequestIdRef.current = null;
        activeAssistantMsgIdRef.current = null;
        pendingDeltaRef.current = "";
        if (
          deltaRafRef.current !== null &&
          typeof window !== "undefined" &&
          typeof window.cancelAnimationFrame === "function"
        ) {
          window.cancelAnimationFrame(deltaRafRef.current);
          deltaRafRef.current = null;
        }
        setStreamingRequestId(null);
        if (typeof gatoIpc.cancelSideQuestion === "function") {
          void gatoIpc.cancelSideQuestion(oldReq).catch(() => {});
        }
      }
      prevSessionIdRef.current = session.id;
      const loaded = loadSideSessionState(session.id);
      messagesRef.current = loaded.messages;
      pendingQuoteRef.current = loaded.pendingQuote;
      draftRef.current = loaded.draft;
      hydratedSessionIdRef.current = session.id;
      stickToBottomRef.current = true;
      setStateSessionId(session.id);
      setMessages(loaded.messages);
      setPendingQuote(loaded.pendingQuote);
      setDraft(loaded.draft);
      setActiveAgent(null);
      onMessageCountChange?.(session.id, loaded.messages.length);
    }, [session.id, onMessageCountChange]);

    // Persist state & update badge count ONLY when React state belongs to `session.id`
    useEffect(() => {
      if (
        prevSessionIdRef.current !== session.id ||
        hydratedSessionIdRef.current !== session.id ||
        stateSessionId !== session.id
      ) {
        return;
      }
      saveSideSessionState(session.id, {
        messages: messagesRef.current,
        pendingQuote: pendingQuoteRef.current,
        draft: draftRef.current,
      });
      onMessageCountChange?.(session.id, messagesRef.current.length);
    }, [session.id, stateSessionId, messages, pendingQuote, draft, onMessageCountChange]);

    // Track whether the user is near the bottom so streaming deltas auto-scroll
    // smoothly without hijacking manual scroll-up.
    const handleThreadScroll = useCallback(() => {
      const el = scrollRef.current;
      if (!el) return;
      stickToBottomRef.current =
        el.scrollHeight - el.scrollTop - el.clientHeight < 64;
    }, []);

    // Auto-scroll to bottom on open, new turns, and live streaming deltas
    useEffect(() => {
      if (!open) return;
      const el = scrollRef.current;
      if (!el || !stickToBottomRef.current) return;
      el.scrollTop = el.scrollHeight;
    }, [open, messages, streamingRequestId]);

    // Focus side composer when opened and snap scroll to latest
    useEffect(() => {
      if (!open) return;
      stickToBottomRef.current = true;
      const raf = window.requestAnimationFrame(() => {
        inputRef.current?.focus();
      });
      return () => window.cancelAnimationFrame(raf);
    }, [open]);

    // Global `Esc` close/cancel while open — works even when focus is on an
    // answer, button, or anywhere outside the textarea.
    useEffect(() => {
      if (!open) return;
      const onWindowKeyDown = (e: globalThis.KeyboardEvent) => {
        if (e.defaultPrevented || e.isComposing || e.key !== "Escape") return;
        if (
          typeof document !== "undefined" &&
          document.querySelector('[aria-modal="true"]')
        ) {
          return;
        }
        e.preventDefault();
        e.stopPropagation();
        if (activeRequestIdRef.current) {
          cancelActiveStream(true);
        } else {
          onClose();
        }
      };
      window.addEventListener("keydown", onWindowKeyDown);
      return () => window.removeEventListener("keydown", onWindowKeyDown);
    }, [open, cancelActiveStream, onClose]);

    // Auto-resize side textarea
    useEffect(() => {
      const el = inputRef.current;
      if (!el) return;
      el.style.height = "auto";
      el.style.height = `${Math.min(el.scrollHeight, 140)}px`;
    }, [draft, open]);

    const submitQuestion = useCallback(
      async (overrideQuestion?: string, overrideQuote?: ChatQuoteRef | null) => {
        const q = (overrideQuestion ?? draftRef.current).trim();
        if (!q || activeRequestIdRef.current) return;

        const targetSessionId = session.id;
        const quoteToUse =
          overrideQuote !== undefined ? overrideQuote : pendingQuoteRef.current;
        const priorHistory = toSideHistoryTurns(messagesRef.current);

        const userMsg: SideQuestionMessage = {
          id: nextSideId("sq-user"),
          role: "user",
          text: q,
          quotedText: quoteToUse?.text ?? null,
          timestamp: Date.now(),
        };
        const assistantMsgId = nextSideId("sq-asst");
        const assistantMsg: SideQuestionMessage = {
          id: assistantMsgId,
          role: "assistant",
          text: "",
          agent: session.tool,
          timestamp: Date.now(),
          streaming: true,
        };

        const reqId = nextSideId("sq-req");
        activeRequestIdRef.current = reqId;
        activeAssistantMsgIdRef.current = assistantMsgId;
        pendingDeltaRef.current = "";
        stickToBottomRef.current = true;
        setStreamingRequestId(reqId);
        setActiveAgent(session.tool);

        if (overrideQuestion === undefined) {
          draftRef.current = "";
          setDraft("");
        }
        pendingQuoteRef.current = null;
        setPendingQuote(null);

        setMessages((prev) => {
          const next = [...prev, userMsg, assistantMsg];
          messagesRef.current = next;
          return next;
        });

        const contextSummary = buildSideQuestionContext(
          contextItemsRef.current,
          10_000,
        );

        const handleEvent = (ev: SideQuestionEvent) => {
          if (
            !mountedRef.current ||
            sessionIdRef.current !== targetSessionId ||
            activeRequestIdRef.current !== reqId
          ) {
            return;
          }

          if (ev.event === "started") {
            setActiveAgent(ev.agent);
            setMessages((prev) => {
              const next = prev.map((m) =>
                m.id === assistantMsgId ? { ...m, agent: ev.agent } : m,
              );
              messagesRef.current = next;
              return next;
            });
            return;
          }

          if (ev.event === "delta") {
            pendingDeltaRef.current += ev.text;
            if (
              typeof window !== "undefined" &&
              typeof window.requestAnimationFrame === "function"
            ) {
              if (deltaRafRef.current === null) {
                deltaRafRef.current =
                  window.requestAnimationFrame(flushPendingDelta);
              }
            } else {
              flushPendingDelta();
            }
            return;
          }

          // Terminal events: flush pending deltas first and release active request lock
          if (
            deltaRafRef.current !== null &&
            typeof window !== "undefined" &&
            typeof window.cancelAnimationFrame === "function"
          ) {
            window.cancelAnimationFrame(deltaRafRef.current);
            deltaRafRef.current = null;
          }
          const leftover = pendingDeltaRef.current;
          pendingDeltaRef.current = "";
          activeRequestIdRef.current = null;
          activeAssistantMsgIdRef.current = null;
          setStreamingRequestId(null);

          if (ev.event === "done") {
            setActiveAgent(ev.agent);
            setMessages((prev) => {
              const next = prev.map((m) =>
                m.id === assistantMsgId
                  ? {
                      ...m,
                      text: ev.fullText || m.text + leftover,
                      agent: ev.agent,
                      streaming: false,
                      error: null,
                    }
                  : m,
              );
              messagesRef.current = next;
              return next;
            });
            return;
          }

          if (ev.event === "cancelled") {
            setMessages((prev) => {
              const next = prev.map((m) =>
                m.id === assistantMsgId
                  ? {
                      ...m,
                      text: m.text + leftover,
                      streaming: false,
                      cancelled: true,
                    }
                  : m,
              );
              messagesRef.current = next;
              return next;
            });
            return;
          }

          if (ev.event === "error") {
            setMessages((prev) => {
              const next = prev.map((m) =>
                m.id === assistantMsgId
                  ? {
                      ...m,
                      text: m.text + leftover,
                      streaming: false,
                      error: ev.message || "Side question failed",
                    }
                  : m,
              );
              messagesRef.current = next;
              return next;
            });
          }
        };

        try {
          if (typeof gatoIpc.askSideQuestion !== "function") {
            throw new Error(
              "Side Question IPC is only available inside Gato Desktop.",
            );
          }
          await gatoIpc.askSideQuestion(
            {
              requestId: reqId,
              sessionId: targetSessionId,
              tool: session.tool,
              projectPath: session.project_path,
              question: q,
              quotedText: quoteToUse?.text ?? null,
              contextSummary: contextSummary || null,
              sideHistory: priorHistory,
            },
            handleEvent,
          );
          // Safety guard: if IPC resolved without emitting a terminal event
          if (
            mountedRef.current &&
            activeRequestIdRef.current === reqId
          ) {
            flushPendingDelta();
            activeRequestIdRef.current = null;
            activeAssistantMsgIdRef.current = null;
            setStreamingRequestId(null);
            setMessages((prev) => {
              const next = prev.map((m) =>
                m.id === assistantMsgId ? { ...m, streaming: false } : m,
              );
              messagesRef.current = next;
              return next;
            });
          }
        } catch (err) {
          if (
            !mountedRef.current ||
            sessionIdRef.current !== targetSessionId ||
            activeRequestIdRef.current !== reqId
          ) {
            return;
          }
          activeRequestIdRef.current = null;
          activeAssistantMsgIdRef.current = null;
          pendingDeltaRef.current = "";
          setStreamingRequestId(null);
          const msg = err instanceof Error ? err.message : String(err);
          setMessages((prev) => {
            const next = prev.map((m) =>
              m.id === assistantMsgId
                ? {
                    ...m,
                    streaming: false,
                    error: msg || "Failed to run side question",
                  }
                : m,
            );
            messagesRef.current = next;
            return next;
          });
        }
      },
      [flushPendingDelta, session.id, session.project_path, session.tool],
    );

    // Process imperative triggers (selection popover, message action, `⌘E`, `/btw <q>`)
    useEffect(() => {
      if (!pendingCommand || pendingCommand.id === lastCommandIdRef.current) {
        return;
      }
      if (
        pendingCommand.sessionId &&
        pendingCommand.sessionId !== session.id
      ) {
        return;
      }
      lastCommandIdRef.current = pendingCommand.id;

      if (pendingCommand.quote !== undefined) {
        pendingQuoteRef.current = pendingCommand.quote;
        setPendingQuote(pendingCommand.quote);
      }

      const initialQ = (pendingCommand.initialQuestion ?? "").trim();
      if (pendingCommand.autoSubmit && initialQ) {
        if (activeRequestIdRef.current) {
          cancelActiveStream(false);
        }
        void submitQuestion(initialQ, pendingCommand.quote ?? null);
      } else if (initialQ) {
        draftRef.current = initialQ;
        setDraft(initialQ);
      }
    }, [pendingCommand, session.id, cancelActiveStream, submitQuestion]);

    const handleClearThread = useCallback(() => {
      if (activeRequestIdRef.current) {
        cancelActiveStream(false);
      }
      messagesRef.current = [];
      pendingQuoteRef.current = null;
      draftRef.current = "";
      setMessages([]);
      setPendingQuote(null);
      setDraft("");
      clearSideSessionState(session.id);
      onMessageCountChange?.(session.id, 0);
    }, [cancelActiveStream, onMessageCountChange, session.id]);

    const handleCopyAnswer = useCallback(
      (msg: SideQuestionMessage) => {
        if (!msg.text.trim()) return;
        void copyPlainText(msg.text).then((ok) => {
          if (ok) {
            setCopiedId(msg.id);
            onNotify("Copied side answer", "success");
            if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
            copyTimerRef.current = setTimeout(() => setCopiedId(null), 1500);
          }
        });
      },
      [onNotify],
    );

    const handleQuoteAnswerToMain = useCallback(
      (msg: SideQuestionMessage) => {
        const ref = createChatQuoteRef(msg.text, "side", msg.id);
        if (!ref) return;
        onQuoteToMain(ref);
      },
      [onQuoteToMain],
    );

    const handleRetry = useCallback(
      (failedIdx: number) => {
        if (activeRequestIdRef.current) return;
        const curr = messagesRef.current;
        // Find the preceding user message for this failed/cancelled assistant message
        // and strip that failed pair cleanly before re-submitting (no duplicates).
        for (let i = failedIdx - 1; i >= 0; i -= 1) {
          const prevUser = curr[i];
          if (prevUser && prevUser.role === "user") {
            const quote = prevUser.quotedText
              ? createChatQuoteRef(prevUser.quotedText, "assistant")
              : null;
            const pruned = curr.filter((_, idx) => idx !== i && idx !== failedIdx);
            messagesRef.current = pruned;
            setMessages(pruned);
            void submitQuestion(prevUser.text, quote);
            return;
          }
        }
      },
      [submitQuestion],
    );

    const handleKeyDown = useCallback(
      (e: KeyboardEvent<HTMLTextAreaElement>) => {
        if (e.nativeEvent.isComposing) return;
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          if (activeRequestIdRef.current) {
            cancelActiveStream(true);
          } else {
            onClose();
          }
          return;
        }
        if (e.key === "Enter" && !e.shiftKey) {
          e.preventDefault();
          void submitQuestion();
          return;
        }
        if (
          e.key === "Backspace" &&
          draftRef.current.length === 0 &&
          pendingQuoteRef.current
        ) {
          e.preventDefault();
          pendingQuoteRef.current = null;
          setPendingQuote(null);
        }
      },
      [cancelActiveStream, onClose, submitQuestion],
    );

    if (!open) return null;

    // Eliminate 1-frame cross-session flicker when `session.id` switches before
    // the hydration effect commits by reading the pure snapshot synchronously.
    const isStaleSessionFrame = stateSessionId !== session.id;
    const syncedSnapshot = isStaleSessionFrame
      ? peekSideSessionState(session.id)
      : null;
    const displayMessages = syncedSnapshot ? syncedSnapshot.messages : messages;
    const displayPendingQuote = syncedSnapshot
      ? syncedSnapshot.pendingQuote
      : pendingQuote;
    const displayDraft = syncedSnapshot ? syncedSnapshot.draft : draft;

    const isStreaming = !isStaleSessionFrame && streamingRequestId !== null;
    const canSend = displayDraft.trim().length > 0 && !isStreaming;
    const shortcutLabel = isMac ? "⌘E" : "Ctrl+E";

    return (
      <aside
        role="complementary"
        aria-label="Side Question"
        data-testid="side-question-panel"
        data-no-quote-popover="true"
        className={`absolute inset-y-2 right-2 z-40 flex flex-col overflow-hidden rounded-2xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] shadow-[0_14px_34px_-12px_rgba(0,0,0,0.46),0_4px_12px_-4px_rgba(0,0,0,0.24)] animate-[gato-glass-pop_120ms_cubic-bezier(0.2,0.9,0.25,1)] motion-reduce:animate-none ${
          compact
            ? "w-[min(340px,calc(100%-16px))]"
            : "w-[clamp(320px,42%,420px)] max-w-[calc(100%-16px)]"
        }`}
      >
        {/* Crisp Solid Header */}
        <header className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-2.5 select-none">
          <div className="flex min-w-0 items-center gap-2">
            <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-elevated)] text-[var(--gato-fresh-idle)]">
              <MessageSquarePlus className="h-3.5 w-3.5" />
            </span>
            <div className="flex min-w-0 items-baseline gap-1.5">
              <h3 className="shrink-0 text-[12.5px] font-semibold text-[var(--gato-text)]">
                Side Question
              </h3>
              <span className="truncate font-mono text-[10.5px] text-[var(--gato-dimmed)]">
                (read-only · {shortcutLabel})
              </span>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {displayMessages.length > 0 && (
              <button
                type="button"
                data-testid="side-question-clear"
                onClick={handleClearThread}
                aria-label="Clear side question thread"
                title="Start fresh side thread"
                className="inline-flex h-6 w-6 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <Trash2 className="h-3.5 w-3.5" />
              </button>
            )}
            <button
              type="button"
              data-testid="side-question-close"
              onClick={onClose}
              aria-label="Close side question panel"
              title="Close (Esc)"
              className="inline-flex h-6 w-6 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        </header>

        {/* Scrollable Q&A Thread */}
        <div
          ref={scrollRef}
          onScroll={handleThreadScroll}
          className="gato-chat-scroll flex-1 min-h-0 overflow-y-auto px-3.5 py-3.5"
        >
          {displayMessages.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center px-4 text-center">
              <div className="mb-3 flex h-9 w-9 items-center justify-center rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] text-[var(--gato-fresh-idle)]">
                <MessageSquarePlus className="h-4 w-4" />
              </div>
              <p className="text-[13px] font-medium text-[var(--gato-text)]">
                Ask anything on the side
              </p>
              <p className="mt-1 max-w-[280px] text-[11.5px] leading-relaxed text-[var(--gato-dimmed)]">
                Explore a detail or ask about highlighted text without pausing{" "}
                <span className="font-medium text-[var(--gato-text)]">
                  {session.title}
                </span>
                .
              </p>
              <div className="mt-3 flex flex-wrap justify-center gap-1.5">
                {[
                  "Explain this more simply",
                  "Are there edge cases here?",
                  "Summarize the current plan",
                ].map((suggestion) => (
                  <button
                    key={suggestion}
                    type="button"
                    onClick={() => void submitQuestion(suggestion)}
                    className="rounded-full border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2.5 py-1 text-[11px] text-[var(--gato-text)] transition-colors hover:border-[var(--gato-accent)] hover:bg-[var(--gato-hover)] cursor-pointer"
                  >
                    {suggestion}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <div className="space-y-3.5">
              {displayMessages.map((msg, idx) =>
                msg.role === "user" ? (
                  <div
                    key={msg.id}
                    data-testid="side-question-user-msg"
                    className="flex flex-col items-end"
                  >
                    <div className="max-w-[92%] space-y-2 rounded-2xl rounded-br-[6px] border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-2.5 text-[13px] text-[var(--gato-text)]">
                      {msg.quotedText && (
                        <div className="rounded-lg border-l-2 border-[var(--gato-accent)] bg-[var(--gato-bg)] px-2.5 py-1.5 text-[11.5px] leading-snug text-[var(--gato-dimmed)] whitespace-pre-wrap break-words">
                          {msg.quotedText.length > 260
                            ? `${msg.quotedText.slice(0, 259)}…`
                            : msg.quotedText}
                        </div>
                      )}
                      <div className="whitespace-pre-wrap break-words leading-relaxed">
                        {msg.text}
                      </div>
                    </div>
                  </div>
                ) : (
                  <div
                    key={msg.id}
                    data-testid="side-question-assistant-msg"
                    className="group/smsg space-y-1.5 rounded-2xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-3"
                  >
                    <div className="flex items-center justify-between gap-2 text-[10.5px] font-medium text-[var(--gato-dimmed)]">
                      <span className="inline-flex items-center gap-1.5">
                        {msg.streaming ? (
                          <Loader2 className="h-3 w-3 animate-spin text-[var(--gato-running)]" />
                        ) : (
                          <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-fresh-idle)]" />
                        )}
                        <span>{formatAgentDisplay(msg.agent)}</span>
                        {msg.streaming && (
                          <span className="text-[var(--gato-running)]">
                            Answering…
                          </span>
                        )}
                        {msg.cancelled && (
                          <span className="text-[var(--gato-hint)]">
                            Stopped
                          </span>
                        )}
                      </span>
                    </div>

                    {msg.text.trim().length > 0 && (
                      <RichMessageContent
                        content={msg.text}
                        sessionRoot={session.project_path}
                        artifactDir={artifactDir ?? undefined}
                        sshHost={sshHost ?? undefined}
                        onOpenFile={onOpenFile}
                        onNotify={onNotify}
                        resolveMedia={resolveMedia}
                        className="gato-chat-prose text-[13px]"
                      />
                    )}

                    {msg.error && (
                      <div className="flex items-start gap-2 rounded-xl border border-[rgb(var(--gato-error-rgb)/0.38)] bg-[var(--gato-bg)] px-2.5 py-2 text-[11.5px] text-[var(--gato-error)]">
                        <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                        <span className="min-w-0 flex-1 break-words">
                          {msg.error}
                        </span>
                      </div>
                    )}

                    {!msg.streaming && (
                      <div className="flex flex-wrap items-center gap-1.5 pt-1 text-[11px] text-[var(--gato-dimmed)] select-none">
                        {msg.text.trim().length > 0 && (
                          <>
                            <button
                              type="button"
                              data-testid="side-answer-quote-to-main"
                              onClick={() => handleQuoteAnswerToMain(msg)}
                              title="Quote this side answer into the main composer"
                              className="inline-flex items-center gap-1 rounded-md border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--gato-text)] transition-colors hover:border-[var(--gato-accent)] hover:bg-[var(--gato-hover)] cursor-pointer"
                            >
                              <Quote className="h-3 w-3 text-[var(--gato-accent)]" />
                              <span>Quote to chat</span>
                            </button>
                            <button
                              type="button"
                              onClick={() => handleCopyAnswer(msg)}
                              aria-label="Copy side answer"
                              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                            >
                              {copiedId === msg.id ? (
                                <>
                                  <Check className="h-3 w-3 text-[var(--gato-running)]" />
                                  <span>Copied</span>
                                </>
                              ) : (
                                <>
                                  <Copy className="h-3 w-3" />
                                  <span>Copy</span>
                                </>
                              )}
                            </button>
                          </>
                        )}
                        {(msg.error || msg.cancelled) && (
                          <button
                            type="button"
                            onClick={() => handleRetry(idx)}
                            className="inline-flex items-center gap-1 rounded-md border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2 py-0.5 text-[11px] text-[var(--gato-text)] transition-colors hover:border-[var(--gato-accent)] cursor-pointer"
                          >
                            <RotateCcw className="h-3 w-3" />
                            <span>Retry</span>
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                ),
              )}
            </div>
          )}
        </div>

        {/* Solid Bottom Side-Question Composer */}
        <div className="shrink-0 border-t border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3">
          {displayPendingQuote && (
            <div
              data-testid="side-pending-quote-chip"
              className="mb-2 flex items-start gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2"
            >
              <div className="mt-0.5 h-full w-0.5 shrink-0 self-stretch rounded-full bg-[var(--gato-accent)]" />
              <div className="min-w-0 flex-1">
                <div className="text-[10px] font-semibold uppercase tracking-wide text-[var(--gato-accent)]">
                  {formatQuoteSourceLabel(displayPendingQuote.sourceRole)}
                </div>
                <p className="mt-0.5 line-clamp-2 text-[11.5px] leading-snug text-[var(--gato-dimmed)]">
                  {displayPendingQuote.preview}
                </p>
              </div>
              <button
                type="button"
                aria-label="Remove quoted context"
                onClick={() => {
                  pendingQuoteRef.current = null;
                  setPendingQuote(null);
                }}
                className="shrink-0 rounded-md p-0.5 text-[var(--gato-hint)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          <div className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-3 py-2 focus-within:border-[var(--gato-accent)]">
            <textarea
              ref={inputRef}
              data-testid="side-question-input"
              rows={2}
              value={displayDraft}
              onChange={(e) => {
                draftRef.current = e.target.value;
                setDraft(e.target.value);
              }}
              onKeyDown={handleKeyDown}
              placeholder={
                displayPendingQuote
                  ? "Ask a side question about this quote…"
                  : "Ask a quick side question (or /btw)…"
              }
              aria-label="Side question input"
              className="w-full resize-none bg-transparent text-[13px] leading-snug text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
            />
            <div className="mt-1.5 flex items-center justify-between gap-2">
              <span className="truncate font-mono text-[10px] text-[var(--gato-hint)]">
                {isStreaming
                  ? `Running ${formatAgentDisplay(activeAgent)} (read-only)…`
                  : "Enter to ask · Shift+Enter newline · Esc close"}
              </span>
              {isStreaming ? (
                <button
                  type="button"
                  data-testid="side-question-stop"
                  onClick={() => cancelActiveStream(true)}
                  aria-label="Stop side question"
                  className="inline-flex h-7 items-center gap-1 rounded-full border border-[rgb(var(--gato-error-rgb)/0.45)] bg-[var(--gato-surface)] px-2.5 text-[11px] font-medium text-[var(--gato-error)] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
                >
                  <Square className="h-2.5 w-2.5 fill-current" />
                  <span>Stop</span>
                </button>
              ) : (
                <button
                  type="button"
                  data-testid="side-question-send"
                  disabled={!canSend}
                  onClick={() => void submitQuestion()}
                  aria-label="Send side question"
                  className="inline-flex h-7 w-7 items-center justify-center rounded-full transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-35"
                  style={{
                    backgroundColor: canSend
                      ? "var(--gato-accent)"
                      : "var(--gato-elevated)",
                    color: canSend ? "var(--gato-bg)" : "var(--gato-dimmed)",
                  }}
                >
                  <ArrowUp className="h-3.5 w-3.5 stroke-[2.25]" />
                </button>
              )}
            </div>
          </div>
        </div>
      </aside>
    );
  },
);

export default SideQuestionPanel;
