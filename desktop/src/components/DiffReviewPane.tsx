/**
 * Orca-inspired Diff Review Pane with:
 * - Unified & Side-by-Side Split diff view toggle
 * - Lightweight zero-dependency O(N) syntax highlighting
 * - Single-line & multi-line range click/drag comments batched to the agent
 * - Per-file "Mark as viewed" checkboxes with collapse-when-viewed & progress bar
 * - In-diff Cmd/Ctrl+F search & hunk filtering
 * - Native Git Write actions (stage/unstage/discard file & hunk, commit, AI commit draft,
 *   push / force-with-lease, PR create/merge)
 * - PR & CI Checks bar ("Fix broken checks") and Merge Conflict banner ("Resolve with AI")
 */

import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Columns2,
  Eye,
  FileCode2,
  Filter,
  GitBranch,
  GitCommitHorizontal,
  MessageSquarePlus,
  Minus,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  RotateCcw,
  Rows3,
  Search,
  Send,
  Trash2,
  X,
} from "lucide-react";
import {
  gatoIpc,
  type DiffFileContent,
  type DiffFileSummary,
  type DiffFilesResponse,
  type GatoSession,
  type ThemePalette,
} from "../lib/ipc";
import {
  diffPreviewIpc,
  isUnmanagedRemoteSshSession,
  type GitPrChecksResponse,
} from "../lib/ipcDiffPreview";
import type { NotifyFn } from "../lib/uiTypes";
import {
  getSessionViewState,
  updateSessionViewState,
  type PersistedDiffComment,
} from "../lib/workspaceState";
import {
  buildSplitRows,
  findDiffSearchMatches,
  formatCommentLocation,
  loadCommentRanges,
  loadDiffViewMode,
  loadViewedFiles,
  makeDiffFileKey,
  parseUnifiedPatchWithHunks,
  saveCommentRanges,
  saveDiffViewMode,
  saveViewedFiles,
  type CommentLineRange,
  type DiffHunkPatch,
  type DiffViewMode,
  type ParsedDiffLine,
  type SplitDiffRow,
} from "./diff/diffModel";
import {
  detectDiffLanguage,
  renderHighlightedDiffLine,
  type DiffHighlightLanguage,
} from "./diff/syntaxHighlight";
import {
  GitCommitDrawer,
  GitConflictBanner,
  GitPushControls,
  PrActionPopover,
  PrChecksBar,
} from "./diff/GitActionsBar";

export interface DiffReviewPaneProps {
  session: GatoSession;
  theme: ThemePalette;
  /** Compact mode when mounted inside the right-hand split pane. */
  compact?: boolean;
  onNotify: NotifyFn;
  onSentToAgent?: () => void;
}

type DiffReviewComment = PersistedDiffComment;

interface BranchEntry {
  name: string;
  is_current?: boolean;
  remote_only?: boolean;
}

interface ActiveComposerState {
  lineKey: string;
  filePath: string;
  line: number;
  endLine?: number;
  side: "new" | "old";
  codeSnippet: string;
  initialText: string;
}

interface RangeDragState {
  filePath: string;
  side: "new" | "old";
  anchorLine: number;
  currentLine: number;
  anchorLineKey: string;
  currentLineKey: string;
}

export const INITIAL_DIFF_LINES = 1500;
const DIFF_LINES_STEP = 1500;

export function parseUnifiedPatch(
  patch: string,
  fallbackNewContent?: string,
): ParsedDiffLine[] {
  return parseUnifiedPatchWithHunks(patch, fallbackNewContent).lines;
}

function normalizeBranches(raw: unknown): BranchEntry[] {
  const list = Array.isArray(raw)
    ? raw
    : raw &&
        typeof raw === "object" &&
        "branches" in raw &&
        Array.isArray((raw as { branches: unknown }).branches)
      ? (raw as { branches: unknown[] }).branches
      : [];

  const result: BranchEntry[] = [];
  for (const item of list) {
    if (typeof item === "string") {
      result.push({ name: item });
    } else if (item && typeof item === "object" && "name" in item) {
      const obj = item as {
        name: unknown;
        is_current?: unknown;
        remote_only?: unknown;
      };
      if (typeof obj.name === "string" && obj.name.trim()) {
        result.push({
          name: obj.name,
          is_current: Boolean(obj.is_current),
          remote_only: Boolean(obj.remote_only),
        });
      }
    }
  }
  return result;
}

function statusBadgeStyle(status: string): { letter: string; colorVar: string } {
  const s = status.toLowerCase();
  if (s.startsWith("a") || s.includes("new") || s.includes("untrack")) {
    return { letter: "A", colorVar: "var(--gato-diff-add)" };
  }
  if (s.startsWith("d") || s.includes("del")) {
    return { letter: "D", colorVar: "var(--gato-diff-delete)" };
  }
  if (s.startsWith("r") || s.includes("ren")) {
    return { letter: "R", colorVar: "var(--gato-diff-header)" };
  }
  return { letter: "M", colorVar: "var(--gato-diff-modified)" };
}

function splitPathParts(path: string): { fileName: string; dir: string } {
  const idx = path.lastIndexOf("/");
  if (idx < 0) return { fileName: path, dir: "" };
  return {
    fileName: path.slice(idx + 1),
    dir: path.slice(0, idx),
  };
}

function collectRangeSnippet(
  lines: ParsedDiffLine[],
  side: "new" | "old",
  startLine: number,
  endLine: number,
): string {
  const collected: string[] = [];
  for (const l of lines) {
    const lSide: "new" | "old" = l.kind === "delete" ? "old" : "new";
    if (lSide !== side || l.anchorLine === null) continue;
    if (l.anchorLine >= startLine && l.anchorLine <= endLine) {
      collected.push(l.text);
      if (collected.length >= 4) break;
    }
  }
  return collected.join(" | ").trim().slice(0, 180);
}

/** Isolated inline review composer so typing never re-renders the diff list. */
const DiffCommentComposer = memo(function DiffCommentComposer({
  filePath,
  line,
  endLine,
  initialText = "",
  onDraftChange,
  onSave,
  onCancel,
}: {
  filePath: string;
  line: number;
  endLine?: number;
  initialText?: string;
  onDraftChange?: (text: string) => void;
  onSave: (body: string) => void;
  onCancel: () => void;
}) {
  const [text, setText] = useState(() => initialText);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    const raf = window.requestAnimationFrame(() => inputRef.current?.focus());
    return () => window.cancelAnimationFrame(raf);
  }, []);

  const submit = () => {
    const trimmed = text.trim();
    if (!trimmed) return;
    onSave(trimmed);
  };

  const rangeLabel =
    endLine && endLine > line ? `${filePath}:${line}-${endLine}` : `${filePath}:${line}`;

  return (
    <div
      className="mx-10 my-2 liquid-glass-menu rounded-xl p-3 font-sans"
      style={{
        backgroundColor: "var(--gato-elevated)",
        borderColor: "var(--gato-accent)",
      }}
    >
      <div className="flex items-center justify-between mb-1.5">
        <span
          className="text-[11px] font-mono font-medium"
          style={{ color: "var(--gato-accent)" }}
        >
          Comment on {rangeLabel}
        </span>
        <button
          type="button"
          onClick={onCancel}
          className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
          style={{ color: "var(--gato-dimmed)" }}
        >
          <X className="w-3.5 h-3.5" />
        </button>
      </div>
      <textarea
        ref={inputRef}
        rows={2}
        value={text}
        onChange={(e) => {
          const next = e.target.value;
          setText(next);
          onDraftChange?.(next);
        }}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            submit();
          } else if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
        }}
        placeholder="Write feedback for the agent (⌘↵ to queue)…"
        className="w-full rounded-lg px-2.5 py-1.5 text-xs outline-none resize-y border"
        style={{
          backgroundColor: "var(--gato-input-bg)",
          borderColor: "var(--gato-border-subtle)",
          color: "var(--gato-text)",
        }}
      />
      <div className="mt-2 flex items-center justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          className="px-2.5 py-1 rounded-lg text-xs cursor-pointer hover:bg-[var(--glass-hover)]"
          style={{ color: "var(--gato-dimmed)" }}
        >
          Cancel
        </button>
        <button
          type="button"
          disabled={!text.trim()}
          onClick={submit}
          className="px-3 py-1 rounded-lg text-xs font-medium cursor-pointer disabled:opacity-40"
          style={{
            backgroundColor: "var(--gato-accent)",
            color: "var(--gato-bg)",
          }}
        >
          Add comment
        </button>
      </div>
    </div>
  );
});

const HunkActionButtons = memo(function HunkActionButtons({
  hunkIndex,
  busy,
  confirmingDiscard,
  onStageHunk,
  onUnstageHunk,
  onRequestDiscardHunk,
  onConfirmDiscardHunk,
  onCancelDiscardHunk,
}: {
  hunkIndex: number;
  busy: boolean;
  confirmingDiscard: boolean;
  onStageHunk: (hunkIndex: number) => void;
  onUnstageHunk: (hunkIndex: number) => void;
  onRequestDiscardHunk: (hunkIndex: number) => void;
  onConfirmDiscardHunk: (hunkIndex: number) => void;
  onCancelDiscardHunk: () => void;
}) {
  return (
    <div className="shrink-0 flex items-center gap-1 pr-2 font-sans text-[10.5px]">
      <button
        type="button"
        disabled={busy}
        onClick={(e) => {
          e.stopPropagation();
          onStageHunk(hunkIndex);
        }}
        title="Stage hunk"
        className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded border cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
        style={{
          backgroundColor: "var(--gato-pill-bg)",
          borderColor: "var(--gato-border-subtle)",
          color: "var(--gato-diff-add)",
        }}
      >
        <Plus className="w-2.5 h-2.5" />
        <span>Stage</span>
      </button>
      <button
        type="button"
        disabled={busy}
        onClick={(e) => {
          e.stopPropagation();
          onUnstageHunk(hunkIndex);
        }}
        title="Unstage hunk"
        className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded border cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
        style={{
          backgroundColor: "var(--gato-pill-bg)",
          borderColor: "var(--gato-border-subtle)",
          color: "var(--gato-dimmed)",
        }}
      >
        <Minus className="w-2.5 h-2.5" />
        <span>Unstage</span>
      </button>
      {!confirmingDiscard ? (
        <button
          type="button"
          disabled={busy}
          onClick={(e) => {
            e.stopPropagation();
            onRequestDiscardHunk(hunkIndex);
          }}
          title="Discard hunk"
          className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded border cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
          style={{
            backgroundColor: "var(--gato-pill-bg)",
            borderColor: "var(--gato-border-subtle)",
            color: "var(--gato-diff-delete)",
          }}
        >
          <RotateCcw className="w-2.5 h-2.5" />
          <span>Discard</span>
        </button>
      ) : (
        <span className="inline-flex items-center gap-1">
          <button
            type="button"
            disabled={busy}
            onClick={(e) => {
              e.stopPropagation();
              onConfirmDiscardHunk(hunkIndex);
            }}
            className="px-1.5 py-0.5 rounded font-semibold cursor-pointer"
            style={{
              backgroundColor: "var(--gato-error)",
              color: "var(--gato-bg)",
            }}
          >
            Confirm discard
          </button>
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onCancelDiscardHunk();
            }}
            className="px-1.5 py-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
            style={{ color: "var(--gato-dimmed)" }}
          >
            Cancel
          </button>
        </span>
      )}
    </div>
  );
});

