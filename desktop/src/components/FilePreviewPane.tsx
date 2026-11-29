/**
 * Orca-inspired Workspace File Explorer & Code Preview pane.
 * Lists workspace files via `gatoIpc.listSessionFiles`, previews contents via
 * `gatoIpc.readSessionFile`, renders line-numbered syntax-tinted code (strictly
 * O(N) pure React spans), and offers 1-click `@path` / `@path:line` insertion
 * directly into the active agent!
 */

import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AtSign,
  Check,
  Copy,
  ExternalLink,
  FileCode2,
  FolderOpen,
  FolderTree,
  PanelLeftClose,
  PanelLeftOpen,
  RefreshCw,
  Search,
} from "lucide-react";
import {
  gatoIpc,
  type GatoSession,
  type SessionFileContentResponse,
  type ThemePalette,
} from "../lib/ipc";
import { detectMediaKind, type LocalMediaInfo } from "../lib/mediaUrl";
import type { NotifyFn } from "../lib/uiTypes";
import { getSessionViewState, updateSessionViewState } from "../lib/workspaceState";
import { InlineMediaCard } from "./InlineMediaCard";

export interface FilePreviewPaneProps {
  session: GatoSession;
  theme: ThemePalette;
  selectedFilePath: string | null;
  compact?: boolean;
  onSelectFile: (path: string | null) => void;
  onInsertPathToAgent: (mention: string) => void;
  onNotify: NotifyFn;
  /** Optional local media resolver override (primarily for tests). */
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
}

export const INITIAL_PREVIEW_LINES = 1500;
const PREVIEW_LINES_STEP = 1500;

