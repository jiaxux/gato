/**
 * Orca-inspired Diff Review Pane with line-level click-to-comment annotations
 * that batch across files and inject clean `path:line` review feedback directly
 * into the running agent via `gatoIpc.sendSessionInput`.
 */

import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  FileCode2,
  GitBranch,
  MessageSquarePlus,
  PanelLeftClose,
  PanelLeftOpen,
  RefreshCw,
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
import type { NotifyFn } from "../lib/uiTypes";
import {
  getSessionViewState,
  updateSessionViewState,
  type PersistedDiffComment,
} from "../lib/workspaceState";

export interface DiffReviewPaneProps {
  session: GatoSession;
  theme: ThemePalette;
  /** Compact mode when mounted inside the right-hand split pane. */
  compact?: boolean;
  onNotify: NotifyFn;
  onSentToAgent?: () => void;
}

interface ParsedDiffLine {
  key: string;
  kind: "hunk" | "add" | "delete" | "context" | "meta";
  text: string;
  oldLine: number | null;
  newLine: number | null;
  /** Preferred anchor line number used when commenting on this line. */
  anchorLine: number | null;
}

type DiffReviewComment = PersistedDiffComment;

interface BranchEntry {
  name: string;
  is_current?: boolean;
  remote_only?: boolean;
}

export const INITIAL_DIFF_LINES = 1500;
const DIFF_LINES_STEP = 1500;

export function parseUnifiedPatch(patch: string, fallbackNewContent?: string): ParsedDiffLine[] {
  const lines: ParsedDiffLine[] = [];
  const trimmed = patch.trim();

  if (!trimmed) {
    if (fallbackNewContent && fallbackNewContent.length > 0) {
      const rawLines = fallbackNewContent.split("\n");
      for (let i = 0; i < rawLines.length; i += 1) {
        lines.push({
          key: `new-${i + 1}`,
          kind: "add",
          text: rawLines[i],
          oldLine: null,
          newLine: i + 1,
          anchorLine: i + 1,
        });
      }
    }
    return lines;
  }

  const rawLines = patch.split("\n");
  let oldLine = 0;
  let newLine = 0;
  let inHunk = false;

  for (let i = 0; i < rawLines.length; i += 1) {
    const raw = rawLines[i];
    if (raw.startsWith("@@")) {
      const match = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
      if (match) {
        oldLine = Number.parseInt(match[1], 10);
        newLine = Number.parseInt(match[2], 10);
      }
      inHunk = true;
      lines.push({
        key: `hunk-${i}`,
        kind: "hunk",
        text: raw,
        oldLine: null,
        newLine: null,
        anchorLine: null,
      });
      continue;
    }

    if (!inHunk) {
      // Skip verbose git headers (`diff --git`, `index`, `---`, `+++`)
      continue;
    }

    if (raw.startsWith("+")) {
      const lineNum = newLine;
      newLine += 1;
      lines.push({
        key: `add-${i}-${lineNum}`,
        kind: "add",
        text: raw.slice(1),
        oldLine: null,
        newLine: lineNum,
        anchorLine: lineNum,
      });
    } else if (raw.startsWith("-")) {
      const lineNum = oldLine;
      oldLine += 1;
      lines.push({
        key: `del-${i}-${lineNum}`,
        kind: "delete",
        text: raw.slice(1),
        oldLine: lineNum,
        newLine: null,
        anchorLine: lineNum,
      });
    } else if (raw.startsWith("\\")) {
      lines.push({
        key: `meta-${i}`,
        kind: "meta",
        text: raw,
        oldLine: null,
        newLine: null,
        anchorLine: null,
      });
    } else {
      const oLine = oldLine;
      const nLine = newLine;
      oldLine += 1;
      newLine += 1;
      lines.push({
        key: `ctx-${i}-${nLine}`,
        kind: "context",
        text: raw.startsWith(" ") ? raw.slice(1) : raw,
        oldLine: oLine,
        newLine: nLine,
        anchorLine: nLine,
      });
    }
  }

  return lines;
}

