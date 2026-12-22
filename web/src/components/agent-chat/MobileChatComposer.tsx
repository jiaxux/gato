import {
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactElement,
  type RefObject,
} from "react";
import { AtSign, Hash, Radio, Send, X } from "lucide-react";
import { useIsCoarsePointer } from "../../hooks/useIsCoarsePointer";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../../hooks/useMobileViewportLock";
import { getAgentIconUrl } from "../../lib/agentIcons";
import { mobileComposerBottomStyle } from "../../lib/mobileComposerLayout";
import { isIOS, isStandalone } from "../../lib/platform";
import { statusDotClass } from "../../lib/statusDotClass";
import { buildMentionCandidates, detectActiveMentionQuery } from "./helpers";
import type {
  ChannelSelection,
  ComposerFeedback,
  ComposerRoute,
  EnrichedPeer,
  GroupChannelSummary,
  MentionCandidate,
  ReplyContext,
} from "./types";

const MAX_TEXTAREA_HEIGHT_PX = 136;
const MAX_TEXTAREA_HEIGHT_KEYBOARD_PX = 96;

export interface MobileChatComposerPairTarget {
  id: string;
  title: string;
  tool?: string;
  status?: string;
}

export interface MobileChatComposerProps {
  draft: string;
  onDraftChange: (next: string) => void;
  selectedChannel: ChannelSelection;
  route: ComposerRoute;
  peers: EnrichedPeer[];
  groups: GroupChannelSummary[];
  activePeerCount: number;
  composerKind: "ask" | "message";
  onComposerKindChange: (kind: "ask" | "message") => void;
  forceBroadcast: boolean;
  onForceBroadcastChange: (force: boolean) => void;
  replyContext: ReplyContext | null;
  onClearReply: () => void;
  feedback: ComposerFeedback | null;
  onSend: () => void;
  readOnly?: boolean;
  textareaRef?: RefObject<HTMLTextAreaElement | null>;
  inSheet?: boolean;
  pairTargets?: MobileChatComposerPairTarget[];
  selectedPairTargetId?: string | null;
  onSelectPairTarget?: (peerId: string) => void;
}