const TOKEN_RE =
  /(\/\/.*$|#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b(?:const|let|var|fn|pub|struct|enum|impl|trait|match|return|if|else|for|while|loop|async|await|import|export|from|type|interface|class|def|use|mod|where|true|false|null|undefined|None|Some|Ok|Err)\b|\b\d+(?:\.\d+)?\b)/g;

const KEYWORDS = new Set([
  "const",
  "let",
  "var",
  "fn",
  "pub",
  "struct",
  "enum",
  "impl",
  "trait",
  "match",
  "return",
  "if",
  "else",
  "for",
  "while",
  "loop",
  "async",
  "await",
  "import",
  "export",
  "from",
  "type",
  "interface",
  "class",
  "def",
  "use",
  "mod",
  "where",
  "true",
  "false",
  "null",
  "undefined",
  "None",
  "Some",
  "Ok",
  "Err",
]);

function renderSyntaxTintedLine(line: string): React.ReactNode {
  if (line.length === 0) return "\u00A0";
  if (line.length > 600) return line; // Fast path for minified lines

  const nodes: React.ReactNode[] = [];
  TOKEN_RE.lastIndex = 0;
  let lastIdx = 0;
  let match: RegExpExecArray | null = TOKEN_RE.exec(line);
  let keyIdx = 0;

  while (match !== null) {
    if (match.index > lastIdx) {
      nodes.push(line.slice(lastIdx, match.index));
    }
    const token = match[0];
    let color: string | undefined;
    if (token.startsWith("//") || token.startsWith("#")) {
      color = "var(--gato-dimmed)";
    } else if (
      token.startsWith('"') ||
      token.startsWith("'") ||
      token.startsWith("`")
    ) {
      color = "var(--gato-running)";
    } else if (KEYWORDS.has(token)) {
      color = "var(--gato-group)";
    } else if (/^\d/.test(token)) {
      color = "var(--gato-waiting)";
    }

    if (color) {
      nodes.push(
        <span key={keyIdx} style={{ color }}>
          {token}
        </span>
      );
      keyIdx += 1;
    } else {
      nodes.push(token);
    }

    lastIdx = match.index + token.length;
    if (token.length === 0) {
      TOKEN_RE.lastIndex += 1;
    }
    match = TOKEN_RE.exec(line);
  }

  if (lastIdx < line.length) {
    nodes.push(line.slice(lastIdx));
  }
  return nodes;
}

function extensionDotColor(path: string): string {
  const mediaKind = detectMediaKind(path);
  if (mediaKind === "image") return "var(--gato-fresh-idle)";
  if (mediaKind === "pdf") return "var(--gato-error)";
  if (mediaKind === "video") return "var(--gato-branch)";
  const lower = path.toLowerCase();
  if (lower.endsWith(".rs")) return "var(--gato-unread)";
  if (lower.endsWith(".ts") || lower.endsWith(".tsx")) return "var(--gato-accent)";
  if (lower.endsWith(".js") || lower.endsWith(".jsx")) return "var(--gato-waiting)";
  if (lower.endsWith(".py")) return "var(--gato-running)";
  if (lower.endsWith(".json") || lower.endsWith(".toml") || lower.endsWith(".yaml") || lower.endsWith(".yml")) {
    return "var(--gato-group)";
  }
  if (lower.endsWith(".css") || lower.endsWith(".scss") || lower.endsWith(".html")) {
    return "var(--gato-diff-header)";
  }
  if (lower.endsWith(".md")) return "var(--gato-text)";
  return "var(--gato-dimmed)";
}

function splitPath(path: string): { name: string; dir: string } {
  const idx = path.lastIndexOf("/");
  if (idx < 0) return { name: path, dir: "" };
  return { name: path.slice(idx + 1), dir: path.slice(0, idx) };
}

function joinWorkspacePath(root: string, rel: string): string {
  if (!root) return rel;
  if (
    rel.startsWith("/") ||
    rel === "~" ||
    rel.startsWith("~/") ||
    /^[A-Za-z]:[\\/]/.test(rel)
  ) {
    return rel;
  }
  return `${root.replace(/\/+$/, "")}/${rel.replace(/^\/+/, "")}`;
}

interface CodePreviewSurfaceProps {
  selectedFilePath: string;
  fileData: SessionFileContentResponse | null;
  visibleLineLimit: number;
  onShowMore: () => void;
  onShowAll: (totalLines: number) => void;
  onInsertPathToAgent: (mention: string) => void;
}

/**
 * Memoized code surface: slices lines BEFORE regex syntax tinting and stays
 * completely isolated from file-tree filter & copy-button re-renders.
 */
const CodePreviewSurface = memo(function CodePreviewSurface({
  selectedFilePath,
  fileData,
  visibleLineLimit,
  onShowMore,
  onShowAll,
  onInsertPathToAgent,
}: CodePreviewSurfaceProps) {
  const contentLines = useMemo(() => {
    if (!fileData || fileData.is_binary) return [];
    return fileData.content.split("\n");
  }, [fileData]);

  const visibleRawLines = useMemo(
    () => contentLines.slice(0, visibleLineLimit),
    [contentLines, visibleLineLimit]
  );

  const renderedLines = useMemo(
    () => visibleRawLines.map((line) => renderSyntaxTintedLine(line)),
    [visibleRawLines]
  );

  return (
    <div>
      {fileData?.truncated && (
        <div
          className="px-3 py-1 text-[11px] border-b"
          style={{
            backgroundColor: "rgb(var(--gato-waiting-rgb) / 0.1)",
            borderColor: "rgb(var(--gato-waiting-rgb) / 0.2)",
            color: "var(--gato-waiting)",
          }}
        >
          File truncated for fast preview.
        </div>
      )}

      <div className="py-2 font-mono text-[12px] leading-[1.6]">
        {renderedLines.map((nodes, idx) => {
          const lineNum = idx + 1;
          return (
            <div
              key={lineNum}
              className="group flex items-stretch hover:bg-[var(--glass-hover)]"
            >
              <button
                type="button"
                onClick={() =>
                  onInsertPathToAgent(`@${selectedFilePath}:${lineNum} `)
                }
                title={`Insert @${selectedFilePath}:${lineNum} into agent`}
                className="w-12 shrink-0 pr-3 text-right select-none tabular-nums cursor-pointer opacity-45 group-hover:opacity-100"
                style={{ color: "var(--gato-dimmed)" }}
              >
                {lineNum}
              </button>
              <pre
                className="flex-1 min-w-0 pr-4 whitespace-pre"
                style={{ color: "var(--gato-text)" }}
              >
                {nodes}
              </pre>
            </div>
          );
        })}
      </div>

      {contentLines.length > renderedLines.length && (
        <div
          className="mx-4 mb-4 flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2 text-xs"
          style={{
            borderColor: "rgb(var(--gato-border-rgb) / 0.28)",
            backgroundColor: "rgb(var(--gato-surface-rgb) / 0.45)",
          }}
        >
          <span style={{ color: "var(--gato-dimmed)" }}>
            Showing {renderedLines.length.toLocaleString()} of{" "}
            {contentLines.length.toLocaleString()} lines
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onShowMore}
              className="liquid-glass-pill rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer"
              style={{ color: "var(--gato-text)" }}
            >
              Show next {PREVIEW_LINES_STEP.toLocaleString()} lines
            </button>
            <button
              type="button"
              onClick={() => onShowAll(contentLines.length)}
              className="rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
            >
              Show all
            </button>
          </div>
        </div>
      )}
    </div>
  );
});

