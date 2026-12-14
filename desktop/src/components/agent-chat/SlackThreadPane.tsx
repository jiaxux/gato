import { memo } from "react";
import { MessageSquare, Reply, X } from "lucide-react";
import type { ChatMessage } from "../../lib/ipc";
import { getToolIconPath } from "../../lib/uiTypes";
import {
  formatRelativeTimestamp,
  formatSenderName,
  isHumanMessage,
  senderAvatarToneClass,
  senderInitial,
} from "./helpers";
import { ChatMessageBody } from "./SlackMessageRow";

interface SlackThreadPaneProps {
  rootMessage: ChatMessage;
  replies: ChatMessage[];
  resolveMessageRoot: (msg: ChatMessage) => string | undefined;
  resolveMessageArtifactDir: (msg: ChatMessage) => string | undefined;
  onJumpToMessage: (seq: number) => void;
  onMentionClick: (mention: string, meta?: { shiftKey?: boolean }) => void;
  onOpenFile: (path: string, sessionRoot?: string) => void;
  onNotify: (message: string, tone?: "info" | "success" | "error") => void;
  onReplyInThread: (msg: ChatMessage) => void;
  onClose: () => void;
}

export const SlackThreadPane = memo(function SlackThreadPane({
  rootMessage,
  replies,
  resolveMessageRoot,
  resolveMessageArtifactDir,
  onJumpToMessage,
  onMentionClick,
  onOpenFile,
  onNotify,
  onReplyInThread,
  onClose,
}: SlackThreadPaneProps) {
  const renderEntry = (msg: ChatMessage, isRoot: boolean) => {
    const human = isHumanMessage(msg);
    const icon = human ? null : getToolIconPath(msg.from_tool);
    const initial = senderInitial(msg.from_title, msg.from_tool, msg.from_id);
    const msgRoot = resolveMessageRoot(msg);

    return (
      <div
        key={msg.seq}
        className={`flex gap-2 rounded-lg p-2 ${
          isRoot
            ? "border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)]"
            : "hover:bg-[var(--gato-surface)]"
        }`}
      >
        <div className="shrink-0 pt-0.5">
          {icon ? (
            <span className="flex h-6 w-6 items-center justify-center rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-bg)]">
              <img
                src={icon}
                alt=""
                className="h-3.5 w-3.5 rounded-sm object-contain"
              />
            </span>
          ) : (
            <span
              aria-hidden="true"
              className={`flex h-6 w-6 items-center justify-center rounded-md border font-mono text-[10px] font-bold ${senderAvatarToneClass(
                msg.from_id,
              )}`}
            >
              {initial}
            </span>
          )}
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-1.5">
            <span
              className={`text-xs font-semibold ${
                human ? "text-[var(--gato-accent)]" : "text-[var(--gato-text)]"
              }`}
            >
              {formatSenderName(msg)}
            </span>
            {!human && msg.from_tool && (
              <span className="font-mono text-[9.5px] text-[var(--gato-hint)]">
                {msg.from_tool}
              </span>
            )}
            <span className="font-mono text-[10px] text-[var(--gato-hint)]">
              {formatRelativeTimestamp(msg.ts)}
            </span>
            <span className="font-mono text-[10px] text-[var(--gato-hint)] opacity-75">
              #{msg.seq}
            </span>
          </div>
          <ChatMessageBody
            body={msg.body}
            sessionRoot={msgRoot}
            artifactDir={resolveMessageArtifactDir(msg)}
            onJumpToMessage={onJumpToMessage}
            onMentionClick={onMentionClick}
            onOpenFile={(p) => onOpenFile(p, msgRoot)}
            onNotify={onNotify}
          />
        </div>
      </div>
    );
  };

  return (
    <aside
      data-testid="agent-chat-thread-pane"
      aria-label={`Thread #${rootMessage.seq}`}
      className="flex w-[280px] shrink-0 flex-col border-l border-[var(--glass-edge)] bg-[var(--gato-sidebar-bg)]"
    >
      <div className="flex shrink-0 items-center justify-between border-b border-[var(--glass-edge)] px-3 py-2.5">
        <div className="flex min-w-0 items-center gap-1.5">
          <MessageSquare className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
          <span className="truncate text-xs font-semibold text-[var(--gato-text)]">
            Thread
          </span>
          <span className="font-mono text-[10.5px] text-[var(--gato-hint)]">
            #{rootMessage.seq}
          </span>
        </div>
        <button
          type="button"
          onClick={onClose}
          aria-label="Close thread"
          className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      <div className="gato-chat-scroll min-h-0 flex-1 overflow-y-auto p-2.5 space-y-2">
        {renderEntry(rootMessage, true)}

        <div className="flex items-center gap-2 py-1">
          <span className="font-mono text-[10px] font-medium text-[var(--gato-hint)]">
            {replies.length} {replies.length === 1 ? "reply" : "replies"}
          </span>
          <span className="h-px flex-1 bg-[var(--gato-border-subtle)]" />
        </div>

        <div className="space-y-1.5">
          {replies.map((reply) => renderEntry(reply, false))}
        </div>
      </div>

      <div className="shrink-0 border-t border-[var(--glass-edge)] p-2.5">
        <button
          type="button"
          onClick={() => onReplyInThread(replies[replies.length - 1] ?? rootMessage)}
          className="flex w-full items-center justify-center gap-1.5 rounded-lg bg-[rgb(var(--gato-accent-rgb)/0.16)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
        >
          <Reply className="h-3.5 w-3.5" />
          <span>Reply in thread</span>
        </button>
      </div>
    </aside>
  );
});