function normalizeBranches(raw: unknown): BranchEntry[] {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === "object" && "branches" in raw && Array.isArray((raw as { branches: unknown }).branches)
      ? (raw as { branches: unknown[] }).branches
      : [];

  const result: BranchEntry[] = [];
  for (const item of list) {
    if (typeof item === "string") {
      result.push({ name: item });
    } else if (item && typeof item === "object" && "name" in item) {
      const obj = item as { name: unknown; is_current?: unknown; remote_only?: unknown };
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

/** Isolated inline review composer so typing never re-renders the diff list. */
const DiffCommentComposer = memo(function DiffCommentComposer({
  filePath,
  line,
  initialText = "",
  onDraftChange,
  onSave,
  onCancel,
}: {
  filePath: string;
  line: number;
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

  return (
    <div
      className="mx-10 my-2 liquid-glass-menu rounded-xl p-3 font-sans"
      style={{
        borderColor: "rgb(var(--gato-accent-rgb) / 0.48)",
      }}
    >
      <div className="flex items-center justify-between mb-1.5">
        <span
          className="text-[11px] font-mono font-medium"
          style={{ color: "var(--gato-accent)" }}
        >
          Comment on {filePath}:{line}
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
          backgroundColor: "rgb(var(--gato-bg-rgb) / 0.72)",
          borderColor: "rgb(var(--gato-border-rgb) / 0.35)",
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

interface DiffLineRowProps {
  line: ParsedDiffLine;
  filePath: string;
  anchoredComments: DiffReviewComment[] | undefined;
  isComposerOpen: boolean;
  composerInitialText?: string;
  onComposerDraftChange: (text: string) => void;
  onOpenComposer: (line: ParsedDiffLine, side: "new" | "old") => void;
  onDeleteComment: (id: string) => void;
  onSaveComment: (body: string) => void;
  onCancelComposer: () => void;
}

const DiffLineRow = memo(function DiffLineRow({
  line,
  filePath,
  anchoredComments,
  isComposerOpen,
  composerInitialText,
  onComposerDraftChange,
  onOpenComposer,
  onDeleteComment,
  onSaveComment,
  onCancelComposer,
}: DiffLineRowProps) {
  const isHunk = line.kind === "hunk";
  const isAdd = line.kind === "add";
  const isDel = line.kind === "delete";
  const side: "new" | "old" = isDel ? "old" : "new";
  const canComment = line.anchorLine !== null && !isHunk && line.kind !== "meta";

  const rowBg = isHunk
    ? "rgb(var(--gato-accent-rgb) / 0.1)"
    : isAdd
      ? "rgb(var(--gato-running-rgb) / 0.12)"
      : isDel
        ? "rgb(var(--gato-error-rgb) / 0.13)"
        : undefined;
  const leftBorderColor = isAdd
    ? "var(--gato-diff-add)"
    : isDel
      ? "var(--gato-diff-delete)"
      : "transparent";

  return (
    <>
      <div
        className="group flex items-stretch border-l-2 transition-colors hover:bg-[var(--glass-hover)]"
        style={{
          backgroundColor: rowBg,
          borderLeftColor: leftBorderColor,
        }}
      >
        {/* Click-to-comment `+` gutter button */}
        <div className="w-7 shrink-0 flex items-center justify-center select-none">
          {canComment && (
            <button
              type="button"
              onClick={() => onOpenComposer(line, side)}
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

        {/* Old / New line numbers */}
        <div
          className="w-10 shrink-0 pr-2 text-right select-none tabular-nums opacity-55"
          style={{ color: "var(--gato-dimmed)" }}
        >
          {line.oldLine ?? ""}
        </div>
        <div
          className="w-10 shrink-0 pr-2 text-right select-none tabular-nums opacity-55 border-r"
          style={{
            color: "var(--gato-dimmed)",
            borderColor: "rgb(var(--gato-border-rgb) / 0.16)",
          }}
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
          {isHunk ? line.text.replace(/^@@/, "") : line.text}
        </pre>
      </div>

      {/* Saved inline comments for this line */}
      {anchoredComments?.map((c) => (
        <div
          key={c.id}
          className="mx-10 my-1.5 rounded-xl px-3 py-2 border flex items-start justify-between gap-2 font-sans text-xs"
          style={{
            backgroundColor: "rgb(var(--gato-surface-rgb) / 0.85)",
            borderColor: "rgb(var(--gato-accent-rgb) / 0.38)",
          }}
        >
          <div className="min-w-0">
            <div
              className="text-[10px] font-mono mb-0.5"
              style={{ color: "var(--gato-accent)" }}
            >
              {c.filePath}:{c.line}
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
      ))}

      {/* Active inline Liquid Glass comment composer */}
      {isComposerOpen && line.anchorLine !== null && (
        <DiffCommentComposer
          key={`${filePath}:${line.key}`}
          filePath={filePath}
          line={line.anchorLine}
          initialText={composerInitialText}
          onDraftChange={onComposerDraftChange}
          onSave={onSaveComment}
          onCancel={onCancelComposer}
        />
      )}
    </>
  );
});

export const DiffReviewPane: React.FC<DiffReviewPaneProps> = memo(({
  session,
  compact = false,
  onNotify,
  onSentToAgent,
}) => {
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
    () => initialView.diffShowFileList ?? !compact
  );
  const [branches, setBranches] = useState<BranchEntry[]>([]);
  const [branchMenuOpen, setBranchMenuOpen] = useState(false);
  const [changingBase, setChangingBase] = useState(false);

  // Orca click-to-comment review queue (persisted per session in workspaceState)
  const [comments, setComments] = useState<DiffReviewComment[]>(
    () => initialView.diffComments
  );
  const [activeComposer, setActiveComposer] = useState<{
    lineKey: string;
    filePath: string;
    line: number;
    side: "new" | "old";
    codeSnippet: string;
    initialText: string;
  } | null>(() =>
    initialView.diffComposerDraft
      ? {
          lineKey: initialView.diffComposerDraft.lineKey,
          filePath: initialView.diffComposerDraft.filePath,
          line: initialView.diffComposerDraft.line,
          side: initialView.diffComposerDraft.side,
          codeSnippet: initialView.diffComposerDraft.codeSnippet,
          initialText: initialView.diffComposerDraft.text,
        }
      : null
  );
  const [visibleLineLimit, setVisibleLineLimit] = useState(INITIAL_DIFF_LINES);
  const [sendingReview, setSendingReview] = useState(false);

  const branchMenuRef = useRef<HTMLDivElement | null>(null);
  const diffStreamRef = useRef<HTMLDivElement | null>(null);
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
  const showFileListRef = useRef<boolean>(showFileList);
  showFileListRef.current = showFileList;
  const activeComposerRef = useRef(activeComposer);
  activeComposerRef.current = activeComposer;
  const preferredFileRef = useRef<{ path: string | null; repoName: string | null }>({
    path: initialView.diffFilePath,
    repoName: initialView.diffRepoName,
  });
  const pendingScrollRestoreRef = useRef<number | null>(
    initialView.diffScrollTop > 0 ? initialView.diffScrollTop : null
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
        : null
    );
    setSelectedFile(null);
    setFileContent(null);
    setBranches([]);
    setBranchMenuOpen(false);
    setVisibleLineLimit(INITIAL_DIFF_LINES);
  }, [session.id]);

  // Reset progressive line window when switching files
  useEffect(() => {
    setVisibleLineLimit(INITIAL_DIFF_LINES);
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
      if (branchMenuRef.current && !branchMenuRef.current.contains(e.target as Node)) {
        setBranchMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [branchMenuOpen]);

  const loadDiffFiles = useCallback(async () => {
    const reqSeq = ++diffListReqSeqRef.current;
    if (session.ssh_host) return;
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
            (f) => f.path === prev.path && f.repo_name === prev.repo_name
          ) ?? null;
      }
      if (!nextSelected && pref.path) {
        nextSelected =
          resp.files.find(
            (f) =>
              f.path === pref.path &&
              (pref.repoName === null || (f.repo_name ?? null) === pref.repoName)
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
  }, [session.id, session.ssh_host]);

  useEffect(() => {
    void loadDiffFiles();
  }, [loadDiffFiles]);

  // Load selected file diff content
  useEffect(() => {
    if (!selectedFile || session.ssh_host) {
      setFileContent(null);
      return;
    }
    let cancelled = false;
    setLoadingFile(true);
    setFileError(null);

    gatoIpc
      .getDiffFile(session.id, selectedFile.path, selectedFile.repo_name ?? undefined)
      .then((content) => {
        if (!cancelled) setFileContent(content);
      })
      .catch((err) => {
        if (!cancelled) setFileError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (!cancelled) setLoadingFile(false);
      });

    return () => {
      cancelled = true;
    };
  }, [session.id, session.ssh_host, selectedFile]);

  const primaryRepo = diffResp?.per_repo_bases[0] ?? null;
  const activeBaseBranch =
    primaryRepo?.base_override || primaryRepo?.base_branch || session.base_branch || "main";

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
  }, [branchMenuOpen, branches.length, primaryRepo?.repo_path, session.project_path]);

  const handleSelectBaseBranch = useCallback(
    async (branch: string | null) => {
      setBranchMenuOpen(false);
      setChangingBase(true);
      try {
        await gatoIpc.setDiffBase(
          session.id,
          branch,
          primaryRepo?.repo_name ?? undefined
        );
        await loadDiffFiles();
        onNotify(
          branch ? `Diff base set to ${branch}` : "Diff base reset to auto",
          "info",
          session.tool
        );
      } catch (err) {
        onNotify(
          `Failed to change diff base: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool
        );
      } finally {
        setChangingBase(false);
      }
    },
    [session.id, session.tool, primaryRepo?.repo_name, loadDiffFiles, onNotify]
  );

  const parsedLines = useMemo(
    () =>
      fileContent
        ? parseUnifiedPatch(fileContent.patch, fileContent.new_content)
        : [],
    [fileContent]
  );

  const visibleLines = useMemo(
    () => parsedLines.slice(0, visibleLineLimit),
    [parsedLines, visibleLineLimit]
  );

  const selectedFileIdx = useMemo(() => {
    if (!selectedFile) return -1;
    const list = diffResp?.files ?? [];
    return list.findIndex(
      (f) => f.path === selectedFile.path && f.repo_name === selectedFile.repo_name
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
      const key = `${c.side}:${c.line}`;
      const arr = byAnchor.get(key);
      if (arr) arr.push(c);
      else byAnchor.set(key, [c]);
    }
    return byAnchor;
  }, [comments, selectedFile]);

  const handleOpenComposer = useCallback(
    (line: ParsedDiffLine, side: "new" | "old") => {
      const file = selectedFileRef.current;
      if (!file || line.anchorLine === null) return;
      const existing = activeComposerRef.current;
      if (
        existing &&
        existing.filePath === file.path &&
        existing.lineKey === line.key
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
    []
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
    const nextComment: DiffReviewComment = {
      id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
      filePath: composer.filePath,
      line: composer.line,
      side: composer.side,
      codeSnippet: composer.codeSnippet.trim().slice(0, 120),
      body,
    };
    const next = [...commentsRef.current, nextComment];
    commentsRef.current = next;
    setComments(next);
    setActiveComposer(null);
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: next, diffComposerDraft: null },
      { immediate: true }
    );
  }, []);

  const handleDeleteComment = useCallback((id: string) => {
    const next = commentsRef.current.filter((c) => c.id !== id);
    commentsRef.current = next;
    setComments(next);
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: next },
      { immediate: true }
    );
  }, []);

  const handleClearComments = useCallback(() => {
    commentsRef.current = [];
    setComments([]);
    updateSessionViewState(
      sessionIdRef.current,
      { diffComments: [] },
      { immediate: true }
    );
  }, []);

  const handleSendAllComments = useCallback(async () => {
    if (comments.length === 0 || sendingReview) return;
    setSendingReview(true);

    const lines: string[] = ["Please address these code review comments:"];
    for (const c of comments) {
      const sideTag = c.side === "old" ? " (removed line)" : "";
      lines.push(`- \`${c.filePath}:${c.line}\`${sideTag}: ${c.body}`);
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
        { immediate: true }
      );
      if (mountedRef.current && sessionIdRef.current === session.id) {
        commentsRef.current = [];
        setComments([]);
        setActiveComposer(null);
      }
      onNotify(
        `Sent ${count} review ${count === 1 ? "comment" : "comments"} to ${session.title}`,
        "success",
        session.tool
      );
      onSentToAgent?.();
    } catch (err) {
      onNotify(
        `Failed to send review to agent: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool
      );
    } finally {
      if (mountedRef.current) {
        setSendingReview(false);
      }
    }
  }, [comments, sendingReview, session.id, session.title, session.tool, onNotify, onSentToAgent]);

  if (session.ssh_host) {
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

  return (
    <div
      className="relative flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Top Diff Toolbar */}
      <div
        className="shrink-0 h-9 px-3 flex items-center justify-between gap-2 border-b text-xs"
        style={{
          borderColor: "rgb(var(--gato-border-rgb) / 0.25)",
          backgroundColor: "rgb(var(--gato-surface-rgb) / 0.45)",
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
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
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
              <span className="max-w-[120px] truncate" style={{ color: "var(--gato-branch)" }}>
                {activeBaseBranch}
              </span>
              <ChevronDown className="w-3 h-3" style={{ color: "var(--gato-dimmed)" }} />
            </button>

            {branchMenuOpen && (
              <div className="liquid-glass-menu absolute right-0 mt-1.5 w-56 max-h-64 overflow-y-auto rounded-xl p-1.5 z-40">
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
                  style={{ borderColor: "rgb(var(--gato-border-rgb) / 0.2)" }}
                />
                {branches.length === 0 ? (
                  <div className="px-2.5 py-2 text-[11px]" style={{ color: "var(--gato-dimmed)" }}>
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
                          color: selected ? "var(--gato-accent)" : "var(--gato-text)",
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
            onClick={() => void loadDiffFiles()}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title="Refresh diff"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingList ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      {/* Warning Banner */}
      {diffResp?.warning && (
        <div
          className="shrink-0 px-3 py-1.5 text-[11px] border-b"
          style={{
            backgroundColor: "rgb(var(--gato-waiting-rgb) / 0.1)",
            borderColor: "rgb(var(--gato-waiting-rgb) / 0.25)",
            color: "var(--gato-waiting)",
          }}
        >
          {diffResp.warning}
        </div>
      )}

      {/* Main Split: File Sidebar + Unified Diff Stream */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {showFileList && (
          <div
            className="w-56 shrink-0 border-r overflow-y-auto py-1.5 px-1.5 flex flex-col gap-0.5"
            style={{
              borderColor: "rgb(var(--gato-border-rgb) / 0.22)",
              backgroundColor: "rgb(var(--gato-surface-rgb) / 0.24)",
            }}
          >
            {listError ? (
              <div className="p-2.5 text-xs" style={{ color: "var(--gato-error)" }}>
                {listError}
              </div>
            ) : !loadingList && (diffResp?.files.length ?? 0) === 0 ? (
              <div className="p-3 text-xs text-center" style={{ color: "var(--gato-dimmed)" }}>
                Working tree clean
              </div>
            ) : (
              (diffResp?.files ?? []).map((f) => {
                const isSelected =
                  selectedFile?.path === f.path &&
                  selectedFile?.repo_name === f.repo_name;
                const badge = statusBadgeStyle(f.status);
                const { fileName, dir } = splitPathParts(f.path);
                const fileCommentCount = commentCountByFile.get(f.path) ?? 0;

                return (
                  <button
                    key={`${f.repo_name ?? ""}:${f.path}`}
                    type="button"
                    onClick={() => handleSelectDiffFile(f)}
                    className="w-full text-left px-2 py-1.5 rounded-lg flex items-start gap-2 cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                    style={{
                      backgroundColor: isSelected
                        ? "rgb(var(--gato-accent-rgb) / 0.16)"
                        : undefined,
                    }}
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
                          className="text-xs font-medium truncate"
                          style={{ color: "var(--gato-text)" }}
                        >
                          {fileName}
                        </span>
                        {fileCommentCount > 0 && (
                          <span
                            className="shrink-0 px-1.5 py-[2px] rounded-full text-[10px] font-mono font-semibold"
                            style={{
                              backgroundColor: "rgb(var(--gato-accent-rgb) / 0.22)",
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
                            <span style={{ color: "var(--gato-diff-add)" }}>+{f.additions}</span>
                          )}
                          {f.deletions > 0 && (
                            <span style={{ color: "var(--gato-diff-delete)" }}>-{f.deletions}</span>
                          )}
                        </span>
                      </div>
                    </div>
                  </button>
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
              <FileCode2 className="w-7 h-7" style={{ color: "var(--gato-dimmed)" }} />
              <p className="text-sm font-medium" style={{ color: "var(--gato-text)" }}>
                {loadingList ? "Scanning changes…" : "No diff changes to review"}
              </p>
              <p className="text-xs max-w-xs" style={{ color: "var(--gato-dimmed)" }}>
                Hover any diff line and click <span className="font-mono">+</span> to queue
                line-level review feedback directly for {session.title}.
              </p>
            </div>
          ) : loadingFile ? (
            <div className="p-6 flex items-center gap-2 text-xs" style={{ color: "var(--gato-dimmed)" }}>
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
              {/* File header bar */}
              <div
                className="sticky top-0 z-10 px-3 py-1.5 border-b flex items-center justify-between gap-2 text-xs font-mono"
                style={{
                  backgroundColor: "rgb(var(--gato-surface-rgb) / 0.92)",
                  borderColor: "rgb(var(--gato-border-rgb) / 0.22)",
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
                          if (selectedFileIdx >= 0 && selectedFileIdx < list.length - 1) {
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
                <span className="shrink-0 text-[11px]" style={{ color: "var(--gato-dimmed)" }}>
                  Click <span style={{ color: "var(--gato-accent)" }}>+</span> on any line to
                  comment
                </span>
              </div>

              {fileContent?.truncated && (
                <div
                  className="px-3 py-1 text-[11px] border-b"
                  style={{
                    backgroundColor: "rgb(var(--gato-waiting-rgb) / 0.1)",
                    borderColor: "rgb(var(--gato-waiting-rgb) / 0.2)",
                    color: "var(--gato-waiting)",
                  }}
                >
                  Large diff truncated for fast rendering.
                </div>
              )}

              {/* Unified diff rows (bounded progressively for large patches) */}
              <div className="font-mono text-[12.5px] leading-[1.6]">
                {visibleLines.map((line) => {
                  const side: "new" | "old" = line.kind === "delete" ? "old" : "new";
                  const lineAnchorKey =
                    line.anchorLine !== null ? `${side}:${line.anchorLine}` : null;
                  const anchoredComments = lineAnchorKey
                    ? commentsForSelectedFile.get(lineAnchorKey)
                    : undefined;
                  const isComposerOpen = Boolean(
                    activeComposer &&
                      activeComposer.filePath === selectedFile.path &&
                      (activeComposer.lineKey === line.key ||
                        (line.anchorLine !== null &&
                          activeComposer.line === line.anchorLine &&
                          activeComposer.side === side))
                  );
                  return (
                    <DiffLineRow
                      key={line.key}
                      line={line}
                      filePath={selectedFile.path}
                      anchoredComments={anchoredComments}
                      isComposerOpen={isComposerOpen}
                      composerInitialText={isComposerOpen ? activeComposer?.initialText : undefined}
                      onComposerDraftChange={handleComposerDraftChange}
                      onOpenComposer={handleOpenComposer}
                      onDeleteComment={handleDeleteComment}
                      onSaveComment={handleSaveComment}
                      onCancelComposer={handleCancelComposer}
                    />
                  );
                })}
              </div>

              {parsedLines.length > visibleLines.length && (
                <div
                  className="mx-4 my-3 flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2 text-xs"
                  style={{
                    borderColor: "rgb(var(--gato-border-rgb) / 0.28)",
                    backgroundColor: "rgb(var(--gato-surface-rgb) / 0.45)",
                  }}
                >
                  <span style={{ color: "var(--gato-dimmed)" }}>
                    Showing {visibleLines.length.toLocaleString()} of{" "}
                    {parsedLines.length.toLocaleString()} diff lines
                  </span>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => setVisibleLineLimit((n) => n + DIFF_LINES_STEP)}
                      className="liquid-glass-pill rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer"
                      style={{ color: "var(--gato-text)" }}
                    >
                      Show next {DIFF_LINES_STEP.toLocaleString()} lines
                    </button>
                    <button
                      type="button"
                      onClick={() => setVisibleLineLimit(parsedLines.length)}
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
          <div className="liquid-glass-menu rounded-full px-3.5 py-1.5 flex items-center gap-3 shadow-lg">
            <span className="text-xs font-medium whitespace-nowrap" style={{ color: "var(--gato-text)" }}>
              <span style={{ color: "var(--gato-accent)" }}>{comments.length}</span>{" "}
              {comments.length === 1 ? "comment" : "comments"} across {reviewedFilesCount}{" "}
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