export const FilePreviewPane: React.FC<FilePreviewPaneProps> = memo(({
  session,
  selectedFilePath,
  compact = false,
  onSelectFile,
  onInsertPathToAgent,
  onNotify,
  resolveMedia,
}) => {
  const initialViewRef = useRef<ReturnType<typeof getSessionViewState> | null>(null);
  if (initialViewRef.current === null) {
    initialViewRef.current = getSessionViewState(session.id);
  }
  const initialView = initialViewRef.current;

  const [files, setFiles] = useState<string[]>([]);
  const [truncatedList, setTruncatedList] = useState(false);
  const [loadingList, setLoadingList] = useState(false);
  const [listError, setListError] = useState<string | null>(null);

  const [filter, setFilter] = useState<string>(() => initialView.fileFilter);
  const [showTree, setShowTree] = useState<boolean>(
    () => initialView.fileShowTree ?? (!compact || !selectedFilePath)
  );

  const [fileData, setFileData] = useState<SessionFileContentResponse | null>(null);
  const [loadingFile, setLoadingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [visibleLineLimit, setVisibleLineLimit] = useState(INITIAL_PREVIEW_LINES);

  const mountedRef = useRef(true);
  const sessionIdRef = useRef(session.id);
  sessionIdRef.current = session.id;
  const prevSessionIdRef = useRef(session.id);
  const compactRef = useRef(compact);
  compactRef.current = compact;
  const selectedFilePathRef = useRef<string | null>(selectedFilePath);
  selectedFilePathRef.current = selectedFilePath;
  const prevSelectedFileRef = useRef<{ sessionId: string; path: string | null }>({
    sessionId: session.id,
    path: selectedFilePath,
  });
  const hasExplicitShowTreeRef = useRef<boolean>(initialView.fileShowTree !== null);
  const fileTreeScrollRef = useRef<HTMLDivElement | null>(null);
  const fileContentScrollRef = useRef<HTMLDivElement | null>(null);
  const pendingTreeScrollRestoreRef = useRef<number | null>(
    initialView.fileTreeScrollTop > 0 ? initialView.fileTreeScrollTop : null
  );
  const pendingFileScrollRestoreRef = useRef<number | null>(
    initialView.fileScrollTop > 0 ? initialView.fileScrollTop : null
  );
  const restoringTreeScrollRef = useRef(false);
  const restoringFileScrollRef = useRef(false);
  const filesReqSeqRef = useRef(0);
  const copiedTimerRef = useRef<number | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      filesReqSeqRef.current += 1;
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = null;
      }
    };
  }, []);

  const loadFiles = useCallback(async () => {
    const reqSeq = ++filesReqSeqRef.current;
    if (session.ssh_host) return;
    setLoadingList(true);
    setListError(null);
    try {
      const resp = await gatoIpc.listSessionFiles(session.id);
      if (!mountedRef.current || reqSeq !== filesReqSeqRef.current) return;
      setFiles(resp.files);
      setTruncatedList(resp.truncated);
    } catch (err) {
      if (!mountedRef.current || reqSeq !== filesReqSeqRef.current) return;
      setListError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current && reqSeq === filesReqSeqRef.current) {
        setLoadingList(false);
      }
    }
  }, [session.id, session.ssh_host]);

  // Hydrate per-session file filter, tree visibility, and scroll bookmarks on session switch
  useEffect(() => {
    if (prevSessionIdRef.current === session.id) return;
    prevSessionIdRef.current = session.id;
    const saved = getSessionViewState(session.id);
    hasExplicitShowTreeRef.current = saved.fileShowTree !== null;
    setFilter(saved.fileFilter);
    setShowTree(
      saved.fileShowTree ?? (!compactRef.current || !selectedFilePathRef.current)
    );
    pendingTreeScrollRestoreRef.current =
      saved.fileTreeScrollTop > 0 ? saved.fileTreeScrollTop : null;
    pendingFileScrollRestoreRef.current =
      saved.fileScrollTop > 0 ? saved.fileScrollTop : null;
    prevSelectedFileRef.current = {
      sessionId: session.id,
      path: selectedFilePathRef.current,
    };
    setFiles([]);
    setFileData(null);
    setFileError(null);
    setVisibleLineLimit(INITIAL_PREVIEW_LINES);
  }, [session.id]);

  useEffect(() => {
    void loadFiles();
  }, [loadFiles]);

  // Reset progressive line window (and saved file scroll offset when picking a new file in the same session)
  useEffect(() => {
    const prev = prevSelectedFileRef.current;
    const changedFileInSameSession =
      prev.sessionId === session.id && prev.path !== selectedFilePath;
    prevSelectedFileRef.current = {
      sessionId: session.id,
      path: selectedFilePath,
    };
    setVisibleLineLimit(INITIAL_PREVIEW_LINES);
    if (changedFileInSameSession) {
      pendingFileScrollRestoreRef.current = 0;
      updateSessionViewState(session.id, { fileScrollTop: 0 });
    }
  }, [session.id, selectedFilePath]);

  // If a file is selected via Cmd+P while compact, prioritize showing code (unless user explicitly persisted tree visibility)
  useEffect(() => {
    if (compact && selectedFilePath && !hasExplicitShowTreeRef.current) {
      setShowTree(false);
    }
  }, [compact, selectedFilePath]);

  const selectedMediaKind = useMemo(
    () => (selectedFilePath ? detectMediaKind(selectedFilePath) : null),
    [selectedFilePath]
  );

  // Restore saved file-tree scroll position after workspace files finish loading
  useEffect(() => {
    if (!showTree || loadingList || files.length === 0) return;
    const targetTop = pendingTreeScrollRestoreRef.current;
    if (targetTop === null) return;
    pendingTreeScrollRestoreRef.current = null;
    restoringTreeScrollRef.current = true;
    let innerRaf: number | null = null;
    const outerRaf = window.requestAnimationFrame(() => {
      const el = fileTreeScrollRef.current;
      if (el) {
        el.scrollTop = targetTop;
      }
      innerRaf = window.requestAnimationFrame(() => {
        innerRaf = null;
        restoringTreeScrollRef.current = false;
      });
    });
    return () => {
      window.cancelAnimationFrame(outerRaf);
      if (innerRaf !== null) {
        window.cancelAnimationFrame(innerRaf);
      }
      restoringTreeScrollRef.current = false;
    };
  }, [showTree, loadingList, files.length, session.id]);

  // Restore saved code/media preview scroll position after selected file renders
  useEffect(() => {
    const contentReady =
      selectedMediaKind !== null || (!loadingFile && fileData !== null);
    if (!selectedFilePath || !contentReady) return;
    const targetTop = pendingFileScrollRestoreRef.current;
    if (targetTop === null) return;
    pendingFileScrollRestoreRef.current = null;
    restoringFileScrollRef.current = true;
    let innerRaf: number | null = null;
    const outerRaf = window.requestAnimationFrame(() => {
      const el = fileContentScrollRef.current;
      if (el) {
        el.scrollTop = targetTop;
      }
      innerRaf = window.requestAnimationFrame(() => {
        innerRaf = null;
        restoringFileScrollRef.current = false;
      });
    });
    return () => {
      window.cancelAnimationFrame(outerRaf);
      if (innerRaf !== null) {
        window.cancelAnimationFrame(innerRaf);
      }
      restoringFileScrollRef.current = false;
    };
  }, [session.id, selectedFilePath, selectedMediaKind, loadingFile, fileData]);

  const handleToggleTree = useCallback(() => {
    const next = !showTree;
    hasExplicitShowTreeRef.current = true;
    setShowTree(next);
    updateSessionViewState(sessionIdRef.current, { fileShowTree: next });
    if (next) {
      const savedTreeTop = getSessionViewState(sessionIdRef.current).fileTreeScrollTop;
      if (savedTreeTop > 0) {
        pendingTreeScrollRestoreRef.current = savedTreeTop;
      }
    }
  }, [showTree]);

  const handleFilterChange = useCallback((next: string) => {
    setFilter(next);
    updateSessionViewState(sessionIdRef.current, { fileFilter: next });
  }, []);

  const handleTreeScroll = useCallback(() => {
    if (restoringTreeScrollRef.current) return;
    const el = fileTreeScrollRef.current;
    if (!el) return;
    updateSessionViewState(sessionIdRef.current, {
      fileTreeScrollTop: Math.max(0, Math.round(el.scrollTop)),
    });
  }, []);

  const handleFileContentScroll = useCallback(() => {
    if (restoringFileScrollRef.current) return;
    const el = fileContentScrollRef.current;
    if (!el) return;
    updateSessionViewState(sessionIdRef.current, {
      fileScrollTop: Math.max(0, Math.round(el.scrollTop)),
    });
  }, []);

  useEffect(() => {
    if (!selectedFilePath || session.ssh_host || selectedMediaKind !== null) {
      setFileData(null);
      setFileError(null);
      setLoadingFile(false);
      return;
    }
    let cancelled = false;
    setLoadingFile(true);
    setFileError(null);

    gatoIpc
      .readSessionFile(session.id, selectedFilePath)
      .then((res) => {
        if (!cancelled) setFileData(res);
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
  }, [session.id, session.ssh_host, selectedFilePath, selectedMediaKind]);

  const filteredFiles = useMemo(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return files.slice(0, 300);
    const terms = q.split(/\s+/).filter(Boolean);
    const out: string[] = [];
    for (let i = 0; i < files.length; i += 1) {
      const candidate = files[i];
      const lower = candidate.toLowerCase();
      let ok = true;
      for (let t = 0; t < terms.length; t += 1) {
        if (!lower.includes(terms[t])) {
          ok = false;
          break;
        }
      }
      if (ok) {
        out.push(candidate);
        if (out.length >= 250) break;
      }
    }
    return out;
  }, [files, filter]);

  const handleShowMoreLines = useCallback(() => {
    setVisibleLineLimit((n) => n + PREVIEW_LINES_STEP);
  }, []);

  const handleShowAllLines = useCallback((total: number) => {
    setVisibleLineLimit(total);
  }, []);

  const handleCopyPath = useCallback(async () => {
    if (!selectedFilePath) return;
    try {
      await navigator.clipboard.writeText(selectedFilePath);
      if (!mountedRef.current) return;
      setCopied(true);
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
      }
      copiedTimerRef.current = window.setTimeout(() => {
        copiedTimerRef.current = null;
        if (mountedRef.current) setCopied(false);
      }, 1200);
    } catch {
      onNotify("Could not copy path to clipboard", "error");
    }
  }, [selectedFilePath, onNotify]);

  const handleOpenInEditor = useCallback(async () => {
    if (!selectedFilePath) return;
    const full = joinWorkspacePath(session.project_path, selectedFilePath);
    try {
      await gatoIpc.openExternal(full, "cursor");
    } catch {
      try {
        await gatoIpc.openExternal(full, "vscode");
      } catch (err) {
        onNotify(
          `Could not open editor: ${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      }
    }
  }, [selectedFilePath, session.project_path, onNotify]);

  const handleOpenMediaExternally = useCallback(
    (path: string) => {
      const full = joinWorkspacePath(session.project_path, path);
      void gatoIpc.openExternal(full, "default").catch((err) => {
        onNotify(
          `Could not open media in default app: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool
        );
      });
    },
    [session.project_path, session.tool, onNotify]
  );

  const handleRevealSelectedInFinder = useCallback(() => {
    if (!selectedFilePath) return;
    const full = joinWorkspacePath(session.project_path, selectedFilePath);
    void gatoIpc.openExternal(full, "finder").catch((err) => {
      onNotify(
        `Could not reveal file in Finder: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool
      );
    });
  }, [selectedFilePath, session.project_path, session.tool, onNotify]);

  const handleMediaNotify = useCallback(
    (message: string, tone?: "info" | "success" | "error") => {
      onNotify(message, tone, session.tool);
    },
    [onNotify, session.tool]
  );

  if (session.ssh_host) {
    return (
      <div
        className="flex-1 flex flex-col items-center justify-center p-8 text-center gap-2"
        style={{ backgroundColor: "var(--gato-bg)" }}
      >
        <FolderTree className="w-7 h-7" style={{ color: "var(--gato-dimmed)" }} />
        <p className="text-sm font-medium" style={{ color: "var(--gato-text)" }}>
          Local File Explorer is unavailable for Remote SSH sessions
        </p>
        <p className="text-xs max-w-sm" style={{ color: "var(--gato-dimmed)" }}>
          Browse files directly in your SSH session on{" "}
          <span className="font-mono">{session.ssh_host}</span>.
        </p>
      </div>
    );
  }

  return (
    <div
      className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Top File Preview Toolbar */}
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
            onClick={handleToggleTree}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title={showTree ? "Hide file list" : "Show file list"}
            style={{ color: "var(--gato-dimmed)" }}
          >
            {showTree ? (
              <PanelLeftClose className="w-3.5 h-3.5" />
            ) : (
              <PanelLeftOpen className="w-3.5 h-3.5" />
            )}
          </button>

          {selectedFilePath ? (
            <span className="font-mono truncate" style={{ color: "var(--gato-text)" }}>
              {selectedFilePath}
            </span>
          ) : (
            <span style={{ color: "var(--gato-dimmed)" }}>
              Workspace Files ({files.length}
              {truncatedList ? "+" : ""})
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          {selectedFilePath && (
            <>
              <button
                type="button"
                onClick={() => onInsertPathToAgent(`@${selectedFilePath} `)}
                className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2.5 py-0.5 text-[11px] font-medium cursor-pointer transition-opacity hover:opacity-90"
                style={{
                  backgroundColor: "rgb(var(--gato-accent-rgb) / 0.2)",
                  borderColor: "rgb(var(--gato-accent-rgb) / 0.45)",
                  color: "var(--gato-text)",
                }}
                title="Insert @path into active agent"
              >
                <AtSign className="w-3 h-3" style={{ color: "var(--gato-accent)" }} />
                <span>Insert @path</span>
              </button>

              <button
                type="button"
                onClick={() => void handleCopyPath()}
                className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                title="Copy relative path"
                style={{ color: "var(--gato-dimmed)" }}
              >
                {copied ? (
                  <Check className="w-3.5 h-3.5" style={{ color: "var(--gato-running)" }} />
                ) : (
                  <Copy className="w-3.5 h-3.5" />
                )}
              </button>

              {selectedMediaKind !== null ? (
                <>
                  <button
                    type="button"
                    onClick={() => handleOpenMediaExternally(selectedFilePath)}
                    className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px] font-medium cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                    title="Open in Preview / Default App"
                    aria-label="Open in Default App"
                    style={{ color: "var(--gato-text)" }}
                  >
                    <ExternalLink className="w-3 h-3" />
                    <span className="hidden sm:inline">Open in Default App</span>
                  </button>
                  <button
                    type="button"
                    onClick={handleRevealSelectedInFinder}
                    className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                    title="Reveal in Finder"
                    aria-label="Reveal in Finder"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    <FolderOpen className="w-3.5 h-3.5" />
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  onClick={() => void handleOpenInEditor()}
                  className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                  title="Open file in external editor"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <ExternalLink className="w-3.5 h-3.5" />
                </button>
              )}
            </>
          )}

          <button
            type="button"
            onClick={() => void loadFiles()}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title="Refresh workspace files"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingList ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      {/* Main Content */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {showTree && (
          <div
            className="w-60 shrink-0 border-r flex flex-col overflow-hidden"
            style={{
              borderColor: "rgb(var(--gato-border-rgb) / 0.22)",
              backgroundColor: "rgb(var(--gato-surface-rgb) / 0.24)",
            }}
          >
            <div
              className="p-2 border-b"
              style={{ borderColor: "rgb(var(--gato-border-rgb) / 0.18)" }}
            >
              <div
                className="flex items-center gap-1.5 px-2 py-1 rounded-lg border"
                style={{
                  backgroundColor: "rgb(var(--gato-bg-rgb) / 0.65)",
                  borderColor: "rgb(var(--gato-border-rgb) / 0.28)",
                }}
              >
                <Search className="w-3 h-3 shrink-0" style={{ color: "var(--gato-dimmed)" }} />
                <input
                  type="text"
                  value={filter}
                  onChange={(e) => handleFilterChange(e.target.value)}
                  placeholder="Filter files…"
                  className="w-full bg-transparent text-xs outline-none"
                  style={{ color: "var(--gato-text)" }}
                />
              </div>
            </div>

            <div
              ref={fileTreeScrollRef}
              onScroll={handleTreeScroll}
              data-testid="file-preview-tree-scroll"
              className="flex-1 overflow-y-auto p-1.5 flex flex-col gap-0.5"
            >
              {listError ? (
                <div className="p-2 text-xs" style={{ color: "var(--gato-error)" }}>
                  {listError}
                </div>
              ) : filteredFiles.length === 0 ? (
                <div className="p-3 text-xs text-center" style={{ color: "var(--gato-dimmed)" }}>
                  {loadingList ? "Indexing workspace…" : "No matching files"}
                </div>
              ) : (
                filteredFiles.map((path) => {
                  const selected = path === selectedFilePath;
                  const { name, dir } = splitPath(path);
                  return (
                    <button
                      key={path}
                      type="button"
                      onClick={() => onSelectFile(path)}
                      className="w-full text-left px-2 py-1 rounded-lg flex items-center gap-2 cursor-pointer transition-colors"
                      style={{
                        backgroundColor: selected
                          ? "rgb(var(--gato-accent-rgb) / 0.16)"
                          : "transparent",
                      }}
                    >
                      <span
                        className="w-1.5 h-1.5 rounded-full shrink-0"
                        style={{ backgroundColor: extensionDotColor(path) }}
                      />
                      <div className="min-w-0 flex-1">
                        <div
                          className="text-xs truncate"
                          style={{
                            color: selected ? "var(--gato-accent)" : "var(--gato-text)",
                          }}
                        >
                          {name}
                        </div>
                        {dir && (
                          <div
                            className="text-[10px] font-mono truncate"
                            style={{ color: "var(--gato-dimmed)" }}
                          >
                            {dir}
                          </div>
                        )}
                      </div>
                    </button>
                  );
                })
              )}
            </div>
          </div>
        )}

        {/* Code / Rich Media Preview Surface */}
        <div
          ref={fileContentScrollRef}
          onScroll={handleFileContentScroll}
          data-testid="file-preview-content-scroll"
          className="flex-1 min-w-0 overflow-auto"
        >
          {!selectedFilePath ? (
            <div className="h-full flex flex-col items-center justify-center p-8 text-center gap-2">
              <FileCode2 className="w-7 h-7" style={{ color: "var(--gato-dimmed)" }} />
              <p className="text-sm font-medium" style={{ color: "var(--gato-text)" }}>
                Select a file to preview
              </p>
              <p className="text-xs max-w-xs" style={{ color: "var(--gato-dimmed)" }}>
                Use <span className="font-mono">⌘P</span> for instant fuzzy open, or click any
                line number to insert <span className="font-mono">@path:line</span> into your
                agent.
              </p>
            </div>
          ) : selectedMediaKind !== null ? (
            <div
              data-testid="file-preview-media"
              className="mx-auto max-w-4xl p-4 sm:p-6"
            >
              <InlineMediaCard
                src={selectedFilePath}
                kind={selectedMediaKind}
                sessionRoot={session.project_path}
                artifactDir={session.artifact_dir || undefined}
                onOpenFile={handleOpenMediaExternally}
                onNotify={handleMediaNotify}
                resolveMedia={resolveMedia}
              />
            </div>
          ) : loadingFile ? (
            <div className="p-6 flex items-center gap-2 text-xs" style={{ color: "var(--gato-dimmed)" }}>
              <RefreshCw className="w-3.5 h-3.5 animate-spin" />
              <span>Loading {selectedFilePath}…</span>
            </div>
          ) : fileError ? (
            <div className="p-6 text-xs" style={{ color: "var(--gato-error)" }}>
              {fileError}
            </div>
          ) : fileData?.is_binary ? (
            <div className="p-6 text-xs" style={{ color: "var(--gato-dimmed)" }}>
              Binary file cannot be rendered as text.
            </div>
          ) : (
            <CodePreviewSurface
              selectedFilePath={selectedFilePath}
              fileData={fileData}
              visibleLineLimit={visibleLineLimit}
              onShowMore={handleShowMoreLines}
              onShowAll={handleShowAllLines}
              onInsertPathToAgent={onInsertPathToAgent}
            />
          )}
        </div>
      </div>
    </div>
  );
});

export default FilePreviewPane;