const SavedCommentsList = memo(function SavedCommentsList({
  comments,
  commentRanges,
  onDeleteComment,
}: {
  comments: DiffReviewComment[];
  commentRanges: Record<string, CommentLineRange>;
  onDeleteComment: (id: string) => void;
}) {
  return (
    <>
      {comments.map((c) => {
        const range = commentRanges[c.id];
        return (
          <div
            key={c.id}
            className="mx-10 my-1.5 rounded-xl px-3 py-2 border flex items-start justify-between gap-2 font-sans text-xs"
            style={{
              backgroundColor: "var(--gato-surface)",
              borderColor: "var(--gato-accent)",
            }}
          >
            <div className="min-w-0">
              <div
                className="text-[10px] font-mono mb-0.5"
                style={{ color: "var(--gato-accent)" }}
              >
                {formatCommentLocation(c.filePath, c.line, range)}
              </div>
              <p
                className="whitespace-pre-wrap break-words"
                style={{ color: "var(--gato-text)" }}
              >
                {c.body}
              </p>
            </div>
            <button
              type="button"
              onClick={() => onDeleteComment(c.id)}
              title="Remove comment"
              className="shrink-0 p-1 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        );
      })}
    </>
  );
});

interface DiffLineRowProps {
  line: ParsedDiffLine;
  filePath: string;
  language: DiffHighlightLanguage;
  searchQuery: string;
  isActiveSearchMatch: boolean;
  isInRangeSelection: boolean;
  anchoredComments: DiffReviewComment[] | undefined;
  commentRanges: Record<string, CommentLineRange>;
  isComposerOpen: boolean;
  composerStartLine?: number;
  composerEndLine?: number;
  composerInitialText?: string;
  hunkAvailable: boolean;
  hunkBusy: boolean;
  confirmingDiscardHunk: boolean;
  onStageHunk: (hunkIndex: number) => void;
  onUnstageHunk: (hunkIndex: number) => void;
  onRequestDiscardHunk: (hunkIndex: number) => void;
  onConfirmDiscardHunk: (hunkIndex: number) => void;
  onCancelDiscardHunk: () => void;
  onComposerDraftChange: (text: string) => void;
  onOpenComposer: (
    line: ParsedDiffLine,
    side: "new" | "old",
    shiftKey?: boolean,
  ) => void;
  onStartRangeDrag: (line: ParsedDiffLine, side: "new" | "old") => void;
  onExtendRangeDrag: (line: ParsedDiffLine, side: "new" | "old") => void;
  onDeleteComment: (id: string) => void;
  onSaveComment: (body: string) => void;
  onCancelComposer: () => void;
  rowRef?: (el: HTMLDivElement | null) => void;
}

const DiffLineRow = memo(function DiffLineRow({
  line,
  filePath,
  language,
  searchQuery,
  isActiveSearchMatch,
  isInRangeSelection,
  anchoredComments,
  commentRanges,
  isComposerOpen,
  composerStartLine,
  composerEndLine,
  composerInitialText,
  hunkAvailable,
  hunkBusy,
  confirmingDiscardHunk,
  onStageHunk,
  onUnstageHunk,
  onRequestDiscardHunk,
  onConfirmDiscardHunk,
  onCancelDiscardHunk,
  onComposerDraftChange,
  onOpenComposer,
  onStartRangeDrag,
  onExtendRangeDrag,
  onDeleteComment,
  onSaveComment,
  onCancelComposer,
  rowRef,
}: DiffLineRowProps) {
  const isHunk = line.kind === "hunk";
  const isAdd = line.kind === "add";
  const isDel = line.kind === "delete";
  const side: "new" | "old" = isDel ? "old" : "new";
  const canComment =
    line.anchorLine !== null && !isHunk && line.kind !== "meta";

  const rowBg = isInRangeSelection
    ? "rgb(var(--gato-accent-rgb) / 0.24)"
    : isActiveSearchMatch
      ? "rgb(var(--gato-waiting-rgb) / 0.22)"
      : isHunk
        ? "rgb(var(--gato-accent-rgb) / 0.1)"
        : isAdd
          ? "rgb(var(--gato-running-rgb) / 0.12)"
          : isDel
            ? "rgb(var(--gato-error-rgb) / 0.13)"
            : undefined;
  const leftBorderColor = isInRangeSelection
    ? "var(--gato-accent)"
    : isAdd
      ? "var(--gato-diff-add)"
      : isDel
        ? "var(--gato-diff-delete)"
        : "transparent";

  const highlightedCode = useMemo(() => {
    if (isHunk) return line.text.replace(/^@@/, "");
    if (line.kind === "meta") return line.text;
    return renderHighlightedDiffLine(
      line.text,
      language,
      searchQuery,
      isActiveSearchMatch,
    );
  }, [isHunk, line.kind, line.text, language, searchQuery, isActiveSearchMatch]);

  return (
    <>
      <div
        ref={rowRef}
        data-diff-line-key={line.key}
        data-range-selected={isInRangeSelection ? "true" : undefined}
        onMouseEnter={() => {
          if (canComment) onExtendRangeDrag(line, side);
        }}
        className="group flex items-stretch border-l-2 transition-colors hover:bg-[var(--glass-hover)]"
        style={{
          backgroundColor: rowBg,
          borderLeftColor: leftBorderColor,
        }}
      >
        {/* Click-to-comment `+` gutter button (supports click & Shift-click for multi-line range) */}
        <div className="w-7 shrink-0 flex items-center justify-center select-none">
          {canComment && (
            <button
              type="button"
              onClick={(e) => onOpenComposer(line, side, e.shiftKey)}
              title={`Comment on ${filePath}:${line.anchorLine}`}
              className="opacity-0 group-hover:opacity-100 focus:opacity-100 w-4 h-4 rounded flex items-center justify-center cursor-pointer transition-opacity"
              style={{
                backgroundColor: "var(--gato-accent)",
                color: "var(--gato-bg)",
              }}
            >
              <MessageSquarePlus className="w-3 h-3" />
            </button>
          )}
        </div>

        {/* Old / New line numbers (mouseDown + drag selects multi-line comment range) */}
        <div
          onMouseDown={(e) => {
            if (canComment && e.button === 0 && !e.shiftKey) {
              onStartRangeDrag(line, side);
            }
          }}
          onClick={(e) => {
            if (canComment && e.shiftKey) {
              onOpenComposer(line, side, true);
            }
          }}
          className={`w-10 shrink-0 pr-2 text-right select-none tabular-nums opacity-55 ${
            canComment ? "cursor-crosshair" : ""
          }`}
          style={{ color: "var(--gato-dimmed)" }}
          title={canComment ? "Drag or Shift+click for range comment" : undefined}
        >
          {line.oldLine ?? ""}
        </div>
        <div
          onMouseDown={(e) => {
            if (canComment && e.button === 0 && !e.shiftKey) {
              onStartRangeDrag(line, side);
            }
          }}
          onClick={(e) => {
            if (canComment && e.shiftKey) {
              onOpenComposer(line, side, true);
            }
          }}
          className={`w-10 shrink-0 pr-2 text-right select-none tabular-nums opacity-55 border-r ${
            canComment ? "cursor-crosshair" : ""
          }`}
          style={{
            color: "var(--gato-dimmed)",
            borderColor: "rgb(var(--gato-border-rgb) / 0.16)",
          }}
          title={canComment ? "Drag or Shift+click for range comment" : undefined}
        >
          {line.newLine ?? ""}
        </div>

        {/* Sign prefix */}
        <div
          className="w-5 shrink-0 text-center select-none font-bold"
          style={{
            color: isAdd
              ? "var(--gato-diff-add)"
              : isDel
                ? "var(--gato-diff-delete)"
                : isHunk
                  ? "var(--gato-diff-header)"
                  : "var(--gato-dimmed)",
          }}
        >
          {isAdd ? "+" : isDel ? "-" : isHunk ? "@@" : " "}
        </div>

        {/* Code line */}
        <pre
          className="flex-1 min-w-0 pr-4 whitespace-pre overflow-x-visible"
          style={{
            color: isHunk
              ? "var(--gato-diff-header)"
              : line.kind === "meta"
                ? "var(--gato-dimmed)"
                : "var(--gato-text)",
          }}
        >
          {highlightedCode}
        </pre>

        {/* Inline hunk actions on @@ header rows */}
        {isHunk && line.hunkIndex !== null && hunkAvailable && (
          <HunkActionButtons
            hunkIndex={line.hunkIndex}
            busy={hunkBusy}
            confirmingDiscard={confirmingDiscardHunk}
            onStageHunk={onStageHunk}
            onUnstageHunk={onUnstageHunk}
            onRequestDiscardHunk={onRequestDiscardHunk}
            onConfirmDiscardHunk={onConfirmDiscardHunk}
            onCancelDiscardHunk={onCancelDiscardHunk}
          />
        )}
      </div>

      {/* Saved inline comments for this line */}
      {anchoredComments && anchoredComments.length > 0 && (
        <SavedCommentsList
          comments={anchoredComments}
          commentRanges={commentRanges}
          onDeleteComment={onDeleteComment}
        />
      )}

      {/* Active inline comment composer */}
      {isComposerOpen && line.anchorLine !== null && (
        <DiffCommentComposer
          key={`${filePath}:${line.key}:${composerStartLine ?? line.anchorLine}:${composerEndLine ?? ""}`}
          filePath={filePath}
          line={composerStartLine ?? line.anchorLine}
          endLine={composerEndLine}
          initialText={composerInitialText}
          onDraftChange={onComposerDraftChange}
          onSave={onSaveComment}
          onCancel={onCancelComposer}
        />
      )}
    </>
  );
});

const SplitDiffCell = memo(function SplitDiffCell({
  line,
  cellSide,
  filePath,
  language,
  searchQuery,
  isActiveSearchMatch,
  isInRangeSelection,
  onOpenComposer,
  onStartRangeDrag,
  onExtendRangeDrag,
}: {
  line: ParsedDiffLine | null;
  cellSide: "old" | "new";
  filePath: string;
  language: DiffHighlightLanguage;
  searchQuery: string;
  isActiveSearchMatch: boolean;
  isInRangeSelection: boolean;
  onOpenComposer: (
    line: ParsedDiffLine,
    side: "new" | "old",
    shiftKey?: boolean,
  ) => void;
  onStartRangeDrag: (line: ParsedDiffLine, side: "new" | "old") => void;
  onExtendRangeDrag: (line: ParsedDiffLine, side: "new" | "old") => void;
}) {
  if (!line) {
    return (
      <div
        className="flex-1 min-w-0 flex items-stretch select-none"
        style={{ backgroundColor: "var(--gato-sidebar-bg)" }}
      >
        <div className="w-6 shrink-0" />
        <div className="w-10 shrink-0 border-r" style={{ borderColor: "var(--gato-border-subtle)" }} />
        <div className="flex-1 min-w-0" />
      </div>
    );
  }

  const isAdd = line.kind === "add";
  const isDel = line.kind === "delete";
  const lineNumber = cellSide === "old" ? line.oldLine : line.newLine;
  const effectiveSide: "old" | "new" = isDel ? "old" : "new";
  const canComment = line.anchorLine !== null && line.kind !== "meta";

  const bg = isInRangeSelection
    ? "rgb(var(--gato-accent-rgb) / 0.24)"
    : isActiveSearchMatch
      ? "rgb(var(--gato-waiting-rgb) / 0.22)"
      : isAdd
        ? "rgb(var(--gato-running-rgb) / 0.12)"
        : isDel
          ? "rgb(var(--gato-error-rgb) / 0.13)"
          : undefined;

  const rendered = renderHighlightedDiffLine(
    line.text,
    language,
    searchQuery,
    isActiveSearchMatch,
  );

  return (
    <div
      data-split-side={cellSide}
      data-range-selected={isInRangeSelection ? "true" : undefined}
      onMouseEnter={() => {
        if (canComment) onExtendRangeDrag(line, effectiveSide);
      }}
      className="group flex-1 min-w-0 flex items-stretch transition-colors hover:bg-[var(--glass-hover)]"
      style={{ backgroundColor: bg }}
    >
      <div className="w-6 shrink-0 flex items-center justify-center select-none">
        {canComment && (cellSide === "new" || isDel) && (
          <button
            type="button"
            onClick={(e) => onOpenComposer(line, effectiveSide, e.shiftKey)}
            title={`Comment on ${filePath}:${line.anchorLine}`}
            className="opacity-0 group-hover:opacity-100 focus:opacity-100 w-4 h-4 rounded flex items-center justify-center cursor-pointer transition-opacity"
            style={{
              backgroundColor: "var(--gato-accent)",
              color: "var(--gato-bg)",
            }}
          >
            <MessageSquarePlus className="w-3 h-3" />
          </button>
        )}
      </div>
      <div
        onMouseDown={(e) => {
          if (canComment && e.button === 0 && !e.shiftKey) {
            onStartRangeDrag(line, effectiveSide);
          }
        }}
        onClick={(e) => {
          if (canComment && e.shiftKey) {
            onOpenComposer(line, effectiveSide, true);
          }
        }}
        className={`w-10 shrink-0 pr-2 text-right select-none tabular-nums opacity-55 border-r ${
          canComment ? "cursor-crosshair" : ""
        }`}
        style={{
          color: "var(--gato-dimmed)",
          borderColor: "rgb(var(--gato-border-rgb) / 0.16)",
        }}
      >
        {lineNumber ?? ""}
      </div>
      <div
        className="w-4 shrink-0 text-center select-none font-bold"
        style={{
          color: isAdd
            ? "var(--gato-diff-add)"
            : isDel
              ? "var(--gato-diff-delete)"
              : "var(--gato-dimmed)",
        }}
      >
        {isAdd ? "+" : isDel ? "-" : " "}
      </div>
      <pre
        className="flex-1 min-w-0 pr-3 whitespace-pre overflow-x-auto"
        style={{ color: "var(--gato-text)" }}
      >
        {rendered}
      </pre>
    </div>
  );
});

export const DiffReviewPane: React.FC<DiffReviewPaneProps> = memo(({
  session,
  compact = false,
  onNotify,
  onSentToAgent,
}) => {
  const isUnmanagedSsh = isUnmanagedRemoteSshSession(session);

  const initialViewRef = useRef<ReturnType<typeof getSessionViewState> | null>(null);
  if (initialViewRef.current === null) {
    initialViewRef.current = getSessionViewState(session.id);
  }
  const initialView = initialViewRef.current;

  const [diffResp, setDiffResp] = useState<DiffFilesResponse | null>(null);
  const [loadingList, setLoadingList] = useState(false);
  const [listError, setListError] = useState<string | null>(null);

  const [selectedFile, setSelectedFile] = useState<DiffFileSummary | null>(null);
  const [fileContent, setFileContent] = useState<DiffFileContent | null>(null);
  const [loadingFile, setLoadingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);

  const [showFileList, setShowFileList] = useState<boolean>(
    () => initialView.diffShowFileList ?? !compact,
  );
  const [branches, setBranches] = useState<BranchEntry[]>([]);
  const [branchMenuOpen, setBranchMenuOpen] = useState(false);
  const [changingBase, setChangingBase] = useState(false);

  // Rich diff viewer state: view mode, viewed files, search, range comments
  const [viewMode, setViewMode] = useState<DiffViewMode>(() =>
    loadDiffViewMode(session.id),
  );
  const [viewedFiles, setViewedFiles] = useState<Set<string>>(() =>
    loadViewedFiles(session.id),
  );
  const [expandedViewedKeys, setExpandedViewedKeys] = useState<Set<string>>(
    () => new Set(),
  );
  const [commentRanges, setCommentRanges] = useState<
    Record<string, CommentLineRange>
  >(() => loadCommentRanges(session.id));

  // In-diff search (`Cmd/Ctrl+F`)
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [activeMatchIdx, setActiveMatchIdx] = useState(0);
  const [filterSearchLines, setFilterSearchLines] = useState(false);

  // Git write / PR / CI / Conflicts state
  const [conflicts, setConflicts] = useState<string[]>([]);
  const [prChecks, setPrChecks] = useState<GitPrChecksResponse | null>(null);
  const [commitDrawerOpen, setCommitDrawerOpen] = useState(false);
  const [gitOpBusy, setGitOpBusy] = useState(false);
  const [confirmDiscardFile, setConfirmDiscardFile] = useState(false);
  const [confirmDiscardHunkIdx, setConfirmDiscardHunkIdx] = useState<number | null>(
    null,
  );

  // Click-to-comment + multi-line range drag review queue
  const [comments, setComments] = useState<DiffReviewComment[]>(
    () => initialView.diffComments,
  );
  const [activeComposer, setActiveComposer] = useState<ActiveComposerState | null>(
    () =>
      initialView.diffComposerDraft
        ? {
            lineKey: initialView.diffComposerDraft.lineKey,
            filePath: initialView.diffComposerDraft.filePath,
            line: initialView.diffComposerDraft.line,
            side: initialView.diffComposerDraft.side,
            codeSnippet: initialView.diffComposerDraft.codeSnippet,
            initialText: initialView.diffComposerDraft.text,
          }
        : null,
  );
  const [lastAnchorLine, setLastAnchorLine] = useState<{
    filePath: string;
    line: number;
    side: "new" | "old";
    lineKey: string;
  } | null>(null);
  const [rangeDrag, setRangeDrag] = useState<RangeDragState | null>(null);

  const [visibleLineLimit, setVisibleLineLimit] = useState(INITIAL_DIFF_LINES);
  const [sendingReview, setSendingReview] = useState(false);

  const paneRootRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const branchMenuRef = useRef<HTMLDivElement | null>(null);
  const diffStreamRef = useRef<HTMLDivElement | null>(null);
  const lineRowElsRef = useRef<Map<string, HTMLDivElement>>(new Map());

  const mountedRef = useRef(true);
  const sessionIdRef = useRef(session.id);
  sessionIdRef.current = session.id;
  const compactRef = useRef(compact);
  compactRef.current = compact;
  const prevSessionIdRef = useRef(session.id);
  const diffListReqSeqRef = useRef(0);
  const branchesReqSeqRef = useRef(0);
  const selectedFileRef = useRef<DiffFileSummary | null>(selectedFile);
  selectedFileRef.current = selectedFile;
  const commentsRef = useRef<DiffReviewComment[]>(comments);
  commentsRef.current = comments;
  const commentRangesRef = useRef<Record<string, CommentLineRange>>(commentRanges);
  commentRangesRef.current = commentRanges;
  const showFileListRef = useRef<boolean>(showFileList);
  showFileListRef.current = showFileList;
  const activeComposerRef = useRef<ActiveComposerState | null>(activeComposer);
  activeComposerRef.current = activeComposer;
  const lastAnchorLineRef = useRef(lastAnchorLine);
  lastAnchorLineRef.current = lastAnchorLine;
  const rangeDragRef = useRef<RangeDragState | null>(rangeDrag);
  rangeDragRef.current = rangeDrag;

  const preferredFileRef = useRef<{ path: string | null; repoName: string | null }>({
    path: initialView.diffFilePath,
    repoName: initialView.diffRepoName,
  });
  const pendingScrollRestoreRef = useRef<number | null>(
    initialView.diffScrollTop > 0 ? initialView.diffScrollTop : null,
  );
  const restoringScrollRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      diffListReqSeqRef.current += 1;
      branchesReqSeqRef.current += 1;
    };
  }, []);

  // Hydrate per-session diff state on session change (never wiping saved comments/drafts)
  useEffect(() => {
    if (prevSessionIdRef.current === session.id) return;
    prevSessionIdRef.current = session.id;
    diffListReqSeqRef.current += 1;
    branchesReqSeqRef.current += 1;
    const saved = getSessionViewState(session.id);
    preferredFileRef.current = {
      path: saved.diffFilePath,
      repoName: saved.diffRepoName,
    };
    pendingScrollRestoreRef.current =
      saved.diffScrollTop > 0 ? saved.diffScrollTop : null;
    selectedFileRef.current = null;
    setShowFileList(saved.diffShowFileList ?? !compactRef.current);
    setComments(saved.diffComments);
    setCommentRanges(loadCommentRanges(session.id));
    setViewedFiles(loadViewedFiles(session.id));
    setExpandedViewedKeys(new Set());
    setViewMode(loadDiffViewMode(session.id));
    setActiveComposer(
      saved.diffComposerDraft
        ? {
            lineKey: saved.diffComposerDraft.lineKey,
            filePath: saved.diffComposerDraft.filePath,
            line: saved.diffComposerDraft.line,
            side: saved.diffComposerDraft.side,
            codeSnippet: saved.diffComposerDraft.codeSnippet,
            initialText: saved.diffComposerDraft.text,
          }
        : null,
    );
    setLastAnchorLine(null);
    setRangeDrag(null);
    setSelectedFile(null);
    setFileContent(null);
    setBranches([]);
    setBranchMenuOpen(false);
    setConflicts([]);
    setPrChecks(null);
    setCommitDrawerOpen(false);
    setConfirmDiscardFile(false);
    setConfirmDiscardHunkIdx(null);
    setSearchOpen(false);
    setSearchQuery("");
    setActiveMatchIdx(0);
    setFilterSearchLines(false);
    setVisibleLineLimit(INITIAL_DIFF_LINES);
  }, [session.id]);

  // Reset progressive line window & transient confirmations when switching files
  useEffect(() => {
    setVisibleLineLimit(INITIAL_DIFF_LINES);
    setConfirmDiscardFile(false);
    setConfirmDiscardHunkIdx(null);
    setLastAnchorLine(null);
    setRangeDrag(null);
    setActiveMatchIdx(0);
  }, [selectedFile?.path, selectedFile?.repo_name]);

  // Restore saved diff scroll position once selected file content renders
  useEffect(() => {
    if (loadingFile || !fileContent || !selectedFile) return;
    const targetTop = pendingScrollRestoreRef.current;
    if (targetTop === null) return;
    pendingScrollRestoreRef.current = null;
    restoringScrollRef.current = true;
    let innerRaf: number | null = null;
    const outerRaf = window.requestAnimationFrame(() => {
      const el = diffStreamRef.current;
      if (el) {
        el.scrollTop = targetTop;
      }
      innerRaf = window.requestAnimationFrame(() => {
        innerRaf = null;
        restoringScrollRef.current = false;
      });
    });
    return () => {
      window.cancelAnimationFrame(outerRaf);
      if (innerRaf !== null) {
        window.cancelAnimationFrame(innerRaf);
      }
      restoringScrollRef.current = false;
    };
  }, [selectedFile?.path, selectedFile?.repo_name, loadingFile, fileContent]);

  const handleDiffStreamScroll = useCallback(() => {
    if (restoringScrollRef.current) return;
    const el = diffStreamRef.current;
    if (!el) return;
    updateSessionViewState(sessionIdRef.current, {
      diffScrollTop: Math.max(0, Math.round(el.scrollTop)),
    });
  }, []);

  const handleSelectDiffFile = useCallback((file: DiffFileSummary) => {
    selectedFileRef.current = file;
    preferredFileRef.current = {
      path: file.path,
      repoName: file.repo_name ?? null,
    };
    pendingScrollRestoreRef.current = 0;
    setSelectedFile(file);
    setActiveComposer(null);
    updateSessionViewState(sessionIdRef.current, {
      diffFilePath: file.path,
      diffRepoName: file.repo_name ?? null,
      diffScrollTop: 0,
      diffComposerDraft: null,
    });
  }, []);

  // Close branch menu on outside click
  useEffect(() => {
    if (!branchMenuOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (
        branchMenuRef.current &&
        !branchMenuRef.current.contains(e.target as Node)
      ) {
        setBranchMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [branchMenuOpen]);

  const loadGitStatusExtras = useCallback(async () => {
    if (isUnmanagedSsh) return;
    const targetSessionId = session.id;
    const [conflictRes, prRes] = await Promise.all([
      diffPreviewIpc.gitGetConflicts(targetSessionId).catch(() => null),
      diffPreviewIpc.gitGetPrChecks(targetSessionId).catch(() => null),
    ]);
    if (!mountedRef.current || sessionIdRef.current !== targetSessionId) return;
    if (conflictRes && Array.isArray(conflictRes.files)) {
      setConflicts(conflictRes.files);
    } else {
      setConflicts([]);
    }
    if (prRes && Array.isArray(prRes.checks)) {
      setPrChecks(prRes);
    } else {
      setPrChecks(null);
    }
  }, [session.id, isUnmanagedSsh]);

  const loadDiffFiles = useCallback(async () => {
    const reqSeq = ++diffListReqSeqRef.current;
    if (isUnmanagedSsh) return;
    setLoadingList(true);
    setListError(null);
    try {
      const resp = await gatoIpc.listDiffFiles(session.id);
      if (!mountedRef.current || reqSeq !== diffListReqSeqRef.current) return;
      setDiffResp(resp);
      const prev = selectedFileRef.current;
      const pref = preferredFileRef.current;
      let nextSelected: DiffFileSummary | null = null;
      if (prev) {
        nextSelected =
          resp.files.find(
            (f) => f.path === prev.path && f.repo_name === prev.repo_name,
          ) ?? null;
      }
      if (!nextSelected && pref.path) {
        nextSelected =
          resp.files.find(
            (f) =>
              f.path === pref.path &&
              (pref.repoName === null ||
                (f.repo_name ?? null) === pref.repoName),
          ) ??
          resp.files.find((f) => f.path === pref.path) ??
          null;
      }
      if (!nextSelected) {
        nextSelected = resp.files[0] ?? null;
      }
      selectedFileRef.current = nextSelected;
      setSelectedFile(nextSelected);

      const nextPath = nextSelected?.path ?? null;
      const nextRepo = nextSelected?.repo_name ?? null;
      if (pref.path && nextPath !== pref.path) {
        pendingScrollRestoreRef.current = null;
      }
      const stored = getSessionViewState(session.id);
      if (
        nextPath !== null &&
        (stored.diffFilePath !== nextPath || stored.diffRepoName !== nextRepo)
      ) {
        preferredFileRef.current = { path: nextPath, repoName: nextRepo };
        updateSessionViewState(session.id, {
          diffFilePath: nextPath,
          diffRepoName: nextRepo,
        });
      }
    } catch (err) {
      if (!mountedRef.current || reqSeq !== diffListReqSeqRef.current) return;
      setListError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current && reqSeq === diffListReqSeqRef.current) {
        setLoadingList(false);
      }
    }
  }, [session.id, isUnmanagedSsh]);

  const reloadAll = useCallback(async () => {
    await Promise.all([loadDiffFiles(), loadGitStatusExtras()]);
    const current = selectedFileRef.current;
    if (current && !isUnmanagedSsh) {
      try {
        const content = await gatoIpc.getDiffFile(
          sessionIdRef.current,
          current.path,
          current.repo_name ?? undefined,
        );
        if (mountedRef.current) setFileContent(content);
      } catch {
        // Handled by normal selectedFile effect if file was removed
      }
    }
  }, [loadDiffFiles, loadGitStatusExtras, isUnmanagedSsh]);

  useEffect(() => {
    void loadDiffFiles();
    void loadGitStatusExtras();
  }, [loadDiffFiles, loadGitStatusExtras]);

  // Load selected file diff content
  useEffect(() => {
    if (!selectedFile || isUnmanagedSsh) {
      setFileContent(null);
      return;
    }
    let cancelled = false;
    setLoadingFile(true);
    setFileError(null);

    gatoIpc
      .getDiffFile(
        session.id,
        selectedFile.path,
        selectedFile.repo_name ?? undefined,
      )
      .then((content) => {
        if (!cancelled) setFileContent(content);
      })
      .catch((err) => {
        if (!cancelled) {
          setFileError(err instanceof Error ? err.message : String(err));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingFile(false);
      });

    return () => {
      cancelled = true;
    };
  }, [session.id, isUnmanagedSsh, selectedFile]);

  const primaryRepo = diffResp?.per_repo_bases[0] ?? null;
  const activeBaseBranch =
    primaryRepo?.base_override ||
    primaryRepo?.base_branch ||
    session.base_branch ||
    "main";

  const handleToggleBranchMenu = useCallback(async () => {
    const next = !branchMenuOpen;
    setBranchMenuOpen(next);
    if (next && branches.length === 0) {
      const repoPath = primaryRepo?.repo_path || session.project_path;
      if (!repoPath) return;
      const reqSeq = ++branchesReqSeqRef.current;
      try {
        const raw = await gatoIpc.listGitBranches(repoPath);
        if (!mountedRef.current || reqSeq !== branchesReqSeqRef.current) return;
        setBranches(normalizeBranches(raw));
      } catch {
        if (!mountedRef.current || reqSeq !== branchesReqSeqRef.current) return;
        setBranches([]);
      }
    }
  }, [
    branchMenuOpen,
    branches.length,
    primaryRepo?.repo_path,
    session.project_path,
  ]);

  const handleSelectBaseBranch = useCallback(
    async (branch: string | null) => {
      setBranchMenuOpen(false);
      setChangingBase(true);
      try {
        await gatoIpc.setDiffBase(
          session.id,
          branch,
          primaryRepo?.repo_name ?? undefined,
        );
        await loadDiffFiles();
        onNotify(
          branch ? `Diff base set to ${branch}` : "Diff base reset to auto",
          "info",
          session.tool,
        );
      } catch (err) {
        onNotify(
          `Failed to change diff base: ${
            err instanceof Error ? err.message : String(err)
          }`,
          "error",
          session.tool,
        );
      } finally {
        setChangingBase(false);
      }
    },
    [
      session.id,
      session.tool,
      primaryRepo?.repo_name,
      loadDiffFiles,
      onNotify,
    ],
  );

  const parsedResult = useMemo(() => {
    if (!fileContent) {
      return {
        lines: [] as ParsedDiffLine[],
        hunks: new Map<number, DiffHunkPatch>(),
      };
    }
    return parseUnifiedPatchWithHunks(
      fileContent.patch,
      fileContent.new_content,
      selectedFile
        ? {
            path: selectedFile.path,
            oldPath: selectedFile.old_path,
            status: selectedFile.status,
          }
        : undefined,
    );
  }, [fileContent, selectedFile]);

  const parsedLines = parsedResult.lines;
  const parsedHunks = parsedResult.hunks;
  const parsedLinesRef = useRef<ParsedDiffLine[]>(parsedLines);
  parsedLinesRef.current = parsedLines;

  const lineIndexByKey = useMemo(() => {
    const map = new Map<string, number>();
    for (let i = 0; i < parsedLines.length; i += 1) {
      map.set(parsedLines[i].key, i);
    }
    return map;
  }, [parsedLines]);

  const detectedLanguage = useMemo<DiffHighlightLanguage>(
    () => (selectedFile ? detectDiffLanguage(selectedFile.path) : "generic"),
    [selectedFile],
  );

  // In-diff search matches
  const searchMatches = useMemo(
    () => findDiffSearchMatches(parsedLines, searchQuery),
    [parsedLines, searchQuery],
  );

  const clampedMatchIdx =
    searchMatches.length === 0
      ? 0
      : ((activeMatchIdx % searchMatches.length) + searchMatches.length) %
        searchMatches.length;

  const activeMatchLineIndex =
    searchMatches.length > 0 ? searchMatches[clampedMatchIdx] : -1;

  const searchMatchLineSet = useMemo(
    () => new Set(searchMatches),
    [searchMatches],
  );

  // Filtered or full unified lines
  const effectiveLines = useMemo(() => {
    if (!filterSearchLines || !searchQuery.trim()) return parsedLines;
    const matchedHunks = new Set<number>();
    for (const idx of searchMatches) {
      const hi = parsedLines[idx]?.hunkIndex;
      if (hi !== null && hi !== undefined) matchedHunks.add(hi);
    }
    return parsedLines.filter(
      (line, idx) =>
        searchMatchLineSet.has(idx) ||
        (line.kind === "hunk" &&
          line.hunkIndex !== null &&
          matchedHunks.has(line.hunkIndex)),
    );
  }, [
    filterSearchLines,
    searchQuery,
    parsedLines,
    searchMatches,
    searchMatchLineSet,
  ]);

  const visibleLines = useMemo(
    () => effectiveLines.slice(0, visibleLineLimit),
    [effectiveLines, visibleLineLimit],
  );

  const splitRows = useMemo<SplitDiffRow[]>(
    () => (viewMode === "split" ? buildSplitRows(visibleLines) : []),
    [viewMode, visibleLines],
  );

  // Jump to active search match (expanding visibleLineLimit if needed)
  const jumpToSearchMatch = useCallback(
    (nextIndex: number) => {
      if (searchMatches.length === 0) return;
      const wrapped =
        ((nextIndex % searchMatches.length) + searchMatches.length) %
        searchMatches.length;
      setActiveMatchIdx(wrapped);
      const lineIdx = searchMatches[wrapped];
      if (lineIdx >= visibleLineLimit) {
        setVisibleLineLimit(lineIdx + 200);
      }
      const key = parsedLinesRef.current[lineIdx]?.key;
      if (key) {
        window.requestAnimationFrame(() => {
          const el = lineRowElsRef.current.get(key);
          if (el && typeof el.scrollIntoView === "function") {
            el.scrollIntoView({ block: "center" });
          }
        });
      }
    },
    [searchMatches, visibleLineLimit],
  );

  const openSearchBar = useCallback(() => {
    setSearchOpen(true);
    window.requestAnimationFrame(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    });
  }, []);

  // Cmd/Ctrl+F shortcut scoped to DiffReviewPane
  useEffect(() => {
    const onWinKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f") {
        const root = paneRootRef.current;
        if (!root) return;
        const active = document.activeElement;
        if (active && root.contains(active)) {
          e.preventDefault();
          openSearchBar();
        }
      }
    };
    window.addEventListener("keydown", onWinKeyDown);
    return () => window.removeEventListener("keydown", onWinKeyDown);
  }, [openSearchBar]);

  // Global mouseup finalizes drag-to-select multi-line comment range
  useEffect(() => {
    if (!rangeDrag) return;
    const onMouseUp = () => {
      const drag = rangeDragRef.current;
      rangeDragRef.current = null;
      setRangeDrag(null);
      if (!drag) return;
      const startLine = Math.min(drag.anchorLine, drag.currentLine);
      const endLine = Math.max(drag.anchorLine, drag.currentLine);
      if (endLine > startLine) {
        const snippet = collectRangeSnippet(
          parsedLinesRef.current,
          drag.side,
          startLine,
          endLine,
        );
        setActiveComposer({
          lineKey: drag.currentLine >= drag.anchorLine ? drag.currentLineKey : drag.anchorLineKey,
          filePath: drag.filePath,
          line: startLine,
          endLine,
          side: drag.side,
          codeSnippet: snippet,
          initialText: "",
        });
        setLastAnchorLine({
          filePath: drag.filePath,
          line: startLine,
          side: drag.side,
          lineKey: drag.anchorLineKey,
        });
        updateSessionViewState(sessionIdRef.current, { diffComposerDraft: null });
      }
    };
    window.addEventListener("mouseup", onMouseUp);
    return () => window.removeEventListener("mouseup", onMouseUp);
  }, [rangeDrag]);

  const selectedFileIdx = useMemo(() => {
    if (!selectedFile) return -1;
    const list = diffResp?.files ?? [];
    return list.findIndex(
      (f) =>
        f.path === selectedFile.path && f.repo_name === selectedFile.repo_name,
    );
  }, [diffResp?.files, selectedFile]);

  const totals = useMemo(() => {
    let additions = 0;
    let deletions = 0;
    for (const f of diffResp?.files ?? []) {
      additions += f.additions;
      deletions += f.deletions;
    }
    return {
      files: diffResp?.files.length ?? 0,
      additions,
      deletions,
    };
  }, [diffResp]);

  // Mark-file-as-viewed progress
  const viewedStats = useMemo(() => {
    const files = diffResp?.files ?? [];
    let viewedCount = 0;
    for (const f of files) {
      if (viewedFiles.has(makeDiffFileKey(f))) viewedCount += 1;
    }
    return { viewedCount, totalCount: files.length };
  }, [diffResp?.files, viewedFiles]);

  const toggleFileViewed = useCallback(
    (file: DiffFileSummary) => {
      const key = makeDiffFileKey(file);
      setViewedFiles((prev) => {
        const next = new Set(prev);
        const nowViewed = !next.has(key);
        if (nowViewed) {
          next.add(key);
        } else {
          next.delete(key);
        }
        saveViewedFiles(sessionIdRef.current, next);
        return next;
      });
      setExpandedViewedKeys((prev) => {
        if (!prev.has(key)) return prev;
        const next = new Set(prev);
        next.delete(key);
        return next;
      });
    },
    [],
  );

  const selectedFileKey = selectedFile ? makeDiffFileKey(selectedFile) : null;
  const isSelectedFileViewed = Boolean(
    selectedFileKey && viewedFiles.has(selectedFileKey),
  );
  const isSelectedFileCollapsed = Boolean(
    isSelectedFileViewed &&
      selectedFileKey &&
      !expandedViewedKeys.has(selectedFileKey),
  );

  const handleSelectNextUnviewed = useCallback(() => {
    const list = diffResp?.files ?? [];
    const nextUnviewed = list.find((f) => !viewedFiles.has(makeDiffFileKey(f)));
    if (nextUnviewed) {
      handleSelectDiffFile(nextUnviewed);
    }
  }, [diffResp?.files, viewedFiles, handleSelectDiffFile]);

  const commentCountByFile = useMemo(() => {
    const map = new Map<string, number>();
    for (const c of comments) {
      map.set(c.filePath, (map.get(c.filePath) ?? 0) + 1);
    }
    return map;
  }, [comments]);

  const commentsForSelectedFile = useMemo(() => {
    if (!selectedFile) return new Map<string, DiffReviewComment[]>();
    const byAnchor = new Map<string, DiffReviewComment[]>();
    for (const c of comments) {
      if (c.filePath !== selectedFile.path) continue;
      const range = commentRanges[c.id];
      const anchorLine = range && range.endLine > c.line ? range.endLine : c.line;
      const key = `${c.side}:${anchorLine}`;
      const arr = byAnchor.get(key);
      if (arr) arr.push(c);
      else byAnchor.set(key, [c]);
    }
    return byAnchor;
  }, [comments, commentRanges, selectedFile]);

  const handleOpenComposer = useCallback(
    (line: ParsedDiffLine, side: "new" | "old", shiftKey = false) => {
      const file = selectedFileRef.current;
      if (!file || line.anchorLine === null) return;

      // Shift-click builds a multi-line range comment from previous anchor line
      const prevAnchor = lastAnchorLineRef.current;
      if (
        shiftKey &&
        prevAnchor &&
        prevAnchor.filePath === file.path &&
        prevAnchor.side === side &&
        prevAnchor.line !== line.anchorLine
      ) {
        const startLine = Math.min(prevAnchor.line, line.anchorLine);
        const endLine = Math.max(prevAnchor.line, line.anchorLine);
        const snippet = collectRangeSnippet(
          parsedLinesRef.current,
          side,
          startLine,
          endLine,
        );
        setActiveComposer({
          lineKey: line.anchorLine >= prevAnchor.line ? line.key : prevAnchor.lineKey,
          filePath: file.path,
          line: startLine,
          endLine,
          side,
          codeSnippet: snippet,
          initialText: "",
        });
        updateSessionViewState(sessionIdRef.current, { diffComposerDraft: null });
        return;
      }

      setLastAnchorLine({
        filePath: file.path,
        line: line.anchorLine,
        side,
        lineKey: line.key,
      });

      const existing = activeComposerRef.current;
      if (
        existing &&
        existing.filePath === file.path &&
        existing.lineKey === line.key &&
        !existing.endLine
      ) {
        return;
      }
      setActiveComposer({
        lineKey: line.key,
        filePath: file.path,
        line: line.anchorLine,
        side,
        codeSnippet: line.text,
        initialText: "",
      });
      updateSessionViewState(sessionIdRef.current, { diffComposerDraft: null });
    },
    [],
  );

  const handleStartRangeDrag = useCallback(
    (line: ParsedDiffLine, side: "new" | "old") => {
      const file = selectedFileRef.current;
      if (!file || line.anchorLine === null) return;
      const next: RangeDragState = {
        filePath: file.path,
        side,
        anchorLine: line.anchorLine,
        currentLine: line.anchorLine,
        anchorLineKey: line.key,
        currentLineKey: line.key,
      };
      rangeDragRef.current = next;
      setRangeDrag(next);
    },
    [],
  );

  const handleExtendRangeDrag = useCallback(
    (line: ParsedDiffLine, side: "new" | "old") => {
      const drag = rangeDragRef.current;
      if (!drag || drag.side !== side || line.anchorLine === null) return;
      if (drag.currentLine === line.anchorLine) return;
      const next: RangeDragState = {
        ...drag,
        currentLine: line.anchorLine,
        currentLineKey: line.key,
      };
      rangeDragRef.current = next;
      setRangeDrag(next);
    },
    [],
  );

  const handleComposerDraftChange = useCallback((text: string) => {
    const composer = activeComposerRef.current;
    if (!composer) return;
    updateSessionViewState(sessionIdRef.current, {
      diffComposerDraft:
        text.length > 0
          ? {
              lineKey: composer.lineKey,
              filePath: composer.filePath,
              line: composer.line,
              side: composer.side,
              codeSnippet: composer.codeSnippet,
              text,
            }
          : null,
    });
  }, []);

  const handleCancelComposer = useCallback(() => {
    setActiveComposer(null);
    updateSessionViewState(sessionIdRef.current, { diffComposerDraft: null });
  }, []);

  const handleSaveComment = useCallback((rawBody: string) => {
    const composer = activeComposerRef.current;
    if (!composer) return;
    const body = rawBody.trim();
    if (!body) return;
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const nextComment: DiffReviewComment = {
      id,
      filePath: composer.filePath,
      line: composer.line,
      side: composer.side,
      codeSnippet: composer.codeSnippet.trim().slice(0, 120),
      body,
    };
    const next = [...commentsRef.current, nextComment];
    commentsRef.current = next;
    setComments(next);

    if (composer.endLine && composer.endLine > composer.line) {
      const nextRanges = {
        ...commentRangesRef.current,
        [id]: { startLine: composer.line, endLine: composer.endLine },
      };
      commentRangesRef.current = nextRanges;
      setCommentRanges(nextRanges);
      saveCommentRanges(sessionIdRef.current, nextRanges);
    }

    setActiveComposer(null);
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: next, diffComposerDraft: null },
      { immediate: true },
    );
  }, []);

  const handleDeleteComment = useCallback((id: string) => {
    const next = commentsRef.current.filter((c) => c.id !== id);
    commentsRef.current = next;
    setComments(next);
    if (commentRangesRef.current[id]) {
      const nextRanges = { ...commentRangesRef.current };
      delete nextRanges[id];
      commentRangesRef.current = nextRanges;
      setCommentRanges(nextRanges);
      saveCommentRanges(sessionIdRef.current, nextRanges);
    }
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: next },
      { immediate: true },
    );
  }, []);

  const handleClearComments = useCallback(() => {
    commentsRef.current = [];
    setComments([]);
    commentRangesRef.current = {};
    setCommentRanges({});
    saveCommentRanges(sessionIdRef.current, {});
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: [] },
      { immediate: true },
    );
  }, []);

  const handleSendAllComments = useCallback(async () => {
    if (comments.length === 0 || sendingReview) return;
    setSendingReview(true);

    const lines: string[] = ["Please address these code review comments:"];
    for (const c of comments) {
      const sideTag = c.side === "old" ? " (removed line)" : "";
      const loc = formatCommentLocation(
        c.filePath,
        c.line,
        commentRangesRef.current[c.id],
      );
      lines.push(`- \`${loc}\`${sideTag}: ${c.body}`);
      if (c.codeSnippet) {
        lines.push(`  > \`${c.codeSnippet}\``);
      }
    }
    const payload = lines.join("\n");

    try {
      await gatoIpc.sendSessionInput(session.id, payload, true);
      const count = comments.length;
      updateSessionViewState(
        session.id,
        { diffComments: [], diffComposerDraft: null },
        { immediate: true },
      );
      saveCommentRanges(session.id, {});
      if (mountedRef.current && sessionIdRef.current === session.id) {
        commentsRef.current = [];
        commentRangesRef.current = {};
        setComments([]);
        setCommentRanges({});
        setActiveComposer(null);
      }
      onNotify(
        `Sent ${count} review ${count === 1 ? "comment" : "comments"} to ${session.title}`,
        "success",
        session.tool,
      );
      onSentToAgent?.();
    } catch (err) {
      onNotify(
        `Failed to send review to agent: ${
          err instanceof Error ? err.message : String(err)
        }`,
        "error",
        session.tool,
      );
    } finally {
      if (mountedRef.current) {
        setSendingReview(false);
      }
    }
  }, [
    comments,
    sendingReview,
    session.id,
    session.title,
    session.tool,
    onNotify,
    onSentToAgent,
  ]);

  // Native Git Write handlers (file & hunk stage/unstage/discard)
  const handleStageFile = useCallback(
    async (filePath: string) => {
      if (gitOpBusy) return;
      setGitOpBusy(true);
      try {
        await diffPreviewIpc.gitStage({ sessionId: session.id, path: filePath });
        await reloadAll();
        onNotify(`Staged ${filePath}`, "success", session.tool);
      } catch (err) {
        onNotify(
          `Stage failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const handleUnstageFile = useCallback(
    async (filePath: string) => {
      if (gitOpBusy) return;
      setGitOpBusy(true);
      try {
        await diffPreviewIpc.gitUnstage({
          sessionId: session.id,
          path: filePath,
        });
        await reloadAll();
        onNotify(`Unstaged ${filePath}`, "info", session.tool);
      } catch (err) {
        onNotify(
          `Unstage failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const handleDiscardFile = useCallback(
    async (filePath: string) => {
      if (gitOpBusy) return;
      setGitOpBusy(true);
      setConfirmDiscardFile(false);
      try {
        await diffPreviewIpc.gitDiscard({
          sessionId: session.id,
          path: filePath,
        });
        await reloadAll();
        onNotify(`Discarded changes in ${filePath}`, "info", session.tool);
      } catch (err) {
        onNotify(
          `Discard failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const handleStageHunk = useCallback(
    async (hunkIndex: number) => {
      const file = selectedFileRef.current;
      const hunk = parsedHunks.get(hunkIndex);
      if (!file || !hunk || gitOpBusy) return;
      setGitOpBusy(true);
      try {
        await diffPreviewIpc.gitStage({
          sessionId: session.id,
          path: file.path,
          hunkPatch: hunk.patch,
        });
        await reloadAll();
        onNotify(`Staged hunk #${hunkIndex + 1} in ${file.path}`, "success", session.tool);
      } catch (err) {
        onNotify(
          `Stage hunk failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [parsedHunks, gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const handleUnstageHunk = useCallback(
    async (hunkIndex: number) => {
      const file = selectedFileRef.current;
      const hunk = parsedHunks.get(hunkIndex);
      if (!file || !hunk || gitOpBusy) return;
      setGitOpBusy(true);
      try {
        await diffPreviewIpc.gitUnstage({
          sessionId: session.id,
          path: file.path,
          hunkPatch: hunk.patch,
        });
        await reloadAll();
        onNotify(
          `Unstaged hunk #${hunkIndex + 1} in ${file.path}`,
          "info",
          session.tool,
        );
      } catch (err) {
        onNotify(
          `Unstage hunk failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [parsedHunks, gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const handleConfirmDiscardHunk = useCallback(
    async (hunkIndex: number) => {
      const file = selectedFileRef.current;
      const hunk = parsedHunks.get(hunkIndex);
      if (!file || !hunk || gitOpBusy) return;
      setGitOpBusy(true);
      setConfirmDiscardHunkIdx(null);
      try {
        await diffPreviewIpc.gitDiscard({
          sessionId: session.id,
          path: file.path,
          hunkPatch: hunk.patch,
        });
        await reloadAll();
        onNotify(
          `Discarded hunk #${hunkIndex + 1} in ${file.path}`,
          "info",
          session.tool,
        );
      } catch (err) {
        onNotify(
          `Discard hunk failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        if (mountedRef.current) setGitOpBusy(false);
      }
    },
    [parsedHunks, gitOpBusy, session.id, session.tool, reloadAll, onNotify],
  );

  const isLineInActiveRange = useCallback(
    (line: ParsedDiffLine, side: "new" | "old"): boolean => {
      if (line.anchorLine === null) return false;
      if (rangeDrag && rangeDrag.side === side) {
        const lo = Math.min(rangeDrag.anchorLine, rangeDrag.currentLine);
        const hi = Math.max(rangeDrag.anchorLine, rangeDrag.currentLine);
        return line.anchorLine >= lo && line.anchorLine <= hi;
      }
      if (
        activeComposer &&
        selectedFile &&
        activeComposer.filePath === selectedFile.path &&
        activeComposer.side === side &&
        activeComposer.endLine &&
        activeComposer.endLine > activeComposer.line
      ) {
        return (
          line.anchorLine >= activeComposer.line &&
          line.anchorLine <= activeComposer.endLine
        );
      }
      return false;
    },
    [rangeDrag, activeComposer, selectedFile],
  );

  if (isUnmanagedSsh) {
    return (
      <div
        className="flex-1 flex flex-col items-center justify-center p-8 text-center gap-2"
        style={{ backgroundColor: "var(--gato-bg)" }}
      >
        <GitBranch className="w-7 h-7" style={{ color: "var(--gato-dimmed)" }} />
        <p className="text-sm font-medium" style={{ color: "var(--gato-text)" }}>
          Diff Review is unavailable for Remote SSH sessions
        </p>
        <p className="text-xs max-w-sm" style={{ color: "var(--gato-dimmed)" }}>
          Inspect remote diffs directly inside the agent pane or open a remote terminal on{" "}
          <span className="font-mono">{session.ssh_host}</span>.
        </p>
      </div>
    );
  }

  const reviewedFilesCount = commentCountByFile.size;
  const viewedPct =
    viewedStats.totalCount > 0
      ? Math.round((viewedStats.viewedCount / viewedStats.totalCount) * 100)
      : 0;

  return (
    <div
      ref={paneRootRef}
      tabIndex={-1}
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f") {
          e.preventDefault();
          openSearchBar();
        }
      }}
      className="relative flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden outline-none"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Top Diff Toolbar */}
      <div
        className="shrink-0 min-h-9 px-3 py-1 flex flex-wrap items-center justify-between gap-2 border-b text-xs"
        style={{
          borderColor: "var(--gato-border-subtle)",
          backgroundColor: "var(--gato-surface)",
        }}
      >
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={() => {
              const next = !showFileListRef.current;
              showFileListRef.current = next;
              setShowFileList(next);
              updateSessionViewState(sessionIdRef.current, {
                diffShowFileList: next,
              });
            }}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title={showFileList ? "Hide changed files" : "Show changed files"}
            style={{ color: "var(--gato-dimmed)" }}
          >
            {showFileList ? (
              <PanelLeftClose className="w-3.5 h-3.5" />
            ) : (
              <PanelLeftOpen className="w-3.5 h-3.5" />
            )}
          </button>

          <span className="font-medium truncate" style={{ color: "var(--gato-text)" }}>
            {totals.files} {totals.files === 1 ? "file" : "files"}
          </span>
          {(totals.additions > 0 || totals.deletions > 0) && (
            <span className="font-mono text-[11px] flex items-center gap-1.5">
              <span style={{ color: "var(--gato-diff-add)" }}>+{totals.additions}</span>
              <span style={{ color: "var(--gato-diff-delete)" }}>-{totals.deletions}</span>
            </span>
          )}

          {/* Viewed progress indicator (`N/M viewed`) */}
          {viewedStats.totalCount > 0 && (
            <div
              data-testid="diff-viewed-progress"
              className="hidden sm:inline-flex items-center gap-1.5 pl-1 text-[11px] font-mono"
              style={{ color: "var(--gato-dimmed)" }}
            >
              <span>
                {viewedStats.viewedCount}/{viewedStats.totalCount} viewed
              </span>
              <div
                className="w-12 h-1.5 rounded-full overflow-hidden"
                style={{ backgroundColor: "var(--gato-border-subtle)" }}
              >
                <div
                  className="h-full transition-all"
                  style={{
                    width: `${viewedPct}%`,
                    backgroundColor: "var(--gato-running)",
                  }}
                />
              </div>
            </div>
          )}
        </div>

        <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
          {/* Unified / Side-by-Side Split Toggle */}
          <div
            role="group"
            aria-label="Diff view mode"
            className="inline-flex items-center rounded-lg p-0.5 border"
            style={{
              backgroundColor: "var(--gato-bg)",
              borderColor: "var(--gato-border-subtle)",
            }}
          >
            <button
              type="button"
              onClick={() => {
                setViewMode("unified");
                saveDiffViewMode(session.id, "unified");
              }}
              aria-pressed={viewMode === "unified"}
              title="Unified diff view"
              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] cursor-pointer"
              style={{
                backgroundColor:
                  viewMode === "unified" ? "var(--gato-active-bg)" : "transparent",
                color:
                  viewMode === "unified" ? "var(--gato-text)" : "var(--gato-dimmed)",
              }}
            >
              <Rows3 className="w-3 h-3" />
              <span>Unified</span>
            </button>
            <button
              type="button"
              onClick={() => {
                setViewMode("split");
                saveDiffViewMode(session.id, "split");
              }}
              aria-pressed={viewMode === "split"}
              title="Side-by-side split diff view"
              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] cursor-pointer"
              style={{
                backgroundColor:
                  viewMode === "split" ? "var(--gato-active-bg)" : "transparent",
                color:
                  viewMode === "split" ? "var(--gato-text)" : "var(--gato-dimmed)",
              }}
            >
              <Columns2 className="w-3 h-3" />
              <span>Split</span>
            </button>
          </div>

          {/* Search button (`Cmd/Ctrl+F`) */}
          <button
            type="button"
            onClick={() => {
              if (searchOpen) {
                setSearchOpen(false);
                setSearchQuery("");
                setFilterSearchLines(false);
              } else {
                openSearchBar();
              }
            }}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title="Search in diff (⌘F)"
            aria-label="Search in diff"
            style={{
              color: searchOpen ? "var(--gato-accent)" : "var(--gato-dimmed)",
            }}
          >
            <Search className="w-3.5 h-3.5" />
          </button>

          {/* Commit Drawer Toggle */}
          <button
            type="button"
            onClick={() => setCommitDrawerOpen((v) => !v)}
            className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px] cursor-pointer"
            style={{
              color: commitDrawerOpen ? "var(--gato-accent)" : "var(--gato-text)",
              borderColor: commitDrawerOpen ? "var(--gato-accent)" : undefined,
            }}
            title="Commit changes"
          >
            <GitCommitHorizontal className="w-3 h-3" />
            <span>Commit</span>
          </button>

          {/* Push / Force-push-with-lease */}
          <GitPushControls
            session={session}
            onRefresh={reloadAll}
            onNotify={onNotify}
          />

          {/* PR Create / Merge Popover */}
          <PrActionPopover
            session={session}
            activeBaseBranch={activeBaseBranch}
            prChecks={prChecks}
            onRefresh={reloadAll}
            onNotify={onNotify}
          />

          {/* Base Branch Picker (`vs <ref>`) */}
          <div className="relative" ref={branchMenuRef}>
            <button
              type="button"
              disabled={changingBase}
              onClick={handleToggleBranchMenu}
              className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px] font-mono cursor-pointer transition-opacity hover:opacity-90"
              style={{ color: "var(--gato-text)" }}
              title="Change diff base branch"
            >
              <span style={{ color: "var(--gato-dimmed)" }}>vs</span>
              <span
                className="max-w-[100px] truncate"
                style={{ color: "var(--gato-branch)" }}
              >
                {activeBaseBranch}
              </span>
              <ChevronDown
                className="w-3 h-3"
                style={{ color: "var(--gato-dimmed)" }}
              />
            </button>

            {branchMenuOpen && (
              <div
                className="liquid-glass-menu absolute right-0 mt-1.5 w-56 max-h-64 overflow-y-auto rounded-xl p-1.5 z-40"
                style={{ backgroundColor: "var(--gato-elevated)" }}
              >
                <button
                  type="button"
                  onClick={() => handleSelectBaseBranch(null)}
                  className="w-full flex items-center justify-between px-2.5 py-1.5 rounded-lg text-left text-xs cursor-pointer hover:bg-[var(--glass-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <span>Auto-detect base</span>
                  {!primaryRepo?.base_override && <Check className="w-3 h-3" />}
                </button>
                <div
                  className="my-1 border-t"
                  style={{ borderColor: "var(--gato-border-subtle)" }}
                />
                {branches.length === 0 ? (
                  <div
                    className="px-2.5 py-2 text-[11px]"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    No branches found
                  </div>
                ) : (
                  branches.map((b) => {
                    const selected = b.name === activeBaseBranch;
                    return (
                      <button
                        key={b.name}
                        type="button"
                        onClick={() => handleSelectBaseBranch(b.name)}
                        className="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg text-left text-xs font-mono cursor-pointer hover:bg-[var(--glass-hover)]"
                        style={{
                          color: selected
                            ? "var(--gato-accent)"
                            : "var(--gato-text)",
                        }}
                      >
                        <span className="truncate">{b.name}</span>
                        {selected && <Check className="w-3 h-3 shrink-0" />}
                      </button>
                    );
                  })
                )}
              </div>
            )}
          </div>

          <button
            type="button"
            onClick={() => void reloadAll()}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title="Refresh diff"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw
              className={`w-3.5 h-3.5 ${loadingList ? "animate-spin" : ""}`}
            />
          </button>
        </div>
      </div>

      {/* Merge Conflict Banner (`Resolve with AI`) */}
      <GitConflictBanner
        session={session}
        conflicts={conflicts}
        onNotify={onNotify}
        onSentToAgent={onSentToAgent}
      />

      {/* PR & CI Checks Bar (`Fix broken checks`) */}
      <PrChecksBar
        session={session}
        prChecks={prChecks}
        onNotify={onNotify}
        onSentToAgent={onSentToAgent}
      />

      {/* Commit Drawer */}
      <GitCommitDrawer
        session={session}
        files={diffResp?.files ?? []}
        open={commitDrawerOpen}
        onClose={() => setCommitDrawerOpen(false)}
        onRefresh={reloadAll}
        onNotify={onNotify}
        onSentToAgent={onSentToAgent}
      />

      {/* In-Diff Search Bar */}
      {searchOpen && (
        <div
          data-testid="diff-search-bar"
          className="shrink-0 px-3 py-1.5 border-b flex items-center gap-2 text-xs"
          style={{
            backgroundColor: "var(--gato-elevated)",
            borderColor: "var(--gato-border-subtle)",
          }}
        >
          <Search
            className="w-3.5 h-3.5 shrink-0"
            style={{ color: "var(--gato-dimmed)" }}
          />
          <input
            ref={searchInputRef}
            type="text"
            value={searchQuery}
            onChange={(e) => {
              setSearchQuery(e.target.value);
              setActiveMatchIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                jumpToSearchMatch(clampedMatchIdx + (e.shiftKey ? -1 : 1));
              } else if (e.key === "Escape") {
                e.preventDefault();
                setSearchOpen(false);
                setSearchQuery("");
                setFilterSearchLines(false);
              }
            }}
            placeholder="Find in diff…"
            className="flex-1 min-w-0 rounded-md px-2 py-1 text-xs font-mono border outline-none"
            style={{
              backgroundColor: "var(--gato-input-bg)",
              borderColor: "var(--gato-border-subtle)",
              color: "var(--gato-text)",
            }}
          />
          <span
            data-testid="diff-search-count"
            className="font-mono text-[11px] tabular-nums shrink-0"
            style={{ color: "var(--gato-dimmed)" }}
          >
            {searchQuery.trim()
              ? searchMatches.length > 0
                ? `${clampedMatchIdx + 1} / ${searchMatches.length}`
                : "0 matches"
              : ""}
          </span>
          <button
            type="button"
            disabled={searchMatches.length === 0}
            onClick={() => jumpToSearchMatch(clampedMatchIdx - 1)}
            className="p-1 rounded hover:bg-[var(--glass-hover)] cursor-pointer disabled:opacity-35"
            style={{ color: "var(--gato-dimmed)" }}
            title="Previous match"
            aria-label="Previous match"
          >
            <ChevronUp className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            disabled={searchMatches.length === 0}
            onClick={() => jumpToSearchMatch(clampedMatchIdx + 1)}
            className="p-1 rounded hover:bg-[var(--glass-hover)] cursor-pointer disabled:opacity-35"
            style={{ color: "var(--gato-dimmed)" }}
            title="Next match"
            aria-label="Next match"
          >
            <ChevronDown className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={() => setFilterSearchLines((v) => !v)}
            aria-pressed={filterSearchLines}
            className="inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] border cursor-pointer"
            style={{
              backgroundColor: filterSearchLines
                ? "var(--gato-active-bg)"
                : "var(--gato-pill-bg)",
              borderColor: filterSearchLines
                ? "var(--gato-accent)"
                : "var(--gato-border-subtle)",
              color: filterSearchLines
                ? "var(--gato-accent)"
                : "var(--gato-dimmed)",
            }}
            title="Filter to matching lines only"
          >
            <Filter className="w-3 h-3" />
            <span>Filter</span>
          </button>
          <button
            type="button"
            onClick={() => {
              setSearchOpen(false);
              setSearchQuery("");
              setFilterSearchLines(false);
            }}
            className="p-1 rounded hover:bg-[var(--glass-hover)] cursor-pointer"
            style={{ color: "var(--gato-dimmed)" }}
            aria-label="Close diff search"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      )}

      {/* Warning Banner */}
      {diffResp?.warning && (
        <div
          className="shrink-0 px-3 py-1.5 text-[11px] border-b"
          style={{
            backgroundColor: "var(--gato-surface)",
            borderColor: "var(--gato-waiting)",
            color: "var(--gato-waiting)",
          }}
        >
          {diffResp.warning}
        </div>
      )}

      {/* Main Split: File Sidebar + Diff Stream */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {showFileList && (
          <div
            className="w-56 shrink-0 border-r overflow-y-auto py-1.5 px-1.5 flex flex-col gap-0.5"
            style={{
              borderColor: "var(--gato-border-subtle)",
              backgroundColor: "var(--gato-sidebar-bg)",
            }}
          >
            {listError ? (
              <div className="p-2.5 text-xs" style={{ color: "var(--gato-error)" }}>
                {listError}
              </div>
            ) : !loadingList && (diffResp?.files.length ?? 0) === 0 ? (
              <div
                className="p-3 text-xs text-center"
                style={{ color: "var(--gato-dimmed)" }}
              >
                Working tree clean
              </div>
            ) : (
              (diffResp?.files ?? []).map((f) => {
                const fKey = makeDiffFileKey(f);
                const isSelected =
                  selectedFile?.path === f.path &&
                  selectedFile?.repo_name === f.repo_name;
                const isViewed = viewedFiles.has(fKey);
                const badge = statusBadgeStyle(f.status);
                const { fileName, dir } = splitPathParts(f.path);
                const fileCommentCount = commentCountByFile.get(f.path) ?? 0;

                return (
                  <div
                    key={fKey}
                    className="w-full rounded-lg flex items-start gap-1 pr-1 transition-colors hover:bg-[var(--glass-hover)]"
                    style={{
                      backgroundColor: isSelected
                        ? "var(--gato-active-bg)"
                        : undefined,
                      opacity: isViewed && !isSelected ? 0.65 : 1,
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={isViewed}
                      onChange={() => toggleFileViewed(f)}
                      aria-label={`Mark ${f.path} as viewed`}
                      title={isViewed ? "Unmark as viewed" : "Mark as viewed"}
                      className="mt-2 ml-1.5 shrink-0 cursor-pointer accent-[var(--gato-running)]"
                    />
                    <button
                      type="button"
                      onClick={() => handleSelectDiffFile(f)}
                      className="flex-1 min-w-0 text-left px-1.5 py-1.5 flex items-start gap-1.5 cursor-pointer"
                    >
                      <span
                        className="mt-0.5 shrink-0 font-mono text-[10px] font-bold w-3.5 text-center"
                        style={{ color: badge.colorVar }}
                      >
                        {badge.letter}
                      </span>
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center justify-between gap-1">
                          <span
                            className={`text-xs font-medium truncate ${
                              isViewed ? "line-through" : ""
                            }`}
                            style={{ color: "var(--gato-text)" }}
                          >
                            {fileName}
                          </span>
                          {fileCommentCount > 0 && (
                            <span
                              className="shrink-0 px-1.5 py-[2px] rounded-full text-[10px] font-mono font-semibold"
                              style={{
                                backgroundColor: "var(--gato-pill-bg)",
                                color: "var(--gato-accent)",
                              }}
                            >
                              {fileCommentCount}
                            </span>
                          )}
                        </div>
                        <div className="flex items-center justify-between gap-1 mt-0.5">
                          <span
                            className="text-[10px] font-mono truncate"
                            style={{ color: "var(--gato-dimmed)" }}
                          >
                            {dir || (f.repo_name ?? "./")}
                          </span>
                          <span className="shrink-0 font-mono text-[10px] flex items-center gap-1">
                            {f.additions > 0 && (
                              <span style={{ color: "var(--gato-diff-add)" }}>
                                +{f.additions}
                              </span>
                            )}
                            {f.deletions > 0 && (
                              <span style={{ color: "var(--gato-diff-delete)" }}>
                                -{f.deletions}
                              </span>
                            )}
                          </span>
                        </div>
                      </div>
                    </button>
                  </div>
                );
              })
            )}
          </div>
        )}

        {/* Diff Stream */}
        <div
          ref={diffStreamRef}
          onScroll={handleDiffStreamScroll}
          data-testid="diff-review-stream"
          className="flex-1 min-w-0 overflow-auto pb-20"
        >
          {!selectedFile ? (
            <div className="h-full flex flex-col items-center justify-center p-8 text-center gap-2">
              <FileCode2
                className="w-7 h-7"
                style={{ color: "var(--gato-dimmed)" }}
              />
              <p
                className="text-sm font-medium"
                style={{ color: "var(--gato-text)" }}
              >
                {loadingList ? "Scanning changes…" : "No diff changes to review"}
              </p>
              <p
                className="text-xs max-w-xs"
                style={{ color: "var(--gato-dimmed)" }}
              >
                Hover any diff line and click <span className="font-mono">+</span>{" "}
                (or Shift-click / drag line numbers) to queue review feedback
                directly for {session.title}.
              </p>
            </div>
          ) : loadingFile ? (
            <div
              className="p-6 flex items-center gap-2 text-xs"
              style={{ color: "var(--gato-dimmed)" }}
            >
              <RefreshCw className="w-3.5 h-3.5 animate-spin" />
              <span>Loading diff for {selectedFile.path}…</span>
            </div>
          ) : fileError ? (
            <div className="p-6 text-xs" style={{ color: "var(--gato-error)" }}>
              {fileError}
            </div>
          ) : fileContent?.is_binary ? (
            <div className="p-6 text-xs" style={{ color: "var(--gato-dimmed)" }}>
              Binary file changed ({selectedFile.path}).
            </div>
          ) : (
            <div>
              {/* Sticky File Header Bar with File Git Actions + Viewed Checkbox */}
              <div
                className="sticky top-0 z-10 px-3 py-1.5 border-b flex flex-wrap items-center justify-between gap-2 text-xs font-mono"
                style={{
                  backgroundColor: "var(--gato-surface)",
                  borderColor: "var(--gato-border-subtle)",
                }}
              >
                <div className="flex items-center gap-1.5 min-w-0">
                  {(diffResp?.files.length ?? 0) > 1 && (
                    <div className="flex items-center gap-0.5 shrink-0 mr-1">
                      <button
                        type="button"
                        onClick={() => {
                          const list = diffResp?.files ?? [];
                          if (selectedFileIdx > 0) {
                            handleSelectDiffFile(list[selectedFileIdx - 1]!);
                          }
                        }}
                        disabled={selectedFileIdx <= 0}
                        title="Previous changed file"
                        className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-30"
                        style={{ color: "var(--gato-dimmed)" }}
                      >
                        <ChevronLeft className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          const list = diffResp?.files ?? [];
                          if (
                            selectedFileIdx >= 0 &&
                            selectedFileIdx < list.length - 1
                          ) {
                            handleSelectDiffFile(list[selectedFileIdx + 1]!);
                          }
                        }}
                        disabled={
                          selectedFileIdx < 0 ||
                          selectedFileIdx >= (diffResp?.files.length ?? 0) - 1
                        }
                        title="Next changed file"
                        className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-30"
                        style={{ color: "var(--gato-dimmed)" }}
                      >
                        <ChevronRight className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  )}
                  <span className="truncate" style={{ color: "var(--gato-text)" }}>
                    {selectedFile.old_path
                      ? `${selectedFile.old_path} → ${selectedFile.path}`
                      : selectedFile.path}
                  </span>
                </div>

                <div className="flex items-center gap-1.5 shrink-0 font-sans">
                  {/* File-level Stage / Unstage / Discard */}
                  <button
                    type="button"
                    disabled={gitOpBusy}
                    onClick={() => void handleStageFile(selectedFile.path)}
                    title={`Stage ${selectedFile.path}`}
                    className="px-1.5 py-0.5 rounded border text-[11px] cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
                    style={{
                      backgroundColor: "var(--gato-pill-bg)",
                      borderColor: "var(--gato-border-subtle)",
                      color: "var(--gato-diff-add)",
                    }}
                  >
                    Stage file
                  </button>
                  <button
                    type="button"
                    disabled={gitOpBusy}
                    onClick={() => void handleUnstageFile(selectedFile.path)}
                    title={`Unstage ${selectedFile.path}`}
                    className="px-1.5 py-0.5 rounded border text-[11px] cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
                    style={{
                      backgroundColor: "var(--gato-pill-bg)",
                      borderColor: "var(--gato-border-subtle)",
                      color: "var(--gato-dimmed)",
                    }}
                  >
                    Unstage file
                  </button>
                  {!confirmDiscardFile ? (
                    <button
                      type="button"
                      disabled={gitOpBusy}
                      onClick={() => setConfirmDiscardFile(true)}
                      title={`Discard changes in ${selectedFile.path}`}
                      className="px-1.5 py-0.5 rounded border text-[11px] cursor-pointer hover:bg-[var(--glass-hover)] disabled:opacity-40"
                      style={{
                        backgroundColor: "var(--gato-pill-bg)",
                        borderColor: "var(--gato-border-subtle)",
                        color: "var(--gato-diff-delete)",
                      }}
                    >
                      Discard file
                    </button>
                  ) : (
                    <span className="inline-flex items-center gap-1 text-[11px]">
                      <button
                        type="button"
                        disabled={gitOpBusy}
                        onClick={() => void handleDiscardFile(selectedFile.path)}
                        className="px-1.5 py-0.5 rounded font-semibold cursor-pointer"
                        style={{
                          backgroundColor: "var(--gato-error)",
                          color: "var(--gato-bg)",
                        }}
                      >
                        Confirm discard file
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmDiscardFile(false)}
                        className="px-1 py-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
                        style={{ color: "var(--gato-dimmed)" }}
                      >
                        Cancel
                      </button>
                    </span>
                  )}

                  {/* Mark file as viewed checkbox */}
                  <label
                    className="inline-flex items-center gap-1 px-2 py-0.5 rounded border text-[11px] cursor-pointer select-none"
                    style={{
                      backgroundColor: isSelectedFileViewed
                        ? "var(--gato-active-bg)"
                        : "var(--gato-pill-bg)",
                      borderColor: isSelectedFileViewed
                        ? "var(--gato-running)"
                        : "var(--gato-border-subtle)",
                      color: isSelectedFileViewed
                        ? "var(--gato-running)"
                        : "var(--gato-text)",
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={isSelectedFileViewed}
                      onChange={() => toggleFileViewed(selectedFile)}
                      className="accent-[var(--gato-running)]"
                    />
                    <span>Viewed</span>
                  </label>
                </div>
              </div>

              {fileContent?.truncated && (
                <div
                  className="px-3 py-1 text-[11px] border-b"
                  style={{
                    backgroundColor: "var(--gato-surface)",
                    borderColor: "var(--gato-waiting)",
                    color: "var(--gato-waiting)",
                  }}
                >
                  Large diff truncated for fast rendering.
                </div>
              )}

              {/* Collapse-when-viewed state */}
              {isSelectedFileCollapsed ? (
                <div
                  data-testid="diff-viewed-collapsed"
                  className="mx-4 my-6 rounded-xl border px-4 py-5 flex flex-col items-center justify-center gap-2.5 text-center"
                  style={{
                    backgroundColor: "var(--gato-surface)",
                    borderColor: "var(--gato-border-subtle)",
                  }}
                >
                  <div className="flex items-center gap-1.5 text-xs font-medium" style={{ color: "var(--gato-running)" }}>
                    <Check className="w-4 h-4" />
                    <span>Marked {selectedFile.path} as viewed</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => {
                        if (!selectedFileKey) return;
                        setExpandedViewedKeys((prev) => {
                          const next = new Set(prev);
                          next.add(selectedFileKey);
                          return next;
                        });
                      }}
                      className="liquid-glass-pill inline-flex items-center gap-1.5 px-3 py-1 text-xs cursor-pointer"
                      style={{ color: "var(--gato-text)" }}
                    >
                      <Eye className="w-3.5 h-3.5" />
                      <span>Show diff</span>
                    </button>
                    {viewedStats.viewedCount < viewedStats.totalCount && (
                      <button
                        type="button"
                        onClick={handleSelectNextUnviewed}
                        className="rounded-lg px-3 py-1 text-xs font-semibold cursor-pointer"
                        style={{
                          backgroundColor: "var(--gato-accent)",
                          color: "var(--gato-bg)",
                        }}
                      >
                        Next unviewed file
                      </button>
                    )}
                  </div>
                </div>
              ) : viewMode === "unified" ? (
                /* Unified diff rows (bounded progressively for large patches) */
                <div
                  data-testid="diff-unified-view"
                  className="font-mono text-[12.5px] leading-[1.6]"
                >
                  {visibleLines.map((line) => {
                    const side: "new" | "old" =
                      line.kind === "delete" ? "old" : "new";
                    const lineAnchorKey =
                      line.anchorLine !== null
                        ? `${side}:${line.anchorLine}`
                        : null;
                    const anchoredComments = lineAnchorKey
                      ? commentsForSelectedFile.get(lineAnchorKey)
                      : undefined;
                    const isComposerOpen = Boolean(
                      activeComposer &&
                        activeComposer.filePath === selectedFile.path &&
                        (activeComposer.lineKey === line.key ||
                          (!activeComposer.endLine &&
                            line.anchorLine !== null &&
                            activeComposer.line === line.anchorLine &&
                            activeComposer.side === side)),
                    );
                    const originalIdx = lineIndexByKey.get(line.key) ?? -1;
                    const isActiveMatch =
                      activeMatchLineIndex >= 0 &&
                      originalIdx === activeMatchLineIndex;
                    return (
                      <DiffLineRow
                        key={line.key}
                        line={line}
                        filePath={selectedFile.path}
                        language={detectedLanguage}
                        searchQuery={searchQuery}
                        isActiveSearchMatch={isActiveMatch}
                        isInRangeSelection={isLineInActiveRange(line, side)}
                        anchoredComments={anchoredComments}
                        commentRanges={commentRanges}
                        isComposerOpen={isComposerOpen}
                        composerStartLine={
                          isComposerOpen ? activeComposer?.line : undefined
                        }
                        composerEndLine={
                          isComposerOpen ? activeComposer?.endLine : undefined
                        }
                        composerInitialText={
                          isComposerOpen ? activeComposer?.initialText : undefined
                        }
                        hunkAvailable={
                          line.hunkIndex !== null &&
                          parsedHunks.has(line.hunkIndex)
                        }
                        hunkBusy={gitOpBusy}
                        confirmingDiscardHunk={
                          line.hunkIndex !== null &&
                          confirmDiscardHunkIdx === line.hunkIndex
                        }
                        onStageHunk={(idx) => void handleStageHunk(idx)}
                        onUnstageHunk={(idx) => void handleUnstageHunk(idx)}
                        onRequestDiscardHunk={(idx) =>
                          setConfirmDiscardHunkIdx(idx)
                        }
                        onConfirmDiscardHunk={(idx) =>
                          void handleConfirmDiscardHunk(idx)
                        }
                        onCancelDiscardHunk={() => setConfirmDiscardHunkIdx(null)}
                        onComposerDraftChange={handleComposerDraftChange}
                        onOpenComposer={handleOpenComposer}
                        onStartRangeDrag={handleStartRangeDrag}
                        onExtendRangeDrag={handleExtendRangeDrag}
                        onDeleteComment={handleDeleteComment}
                        onSaveComment={handleSaveComment}
                        onCancelComposer={handleCancelComposer}
                        rowRef={(el) => {
                          if (el) lineRowElsRef.current.set(line.key, el);
                          else lineRowElsRef.current.delete(line.key);
                        }}
                      />
                    );
                  })}
                </div>
              ) : (
                /* Side-by-Side Split diff rows */
                <div
                  data-testid="diff-split-view"
                  className="font-mono text-[12.5px] leading-[1.6]"
                >
                  {splitRows.map((row) => {
                    if (row.kind === "hunk") {
                      return (
                        <div
                          key={row.key}
                          className="flex items-center justify-between border-y px-3 py-0.5"
                          style={{
                            backgroundColor: "rgb(var(--gato-accent-rgb) / 0.1)",
                            borderColor: "var(--gato-border-subtle)",
                          }}
                        >
                          <span
                            className="truncate text-[12px]"
                            style={{ color: "var(--gato-diff-header)" }}
                          >
                            {row.line.text}
                          </span>
                          {parsedHunks.has(row.hunkIndex) && (
                            <HunkActionButtons
                              hunkIndex={row.hunkIndex}
                              busy={gitOpBusy}
                              confirmingDiscard={
                                confirmDiscardHunkIdx === row.hunkIndex
                              }
                              onStageHunk={(idx) => void handleStageHunk(idx)}
                              onUnstageHunk={(idx) => void handleUnstageHunk(idx)}
                              onRequestDiscardHunk={(idx) =>
                                setConfirmDiscardHunkIdx(idx)
                              }
                              onConfirmDiscardHunk={(idx) =>
                                void handleConfirmDiscardHunk(idx)
                              }
                              onCancelDiscardHunk={() =>
                                setConfirmDiscardHunkIdx(null)
                              }
                            />
                          )}
                        </div>
                      );
                    }

                    if (row.kind === "meta") {
                      return (
                        <div
                          key={row.key}
                          className="px-4 py-0.5 text-[11px]"
                          style={{ color: "var(--gato-dimmed)" }}
                        >
                          {row.line.text}
                        </div>
                      );
                    }

                    const leftLine = row.left;
                    const rightLine = row.right;
                    const leftIdx = leftLine
                      ? (lineIndexByKey.get(leftLine.key) ?? -1)
                      : -1;
                    const rightIdx = rightLine
                      ? (lineIndexByKey.get(rightLine.key) ?? -1)
                      : -1;
                    const leftActive =
                      activeMatchLineIndex >= 0 && leftIdx === activeMatchLineIndex;
                    const rightActive =
                      activeMatchLineIndex >= 0 && rightIdx === activeMatchLineIndex;

                    const leftAnchored =
                      leftLine &&
                      leftLine.kind === "delete" &&
                      leftLine.anchorLine !== null
                        ? commentsForSelectedFile.get(`old:${leftLine.anchorLine}`)
                        : undefined;
                    const rightAnchored =
                      rightLine && rightLine.anchorLine !== null
                        ? commentsForSelectedFile.get(`new:${rightLine.anchorLine}`)
                        : undefined;
                    const combinedComments = [
                      ...(leftAnchored ?? []),
                      ...(rightAnchored ?? []),
                    ];

                    const composerLine =
                      activeComposer &&
                      activeComposer.filePath === selectedFile.path
                        ? (leftLine &&
                            leftLine.kind === "delete" &&
                            (activeComposer.lineKey === leftLine.key ||
                              (!activeComposer.endLine &&
                                activeComposer.side === "old" &&
                                activeComposer.line === leftLine.anchorLine)))
                          ? leftLine
                          : rightLine &&
                              (activeComposer.lineKey === rightLine.key ||
                                (!activeComposer.endLine &&
                                  activeComposer.side === "new" &&
                                  activeComposer.line === rightLine.anchorLine))
                            ? rightLine
                            : null
                        : null;

                    return (
                      <React.Fragment key={row.key}>
                        <div
                          ref={(el) => {
                            if (leftLine) {
                              if (el) lineRowElsRef.current.set(leftLine.key, el);
                              else lineRowElsRef.current.delete(leftLine.key);
                            }
                            if (rightLine) {
                              if (el) lineRowElsRef.current.set(rightLine.key, el);
                              else lineRowElsRef.current.delete(rightLine.key);
                            }
                          }}
                          className="grid grid-cols-2 border-b border-transparent"
                        >
                          <div
                            className="min-w-0 flex border-r"
                            style={{ borderColor: "var(--gato-border-subtle)" }}
                          >
                            <SplitDiffCell
                              line={leftLine}
                              cellSide="old"
                              filePath={selectedFile.path}
                              language={detectedLanguage}
                              searchQuery={searchQuery}
                              isActiveSearchMatch={leftActive}
                              isInRangeSelection={
                                leftLine
                                  ? isLineInActiveRange(
                                      leftLine,
                                      leftLine.kind === "delete" ? "old" : "new",
                                    )
                                  : false
                              }
                              onOpenComposer={handleOpenComposer}
                              onStartRangeDrag={handleStartRangeDrag}
                              onExtendRangeDrag={handleExtendRangeDrag}
                            />
                          </div>
                          <div className="min-w-0 flex">
                            <SplitDiffCell
                              line={rightLine}
                              cellSide="new"
                              filePath={selectedFile.path}
                              language={detectedLanguage}
                              searchQuery={searchQuery}
                              isActiveSearchMatch={rightActive}
                              isInRangeSelection={
                                rightLine
                                  ? isLineInActiveRange(rightLine, "new")
                                  : false
                              }
                              onOpenComposer={handleOpenComposer}
                              onStartRangeDrag={handleStartRangeDrag}
                              onExtendRangeDrag={handleExtendRangeDrag}
                            />
                          </div>
                        </div>

                        {combinedComments.length > 0 && (
                          <SavedCommentsList
                            comments={combinedComments}
                            commentRanges={commentRanges}
                            onDeleteComment={handleDeleteComment}
                          />
                        )}

                        {composerLine && composerLine.anchorLine !== null && (
                          <DiffCommentComposer
                            key={`${selectedFile.path}:${composerLine.key}:${activeComposer?.endLine ?? ""}`}
                            filePath={selectedFile.path}
                            line={activeComposer?.line ?? composerLine.anchorLine}
                            endLine={activeComposer?.endLine}
                            initialText={activeComposer?.initialText}
                            onDraftChange={handleComposerDraftChange}
                            onSave={handleSaveComment}
                            onCancel={handleCancelComposer}
                          />
                        )}
                      </React.Fragment>
                    );
                  })}
                </div>
              )}

              {!isSelectedFileCollapsed &&
                effectiveLines.length > visibleLines.length && (
                  <div
                    className="mx-4 my-3 flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2 text-xs"
                    style={{
                      borderColor: "var(--gato-border-subtle)",
                      backgroundColor: "var(--gato-surface)",
                    }}
                  >
                    <span style={{ color: "var(--gato-dimmed)" }}>
                      Showing {visibleLines.length.toLocaleString()} of{" "}
                      {effectiveLines.length.toLocaleString()} diff lines
                    </span>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() =>
                          setVisibleLineLimit((n) => n + DIFF_LINES_STEP)
                        }
                        className="liquid-glass-pill rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer"
                        style={{ color: "var(--gato-text)" }}
                      >
                        Show next {DIFF_LINES_STEP.toLocaleString()} lines
                      </button>
                      <button
                        type="button"
                        onClick={() => setVisibleLineLimit(effectiveLines.length)}
                        className="rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer hover:bg-[var(--glass-hover)]"
                        style={{ color: "var(--gato-dimmed)" }}
                      >
                        Show all
                      </button>
                    </div>
                  </div>
                )}
            </div>
          )}
        </div>
      </div>

      {/* Floating Bottom Review Queue Bar */}
      {comments.length > 0 && (
        <div className="absolute bottom-3 left-1/2 -translate-x-1/2 z-30 max-w-[92%]">
          <div
            className="liquid-glass-menu rounded-full px-3.5 py-1.5 flex items-center gap-3 shadow-lg"
            style={{ backgroundColor: "var(--gato-elevated)" }}
          >
            <span
              className="text-xs font-medium whitespace-nowrap"
              style={{ color: "var(--gato-text)" }}
            >
              <span style={{ color: "var(--gato-accent)" }}>
                {comments.length}
              </span>{" "}
              {comments.length === 1 ? "comment" : "comments"} across{" "}
              {reviewedFilesCount}{" "}
              {reviewedFilesCount === 1 ? "file" : "files"}
            </span>
            <button
              type="button"
              onClick={handleClearComments}
              className="inline-flex items-center gap-1 px-2 py-1 rounded-full text-[11px] cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
            >
              <Trash2 className="w-3 h-3" />
              <span>Clear</span>
            </button>
            <button
              type="button"
              disabled={sendingReview}
              onClick={() => void handleSendAllComments()}
              className="inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-semibold cursor-pointer transition-opacity hover:opacity-90 disabled:opacity-50"
              style={{
                backgroundColor: "var(--gato-accent)",
                color: "var(--gato-bg)",
              }}
            >
              <Send className="w-3 h-3" />
              <span>{sendingReview ? "Sending…" : "Send to Agent"}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
});

export default DiffReviewPane;