export function MobileChatComposer({
  draft,
  onDraftChange,
  selectedChannel,
  route,
  peers,
  groups,
  activePeerCount,
  composerKind,
  onComposerKindChange,
  forceBroadcast,
  onForceBroadcastChange,
  replyContext,
  onClearReply,
  feedback,
  onSend,
  readOnly = false,
  textareaRef: externalRef,
  inSheet = false,
  pairTargets,
  selectedPairTargetId,
  onSelectPairTarget,
}: MobileChatComposerProps): ReactElement {
  const internalRef = useRef<HTMLTextAreaElement>(null);
  const textareaRef = externalRef ?? internalRef;

  const coarse = useIsCoarsePointer();
  const { keyboardOpen, keyboardHeight, iosPwaAccessoryOverlap } = useMobileKeyboard();

  const [mentionRange, setMentionRange] = useState<{ start: number; end: number; query: string } | null>(null);
  const [mentionTrayOpen, setMentionTrayOpen] = useState(false);
  const [mentionIndex, setMentionIndex] = useState(0);

  // Auto-grow textarea smoothly (tighter cap while soft keyboard is raised).
  useLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const cap = keyboardOpen ? MAX_TEXTAREA_HEIGHT_KEYBOARD_PX : MAX_TEXTAREA_HEIGHT_PX;
    el.style.height = "auto";
    const nextHeight = Math.min(cap, Math.max(40, el.scrollHeight));
    el.style.height = `${nextHeight}px`;
  }, [draft, textareaRef, keyboardOpen]);

  const activeMentionQuery = draft ? mentionRange : null;
  const showMentionBar = activeMentionQuery !== null || mentionTrayOpen;

  const mentionCandidates = useMemo<MentionCandidate[]>(() => {
    if (!showMentionBar) return [];
    const query = activeMentionQuery?.query ?? "";
    return buildMentionCandidates(peers, groups, query).slice(0, 14);
  }, [showMentionBar, activeMentionQuery, peers, groups]);

  const safeMentionIndex = mentionCandidates.length > 0 ? Math.min(mentionIndex, mentionCandidates.length - 1) : 0;

  const refreshMentionAtCaret = useCallback((text: string, caret: number | null | undefined) => {
    const pos = typeof caret === "number" ? caret : text.length;
    const detected = detectActiveMentionQuery(text, pos);
    setMentionRange(detected);
    if (detected) setMentionIndex(0);
  }, []);

  const handleApplyMentionCandidate = useCallback(
    (candidate: MentionCandidate) => {
      const el = textareaRef.current;
      const inserted = `@${candidate.handle} `;

      let next: string;
      let nextCaret: number;

      if (activeMentionQuery) {
        const before = draft.slice(0, activeMentionQuery.start);
        const after = draft.slice(activeMentionQuery.end);
        next = `${before}${inserted}${after}`;
        nextCaret = before.length + inserted.length;
      } else {
        const start = el?.selectionStart ?? draft.length;
        const end = el?.selectionEnd ?? draft.length;
        const before = draft.slice(0, start);
        const after = draft.slice(end);
        const needsSpace = before.length > 0 && !/\s$/.test(before);
        const prefix = needsSpace ? " " : "";
        next = `${before}${prefix}${inserted}${after}`;
        nextCaret = before.length + prefix.length + inserted.length;
      }

      onDraftChange(next);
      setMentionRange(null);
      setMentionTrayOpen(false);
      setMentionIndex(0);
      if (candidate.kind === "peer" && forceBroadcast) {
        onForceBroadcastChange(false);
      }

      window.setTimeout(() => {
        if (el) {
          el.focus();
          try {
            el.setSelectionRange(nextCaret, nextCaret);
          } catch {
            // jsdom fallback
          }
        }
      }, 0);
    },
    [activeMentionQuery, draft, forceBroadcast, onDraftChange, onForceBroadcastChange, textareaRef],
  );

  const handleToggleMentionTray = () => {
    if (mentionTrayOpen || activeMentionQuery) {
      setMentionTrayOpen(false);
      setMentionRange(null);
      return;
    }
    setMentionTrayOpen(true);
    setMentionIndex(0);
    textareaRef.current?.focus();
  };

  const canSend = draft.trim().length > 0;

  const handleSubmit = () => {
    if (!canSend || readOnly) return;
    setMentionRange(null);
    setMentionTrayOpen(false);
    onSend();
    textareaRef.current?.focus();
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) return;

    if (activeMentionQuery && mentionCandidates.length > 0) {
      if (event.key === "ArrowDown" || event.key === "ArrowRight") {
        event.preventDefault();
        setMentionIndex((i) => (i + 1) % mentionCandidates.length);
        return;
      }
      if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
        event.preventDefault();
        setMentionIndex((i) => (i - 1 + mentionCandidates.length) % mentionCandidates.length);
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        const chosen = mentionCandidates[safeMentionIndex] ?? mentionCandidates[0];
        if (chosen) handleApplyMentionCandidate(chosen);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setMentionRange(null);
        setMentionTrayOpen(false);
        return;
      }
    }

    // On mobile touch keyboards, Return inserts a newline; on hardware keyboards, Enter sends.
    if (event.key === "Enter" && !event.shiftKey && !coarse) {
      event.preventDefault();
      handleSubmit();
    }
  };

  const composerPlaceholder = useMemo(() => {
    if (inSheet && replyContext) {
      return `Reply in thread to #${replyContext.seq}…`;
    }
    if (replyContext) {
      return `Reply to #${replyContext.seq} (${replyContext.fromTitle})…`;
    }
    if (selectedChannel.kind === "pair") {
      const targetName =
        route.mode === "direct"
          ? route.targets[0]?.title
          : (pairTargets?.find((t) => t.id === selectedPairTargetId)?.title ??
            pairTargets?.[0]?.title ??
            selectedChannel.peerA);
      return composerKind === "ask" ? `Ask ${targetName}…` : `Message ${targetName}…`;
    }
    if (selectedChannel.kind === "dm") {
      const targetName = route.mode === "direct" ? route.targets[0]?.title : selectedChannel.peerId;
      return composerKind === "ask" ? `Ask ${targetName}…` : `Message ${targetName}…`;
    }
    if (selectedChannel.kind === "group") {
      return `Message #${selectedChannel.groupName} or @mention…`;
    }
    return "Message #all-agents or @mention…";
  }, [composerKind, inSheet, pairTargets, replyContext, route, selectedChannel, selectedPairTargetId]);

  const showPairTargetSwitcher =
    !inSheet &&
    !replyContext &&
    selectedChannel.kind === "pair" &&
    Boolean(onSelectPairTarget) &&
    Array.isArray(pairTargets) &&
    pairTargets.length === 2;

  const effectiveAccessoryOverlap =
    iosPwaAccessoryOverlap ?? (keyboardOpen && isIOS() && isStandalone() && keyboardHeight === 0);
  const bottomPaddingStyle = mobileComposerBottomStyle({
    keyboardOpen,
    keyboardHeight,
    rootLockedToVisualViewport: isMobileViewportRootLocked(),
    iosPwaAccessoryOverlap: effectiveAccessoryOverlap,
  });

  if (readOnly) {
    return (
      <footer
        className="relative z-10 shrink-0 border-t border-surface-700/60 bg-surface-900 px-3 pt-2.5"
        style={bottomPaddingStyle}
        data-testid="mobile-chat-composer-readonly"
      >
        <p className="py-1.5 text-center font-mono text-xs text-text-muted">
          Read-only mode — sending messages is disabled.
        </p>
      </footer>
    );
  }

  return (
    <footer
      className="relative z-10 shrink-0 border-t border-surface-700/60 bg-surface-900 px-3 pt-2"
      style={bottomPaddingStyle}
      data-testid={inSheet ? "mobile-thread-composer" : "mobile-chat-composer"}
    >
      {/* Compact @mention autocomplete chip bar */}
      {showMentionBar && mentionCandidates.length > 0 && (
        <div
          role="listbox"
          aria-label="Mention an agent or channel"
          data-testid="mobile-mention-bar"
          data-no-swipe-drawer="true"
          className="mb-2 flex items-center gap-1.5 overflow-x-auto pb-0.5 [-webkit-overflow-scrolling:touch]"
        >
          {mentionCandidates.map((cand, idx) => {
            const highlighted = activeMentionQuery !== null && idx === safeMentionIndex;
            const iconUrl = cand.tool ? getAgentIconUrl(cand.tool) : null;
            return (
              <button
                key={cand.id}
                type="button"
                role="option"
                aria-selected={highlighted}
                data-testid={`mobile-mention-chip-${cand.handle}`}
                onPointerDown={(e) => e.preventDefault()}
                onClick={() => handleApplyMentionCandidate(cand)}
                className={`inline-flex min-h-[36px] shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition-colors active:scale-95 cursor-pointer touch-manipulation ${
                  highlighted
                    ? "border-brand-500/60 bg-brand-600/20 text-text-bright"
                    : "border-surface-700 bg-surface-850 text-text-primary active:bg-surface-800"
                }`}
              >
                {cand.kind === "peer" ? (
                  <span className="relative flex h-4 w-4 shrink-0 items-center justify-center">
                    {iconUrl ? (
                      <img src={iconUrl} alt="" className="h-3.5 w-3.5 rounded-sm object-contain" />
                    ) : (
                      <AtSign className="h-3.5 w-3.5 text-brand-400" />
                    )}
                    {cand.status && (
                      <span
                        style={{ width: 6, height: 6 }}
                        className={`absolute -right-0.5 -bottom-0.5 rounded-full ring-1 ring-surface-850 ${statusDotClass(cand.status)}`}
                      />
                    )}
                  </span>
                ) : cand.kind === "all" ? (
                  <Radio className="h-3.5 w-3.5 shrink-0 text-brand-400" />
                ) : (
                  <Hash className="h-3.5 w-3.5 shrink-0 text-accent-500" />
                )}
                <span className="max-w-[132px] truncate font-mono text-[12px]">@{cand.handle}</span>
              </button>
            );
          })}
        </div>
      )}

      {/* Context / Pair Target Switcher / Routing / Feedback strip */}
      {showPairTargetSwitcher && pairTargets && onSelectPairTarget ? (
        <div className="mb-1.5 flex items-center justify-between gap-2 text-[11px]">
          <div
            role="group"
            aria-label="Send message to agent"
            data-testid="mobile-pair-target-switcher"
            className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto"
          >
            <span className="shrink-0 font-mono text-[11px] text-text-dim">To:</span>
            {pairTargets.map((target) => {
              const active =
                route.mode === "direct" && !route.autoRoutedFromMention
                  ? route.targets[0]?.id === target.id
                  : (selectedPairTargetId ?? pairTargets[0]?.id) === target.id;
              const iconUrl = target.tool ? getAgentIconUrl(target.tool) : null;
              return (
                <button
                  key={target.id}
                  type="button"
                  onPointerDown={(e) => e.preventDefault()}
                  onClick={() => {
                    if (forceBroadcast) onForceBroadcastChange(false);
                    onSelectPairTarget(target.id);
                  }}
                  aria-pressed={active}
                  data-testid={`mobile-pair-target-${target.id}`}
                  className={`inline-flex min-h-[32px] min-w-0 max-w-[46%] shrink items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs transition-colors active:scale-95 cursor-pointer touch-manipulation ${
                    active
                      ? "border-brand-500/60 bg-brand-600/20 font-semibold text-text-bright"
                      : "border-surface-700/80 bg-surface-850 text-text-secondary active:bg-surface-800"
                  }`}
                >
                  <span className="flex h-4 w-4 shrink-0 items-center justify-center">
                    {iconUrl ? (
                      <img src={iconUrl} alt="" className="h-3.5 w-3.5 rounded-sm object-contain" />
                    ) : (
                      <AtSign className="h-3.5 w-3.5 text-brand-400" />
                    )}
                  </span>
                  <span className="truncate">{target.title}</span>
                  {target.status && (
                    <span
                      aria-hidden="true"
                      style={{ width: 6, height: 6 }}
                      className={`shrink-0 rounded-full ${statusDotClass(target.status)}`}
                    />
                  )}
                </button>
              );
            })}
          </div>
          {feedback && (
            <span
              role={feedback.tone === "error" ? "alert" : "status"}
              className={`max-w-[110px] shrink-0 truncate font-mono text-[11px] ${
                feedback.tone === "error" ? "text-status-error" : "text-status-running"
              }`}
            >
              {feedback.text}
            </span>
          )}
        </div>
      ) : (
        <div className="mb-1.5 flex flex-wrap items-center justify-between gap-1.5 text-[11px]">
          {replyContext && !inSheet ? (
            <div
              data-testid="mobile-reply-context-pill"
              className="inline-flex min-w-0 max-w-full items-center gap-1.5 rounded-full bg-status-running/15 px-2.5 py-1 font-mono text-[11px] text-status-running ring-1 ring-status-running/30"
            >
              <span className="shrink-0 font-semibold">↳ Reply #{replyContext.seq}</span>
              <span className="truncate text-text-primary">@{replyContext.fromTitle}</span>
              <button
                type="button"
                onClick={onClearReply}
                aria-label="Clear reply"
                className="ml-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded-full hover:bg-status-running/20 cursor-pointer touch-manipulation"
              >
                <X className="h-3 w-3" />
              </button>
            </div>
          ) : !inSheet ? (
            <div className="flex min-w-0 flex-wrap items-center gap-1.5" data-testid="mobile-composer-route">
              {route.mode === "direct" ? (
                <>
                  <span className="inline-flex items-center gap-1 rounded-full bg-brand-600/15 px-2 py-0.5 font-mono text-[11px] font-medium text-brand-400 ring-1 ring-brand-500/30">
                    <span aria-hidden="true">→</span>
                    <span className="max-w-[180px] truncate">{route.targets.map((t) => `@${t.title}`).join(", ")}</span>
                  </span>
                  {route.autoRoutedFromMention && (
                    <button
                      type="button"
                      onClick={() => onForceBroadcastChange(true)}
                      className="rounded-full px-2 py-0.5 font-mono text-[10.5px] text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
                    >
                      @all instead
                    </button>
                  )}
                </>
              ) : route.mode === "broadcast" ? (
                <>
                  <span className="inline-flex items-center gap-1 rounded-full bg-brand-600/15 px-2 py-0.5 font-mono text-[11px] font-medium text-brand-400 ring-1 ring-brand-500/30">
                    <Radio className="h-3 w-3 shrink-0" aria-hidden="true" />
                    <span>
                      {route.groupName ? `Broadcast #${route.groupName}` : `Broadcast @all (${activePeerCount} active)`}
                    </span>
                  </span>
                  {forceBroadcast && (
                    <button
                      type="button"
                      onClick={() => onForceBroadcastChange(false)}
                      className="rounded-full px-2 py-0.5 font-mono text-[10.5px] text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
                    >
                      Auto-route @
                    </button>
                  )}
                </>
              ) : null}
            </div>
          ) : (
            <span className="font-mono text-[11px] text-text-dim">Replying in thread #{replyContext?.seq ?? ""}</span>
          )}

          {feedback && (
            <span
              role={feedback.tone === "error" ? "alert" : "status"}
              className={`truncate font-mono text-[11px] ${
                feedback.tone === "error" ? "text-status-error" : "text-status-running"
              }`}
            >
              {feedback.text}
            </span>
          )}
        </div>
      )}

      {/* Main 16px Composer Card */}
      <div className="rounded-2xl border border-surface-600/90 bg-surface-850 transition-colors focus-within:border-brand-500">
        <textarea
          ref={textareaRef}
          value={draft}
          onChange={(event) => {
            const next = event.target.value;
            onDraftChange(next);
            refreshMentionAtCaret(next, event.target.selectionStart);
          }}
          onClick={(event) => {
            refreshMentionAtCaret(event.currentTarget.value, event.currentTarget.selectionStart);
          }}
          onKeyUp={(event) => {
            if (
              event.key === "ArrowLeft" ||
              event.key === "ArrowRight" ||
              event.key === "Home" ||
              event.key === "End"
            ) {
              refreshMentionAtCaret(event.currentTarget.value, event.currentTarget.selectionStart);
            }
          }}
          onKeyDown={handleKeyDown}
          rows={1}
          placeholder={composerPlaceholder}
          aria-label={inSheet ? "Thread reply" : "Chat message"}
          enterKeyHint={coarse ? "enter" : "send"}
          data-testid={inSheet ? "mobile-thread-input" : "mobile-chat-input"}
          className="min-h-[42px] max-h-[136px] w-full resize-none overflow-y-auto bg-transparent px-3.5 pt-2.5 pb-1 text-[16px] leading-6 text-text-primary placeholder:text-text-dim outline-none"
        />

        <div className="flex items-center justify-between gap-2 px-2 pb-1.5 pt-0.5">
          <div className="flex items-center gap-1.5">
            {/* Quick @mention toggle */}
            <button
              type="button"
              onPointerDown={(e) => e.preventDefault()}
              onClick={handleToggleMentionTray}
              aria-label="Mention an agent or channel"
              aria-pressed={showMentionBar}
              data-testid="mobile-mention-trigger"
              className={`grid size-9 place-items-center rounded-full transition-colors cursor-pointer touch-manipulation ${
                showMentionBar ? "bg-brand-600/20 text-brand-400" : "text-text-secondary active:bg-surface-800"
              }`}
            >
              <AtSign className="h-4 w-4" />
            </button>

            {/* Message / Ask mode toggle when routing directly */}
            {!inSheet && route.mode === "direct" && (
              <div
                role="group"
                aria-label="Message kind"
                className="inline-flex h-9 items-center rounded-full border border-surface-700 bg-surface-900 p-0.5 font-mono text-xs"
              >
                <button
                  type="button"
                  onPointerDown={(e) => e.preventDefault()}
                  onClick={() => onComposerKindChange("message")}
                  aria-pressed={composerKind === "message"}
                  data-testid="mobile-kind-message"
                  className={`h-full rounded-full px-2.5 transition-colors cursor-pointer touch-manipulation ${
                    composerKind === "message" ? "bg-surface-700 font-semibold text-text-bright" : "text-text-muted"
                  }`}
                >
                  Message
                </button>
                <button
                  type="button"
                  onPointerDown={(e) => e.preventDefault()}
                  onClick={() => onComposerKindChange("ask")}
                  aria-pressed={composerKind === "ask"}
                  data-testid="mobile-kind-ask"
                  className={`h-full rounded-full px-2.5 transition-colors cursor-pointer touch-manipulation ${
                    composerKind === "ask"
                      ? "bg-status-waiting/20 font-semibold text-status-waiting"
                      : "text-text-muted"
                  }`}
                >
                  Ask
                </button>
              </div>
            )}
          </div>

          <button
            type="button"
            onPointerDown={(e) => e.preventDefault()}
            onClick={handleSubmit}
            disabled={!canSend}
            aria-label="Send message"
            data-testid={inSheet ? "mobile-thread-send" : "mobile-chat-send"}
            className="grid size-9 shrink-0 place-items-center rounded-full bg-brand-600 text-text-on-brand transition-[opacity,transform] active:scale-90 disabled:bg-surface-700 disabled:text-text-dim cursor-pointer touch-manipulation"
          >
            <Send className="h-4 w-4" />
          </button>
        </div>
      </div>
    </footer>
  );
}
