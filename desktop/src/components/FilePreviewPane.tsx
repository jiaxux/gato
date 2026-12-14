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
import {
  buildGatoMediaUrl,
  detectMediaKind,
  extractMediaFilename,
  resolveLocalMediaSafe,
  splitMediaFragment,
  subscribeMediaServerConfig,
  type LocalMediaInfo,
} from "../lib/mediaUrl";
import type { NotifyFn } from "../lib/uiTypes";
import { getSessionViewState, updateSessionViewState } from "../lib/workspaceState";
import { InlineMediaCard } from "./InlineMediaCard";
import { PdfViewer, type PdfMediaProbeInfo } from "./PdfViewer";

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

const LATEX_EXTENSIONS = new Set([".tex", ".sty", ".cls", ".bib", ".ltx"]);

const LATEX_SECTION_COMMANDS = new Set([
  "\\documentclass",
  "\\usepackage",
  "\\title",
  "\\author",
  "\\date",
  "\\maketitle",
  "\\part",
  "\\part*",
  "\\chapter",
  "\\chapter*",
  "\\section",
  "\\section*",
  "\\subsection",
  "\\subsection*",
  "\\subsubsection",
  "\\subsubsection*",
  "\\paragraph",
  "\\paragraph*",
  "\\subparagraph",
  "\\subparagraph*",
  "\\appendix",
  "\\newcommand",
  "\\renewcommand",
  "\\providecommand",
  "\\DeclareMathOperator",
  "\\newtheorem",
]);

const LATEX_REF_COMMANDS = new Set([
  "\\cite",
  "\\citep",
  "\\citet",
  "\\citeauthor",
  "\\citeyear",
  "\\autocite",
  "\\parencite",
  "\\textcite",
  "\\ref",
  "\\eqref",
  "\\pageref",
  "\\autoref",
  "\\cref",
  "\\Cref",
  "\\label",
  "\\includegraphics",
  "\\input",
  "\\include",
  "\\bibliography",
  "\\addbibresource",
]);

/** Return true for LaTeX/BibTeX source files that get dedicated LaTeX syntax tinting. */
export function isLatexFile(path: string): boolean {
  const clean = splitMediaFragment(path).path.trim().toLowerCase();
  const dot = clean.lastIndexOf(".");
  if (dot < 0) return false;
  return LATEX_EXTENSIONS.has(clean.slice(dot));
}

