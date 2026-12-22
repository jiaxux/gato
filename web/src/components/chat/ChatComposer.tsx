import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  FileDiff,
  FolderTree,
  Image as ImageLucideIcon,
  Layers,
  MessageSquare,
  MoreHorizontal,
  SquareTerminal,
  Terminal,
} from "lucide-react";

import { useIsCoarsePointer } from "../../hooks/useIsCoarsePointer";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../../hooks/useMobileViewportLock";
import { pasteImage, sendSessionMessage, startSession } from "../../lib/api";
import { mobileComposerBottomStyle } from "../../lib/mobileComposerLayout";
import { isIOS, isStandalone } from "../../lib/platform";
import { isFederatedRemoteSession } from "../../lib/remoteSession";
import type { SessionResponse, SessionStatus } from "../../lib/types";

/** Tallest the field grows before it scrolls (tighter while soft keyboard is open). */
const MAX_FIELD_PX = 140;
const MAX_FIELD_PX_KEYBOARD = 96;

const WAITING_QUICK_REPLIES = ["Continue", "Yes", "No", "1", "2"] as const;

interface ImageAttachment {
  id: number;
  name: string;
  previewUrl: string | null;
  status: "uploading" | "ready" | "error";
  path: string | null;
}

interface Notice {
  tone: "info" | "success" | "error";
  text: string;
}

export interface NextAttentionTarget {
  id: string;
  title: string;
  waiting: boolean;
}

export interface ChatComposerProps {
  sessionId: string;
  placeholder: string;
  onSend: (text: string) => void;
  /** Session status drives quick-action chips and the Stopped/Error resume bar. */
  status?: SessionStatus;
  /** Session error text displayed when `status === "Error"`. */
  lastError?: string | null;
  /** True while the inline permission card is visible (suppresses redundant waiting chips). */
  hasPendingPermission?: boolean;
  /** Raw SSH-tmux sessions do not support host paste-image upload; federated
   *  remote daemon sessions (`remote::<host>::<id>`) proxy `/paste-image`. */
  isSsh?: boolean;
  /** Flip to the live terminal view. */
  onShowTerminal?: () => void;
  /** Send Ctrl+C interrupt without adding a chat bubble; falls back to `sendSessionMessage(id, "\x03")`. */
  onInterrupt?: () => Promise<string | null> | void;
  /** Notified when `startSession()` succeeds from the Stopped/Error bar. */
  onSessionStarted?: (session: SessionResponse) => void;
  /** When false, an ancestor (e.g. ChatFeedView) already applies `useMobileKeyboard().keyboardHeight`. */
  manageKeyboardLift?: boolean;
  /** Enable Diff / Files actions inside the thumb `+` action tray. */
  canUseDiff?: boolean;
  /** Changed file count shown as a badge on the Diff tile in the `+` action tray. */
  diffCount?: number;
  /** Enable Paired Shell action inside the thumb `+` action tray. */
  canUseTerminal?: boolean;
  /** Open Diff pane from the thumb `+` action tray. */
  onOpenDiff?: () => void;
  /** Open Files pane from the thumb `+` action tray. */
  onOpenFiles?: () => void;
  /** Open Paired Shell pane from the thumb `+` action tray. */
  onOpenPairedTerminal?: () => void;
  /** Open session actions bottom sheet from the thumb `+` action tray. */
  onOpenSessionActions?: () => void;
  /** Open the channels swipe drawer from the thumb `+` action tray. */
  onOpenChannels?: () => void;
  /** Unread peer-to-peer chat count for this session (shown on the Agent Chat tile in the `+` tray). */
  chatUnreadCount?: number;
  /** Open Agent Chat focused on this session from the thumb `+` action tray. */
  onOpenAgentChat?: () => void;
  /** Next waiting/unread session for one-thumb hopping without reaching top-left. */
  nextAttentionSession?: NextAttentionTarget | null;
  /** Jump to `nextAttentionSession`. */
  onJumpToAttention?: () => void;
}

function draftKey(sessionId: string): string {
  return `gato.feed.draft.${sessionId}`;
}

function readDraft(sessionId: string): string {
  try {
    return sessionStorage.getItem(draftKey(sessionId)) ?? "";
  } catch {
    return "";
  }
}

