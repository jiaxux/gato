import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type RefObject,
} from "react";
import {
  AtSign,
  FileCode2,
  FileText,
  Film,
  Hash,
  Image as ImageIcon,
  Paperclip,
  Radio,
  Search,
  Send,
  X,
} from "lucide-react";
import { gatoIpc, type GatoSession } from "../../lib/ipc";
import { detectMediaKind } from "../../lib/mediaUrl";
import { getToolIconPath } from "../../lib/uiTypes";
import {
  buildMentionCandidates,
  detectActiveMentionQuery,
  statusDotColor,
} from "./helpers";
import type {
  ChannelSelection,
  ComposerFeedback,
  ComposerRoute,
  EnrichedPeer,
  GroupChannelSummary,
  MentionCandidate,
  ReplyContext,
} from "./types";

interface SlackComposerProps {
  draft: string;
  onDraftChange: (next: string) => void;
  selectedChannel: ChannelSelection;
  route: ComposerRoute;
  peers: EnrichedPeer[];
  groups: GroupChannelSummary[];
  activePeerCount: number;
  activeSession: GatoSession | null;
  composerKind: "ask" | "message";
  onComposerKindChange: (kind: "ask" | "message") => void;
  forceBroadcast: boolean;
  onForceBroadcastChange: (force: boolean) => void;
  replyContext: ReplyContext | null;
  onClearReply: () => void;
  feedback: ComposerFeedback | null;
  attachOpen: boolean;
  onAttachOpenChange: (open: boolean) => void;
  onSend: () => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
}