/** Return the sibling `.pdf` path for a `.tex` file (e.g. `paper/main.tex` -> `paper/main.pdf`). */
export function siblingPdfPathForTex(path: string): string | null {
  const clean = splitMediaFragment(path).path.trim();
  if (!/\.tex$/i.test(clean)) return null;
  return `${clean.slice(0, -4)}.pdf`;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function getProbeMtimeMs(info: PdfMediaProbeInfo | null): number | null {
  if (!info) return null;
  if (typeof info.mtimeMs === "number" && Number.isFinite(info.mtimeMs)) {
    return info.mtimeMs;
  }
  if (typeof info.modifiedMs === "number" && Number.isFinite(info.modifiedMs)) {
    return info.modifiedMs;
  }
  return null;
}

/**
 * Strictly O(N) pure-React syntax highlighter for `.tex`, `.sty`, `.cls`,
 * `.bib`, and `.ltx` source files: highlights `%` comments, `\section`/
 * `\begin`/`\end` environments, `\cite`/`\ref`/`\label`, general `\commands`,
 * `$math$`/`\(...\)` spans, BibTeX `@entries`, and `{braces}`.
 */
export function renderLatexSyntaxLine(line: string): React.ReactNode {
  if (line.length === 0) return "\u00A0";
  if (line.length > 600) return line;

  const nodes: React.ReactNode[] = [];
  const len = line.length;
  let i = 0;
  let plainStart = 0;
  let keyIdx = 0;

  const flushPlain = (end: number) => {
    if (end > plainStart) {
      nodes.push(line.slice(plainStart, end));
    }
  };

  const pushToken = (
    text: string,
    tokenType: string,
    color: string,
    extraStyle?: React.CSSProperties,
  ) => {
    nodes.push(
      <span
        key={keyIdx}
        data-latex-token={tokenType}
        style={extraStyle ? { color, ...extraStyle } : { color }}
      >
        {text}
      </span>,
    );
    keyIdx += 1;
  };

  while (i < len) {
    const ch = line[i];

    // 1. Line comment (`% ...`), not escaped
    if (ch === "%") {
      flushPlain(i);
      pushToken(line.slice(i), "comment", "var(--gato-dimmed)", {
        fontStyle: "italic",
      });
      return nodes;
    }

    // 2. Inline/display `$ ... $` or `$$ ... $$` math span
    if (ch === "$") {
      const isDouble = i + 1 < len && line[i + 1] === "$";
      const delimLen = isDouble ? 2 : 1;
      let j = i + delimLen;
      let foundClose = -1;
      while (j < len) {
        if (line[j] === "\\" && j + 1 < len) {
          j += 2;
          continue;
        }
        if (line[j] === "$") {
          if (isDouble) {
            if (j + 1 < len && line[j + 1] === "$") {
              foundClose = j + 2;
              break;
            }
          } else {
            foundClose = j + 1;
            break;
          }
        }
        j += 1;
      }
      if (foundClose > i) {
        flushPlain(i);
        pushToken(line.slice(i, foundClose), "math", "var(--gato-waiting)");
        i = foundClose;
        plainStart = i;
        continue;
      }
    }

    // 3. Backslash commands, `\begin{...}`/`\end{...}`, `\(...\)` / `\[...\]`, escaped chars
    if (ch === "\\") {
      // Inline/display LaTeX math `\(...\)` or `\[...\]`
      if (i + 1 < len && (line[i + 1] === "(" || line[i + 1] === "[")) {
        const closeChar = line[i + 1] === "(" ? ")" : "]";
        let j = i + 2;
        let foundClose = -1;
        while (j + 1 < len) {
          if (line[j] === "\\" && line[j + 1] === closeChar) {
            foundClose = j + 2;
            break;
          }
          j += 1;
        }
        if (foundClose > i) {
          flushPlain(i);
          pushToken(line.slice(i, foundClose), "math", "var(--gato-waiting)");
          i = foundClose;
          plainStart = i;
          continue;
        }
      }

      // Named command: `\alpha`, `\section*`, `\begin`, `\makeatletter`
      if (i + 1 < len && /[A-Za-z@]/.test(line[i + 1])) {
        let j = i + 2;
        while (j < len && /[A-Za-z@]/.test(line[j])) {
          j += 1;
        }
        if (j < len && line[j] === "*") {
          j += 1;
        }
        const cmd = line.slice(i, j);
        flushPlain(i);

        if (cmd === "\\begin" || cmd === "\\end") {
          pushToken(cmd, "env", "var(--gato-accent)", { fontWeight: 600 });
          i = j;
          // Highlight `{envname}` right after `\begin` / `\end`
          if (i < len && line[i] === "{") {
            const closeBrace = line.indexOf("}", i + 1);
            if (closeBrace > i) {
              pushToken("{", "brace", "var(--gato-diff-header)");
              pushToken(
                line.slice(i + 1, closeBrace),
                "env-name",
                "var(--gato-branch)",
                { fontWeight: 500 },
              );
              pushToken("}", "brace", "var(--gato-diff-header)");
              i = closeBrace + 1;
            }
          }
          plainStart = i;
          continue;
        }

        if (LATEX_SECTION_COMMANDS.has(cmd)) {
          pushToken(cmd, "section", "var(--gato-accent)", { fontWeight: 500 });
        } else if (LATEX_REF_COMMANDS.has(cmd)) {
          pushToken(cmd, "ref", "var(--gato-fresh-idle)");
        } else {
          pushToken(cmd, "command", "var(--gato-group)");
        }
        i = j;
        plainStart = i;
        continue;
      }

      // Single-character escaped symbol (`\%`, `\$`, `\\`, `\{`, `\,`)
      if (i + 1 < len) {
        flushPlain(i);
        pushToken(line.slice(i, i + 2), "command", "var(--gato-group)");
        i += 2;
        plainStart = i;
        continue;
      }
    }

    // 4. BibTeX entry header (`@article`, `@inproceedings`, etc.)
    if (ch === "@" && (i === 0 || /\s/.test(line[i - 1])) && i + 1 < len && /[A-Za-z]/.test(line[i + 1])) {
      let j = i + 2;
      while (j < len && /[A-Za-z]/.test(line[j])) j += 1;
      flushPlain(i);
      pushToken(line.slice(i, j), "section", "var(--gato-accent)", { fontWeight: 500 });
      i = j;
      plainStart = i;
      continue;
    }

    // 5. Braces & brackets
    if (ch === "{" || ch === "}" || ch === "[" || ch === "]") {
      flushPlain(i);
      pushToken(ch, "brace", "var(--gato-diff-header)");
      i += 1;
      plainStart = i;
      continue;
    }

    i += 1;
  }

  flushPlain(len);
  return nodes;
}

function extensionDotColor(path: string): string {
  const mediaKind = detectMediaKind(path);
  if (mediaKind === "image") return "var(--gato-fresh-idle)";
  if (mediaKind === "pdf") return "var(--gato-error)";
  if (mediaKind === "video") return "var(--gato-branch)";
  if (isLatexFile(path)) return "var(--gato-fresh-idle)";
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

  const useLatexSyntax = useMemo(
    () => isLatexFile(selectedFilePath),
    [selectedFilePath]
  );

  const renderedLines = useMemo(
    () =>
      visibleRawLines.map((line) =>
        useLatexSyntax ? renderLatexSyntaxLine(line) : renderSyntaxTintedLine(line)
      ),
    [visibleRawLines, useLatexSyntax]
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
  const [mediaServerRev, setMediaServerRev] = useState(0);
  const [directPdfProbe, setDirectPdfProbe] = useState<
    | { status: "idle" }
    | { status: "loading" }
    | { status: "missing" }
    | { status: "ready"; info: PdfMediaProbeInfo }
  >({ status: "idle" });
  const [texViewMode, setTexViewMode] = useState<"source" | "pdf">("source");
  const [siblingPdfInfo, setSiblingPdfInfo] = useState<PdfMediaProbeInfo | null>(null);
  const [siblingProbeNonce, setSiblingProbeNonce] = useState(0);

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
    if (session.ssh_host && !session.remote_machine_host) return;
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
  }, [session.id, session.ssh_host, session.remote_machine_host]);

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

  const siblingPdfPath = useMemo(
    () => (selectedFilePath ? siblingPdfPathForTex(selectedFilePath) : null),
    [selectedFilePath]
  );

  const hasSiblingPdf = Boolean(
    siblingPdfPath && siblingPdfInfo?.exists && siblingPdfInfo.kind === "pdf"
  );
  const showingDirectPdf = selectedMediaKind === "pdf";
  const showingTexSiblingPdf = hasSiblingPdf && texViewMode === "pdf";
  const showingFullPdf = showingDirectPdf || showingTexSiblingPdf;

  // Reactively upgrade PDF URLs when loopback HTTP media server configures
  useEffect(() => {
    if (!showingDirectPdf && !siblingPdfPath) return;
    return subscribeMediaServerConfig(() => {
      setMediaServerRev((v) => v + 1);
    });
  }, [showingDirectPdf, siblingPdfPath]);

  // Probe direct `.pdf` metadata for full-pane <PdfViewer mode="full" />
  useEffect(() => {
    if (
      !selectedFilePath ||
      (session.ssh_host && !session.remote_machine_host) ||
      selectedMediaKind !== "pdf"
    ) {
      setDirectPdfProbe({ status: "idle" });
      return;
    }
    let cancelled = false;
    setDirectPdfProbe({ status: "loading" });

    const { path: cleanPath } = splitMediaFragment(selectedFilePath);
    const probePromise = resolveMedia
      ? resolveMedia(cleanPath, session.project_path, session.artifact_dir || undefined)
      : isTauriRuntime()
        ? gatoIpc.resolveLocalMedia(
            cleanPath,
            session.project_path,
            session.artifact_dir || undefined
          )
        : resolveLocalMediaSafe(
            cleanPath,
            session.project_path,
            session.artifact_dir || undefined
          );

    void probePromise
      .then((info) => {
        if (cancelled) return;
        if (!info || !info.exists) {
          setDirectPdfProbe({ status: "missing" });
          return;
        }
        setDirectPdfProbe({ status: "ready", info: info as PdfMediaProbeInfo });
      })
      .catch(() => {
        if (!cancelled) {
          setDirectPdfProbe({ status: "missing" });
        }
      });

    return () => {
      cancelled = true;
    };
  }, [
    selectedFilePath,
    selectedMediaKind,
    session.ssh_host,
    session.remote_machine_host,
    session.project_path,
    session.artifact_dir,
    resolveMedia,
    siblingProbeNonce,
  ]);

  // Reset Source|PDF view mode when switching files or sessions
  useEffect(() => {
    setTexViewMode("source");
    setSiblingPdfInfo(null);
  }, [session.id, selectedFilePath]);

  // Smart `.tex` <-> sibling `.pdf` probe (`paper/main.tex` -> `paper/main.pdf`)
  const siblingListedInFiles = Boolean(
    siblingPdfPath && files.includes(siblingPdfPath)
  );
  useEffect(() => {
    if (!siblingPdfPath || (session.ssh_host && !session.remote_machine_host)) {
      setSiblingPdfInfo(null);
      return;
    }
    // Outside Tauri without an explicit resolver, only resolve if present in file list
    if (!resolveMedia && !isTauriRuntime() && !siblingListedInFiles) {
      setSiblingPdfInfo(null);
      return;
    }

    let cancelled = false;
    const probePromise = resolveMedia
      ? resolveMedia(
          siblingPdfPath,
          session.project_path,
          session.artifact_dir || undefined
        )
      : isTauriRuntime()
        ? gatoIpc.resolveLocalMedia(
            siblingPdfPath,
            session.project_path,
            session.artifact_dir || undefined
          )
        : resolveLocalMediaSafe(
            siblingPdfPath,
            session.project_path,
            session.artifact_dir || undefined
          );

    void probePromise
      .then((info) => {
        if (cancelled) return;
        if (info && info.exists && info.kind === "pdf") {
          setSiblingPdfInfo(info as PdfMediaProbeInfo);
        } else {
          setSiblingPdfInfo(null);
        }
      })
      .catch(() => {
        if (!cancelled) setSiblingPdfInfo(null);
      });

    return () => {
      cancelled = true;
    };
  }, [
    siblingPdfPath,
    siblingListedInFiles,
    session.ssh_host,
    session.remote_machine_host,
    session.project_path,
    session.artifact_dir,
    resolveMedia,
    siblingProbeNonce,
  ]);

  // Active full-pane PDF target info & reactive loopback URL
  const activeFullPdf = useMemo(() => {
    if (!showingFullPdf) return null;
    void mediaServerRev;
    if (showingDirectPdf && selectedFilePath) {
      if (directPdfProbe.status !== "ready") return null;
      const { path: cleanPath, fragment } = splitMediaFragment(selectedFilePath);
      const info = directPdfProbe.info;
      const mtimeMs = getProbeMtimeMs(info);
      const target = info.resolvedPath ?? cleanPath;
      const url = buildGatoMediaUrl(
        target,
        session.project_path,
        session.artifact_dir || undefined,
        {
          cacheBust: mtimeMs ?? undefined,
          fragment: fragment || undefined,
        }
      );
      return {
        url,
        filename: info.filename || extractMediaFilename(selectedFilePath),
        localPath: target,
        targetRelOrAbsPath: selectedFilePath,
        mtimeMs,
        sizeBytes: info.sizeBytes ?? 0,
      };
    }
    if (showingTexSiblingPdf && siblingPdfPath && siblingPdfInfo) {
      const mtimeMs = getProbeMtimeMs(siblingPdfInfo);
      const target = siblingPdfInfo.resolvedPath ?? siblingPdfPath;
      const url = buildGatoMediaUrl(
        target,
        session.project_path,
        session.artifact_dir || undefined,
        {
          cacheBust: mtimeMs ?? undefined,
        }
      );
      return {
        url,
        filename: siblingPdfInfo.filename || extractMediaFilename(siblingPdfPath),
        localPath: target,
        targetRelOrAbsPath: siblingPdfPath,
        mtimeMs,
        sizeBytes: siblingPdfInfo.sizeBytes ?? 0,
      };
    }
    return null;
  }, [
    showingFullPdf,
    showingDirectPdf,
    showingTexSiblingPdf,
    selectedFilePath,
    directPdfProbe,
    siblingPdfPath,
    siblingPdfInfo,
    session.project_path,
    session.artifact_dir,
    mediaServerRev,
  ]);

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
    if (
      !selectedFilePath ||
      (session.ssh_host && !session.remote_machine_host) ||
      selectedMediaKind !== null
    ) {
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
  }, [
    session.id,
    session.ssh_host,
    session.remote_machine_host,
    selectedFilePath,
    selectedMediaKind,
  ]);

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

  if (session.ssh_host && !session.remote_machine_host) {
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
              {hasSiblingPdf && (
                <div
                  role="group"
                  aria-label="LaTeX preview mode"
                  data-testid="tex-pdf-toggle"
                  className="inline-flex shrink-0 items-center rounded-full border border-[rgb(var(--gato-border-rgb)/0.3)] bg-[var(--gato-bg)] p-0.5"
                >
                  <button
                    type="button"
                    onClick={() => setTexViewMode("source")}
                    aria-pressed={texViewMode === "source"}
                    className={`inline-flex h-5 items-center justify-center rounded-full px-2 text-[10.5px] font-medium transition-colors cursor-pointer ${
                      texViewMode === "source"
                        ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]"
                        : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    Source
                  </button>
                  <button
                    type="button"
                    onClick={() => setTexViewMode("pdf")}
                    aria-pressed={texViewMode === "pdf"}
                    title={`Preview compiled ${siblingPdfPath}`}
                    className={`inline-flex h-5 items-center justify-center rounded-full px-2 text-[10.5px] font-medium transition-colors cursor-pointer ${
                      texViewMode === "pdf"
                        ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]"
                        : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    PDF
                  </button>
                </div>
              )}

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
            onClick={() => {
              setSiblingProbeNonce((n) => n + 1);
              void loadFiles();
            }}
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
          className={
            showingFullPdf
              ? "flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
              : "flex-1 min-w-0 overflow-auto"
          }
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
          ) : showingFullPdf ? (
            showingDirectPdf && directPdfProbe.status === "loading" ? (
              <div
                className="p-6 flex items-center gap-2 text-xs"
                style={{ color: "var(--gato-dimmed)" }}
              >
                <RefreshCw className="w-3.5 h-3.5 animate-spin" />
                <span>Loading {selectedFilePath}…</span>
              </div>
            ) : !activeFullPdf || !activeFullPdf.url ? (
              <div
                className="p-6 text-xs"
                style={{ color: "var(--gato-dimmed)" }}
              >
                PDF file could not be resolved for inline preview.
              </div>
            ) : (
              <div
                data-testid="file-preview-media"
                data-media-card="pdf"
                className="flex h-full min-h-0 flex-1 flex-col"
              >
                <PdfViewer
                  mode="full"
                  url={activeFullPdf.url}
                  filename={activeFullPdf.filename}
                  localPath={activeFullPdf.localPath}
                  sessionRoot={session.project_path}
                  artifactDir={session.artifact_dir || undefined}
                  initialMtimeMs={activeFullPdf.mtimeMs}
                  initialSizeBytes={activeFullPdf.sizeBytes}
                  autoReload
                  enableWindowKeyboard={false}
                  resolveMedia={resolveMedia}
                  onOpenExternal={() =>
                    handleOpenMediaExternally(activeFullPdf.targetRelOrAbsPath)
                  }
                  onRevealInFinder={() => {
                    const full = joinWorkspacePath(
                      session.project_path,
                      activeFullPdf.targetRelOrAbsPath
                    );
                    void gatoIpc.openExternal(full, "finder").catch((err) => {
                      onNotify(
                        `Could not reveal file in Finder: ${
                          err instanceof Error ? err.message : String(err)
                        }`,
                        "error",
                        session.tool
                      );
                    });
                  }}
                />
              </div>
            )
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