/** Backslash-escape whitespace and backslashes in a pasted image path so the
 *  CLI agent parses paths with spaces as a single token. */
function escapePastePath(path: string): string {
  return path.replace(/[\\ \t]/g, (c) => `\\${c}`);
}

function safeCreateObjectUrl(file: File): string | null {
  try {
    return typeof URL !== "undefined" && typeof URL.createObjectURL === "function" ? URL.createObjectURL(file) : null;
  } catch {
    return null;
  }
}

function safeRevokeObjectUrl(url: string | null): void {
  if (!url) return;
  try {
    if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      URL.revokeObjectURL(url);
    }
  } catch {
    // Ignore revoke failures in synthetic environments.
  }
}

/** The Slack-grade message composer for mobile chat feeds: 16px no-zoom textarea,
 *  safe-area + smooth keyboard lift, photo upload via `pasteImage()`, context-aware
 *  quick-action chips, and a 1-tap Resume/Start bar when the session is stopped/errored. */
export function ChatComposer({
  sessionId,
  placeholder,
  onSend,
  status,
  lastError,
  hasPendingPermission = false,
  isSsh = false,
  onShowTerminal,
  onInterrupt,
  onSessionStarted,
  manageKeyboardLift = true,
  canUseDiff = false,
  diffCount = 0,
  canUseTerminal = false,
  onOpenDiff,
  onOpenFiles,
  onOpenPairedTerminal,
  onOpenSessionActions,
  onOpenChannels,
  chatUnreadCount = 0,
  onOpenAgentChat,
  nextAttentionSession = null,
  onJumpToAttention,
}: ChatComposerProps) {
  const [text, setText] = useState(() => readDraft(sessionId));
  const [trayOpen, setTrayOpen] = useState(false);
  const composerRef = useRef<HTMLDivElement>(null);
  const fieldRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const coarse = useIsCoarsePointer();
  const { keyboardOpen, keyboardHeight, iosPwaAccessoryOverlap } = useMobileKeyboard();
  const blockImageUpload = isSsh && !isFederatedRemoteSession({ id: sessionId });

  const hasSessionTrayActions = Boolean(
    (canUseDiff && onOpenDiff) ||
    (canUseDiff && onOpenFiles) ||
    (canUseTerminal && onOpenPairedTerminal) ||
    onOpenAgentChat ||
    onOpenSessionActions ||
    onOpenChannels,
  );

  // Close the thumb `+` action tray on outside tap or Escape.
  useEffect(() => {
    if (!trayOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const root = composerRef.current;
      if (root && event.target instanceof Node && !root.contains(event.target)) {
        setTrayOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setTrayOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [trayOpen]);

  const runTrayAction = useCallback((fn: () => void) => {
    setTrayOpen(false);
    fn();
  }, []);

  // --- image attachments ----------------------------------------------------
  const [attachments, setAttachments] = useState<ImageAttachment[]>([]);
  const attachmentsRef = useRef<ImageAttachment[]>([]);
  const nextAttachId = useRef(1);
  const mountedRef = useRef(true);

  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      for (const att of attachmentsRef.current) safeRevokeObjectUrl(att.previewUrl);
    };
  }, []);

  // --- subtle inline status notice (upload / interrupt) ---------------------
  const [notice, setNotice] = useState<Notice | null>(null);
  const noticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const showNotice = useCallback((next: Notice, autoClearMs = 2800) => {
    if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
    setNotice(next);
    if (autoClearMs > 0) {
      noticeTimerRef.current = setTimeout(() => {
        if (mountedRef.current) setNotice(null);
      }, autoClearMs);
    }
  }, []);

  useEffect(
    () => () => {
      if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
    },
    [],
  );

  // --- draft persistence & auto-grow ----------------------------------------
  useEffect(() => {
    try {
      if (text) sessionStorage.setItem(draftKey(sessionId), text);
      else sessionStorage.removeItem(draftKey(sessionId));
    } catch {
      // Private browsing: drafts are a nicety.
    }
  }, [sessionId, text]);

  useLayoutEffect(() => {
    const field = fieldRef.current;
    if (!field) return;
    const cap = keyboardOpen ? MAX_FIELD_PX_KEYBOARD : MAX_FIELD_PX;
    field.style.height = "auto";
    field.style.height = `${Math.min(field.scrollHeight, cap)}px`;
  }, [text, status, keyboardOpen]);

  // --- photo upload ---------------------------------------------------------
  const uploadImages = useCallback(
    async (files: File[]) => {
      const images = files.filter((file) => !file.type || file.type.startsWith("image/"));
      if (images.length === 0) return;

      const entries: { id: number; file: File; previewUrl: string | null }[] = images.map((file) => ({
        id: nextAttachId.current++,
        file,
        previewUrl: safeCreateObjectUrl(file),
      }));

      setAttachments((current) => [
        ...current,
        ...entries.map((entry) => ({
          id: entry.id,
          name: entry.file.name || "Photo",
          previewUrl: entry.previewUrl,
          status: "uploading" as const,
          path: null,
        })),
      ]);
      showNotice(
        { tone: "info", text: images.length > 1 ? `Uploading ${images.length} images…` : "Uploading image…" },
        0,
      );

      let uploadedCount = 0;
      let failedCount = 0;
      await Promise.all(
        entries.map(async (entry) => {
          const path = await pasteImage(sessionId, entry.file);
          if (!mountedRef.current) return;
          if (path) {
            uploadedCount += 1;
            setAttachments((current) =>
              current.map((att) => (att.id === entry.id ? { ...att, status: "ready", path } : att)),
            );
          } else {
            failedCount += 1;
            setAttachments((current) =>
              current.map((att) => (att.id === entry.id ? { ...att, status: "error" } : att)),
            );
          }
        }),
      );

      if (!mountedRef.current) return;
      if (failedCount === 0 && uploadedCount > 0) {
        showNotice({
          tone: "success",
          text: uploadedCount > 1 ? `${uploadedCount} images attached` : "Image attached",
        });
      } else if (uploadedCount > 0) {
        showNotice({
          tone: "error",
          text: `${uploadedCount} attached, ${failedCount} failed to upload`,
        });
      } else {
        showNotice({ tone: "error", text: "Could not upload image" });
      }
    },
    [sessionId, showNotice],
  );

  const removeAttachment = useCallback((id: number) => {
    setAttachments((current) => {
      const target = current.find((att) => att.id === id);
      if (target) safeRevokeObjectUrl(target.previewUrl);
      return current.filter((att) => att.id !== id);
    });
  }, []);

  const handleFileChange = useCallback(
    (event: React.ChangeEvent<HTMLInputElement>) => {
      if (blockImageUpload) return;
      const files = event.target.files ? Array.from(event.target.files) : [];
      // Reset input so selecting the same image again still triggers onChange.
      event.target.value = "";
      if (files.length > 0) void uploadImages(files);
    },
    [blockImageUpload, uploadImages],
  );

  const handlePaste = useCallback(
    (event: React.ClipboardEvent<HTMLTextAreaElement>) => {
      if (blockImageUpload) return;
      const files = Array.from(event.clipboardData?.files ?? []).filter((f) => f.type.startsWith("image/"));
      if (files.length > 0) {
        event.preventDefault();
        void uploadImages(files);
      }
    },
    [blockImageUpload, uploadImages],
  );

  // --- submit ---------------------------------------------------------------
  const uploadingAny = attachments.some((att) => att.status === "uploading");
  const readyAttachments = attachments.filter((att) => att.status === "ready" && att.path);
  const canSend = !uploadingAny && (text.trim().length > 0 || readyAttachments.length > 0);

  const submit = useCallback(() => {
    if (!canSend) return;
    const trimmed = text.trim();
    const imageTokens = readyAttachments.map((att) => escapePastePath(att.path!));
    const payload =
      trimmed && imageTokens.length > 0
        ? `${trimmed}\n${imageTokens.join(" ")}`
        : imageTokens.length > 0
          ? imageTokens.join(" ")
          : trimmed;

    onSend(payload);
    setText("");
    if (attachments.length > 0) {
      for (const att of attachments) safeRevokeObjectUrl(att.previewUrl);
      setAttachments([]);
      if (imageTokens.length > 0) {
        showNotice({ tone: "success", text: imageTokens.length > 1 ? "Images sent" : "Image sent" }, 2000);
      }
    }
    // Keep the keyboard up for the next message when typing text.
    if (trimmed) fieldRef.current?.focus();
  }, [attachments, canSend, onSend, readyAttachments, showNotice, text]);

  // --- interrupt & resume ---------------------------------------------------
  const [interrupting, setInterrupting] = useState(false);
  const handleInterrupt = useCallback(async () => {
    if (interrupting) return;
    setInterrupting(true);
    showNotice({ tone: "info", text: "Sending Ctrl+C…" }, 0);
    const error = onInterrupt ? await onInterrupt() : await sendSessionMessage(sessionId, "\x03");
    if (!mountedRef.current) return;
    setInterrupting(false);
    if (typeof error === "string" && error.length > 0) {
      showNotice({ tone: "error", text: error }, 3200);
    } else {
      showNotice({ tone: "success", text: "Sent Ctrl+C" }, 2000);
    }
  }, [interrupting, onInterrupt, sessionId, showNotice]);

  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const handleStart = useCallback(async () => {
    if (starting) return;
    setStarting(true);
    setStartError(null);
    const updated = await startSession(sessionId);
    if (!mountedRef.current) return;
    setStarting(false);
    if (updated) {
      onSessionStarted?.(updated);
    } else {
      setStartError("Could not start session. Try opening the terminal.");
    }
  }, [onSessionStarted, sessionId, starting]);

  // --- safe-area & keyboard bottom inset ------------------------------------
  const effectiveAccessoryOverlap =
    iosPwaAccessoryOverlap ?? (keyboardOpen && isIOS() && isStandalone() && keyboardHeight === 0);
  const bottomStyle = mobileComposerBottomStyle({
    keyboardOpen,
    keyboardHeight,
    manageKeyboardLift,
    rootLockedToVisualViewport: isMobileViewportRootLocked(),
    iosPwaAccessoryOverlap: effectiveAccessoryOverlap,
  });

  // --- Stopped / Error replacement bar --------------------------------------
  const isStopped = status === "Stopped";
  const isError = status === "Error";
  if (isStopped || isError) {
    return (
      <div
        className="relative z-10 shrink-0 border-t border-surface-700/60 bg-surface-850/95 px-3.5 pt-3"
        style={{
          paddingBottom: "var(--mobile-nav-bottom-pad, max(0.625rem, calc(env(safe-area-inset-bottom, 0px) - 14px)))",
        }}
        data-testid="chat-composer-stopped"
      >
        <div className="flex items-start gap-2.5">
          <span
            aria-hidden
            className={`mt-1.5 size-2 shrink-0 rounded-full ${isError ? "bg-status-error" : "bg-status-stopped"}`}
          />
          <div className="min-w-0 flex-1">
            <div className="flex items-center justify-between gap-2">
              <div className="text-sm font-semibold text-text-primary">
                {isError ? "Session stopped with an error" : "Session stopped"}
              </div>
              {!keyboardOpen && nextAttentionSession && onJumpToAttention && (
                <button
                  type="button"
                  onClick={onJumpToAttention}
                  data-testid="chat-chip-next-attention"
                  className="inline-flex min-h-[28px] max-w-[165px] shrink-0 items-center gap-1 rounded-full border border-status-waiting/45 bg-status-waiting/15 px-2.5 text-[11px] font-semibold text-status-waiting active:scale-95 cursor-pointer touch-manipulation"
                >
                  <span className="truncate">Next: {nextAttentionSession.title}</span>
                  <span aria-hidden>→</span>
                </button>
              )}
            </div>
            {isError && lastError && (
              <p className="mt-0.5 line-clamp-2 break-words text-xs text-status-error/90">{lastError}</p>
            )}
            {!lastError && (
              <p className="mt-0.5 text-xs text-text-dim">Resume this session to continue messaging the agent.</p>
            )}
            {startError && <p className="mt-1 text-xs text-status-error">{startError}</p>}
          </div>
        </div>
        <div className="mt-2.5 flex items-center gap-2">
          <button
            type="button"
            disabled={starting}
            onClick={() => void handleStart()}
            data-testid="chat-composer-resume"
            className="flex min-h-11 flex-1 items-center justify-center gap-2 rounded-xl bg-brand-600 px-4 text-[15px] font-semibold text-text-on-brand active:scale-[0.98] disabled:opacity-60 transition-transform cursor-pointer touch-manipulation"
          >
            <PlayIcon />
            <span>{starting ? "Starting…" : isError ? "Start Session" : "Resume Session"}</span>
          </button>
          {onShowTerminal && (
            <button
              type="button"
              onClick={onShowTerminal}
              data-testid="chat-composer-open-terminal"
              className="flex min-h-11 shrink-0 items-center justify-center gap-1.5 rounded-xl border border-surface-600 bg-surface-900 px-3.5 text-sm font-semibold text-text-primary active:bg-surface-800 active:scale-[0.98] transition-transform cursor-pointer touch-manipulation"
            >
              <TerminalSmallIcon />
              <span>Open Terminal</span>
            </button>
          )}
        </div>
      </div>
    );
  }

  // --- Context-aware quick-action chips -------------------------------------
  // Hide canned waiting quick-replies once the user is actively typing a custom
  // message while the keyboard is raised so the chat feed keeps maximum room.
  const showWaitingChips = status === "Waiting" && !hasPendingPermission && !(keyboardOpen && text.trim().length > 0);
  const showRunningChips = status === "Running" || status === "Starting";
  // Keep the 1-thumb Next-Attention hop chip hidden while the soft keyboard is
  // open so typing stays uncluttered and `chat-composer-chips` unmounts cleanly.
  const showNextAttentionChip = !keyboardOpen && Boolean(nextAttentionSession && onJumpToAttention);
  const chipMinH = keyboardOpen ? "min-h-[30px]" : "min-h-[34px]";
  const showLeftButton = hasSessionTrayActions || !blockImageUpload;

  return (
    <div
      ref={composerRef}
      className="relative z-10 shrink-0 border-t border-surface-700/60 bg-surface-900 px-3 pt-2"
      style={bottomStyle}
    >
      {/* Floating thumb `+` action tray anchored directly above the composer */}
      {trayOpen && hasSessionTrayActions && (
        <div
          role="menu"
          aria-label="Quick session actions"
          data-testid="chat-composer-action-tray"
          data-no-swipe-drawer="true"
          className="mobile-thumb-glass mobile-action-tray-enter absolute bottom-full left-3 right-3 mb-2 z-30 rounded-2xl border border-surface-700/80 p-2 shadow-2xl"
        >
          <div className="grid grid-cols-4 gap-1.5">
            {!blockImageUpload && (
              <button
                type="button"
                role="menuitem"
                disabled={uploadingAny}
                onClick={() => runTrayAction(() => fileInputRef.current?.click())}
                data-testid="chat-composer-attach"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 disabled:opacity-50 cursor-pointer"
              >
                <ImageLucideIcon className="h-[18px] w-[18px] text-brand-400" aria-hidden="true" />
                <span>Photo</span>
              </button>
            )}
            {onOpenAgentChat && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenAgentChat)}
                data-testid="chat-tray-agent-chat"
                className="mobile-tap relative flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <MessageSquare className="h-[18px] w-[18px] text-status-waiting" aria-hidden="true" />
                <span className="whitespace-nowrap">Agent Chat</span>
                {chatUnreadCount > 0 && (
                  <span
                    data-testid="chat-tray-agent-chat-badge"
                    className="absolute right-1.5 top-1 inline-flex min-w-[16px] items-center justify-center rounded-full bg-status-waiting px-1 text-[10px] font-bold leading-4 text-surface-950 tabular-nums"
                  >
                    {chatUnreadCount > 99 ? "99+" : chatUnreadCount}
                  </span>
                )}
              </button>
            )}
            {canUseDiff && onOpenDiff && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenDiff)}
                data-testid="chat-tray-diff"
                className="mobile-tap relative flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <FileDiff className="h-[18px] w-[18px] text-status-running" aria-hidden="true" />
                <span>Diff</span>
                {diffCount > 0 && (
                  <span
                    data-testid="chat-tray-diff-badge"
                    className="absolute right-1.5 top-1 inline-flex min-w-[16px] items-center justify-center rounded-full bg-brand-600 px-1 text-[10px] font-bold leading-4 text-text-on-brand tabular-nums"
                  >
                    {diffCount > 99 ? "99+" : diffCount}
                  </span>
                )}
              </button>
            )}
            {canUseDiff && onOpenFiles && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenFiles)}
                data-testid="chat-tray-files"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <FolderTree className="h-[18px] w-[18px] text-text-secondary" aria-hidden="true" />
                <span>Files</span>
              </button>
            )}
            {onShowTerminal && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onShowTerminal)}
                data-testid="chat-tray-terminal"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <Terminal className="h-[18px] w-[18px] text-text-secondary" aria-hidden="true" />
                <span>Terminal</span>
              </button>
            )}
            {canUseTerminal && onOpenPairedTerminal && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenPairedTerminal)}
                data-testid="chat-tray-shell"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <SquareTerminal className="h-[18px] w-[18px] text-text-secondary" aria-hidden="true" />
                <span>Shell</span>
              </button>
            )}
            {onOpenSessionActions && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenSessionActions)}
                data-testid="chat-tray-actions"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <MoreHorizontal className="h-[18px] w-[18px] text-text-secondary" aria-hidden="true" />
                <span>Actions</span>
              </button>
            )}
            {onOpenChannels && (
              <button
                type="button"
                role="menuitem"
                onClick={() => runTrayAction(onOpenChannels)}
                data-testid="chat-tray-channels"
                className="mobile-tap flex min-h-[54px] flex-col items-center justify-center gap-1 rounded-xl bg-surface-800/80 px-1.5 py-2 text-[11px] font-medium text-text-primary active:bg-surface-700 active:scale-95 cursor-pointer"
              >
                <Layers className="h-[18px] w-[18px] text-brand-400" aria-hidden="true" />
                <span>Channels</span>
              </button>
            )}
          </div>
        </div>
      )}

      {/* Quick-action chips strip */}
      {(showWaitingChips || showRunningChips || showNextAttentionChip) && (
        <div
          className={`${keyboardOpen ? "mb-1.5" : "mb-2"} -mx-1 flex items-center gap-1.5 overflow-x-auto px-1 pb-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden`}
          data-testid="chat-composer-chips"
          data-no-swipe-drawer="true"
        >
          {showWaitingChips && (
            <>
              {WAITING_QUICK_REPLIES.map((reply, index) => (
                <button
                  key={reply}
                  type="button"
                  onClick={() => onSend(reply)}
                  onPointerDown={(e) => e.preventDefault()}
                  data-testid={`chat-chip-${reply.toLowerCase()}`}
                  className={`${chipMinH} shrink-0 whitespace-nowrap rounded-full border px-3 text-xs font-semibold active:scale-[0.96] transition-transform cursor-pointer touch-manipulation ${
                    index === 0
                      ? "border-brand-500/40 bg-brand-600/15 text-brand-400 active:bg-brand-600/25"
                      : "border-surface-700 bg-surface-850 text-text-primary active:bg-surface-700"
                  }`}
                >
                  {reply}
                </button>
              ))}
              {onShowTerminal && (
                <button
                  type="button"
                  onClick={onShowTerminal}
                  data-testid="chat-chip-terminal"
                  className={`inline-flex ${chipMinH} shrink-0 items-center gap-1 whitespace-nowrap rounded-full border border-surface-700 bg-surface-850 px-3 text-xs font-medium text-text-secondary active:bg-surface-700 active:scale-[0.96] transition-transform cursor-pointer touch-manipulation`}
                >
                  <TerminalSmallIcon />
                  <span>Terminal</span>
                </button>
              )}
            </>
          )}

          {showRunningChips && (
            <>
              <button
                type="button"
                disabled={interrupting}
                onClick={() => void handleInterrupt()}
                data-testid="chat-chip-interrupt"
                className={`inline-flex ${chipMinH} shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border border-status-warning/35 bg-status-warning/10 px-3 text-xs font-semibold text-status-warning active:bg-status-warning/20 active:scale-[0.96] disabled:opacity-50 transition-transform cursor-pointer touch-manipulation`}
              >
                <StopCircleIcon />
                <span>{interrupting ? "Interrupting…" : "Interrupt (Ctrl+C)"}</span>
              </button>
              {onShowTerminal && (
                <button
                  type="button"
                  onClick={onShowTerminal}
                  data-testid="chat-chip-terminal"
                  className={`inline-flex ${chipMinH} shrink-0 items-center gap-1 whitespace-nowrap rounded-full border border-surface-700 bg-surface-850 px-3 text-xs font-medium text-text-secondary active:bg-surface-700 active:scale-[0.96] transition-transform cursor-pointer touch-manipulation`}
                >
                  <TerminalSmallIcon />
                  <span>Terminal</span>
                </button>
              )}
            </>
          )}

          {showNextAttentionChip && nextAttentionSession && onJumpToAttention && (
            <button
              type="button"
              onClick={onJumpToAttention}
              data-testid="chat-chip-next-attention"
              className={`inline-flex ${chipMinH} shrink-0 max-w-[215px] items-center gap-1.5 whitespace-nowrap rounded-full border px-3 text-xs font-semibold active:scale-[0.96] transition-transform cursor-pointer touch-manipulation ${
                nextAttentionSession.waiting
                  ? "border-status-waiting/45 bg-status-waiting/15 text-status-waiting active:bg-status-waiting/25"
                  : "border-status-unread/45 bg-status-unread/15 text-status-unread active:bg-status-unread/25"
              }`}
            >
              <span
                aria-hidden
                className={`size-1.5 shrink-0 rounded-full ${
                  nextAttentionSession.waiting ? "bg-status-waiting motion-safe:animate-pulse" : "bg-status-unread"
                }`}
              />
              <span className="truncate">
                {nextAttentionSession.waiting ? "Next waiting" : "Next"}: {nextAttentionSession.title}
              </span>
              <span aria-hidden className="shrink-0">
                →
              </span>
            </button>
          )}
        </div>
      )}

      {/* Subtle upload / interrupt feedback toast */}
      {notice && (
        <div
          role="status"
          aria-live="polite"
          data-testid="chat-composer-notice"
          className={`mb-1.5 flex items-center gap-1.5 px-1 text-xs font-medium ${
            notice.tone === "error"
              ? "text-status-error"
              : notice.tone === "success"
                ? "text-status-running"
                : "text-text-dim"
          }`}
        >
          <span
            aria-hidden
            className={`size-1.5 shrink-0 rounded-full ${
              notice.tone === "error"
                ? "bg-status-error"
                : notice.tone === "success"
                  ? "bg-status-running"
                  : "bg-brand-400 animate-pulse"
            }`}
          />
          <span className="truncate">{notice.text}</span>
        </div>
      )}

      {/* Attached image preview chips */}
      {attachments.length > 0 && (
        <div
          className="mb-2 flex items-center gap-2 overflow-x-auto pb-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
          data-testid="chat-composer-attachments"
          data-no-swipe-drawer="true"
        >
          {attachments.map((att) => (
            <div
              key={att.id}
              className={`relative flex shrink-0 items-center gap-2 rounded-xl border px-2 py-1.5 ${
                att.status === "error"
                  ? "border-status-error/50 bg-status-error/10"
                  : "border-surface-700 bg-surface-850"
              }`}
            >
              {att.previewUrl ? (
                <img src={att.previewUrl} alt="" className="size-9 shrink-0 rounded-lg object-cover bg-surface-900" />
              ) : (
                <div className="grid size-9 shrink-0 place-items-center rounded-lg bg-surface-800 text-text-dim">
                  <ImageIcon />
                </div>
              )}
              <div className="min-w-0 max-w-[120px]">
                <div className="truncate text-xs font-medium text-text-primary">{att.name}</div>
                <div
                  className={`text-[11px] ${
                    att.status === "error"
                      ? "text-status-error"
                      : att.status === "ready"
                        ? "text-status-running"
                        : "text-text-dim"
                  }`}
                >
                  {att.status === "uploading" ? "Uploading…" : att.status === "ready" ? "Ready" : "Failed"}
                </div>
              </div>
              <button
                type="button"
                onClick={() => removeAttachment(att.id)}
                aria-label={`Remove ${att.name}`}
                className="grid size-7 shrink-0 place-items-center rounded-full text-text-dim hover:bg-surface-700 hover:text-text-primary cursor-pointer touch-manipulation"
              >
                <CloseIcon />
              </button>
            </div>
          ))}
        </div>
      )}

      {/* Hidden file picker for photo/image uploads */}
      <input
        ref={fileInputRef}
        type="file"
        accept="image/*"
        multiple
        onChange={handleFileChange}
        className="hidden"
        aria-hidden="true"
        tabIndex={-1}
        data-testid="chat-composer-file-input"
      />

      {/* Composer pill */}
      <div className="flex items-end gap-1.5 rounded-2xl border border-surface-600 bg-surface-850 py-1 pl-1.5 pr-1 focus-within:border-brand-500">
        {hasSessionTrayActions ? (
          <button
            type="button"
            onClick={() => setTrayOpen((open) => !open)}
            aria-label={trayOpen ? "Close quick actions" : "Quick actions"}
            aria-expanded={trayOpen}
            aria-haspopup="menu"
            title="Quick actions"
            data-testid="chat-composer-plus"
            className={`relative mb-0.5 grid size-9 shrink-0 place-items-center rounded-full active:scale-90 transition-[background-color,color,transform] duration-150 cursor-pointer touch-manipulation ${
              trayOpen
                ? "rotate-45 bg-brand-600 text-text-on-brand"
                : "bg-surface-800 text-text-secondary active:bg-surface-700"
            }`}
          >
            <PlusIcon />
            {chatUnreadCount > 0 && !trayOpen && (
              <span
                aria-hidden="true"
                data-testid="chat-composer-plus-unread-dot"
                className="absolute right-0.5 top-0.5 size-2 rounded-full bg-status-waiting ring-2 ring-surface-850"
              />
            )}
          </button>
        ) : (
          !blockImageUpload && (
            <button
              type="button"
              onClick={() => fileInputRef.current?.click()}
              disabled={uploadingAny}
              aria-label="Attach photo"
              title="Attach photo"
              data-testid="chat-composer-attach"
              className="mb-0.5 grid size-9 shrink-0 place-items-center rounded-full bg-surface-800 text-text-secondary active:bg-surface-700 active:scale-90 disabled:opacity-50 transition-[background-color,transform] cursor-pointer touch-manipulation"
            >
              <PlusIcon />
            </button>
          )
        )}
        <textarea
          ref={fieldRef}
          value={text}
          onChange={(event) => setText(event.target.value)}
          onFocus={() => {
            if (trayOpen) setTrayOpen(false);
          }}
          onPaste={handlePaste}
          onKeyDown={(event) => {
            // On a phone Return is a new line, as in messaging apps; with a
            // hardware keyboard Enter sends and Shift+Enter breaks the line.
            if (event.key === "Enter" && !event.shiftKey && !coarse && !event.nativeEvent.isComposing) {
              event.preventDefault();
              submit();
            }
          }}
          rows={1}
          placeholder={placeholder}
          aria-label="Message"
          enterKeyHint={coarse ? "enter" : "send"}
          data-testid="chat-composer-input"
          // 16px keeps iOS from zooming the page when the field is focused.
          className={`min-h-9 flex-1 resize-none bg-transparent py-1.5 text-[16px] leading-6 text-text-primary placeholder:text-text-dim outline-none ${
            showLeftButton ? "pl-1" : "pl-2"
          }`}
        />
        <button
          type="button"
          onClick={submit}
          // Keep focus in the field so the keyboard does not close on send.
          onPointerDown={(event) => event.preventDefault()}
          disabled={!canSend}
          aria-label="Send"
          data-testid="chat-composer-send"
          className="mb-0.5 grid size-9 shrink-0 place-items-center rounded-full bg-brand-600 text-text-on-brand transition-[opacity,transform] active:scale-90 disabled:bg-surface-700 disabled:text-text-dim cursor-pointer touch-manipulation"
        >
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden
          >
            <path d="M12 19V5M5.5 11.5 12 5l6.5 6.5" />
          </svg>
        </button>
      </div>
    </div>
  );
}

function PlusIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <path d="M12 5v14M5 12h14" />
    </svg>
  );
}

function CloseIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <path d="M18 6 6 18M6 6l12 12" />
    </svg>
  );
}

function ImageIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="3" y="5" width="18" height="14" rx="2" />
      <circle cx="8.5" cy="10" r="1.5" />
      <path d="m21 15-4.5-4.5L9 18" />
    </svg>
  );
}

function PlayIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden>
      <polygon points="6 4 20 12 6 20 6 4" />
    </svg>
  );
}

function TerminalSmallIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.1"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="m7.5 9.5 3 2.5-3 2.5M13 14.5h3.5" />
    </svg>
  );
}

function StopCircleIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <circle cx="12" cy="12" r="9" />
      <rect x="9" y="9" width="6" height="6" rx="1" fill="currentColor" stroke="none" />
    </svg>
  );
}