export function SlackComposer({
  draft,
  onDraftChange,
  selectedChannel,
  route,
  peers,
  groups,
  activePeerCount,
  activeSession,
  composerKind,
  onComposerKindChange,
  forceBroadcast,
  onForceBroadcastChange,
  replyContext,
  onClearReply,
  feedback,
  attachOpen,
  onAttachOpenChange,
  onSend,
  textareaRef,
}: SlackComposerProps) {
  // Attach file / media path popover state
  const [attachQuery, setAttachQuery] = useState("");
  const [attachFiles, setAttachFiles] = useState<string[]>([]);
  const [attachLoading, setAttachLoading] = useState(false);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [manualPath, setManualPath] = useState("");

  // `@` mention autocomplete state
  const [mentionRange, setMentionRange] = useState<{
    start: number;
    end: number;
    query: string;
  } | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);

  const attachSearchRef = useRef<HTMLInputElement>(null);
  const attachPopoverRef = useRef<HTMLDivElement>(null);
  const filesCacheRef = useRef<Map<string, string[]>>(new Map());
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Auto-grow composer textarea smoothly between 40px and 160px.
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    const nextHeight = Math.min(160, Math.max(40, el.scrollHeight));
    el.style.height = `${nextHeight}px`;
  }, [draft, textareaRef]);

  // Load workspace files lazily when the attach popover opens.
  useEffect(() => {
    if (!attachOpen) return;
    const focusTimer = window.setTimeout(() => {
      attachSearchRef.current?.focus();
    }, 0);

    const sid = activeSession?.id;
    if (!sid) {
      setAttachFiles([]);
      setAttachLoading(false);
      setAttachError(null);
      return () => window.clearTimeout(focusTimer);
    }

    const cached = filesCacheRef.current.get(sid);
    if (cached) {
      setAttachFiles(cached);
      setAttachLoading(false);
      setAttachError(null);
      return () => window.clearTimeout(focusTimer);
    }

    let cancelled = false;
    setAttachLoading(true);
    setAttachError(null);
    void gatoIpc
      .listSessionFiles(sid)
      .then((res) => {
        if (cancelled || !mountedRef.current) return;
        const files = Array.isArray(res?.files) ? res.files : [];
        filesCacheRef.current.set(sid, files);
        setAttachFiles(files);
        setAttachLoading(false);
      })
      .catch((err) => {
        if (cancelled || !mountedRef.current) return;
        setAttachFiles([]);
        setAttachLoading(false);
        setAttachError(
          err instanceof Error ? err.message : "Could not list workspace files",
        );
      });

    return () => {
      cancelled = true;
      window.clearTimeout(focusTimer);
    };
  }, [attachOpen, activeSession?.id]);

  // Close attach popover on outside pointer clicks.
  useEffect(() => {
    if (!attachOpen) return;
    const handleOutsideMouseDown = (event: MouseEvent) => {
      const target = event.target as Node | null;
      if (
        attachPopoverRef.current &&
        target &&
        !attachPopoverRef.current.contains(target)
      ) {
        onAttachOpenChange(false);
      }
    };
    document.addEventListener("mousedown", handleOutsideMouseDown);
    return () => document.removeEventListener("mousedown", handleOutsideMouseDown);
  }, [attachOpen, onAttachOpenChange]);

  const filteredAttachFiles = useMemo(() => {
    if (!attachOpen || attachFiles.length === 0) return [];
    const q = attachQuery.trim().toLowerCase();
    const matched = q
      ? attachFiles.filter((f) => f.toLowerCase().includes(q))
      : attachFiles;
    const media: string[] = [];
    const other: string[] = [];
    for (const file of matched) {
      if (detectMediaKind(file)) media.push(file);
      else other.push(file);
      if (media.length + other.length >= 200) break;
    }
    return [...media, ...other].slice(0, 40);
  }, [attachOpen, attachFiles, attachQuery]);

  const mentionCandidates = useMemo<MentionCandidate[]>(() => {
    if (!mentionRange) return [];
    return buildMentionCandidates(peers, groups, mentionRange.query);
  }, [mentionRange, peers, groups]);

  // Keep mention highlight index in bounds as query narrows
  useEffect(() => {
    if (mentionIndex >= mentionCandidates.length) {
      setMentionIndex(0);
    }
  }, [mentionCandidates.length, mentionIndex]);

  // Close mention popup when draft becomes empty
  useEffect(() => {
    if (!draft && mentionRange) {
      setMentionRange(null);
    }
  }, [draft, mentionRange]);

  const refreshMentionAtCaret = useCallback(
    (text: string, caret: number | null | undefined) => {
      const pos = typeof caret === "number" ? caret : text.length;
      const detected = detectActiveMentionQuery(text, pos);
      setMentionRange(detected);
      if (detected) setMentionIndex(0);
    },
    [],
  );

  const handleApplyMentionCandidate = useCallback(
    (candidate: MentionCandidate) => {
      const el = textareaRef.current;
      const range = mentionRange ?? {
        start: draft.length,
        end: draft.length,
        query: "",
      };
      const before = draft.slice(0, range.start);
      const after = draft.slice(range.end);
      const inserted = `@${candidate.handle} `;
      const next = `${before}${inserted}${after}`;
      const nextCaret = before.length + inserted.length;

      onDraftChange(next);
      setMentionRange(null);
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
    [
      draft,
      forceBroadcast,
      mentionRange,
      onDraftChange,
      onForceBroadcastChange,
      textareaRef,
    ],
  );

  const handleInsertAtTrigger = useCallback(() => {
    const el = textareaRef.current;
    const start = el?.selectionStart ?? draft.length;
    const end = el?.selectionEnd ?? draft.length;
    const before = draft.slice(0, start);
    const after = draft.slice(end);
    const needsSpace = before.length > 0 && !/\s$/.test(before);
    const insert = needsSpace ? " @" : "@";
    const next = `${before}${insert}${after}`;
    const caret = before.length + insert.length;
    onDraftChange(next);
    setMentionRange({ start: caret - 1, end: caret, query: "" });
    setMentionIndex(0);
    window.setTimeout(() => {
      if (el) {
        el.focus();
        try {
          el.setSelectionRange(caret, caret);
        } catch {
          // Ignore
        }
      }
    }, 0);
  }, [draft, onDraftChange, textareaRef]);

  const handleInsertAttachmentPath = useCallback(
    (rawPath: string) => {
      const clean = rawPath.trim();
      if (!clean) return;
      const next = !draft
        ? clean
        : /\s$/.test(draft)
          ? `${draft}${clean}`
          : `${draft} ${clean}`;
      onDraftChange(next);
      onAttachOpenChange(false);
      setAttachQuery("");
      setManualPath("");
      window.setTimeout(() => {
        textareaRef.current?.focus();
      }, 0);
    },
    [draft, onAttachOpenChange, onDraftChange, textareaRef],
  );

  const onTextareaKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) return;

    // Keyboard navigation when `@` autocomplete popover is active
    if (mentionRange && mentionCandidates.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setMentionIndex((i) => (i + 1) % mentionCandidates.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setMentionIndex(
          (i) => (i - 1 + mentionCandidates.length) % mentionCandidates.length,
        );
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        const chosen = mentionCandidates[mentionIndex] ?? mentionCandidates[0];
        if (chosen) handleApplyMentionCandidate(chosen);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setMentionRange(null);
        return;
      }
    }

    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (draft.trim()) {
        setMentionRange(null);
        onSend();
      }
    }
  };

  const composerPlaceholder = useMemo(() => {
    if (replyContext) {
      return `Reply in thread to #${replyContext.seq} (${replyContext.fromTitle})…`;
    }
    if (selectedChannel.kind === "dm") {
      const targetName =
        route.mode === "direct" ? route.targets[0]?.title : selectedChannel.peerId;
      return composerKind === "ask"
        ? `Ask ${targetName} (expects reply)…`
        : `Send note to ${targetName}…`;
    }
    if (selectedChannel.kind === "group") {
      return `Message #${selectedChannel.groupName} or @mention a peer…`;
    }
    return "Message #all-agents, or type @agent to direct-message…";
  }, [composerKind, replyContext, route, selectedChannel]);

  return (
    <footer className="shrink-0 border-t border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-2.5">
      {/* Top Context / Reply / Live Smart-Routing Bar */}
      <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2 text-[11px]">
        {replyContext ? (
          <div
            data-testid="agent-chat-reply-badge"
            title={replyContext.preview}
            className="inline-flex min-w-0 max-w-full items-center gap-1.5 rounded-lg bg-[rgb(var(--gato-running-rgb)/0.16)] px-2 py-0.5 font-mono text-[11px] text-[var(--gato-running)] ring-1 ring-[rgb(var(--gato-running-rgb)/0.34)]"
          >
            <span className="shrink-0 font-semibold">
              ↳ Reply #{replyContext.seq}
            </span>
            <span className="shrink-0 text-[var(--gato-text)]">
              @{replyContext.fromTitle}
            </span>
            <span className="min-w-0 truncate text-[var(--gato-dimmed)]">
              — {replyContext.preview}
            </span>
            <button
              type="button"
              onClick={onClearReply}
              className="ml-0.5 shrink-0 rounded p-0.5 hover:bg-[rgb(var(--gato-running-rgb)/0.22)] cursor-pointer"
              aria-label="Clear reply"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        ) : (
          <div
            data-testid="composer-route-indicator"
            className="flex flex-wrap items-center gap-1.5"
          >
            {route.mode === "direct" ? (
              <>
                <span className="inline-flex items-center gap-1 rounded-md bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1.5 py-0.5 font-mono text-[10.5px] font-medium text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.3)]">
                  <span>→</span>
                  <span>
                    {route.targets.map((t) => `@${t.title}`).join(", ")}
                  </span>
                </span>
                {route.autoRoutedFromMention && (
                  <button
                    type="button"
                    onClick={() => onForceBroadcastChange(true)}
                    className="rounded px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                  >
                    Broadcast @all instead
                  </button>
                )}
              </>
            ) : route.mode === "broadcast" ? (
              <>
                <span className="inline-flex items-center gap-1 rounded-md bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1.5 py-0.5 font-mono text-[10.5px] font-medium text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.3)]">
                  <Radio className="h-3 w-3" />
                  <span>
                    {route.groupName
                      ? `Broadcast to #${route.groupName}`
                      : `Broadcast @all (${activePeerCount} active)`}
                  </span>
                </span>
                {forceBroadcast && (
                  <button
                    type="button"
                    onClick={() => onForceBroadcastChange(false)}
                    className="rounded px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
                  >
                    Auto-route @mentions
                  </button>
                )}
              </>
            ) : null}
          </div>
        )}

        {feedback && (
          <span
            role={feedback.tone === "error" ? "alert" : "status"}
            className={`truncate font-mono text-[10.5px] ${
              feedback.tone === "error"
                ? "text-[var(--gato-error)]"
                : "text-[var(--gato-running)]"
            }`}
          >
            {feedback.text}
          </span>
        )}
      </div>

      {/* Unified Native Slack Composer Box */}
      <div className="relative rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-bg)] transition-colors focus-within:border-[var(--gato-accent)]">
        {/* `@` Mention Autocomplete Popover (solid opaque elevated surface) */}
        {mentionRange && mentionCandidates.length > 0 && (
          <div
            role="listbox"
            aria-label="Mention an agent or channel"
            data-testid="agent-chat-mention-popover"
            className="absolute bottom-full left-0 right-0 z-30 mb-1.5 max-h-56 overflow-y-auto rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-elevated)] p-1 shadow-lg"
          >
            <div className="px-2 py-1 font-mono text-[9.5px] uppercase tracking-wider text-[var(--gato-hint)]">
              Mention to route · ↑↓ navigate · ↵ insert
            </div>
            {mentionCandidates.map((cand, idx) => {
              const highlighted = idx === mentionIndex;
              const icon = cand.tool ? getToolIconPath(cand.tool) : null;
              return (
                <button
                  key={cand.id}
                  type="button"
                  role="option"
                  aria-selected={highlighted}
                  data-testid={`mention-option-${cand.handle}`}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    handleApplyMentionCandidate(cand);
                  }}
                  onMouseEnter={() => setMentionIndex(idx)}
                  className={`flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                    highlighted
                      ? "bg-[var(--gato-active-bg)] text-[var(--gato-text)]"
                      : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  {cand.kind === "peer" ? (
                    <span className="relative flex h-5 w-5 shrink-0 items-center justify-center rounded border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)]">
                      {icon ? (
                        <img
                          src={icon}
                          alt=""
                          className="h-3.5 w-3.5 object-contain"
                        />
                      ) : (
                        <AtSign className="h-3 w-3 text-[var(--gato-accent)]" />
                      )}
                      {cand.status && (
                        <span
                          className="absolute -right-0.5 -bottom-0.5 h-1.5 w-1.5 rounded-full"
                          style={{
                            backgroundColor: statusDotColor(cand.status),
                          }}
                        />
                      )}
                    </span>
                  ) : cand.kind === "all" ? (
                    <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]">
                      <Radio className="h-3 w-3" />
                    </span>
                  ) : (
                    <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded bg-[rgb(var(--gato-accent-rgb)/0.14)] text-[var(--gato-branch)]">
                      <Hash className="h-3 w-3" />
                    </span>
                  )}

                  <span className="min-w-0 flex-1">
                    <span className="flex items-center gap-1.5">
                      <span className="truncate font-mono font-semibold text-[var(--gato-text)]">
                        @{cand.handle}
                      </span>
                      {cand.tool && (
                        <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                          {cand.tool}
                        </span>
                      )}
                    </span>
                    {cand.subtitle && (
                      <span className="block truncate text-[10.5px] text-[var(--gato-dimmed)]">
                        {cand.subtitle}
                      </span>
                    )}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {/* Textarea (ALWAYS enabled — optimistic send never freezes typing!) */}
        <textarea
          ref={textareaRef}
          value={draft}
          onChange={(event) => {
            const next = event.target.value;
            onDraftChange(next);
            refreshMentionAtCaret(next, event.target.selectionStart);
          }}
          onClick={(event) => {
            refreshMentionAtCaret(
              event.currentTarget.value,
              event.currentTarget.selectionStart,
            );
          }}
          onKeyUp={(event) => {
            if (
              event.key === "ArrowLeft" ||
              event.key === "ArrowRight" ||
              event.key === "Home" ||
              event.key === "End"
            ) {
              refreshMentionAtCaret(
                event.currentTarget.value,
                event.currentTarget.selectionStart,
              );
            }
          }}
          onKeyDown={onTextareaKeyDown}
          rows={1}
          placeholder={composerPlaceholder}
          aria-label="Chat message"
          className="min-h-[40px] max-h-40 w-full resize-none overflow-y-auto bg-transparent px-3 pt-2.5 pb-1.5 text-[13.5px] leading-snug text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
        />

        {/* Compact Bottom Composer Toolbar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--gato-border-subtle)] px-2 py-1.5">
          <div className="flex items-center gap-1">
            {/* Attach File / Media Popover */}
            <div ref={attachPopoverRef} className="relative">
              <button
                type="button"
                onClick={() => onAttachOpenChange(!attachOpen)}
                aria-label="Attach file or media path"
                aria-expanded={attachOpen}
                title="Insert workspace file or media path (image, PDF, video, code)"
                className={`flex h-7 w-7 items-center justify-center rounded-lg transition-colors cursor-pointer ${
                  attachOpen
                    ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)]"
                    : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                }`}
              >
                <Paperclip className="h-3.5 w-3.5" />
              </button>

              {attachOpen && (
                <div
                  role="dialog"
                  aria-label="Attach file or media path"
                  data-testid="agent-chat-attach-popover"
                  className="liquid-glass-menu absolute bottom-full left-0 z-30 mb-2 w-[min(84vw,360px)] overflow-hidden rounded-xl"
                >
                  {activeSession ? (
                    <>
                      <div className="flex items-center gap-2 border-b border-[var(--glass-edge)] px-3 py-2">
                        <Search className="h-3.5 w-3.5 shrink-0 text-[var(--gato-dimmed)]" />
                        <input
                          ref={attachSearchRef}
                          type="text"
                          value={attachQuery}
                          onChange={(e) => setAttachQuery(e.target.value)}
                          placeholder={`Filter files in ${activeSession.title}…`}
                          aria-label="Filter workspace files"
                          className="min-w-0 flex-1 bg-transparent font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
                        />
                        <button
                          type="button"
                          onClick={() => onAttachOpenChange(false)}
                          aria-label="Close file picker"
                          className="rounded p-0.5 text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
                        >
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>

                      <div className="max-h-52 overflow-y-auto p-1.5">
                        {attachLoading ? (
                          <p className="px-2.5 py-4 text-center font-mono text-[11px] text-[var(--gato-dimmed)]">
                            Listing workspace files…
                          </p>
                        ) : attachError ? (
                          <p className="px-2.5 py-3 font-mono text-[11px] text-[var(--gato-error)]">
                            {attachError}
                          </p>
                        ) : filteredAttachFiles.length === 0 ? (
                          <p className="px-2.5 py-4 text-center font-mono text-[11px] text-[var(--gato-hint)]">
                            {attachQuery
                              ? "No matching workspace files."
                              : "No workspace files found."}
                          </p>
                        ) : (
                          filteredAttachFiles.map((filePath) => {
                            const mediaKind = detectMediaKind(filePath);
                            const FileIcon =
                              mediaKind === "image"
                                ? ImageIcon
                                : mediaKind === "pdf"
                                  ? FileText
                                  : mediaKind === "video"
                                    ? Film
                                    : FileCode2;
                            return (
                              <button
                                key={filePath}
                                type="button"
                                onClick={() =>
                                  handleInsertAttachmentPath(filePath)
                                }
                                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left font-mono text-[11.5px] text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.14)] cursor-pointer"
                              >
                                <FileIcon className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)] opacity-85" />
                                <span className="min-w-0 flex-1 truncate">
                                  {filePath}
                                </span>
                                {mediaKind && (
                                  <span className="shrink-0 rounded border border-[rgb(var(--gato-accent-rgb)/0.32)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-1 py-0 text-[9px] uppercase text-[var(--gato-accent)]">
                                    {mediaKind}
                                  </span>
                                )}
                              </button>
                            );
                          })
                        )}
                      </div>
                    </>
                  ) : (
                    <div className="flex items-center justify-between border-b border-[var(--glass-edge)] px-3 py-2">
                      <span className="font-mono text-[11px] font-medium text-[var(--gato-dimmed)]">
                        Insert file or media path
                      </span>
                      <button
                        type="button"
                        onClick={() => onAttachOpenChange(false)}
                        aria-label="Close file picker"
                        className="rounded p-0.5 text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
                      >
                        <X className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  )}

                  <div className="flex items-center gap-1.5 border-t border-[var(--glass-edge)] bg-[var(--gato-surface)] p-2">
                    <input
                      ref={activeSession ? undefined : attachSearchRef}
                      type="text"
                      value={manualPath}
                      onChange={(e) => setManualPath(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && manualPath.trim()) {
                          e.preventDefault();
                          handleInsertAttachmentPath(manualPath);
                        }
                      }}
                      placeholder="/path/to/image.png, report.pdf, demo.mp4…"
                      aria-label="Manual file or media path"
                      className="min-w-0 flex-1 rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2 py-1 font-mono text-[11px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                    />
                    <button
                      type="button"
                      disabled={!manualPath.trim()}
                      onClick={() => handleInsertAttachmentPath(manualPath)}
                      className="shrink-0 rounded-lg bg-[rgb(var(--gato-accent-rgb)/0.2)] px-2.5 py-1 font-mono text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.32)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                    >
                      Insert
                    </button>
                  </div>
                </div>
              )}
            </div>

            {/* Quick `@` Mention Trigger */}
            <button
              type="button"
              onClick={handleInsertAtTrigger}
              aria-label="Mention an agent"
              title="Mention an agent (@)"
              className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <AtSign className="h-3.5 w-3.5" />
            </button>

            {/* Compact Mode Toggle: Ask (expects reply) <-> Note (FYI) */}
            {route.mode === "direct" && (
              <div
                role="group"
                aria-label="Message kind"
                className="ml-1 inline-flex rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] p-0.5 font-mono text-[10.5px]"
              >
                <button
                  type="button"
                  onClick={() => onComposerKindChange("ask")}
                  aria-pressed={composerKind === "ask"}
                  title="Ask (instructs agent to reply right here in Slack)"
                  className={`rounded-md px-2 py-0.5 transition-colors cursor-pointer ${
                    composerKind === "ask"
                      ? "bg-[rgb(var(--gato-waiting-rgb)/0.22)] font-semibold text-[var(--gato-waiting)]"
                      : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  Ask
                </button>
                <button
                  type="button"
                  onClick={() => onComposerKindChange("message")}
                  aria-pressed={composerKind === "message"}
                  title="Note (FYI message without requiring a Slack reply)"
                  className={`rounded-md px-2 py-0.5 transition-colors cursor-pointer ${
                    composerKind === "message"
                      ? "bg-[var(--gato-active-bg)] font-semibold text-[var(--gato-text)]"
                      : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  Note
                </button>
              </div>
            )}
          </div>

          <div className="flex items-center gap-2">
            <span className="hidden sm:inline-flex items-center gap-1 font-mono text-[10px] text-[var(--gato-hint)]">
              <kbd className="gato-kbd">↵</kbd>
              <span>send</span>
              <span className="opacity-40">·</span>
              <kbd className="gato-kbd">⇧↵</kbd>
              <span>newline</span>
            </span>
            <button
              type="button"
              onClick={onSend}
              disabled={!draft.trim()}
              className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-lg bg-[var(--gato-accent)] px-3 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
              aria-label="Send message"
            >
              <Send className="h-3 w-3" />
              <span>Send</span>
            </button>
          </div>
        </div>
      </div>
    </footer>
  );
}
