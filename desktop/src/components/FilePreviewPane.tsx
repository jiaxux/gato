/**
 * Workspace Folder & Subfolder Tree Browser and Code/Media Preview pane.
 *
 * - Lazy collapsible directory tree backed by `gatoIpc.listSessionDir` (works
 *   across local workspaces, synced remote machines, and unmanaged SSH hosts),
 *   with seamless fallback to `gatoIpc.listSessionFiles` when needed.
 * - Clickable Breadcrumb bar (`repo / src / components`) + Up (`..`) drill-in
 *   navigation, inline expand/collapse on single-click, drill-in on double-click.
 * - Toolbar with Filter, Show Hidden (`.`), Collapse All, and Refresh.
 * - Per-row hover actions: Insert `@rel/path` into chat (`gato:inject-chat-prompt`)
 *   and Copy relative path.
 * - Strict remote-safety guards: local-only Finder/editor/default-app launchers
 *   and local media server probes are gated on `!session.ssh_host && !session.remote_machine_host`.
 * - Strict 100% solid opaque surfaces (zero `backdrop-blur` or translucent bg).
 */

import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowUp,
  AtSign,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  FileCode2,
  FileImage,
  FileText,
  Film,
  FoldVertical,
  Folder,
  FolderOpen,
  Link2,
  PanelLeftClose,
  PanelLeftOpen,
  RefreshCw,
  Search,
  Server,
  X,
} from "lucide-react";
import {
  gatoIpc,
  type GatoSession,
  type SessionDirEntry,
  type SessionFileContentResponse,
  type ThemePalette,
} from "../lib/ipc";
import { dispatchInjectChatPrompt } from "../lib/chatAttachments";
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
    if (
      ch === "@" &&
      (i === 0 || /\s/.test(line[i - 1])) &&
      i + 1 < len &&
      /[A-Za-z]/.test(line[i + 1])
    ) {
      let j = i + 2;
      while (j < len && /[A-Za-z]/.test(line[j])) j += 1;
      flushPlain(i);
      pushToken(line.slice(i, j), "section", "var(--gato-accent)", {
        fontWeight: 500,
      });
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
  if (
    lower.endsWith(".json") ||
    lower.endsWith(".toml") ||
    lower.endsWith(".yaml") ||
    lower.endsWith(".yml")
  ) {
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

/** Normalize a relative directory path (strip leading/trailing slashes; `.` -> `""`). */
export function normalizeRelDir(relPath: string): string {
  const cleaned = relPath.trim().replace(/^\/+/, "").replace(/\/+$/, "");
  if (!cleaned || cleaned === ".") return "";
  return cleaned;
}

/** Return the parent directory of a normalized relative path, or `""` when at root. */
export function parentRelDir(relPath: string): string {
  const norm = normalizeRelDir(relPath);
  if (!norm) return "";
  const idx = norm.lastIndexOf("/");
  return idx < 0 ? "" : norm.slice(0, idx);
}

/** Return all ancestor directory paths for a relative file/folder path (`"a/b/c.ts"` -> `["a", "a/b"]`). */
export function ancestorDirsOf(relPath: string): string[] {
  const norm = normalizeRelDir(relPath);
  if (!norm) return [];
  const parts = norm.split("/").filter(Boolean);
  const out: string[] = [];
  for (let i = 0; i < parts.length - 1; i += 1) {
    out.push(parts.slice(0, i + 1).join("/"));
  }
  return out;
}

/** Sort directory entries: directories first, then files (case-insensitive alphabetical). */
export function sortDirEntries(entries: readonly SessionDirEntry[]): SessionDirEntry[] {
  return [...entries].sort((a, b) => {
    if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
    return a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
  });
}

/**
 * Build a hierarchical directory cache from a flat file list (used as a seamless
 * fallback when `list_session_dir` is unavailable, e.g. older backends or legacy tests).
 */
export function buildDirCacheFromFlatFiles(
  flatFiles: readonly string[],
  showHidden: boolean,
): Record<string, SessionDirEntry[]> {
  const dirMaps = new Map<string, Map<string, SessionDirEntry>>();
  const ensureMap = (dir: string) => {
    let m = dirMaps.get(dir);
    if (!m) {
      m = new Map<string, SessionDirEntry>();
      dirMaps.set(dir, m);
    }
    return m;
  };
  ensureMap("");

  for (const raw of flatFiles) {
    const clean = normalizeRelDir(raw);
    if (!clean) continue;
    const parts = clean.split("/").filter(Boolean);
    if (parts.length === 0) continue;
    if (!showHidden && parts.some((p) => p.startsWith("."))) continue;

    let parent = "";
    for (let i = 0; i < parts.length; i += 1) {
      const name = parts[i]!;
      const rel = parent ? `${parent}/${name}` : name;
      const isDir = i < parts.length - 1;
      const map = ensureMap(parent);
      const existing = map.get(name);
      if (!existing || (isDir && !existing.is_dir)) {
        map.set(name, {
          name,
          path: rel,
          is_dir: isDir,
        });
      }
      if (isDir) {
        ensureMap(rel);
      }
      parent = rel;
    }
  }

  const out: Record<string, SessionDirEntry[]> = {};
  for (const [dir, map] of dirMaps.entries()) {
    out[dir] = sortDirEntries(Array.from(map.values()));
  }
  return out;
}

function formatWorkspaceRootLabel(projectPath: string, title?: string): string {
  const trimmed = projectPath.trim().replace(/[\\/]+$/, "");
  if (trimmed) {
    const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
    const base = idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
    if (base) return base;
  }
  return title?.trim() || "workspace";
}

function formatCompactBytes(size?: number): string | null {
  if (typeof size !== "number" || !Number.isFinite(size) || size < 0) return null;
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(size < 10 * 1024 ? 1 : 0)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
}

type FlattenedTreeRow =
  | { kind: "entry"; entry: SessionDirEntry; depth: number; expanded: boolean }
  | { kind: "loading"; dirPath: string; depth: number }
  | { kind: "error"; dirPath: string; message: string; depth: number }
  | { kind: "empty"; dirPath: string; depth: number };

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
    [contentLines, visibleLineLimit],
  );

  const useLatexSyntax = useMemo(
    () => isLatexFile(selectedFilePath),
    [selectedFilePath],
  );

  const renderedLines = useMemo(
    () =>
      visibleRawLines.map((line) =>
        useLatexSyntax ? renderLatexSyntaxLine(line) : renderSyntaxTintedLine(line),
      ),
    [visibleRawLines, useLatexSyntax],
  );

  return (
    <div>
      {fileData?.truncated && (
        <div
          className="px-3 py-1 text-[11px] border-b"
          style={{
            backgroundColor: "var(--gato-surface)",
            borderColor: "var(--gato-border-subtle)",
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
              className="group flex items-stretch hover:bg-[var(--gato-hover)]"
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
            borderColor: "var(--gato-border-subtle)",
            backgroundColor: "var(--gato-surface)",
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
              className="rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-elevated)] px-2.5 py-1 text-[11px] font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
              style={{ color: "var(--gato-text)" }}
            >
              Show next {PREVIEW_LINES_STEP.toLocaleString()} lines
            </button>
            <button
              type="button"
              onClick={() => onShowAll(contentLines.length)}
              className="rounded-lg px-2.5 py-1 text-[11px] font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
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

  const isRemoteSession = Boolean(session.ssh_host || session.remote_machine_host);
  const remoteHostLabel = session.remote_machine_host || session.ssh_host || null;

  // Hierarchical folder browser state
  const [currentDir, setCurrentDir] = useState<string>("");
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(() => new Set());
  const [dirCache, setDirCache] = useState<Record<string, SessionDirEntry[]>>({});
  const [loadingDirs, setLoadingDirs] = useState<Record<string, boolean>>({});
  const [dirErrors, setDirErrors] = useState<Record<string, string>>({});
  const [showHidden, setShowHidden] = useState<boolean>(false);
  const [flatFiles, setFlatFiles] = useState<string[]>([]);
  const [usingFlatFallback, setUsingFlatFallback] = useState<boolean>(false);
  const [resolvedDirRoot, setResolvedDirRoot] = useState<string>("");

  const [filter, setFilter] = useState<string>(() => initialView.fileFilter);
  const [showTree, setShowTree] = useState<boolean>(
    () => initialView.fileShowTree ?? (!compact || !selectedFilePath),
  );

  const [fileData, setFileData] = useState<SessionFileContentResponse | null>(null);
  const [loadingFile, setLoadingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [copiedRowPath, setCopiedRowPath] = useState<string | null>(null);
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
    initialView.fileTreeScrollTop > 0 ? initialView.fileTreeScrollTop : null,
  );
  const pendingFileScrollRestoreRef = useRef<number | null>(
    initialView.fileScrollTop > 0 ? initialView.fileScrollTop : null,
  );
  const restoringTreeScrollRef = useRef(false);
  const restoringFileScrollRef = useRef(false);
  const treeReqSeqRef = useRef(0);
  const dirCacheRef = useRef(dirCache);
  dirCacheRef.current = dirCache;
  const expandedDirsRef = useRef(expandedDirs);
  expandedDirsRef.current = expandedDirs;
  const currentDirRef = useRef(currentDir);
  currentDirRef.current = currentDir;
  const showHiddenRef = useRef(showHidden);
  showHiddenRef.current = showHidden;
  const usingFlatFallbackRef = useRef(usingFlatFallback);
  usingFlatFallbackRef.current = usingFlatFallback;
  const flatFilesLoadedRef = useRef(false);
  const copiedTimerRef = useRef<number | null>(null);
  const copiedRowTimerRef = useRef<number | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      treeReqSeqRef.current += 1;
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = null;
      }
      if (copiedRowTimerRef.current !== null) {
        window.clearTimeout(copiedRowTimerRef.current);
        copiedRowTimerRef.current = null;
      }
    };
  }, []);

  /**
   * Load a single directory via `gatoIpc.listSessionDir`.
   * On root failure (e.g. older backend or legacy test that only mocks `listSessionFiles`),
   * seamlessly builds a virtual hierarchical tree from `gatoIpc.listSessionFiles`.
   */
  const loadDirectory = useCallback(
    async (
      rawRelPath: string,
      opts?: {
        expectedSeq?: number;
        hidden?: boolean;
        allowFlatFallback?: boolean;
        revealAncestorsOf?: string | null;
      },
    ) => {
      const relPath = normalizeRelDir(rawRelPath);
      const seq = opts?.expectedSeq ?? treeReqSeqRef.current;
      const hidden = opts?.hidden ?? showHiddenRef.current;
      const targetSessionId = sessionIdRef.current;

      setLoadingDirs((prev) => ({ ...prev, [relPath]: true }));
      setDirErrors((prev) => {
        if (!(relPath in prev)) return prev;
        const next = { ...prev };
        delete next[relPath];
        return next;
      });

      try {
        if (typeof gatoIpc.listSessionDir !== "function") {
          throw new Error("listSessionDir unavailable");
        }
        const resp = await gatoIpc.listSessionDir(
          targetSessionId,
          relPath || undefined,
          hidden,
        );
        if (
          !mountedRef.current ||
          seq !== treeReqSeqRef.current ||
          sessionIdRef.current !== targetSessionId
        ) {
          return;
        }
        if (relPath === "" && resp.dir) {
          setResolvedDirRoot(resp.dir);
        }
        const sorted = sortDirEntries(Array.isArray(resp.entries) ? resp.entries : []);
        setUsingFlatFallback(false);
        setDirCache((prev) => ({ ...prev, [relPath]: sorted }));

        // Auto-expand ancestor folders of the selected file on initial root load
        if (relPath === "" && opts?.revealAncestorsOf) {
          const ancestors = ancestorDirsOf(opts.revealAncestorsOf);
          if (ancestors.length > 0) {
            setExpandedDirs((prev) => {
              const next = new Set(prev);
              for (const a of ancestors) next.add(a);
              return next;
            });
            for (const a of ancestors) {
              void loadDirectory(a, {
                expectedSeq: seq,
                hidden,
                allowFlatFallback: false,
              });
            }
          }
        }
      } catch (dirErr) {
        if (
          !mountedRef.current ||
          seq !== treeReqSeqRef.current ||
          sessionIdRef.current !== targetSessionId
        ) {
          return;
        }

        // Graceful root fallback to flat `listSessionFiles` if `listSessionDir` is unavailable
        if (
          relPath === "" &&
          opts?.allowFlatFallback !== false &&
          typeof gatoIpc.listSessionFiles === "function"
        ) {
          try {
            const flatResp = await gatoIpc.listSessionFiles(targetSessionId);
            if (
              !mountedRef.current ||
              seq !== treeReqSeqRef.current ||
              sessionIdRef.current !== targetSessionId
            ) {
              return;
            }
            const filesList = Array.isArray(flatResp?.files) ? flatResp.files : [];
            flatFilesLoadedRef.current = true;
            setFlatFiles(filesList);
            setUsingFlatFallback(true);
            const virtualCache = buildDirCacheFromFlatFiles(filesList, hidden);
            setDirCache(virtualCache);

            const revealPath = opts?.revealAncestorsOf ?? selectedFilePathRef.current;
            if (revealPath) {
              const ancestors = ancestorDirsOf(revealPath);
              if (ancestors.length > 0) {
                setExpandedDirs((prev) => {
                  const next = new Set(prev);
                  for (const a of ancestors) next.add(a);
                  return next;
                });
              }
            }
            return;
          } catch {
            // Fall through and surface the primary directory load error
          }
        }

        const msg = dirErr instanceof Error ? dirErr.message : String(dirErr);
        setDirErrors((prev) => ({ ...prev, [relPath]: msg }));
      } finally {
        if (
          mountedRef.current &&
          seq === treeReqSeqRef.current &&
          sessionIdRef.current === targetSessionId
        ) {
          setLoadingDirs((prev) => {
            if (!prev[relPath]) return prev;
            const next = { ...prev };
            delete next[relPath];
            return next;
          });
        }
      }
    },
    [],
  );

  // Reset all directory caches and increment seq on session switch to guarantee zero stale races
  useEffect(() => {
    const isSessionSwitch = prevSessionIdRef.current !== session.id;
    if (isSessionSwitch) {
      prevSessionIdRef.current = session.id;
      const saved = getSessionViewState(session.id);
      hasExplicitShowTreeRef.current = saved.fileShowTree !== null;
      setFilter(saved.fileFilter);
      setShowTree(
        saved.fileShowTree ?? (!compactRef.current || !selectedFilePathRef.current),
      );
      pendingTreeScrollRestoreRef.current =
        saved.fileTreeScrollTop > 0 ? saved.fileTreeScrollTop : null;
      pendingFileScrollRestoreRef.current =
        saved.fileScrollTop > 0 ? saved.fileScrollTop : null;
      prevSelectedFileRef.current = {
        sessionId: session.id,
        path: selectedFilePathRef.current,
      };
      setFileData(null);
      setFileError(null);
      setVisibleLineLimit(INITIAL_PREVIEW_LINES);
    }

    const nextSeq = ++treeReqSeqRef.current;
    flatFilesLoadedRef.current = false;
    setCurrentDir("");
    setExpandedDirs(new Set());
    setDirCache({});
    setLoadingDirs({});
    setDirErrors({});
    setFlatFiles([]);
    setUsingFlatFallback(false);
    setResolvedDirRoot("");

    void loadDirectory("", {
      expectedSeq: nextSeq,
      hidden: showHiddenRef.current,
      allowFlatFallback: true,
      revealAncestorsOf: selectedFilePathRef.current,
    });
  }, [session.id, loadDirectory]);

  // Lazy-fetch flat file index when user types a filter query (enables deep subfolder search!)
  useEffect(() => {
    if (!filter.trim() || flatFilesLoadedRef.current) return;
    if (typeof gatoIpc.listSessionFiles !== "function") return;
    const seq = treeReqSeqRef.current;
    const targetSessionId = session.id;
    flatFilesLoadedRef.current = true;
    void gatoIpc
      .listSessionFiles(targetSessionId)
      .then((resp) => {
        if (
          !mountedRef.current ||
          seq !== treeReqSeqRef.current ||
          sessionIdRef.current !== targetSessionId
        ) {
          return;
        }
        setFlatFiles(Array.isArray(resp?.files) ? resp.files : []);
      })
      .catch(() => {
        // Non-fatal: filter continues working against all cached tree entries
      });
  }, [filter, session.id]);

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
    [selectedFilePath],
  );

  const siblingPdfPath = useMemo(
    () => (selectedFilePath ? siblingPdfPathForTex(selectedFilePath) : null),
    [selectedFilePath],
  );

  const hasSiblingPdf = Boolean(
    !isRemoteSession &&
      siblingPdfPath &&
      siblingPdfInfo?.exists &&
      siblingPdfInfo.kind === "pdf",
  );
  const showingDirectPdf = !isRemoteSession && selectedMediaKind === "pdf";
  const showingTexSiblingPdf = hasSiblingPdf && texViewMode === "pdf";
  const showingFullPdf = showingDirectPdf || showingTexSiblingPdf;

  // Reactively upgrade PDF URLs when loopback HTTP media server configures (local sessions ONLY)
  useEffect(() => {
    if (isRemoteSession || (!showingDirectPdf && !siblingPdfPath)) return;
    return subscribeMediaServerConfig(() => {
      setMediaServerRev((v) => v + 1);
    });
  }, [isRemoteSession, showingDirectPdf, siblingPdfPath]);

  // Probe direct `.pdf` metadata for full-pane <PdfViewer mode="full" /> (local sessions ONLY!)
  useEffect(() => {
    if (
      !selectedFilePath ||
      isRemoteSession ||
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
            session.artifact_dir || undefined,
          )
        : resolveLocalMediaSafe(
            cleanPath,
            session.project_path,
            session.artifact_dir || undefined,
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
    isRemoteSession,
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

  // Smart `.tex` <-> sibling `.pdf` probe (`paper/main.tex` -> `paper/main.pdf`, local sessions ONLY!)
  const siblingListedInTree = useMemo(() => {
    if (!siblingPdfPath) return false;
    if (flatFiles.includes(siblingPdfPath)) return true;
    const parent = parentRelDir(siblingPdfPath);
    const entries = dirCache[parent];
    return Boolean(entries?.some((e) => !e.is_dir && e.path === siblingPdfPath));
  }, [siblingPdfPath, flatFiles, dirCache]);

  useEffect(() => {
    if (!siblingPdfPath || isRemoteSession) {
      setSiblingPdfInfo(null);
      return;
    }
    if (!resolveMedia && !isTauriRuntime() && !siblingListedInTree) {
      setSiblingPdfInfo(null);
      return;
    }

    let cancelled = false;
    const probePromise = resolveMedia
      ? resolveMedia(
          siblingPdfPath,
          session.project_path,
          session.artifact_dir || undefined,
        )
      : isTauriRuntime()
        ? gatoIpc.resolveLocalMedia(
            siblingPdfPath,
            session.project_path,
            session.artifact_dir || undefined,
          )
        : resolveLocalMediaSafe(
            siblingPdfPath,
            session.project_path,
            session.artifact_dir || undefined,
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
    siblingListedInTree,
    isRemoteSession,
    session.project_path,
    session.artifact_dir,
    resolveMedia,
    siblingProbeNonce,
  ]);

  // Active full-pane PDF target info & reactive loopback URL (local sessions ONLY)
  const activeFullPdf = useMemo(() => {
    if (!showingFullPdf || isRemoteSession) return null;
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
        },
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
        },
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
    isRemoteSession,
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

  // Read selected text file contents (works for BOTH local AND remote sessions!)
  useEffect(() => {
    if (!selectedFilePath || selectedMediaKind !== null) {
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
  }, [session.id, selectedFilePath, selectedMediaKind]);

  // Flatten hierarchical directory tree starting at `currentDir`
  const flattenedTreeRows = useMemo<FlattenedTreeRow[]>(() => {
    if (filter.trim()) return [];
    const rows: FlattenedTreeRow[] = [];
    const visited = new Set<string>();

    const walk = (dirPath: string, depth: number) => {
      if (visited.has(dirPath)) return;
      visited.add(dirPath);

      const entries = dirCache[dirPath];
      if (!entries) {
        if (loadingDirs[dirPath]) {
          rows.push({ kind: "loading", dirPath, depth });
        } else if (dirErrors[dirPath]) {
          rows.push({
            kind: "error",
            dirPath,
            message: dirErrors[dirPath]!,
            depth,
          });
        }
        return;
      }

      if (entries.length === 0) {
        if (depth > 0) {
          rows.push({ kind: "empty", dirPath, depth });
        }
        return;
      }

      for (const entry of entries) {
        const isExpanded = entry.is_dir && expandedDirs.has(entry.path);
        rows.push({
          kind: "entry",
          entry,
          depth,
          expanded: isExpanded,
        });
        if (isExpanded) {
          walk(entry.path, depth + 1);
        }
      }
    };

    walk(currentDir, 0);
    return rows;
  }, [filter, currentDir, dirCache, expandedDirs, loadingDirs, dirErrors]);

  // Filtered view combining cached tree entries + deep flat file matches under `currentDir`
  const filteredEntries = useMemo<SessionDirEntry[]>(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return [];
    const terms = q.split(/\s+/).filter(Boolean);
    const scopePrefix = currentDir ? `${currentDir}/` : "";
    const seen = new Set<string>();
    const out: SessionDirEntry[] = [];

    const matches = (path: string) => {
      if (scopePrefix && !path.startsWith(scopePrefix)) return false;
      const lower = path.toLowerCase();
      for (let t = 0; t < terms.length; t += 1) {
        if (!lower.includes(terms[t]!)) return false;
      }
      return true;
    };

    for (const list of Object.values(dirCache)) {
      for (const entry of list) {
        if (seen.has(entry.path)) continue;
        if (matches(entry.path)) {
          seen.add(entry.path);
          out.push(entry);
          if (out.length >= 250) return sortDirEntries(out);
        }
      }
    }

    for (let i = 0; i < flatFiles.length; i += 1) {
      const path = normalizeRelDir(flatFiles[i]!);
      if (!path || seen.has(path)) continue;
      if (!showHidden && path.split("/").some((p) => p.startsWith("."))) continue;
      if (matches(path)) {
        seen.add(path);
        const { name } = splitPath(path);
        out.push({ name, path, is_dir: false });
        if (out.length >= 250) break;
      }
    }

    return sortDirEntries(out);
  }, [filter, currentDir, dirCache, flatFiles, showHidden]);

  const rootLoading = Boolean(loadingDirs[currentDir]);
  const rootError = dirErrors[currentDir] ?? null;
  const visibleRowCount = filter.trim()
    ? filteredEntries.length
    : flattenedTreeRows.length;

  // Restore saved file-tree scroll position after directory entries finish loading
  useEffect(() => {
    if (!showTree || rootLoading || visibleRowCount === 0) return;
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
  }, [showTree, rootLoading, visibleRowCount, session.id]);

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

  // Folder browser handlers
  const handleToggleFolder = useCallback(
    (folderPath: string) => {
      const norm = normalizeRelDir(folderPath);
      const currentlyExpanded = expandedDirsRef.current.has(norm);
      if (currentlyExpanded) {
        setExpandedDirs((prev) => {
          const next = new Set(prev);
          next.delete(norm);
          return next;
        });
        return;
      }
      setExpandedDirs((prev) => {
        const next = new Set(prev);
        next.add(norm);
        return next;
      });
      if (
        !(norm in dirCacheRef.current) &&
        !usingFlatFallbackRef.current
      ) {
        void loadDirectory(norm, { allowFlatFallback: false });
      }
    },
    [loadDirectory],
  );

  const handleDrillIntoDir = useCallback(
    (dirPath: string) => {
      const norm = normalizeRelDir(dirPath);
      setCurrentDir(norm);
      if (
        !(norm in dirCacheRef.current) &&
        !usingFlatFallbackRef.current
      ) {
        void loadDirectory(norm, { allowFlatFallback: norm === "" });
      }
    },
    [loadDirectory],
  );

  const handleAscendDir = useCallback(() => {
    const parent = parentRelDir(currentDirRef.current);
    handleDrillIntoDir(parent);
  }, [handleDrillIntoDir]);

  const handleCollapseAll = useCallback(() => {
    setExpandedDirs(new Set());
  }, []);

  const handleToggleHidden = useCallback(() => {
    const nextHidden = !showHiddenRef.current;
    setShowHidden(nextHidden);
    const nextSeq = ++treeReqSeqRef.current;
    const activeDir = currentDirRef.current;
    const openDirs = Array.from(expandedDirsRef.current);

    if (usingFlatFallbackRef.current && flatFiles.length > 0) {
      setDirCache(buildDirCacheFromFlatFiles(flatFiles, nextHidden));
      return;
    }

    setDirCache({});
    setDirErrors({});
    void loadDirectory(activeDir, {
      expectedSeq: nextSeq,
      hidden: nextHidden,
      allowFlatFallback: activeDir === "",
    });
    for (const dir of openDirs) {
      if (dir !== activeDir) {
        void loadDirectory(dir, {
          expectedSeq: nextSeq,
          hidden: nextHidden,
          allowFlatFallback: false,
        });
      }
    }
  }, [flatFiles, loadDirectory]);

  const handleRefreshTree = useCallback(() => {
    setSiblingProbeNonce((n) => n + 1);
    const nextSeq = ++treeReqSeqRef.current;
    const activeDir = currentDirRef.current;
    const openDirs = Array.from(expandedDirsRef.current);

    flatFilesLoadedRef.current = false;
    setDirCache({});
    setDirErrors({});
    setUsingFlatFallback(false);

    void loadDirectory(activeDir, {
      expectedSeq: nextSeq,
      hidden: showHiddenRef.current,
      allowFlatFallback: activeDir === "",
    });
    for (const dir of openDirs) {
      if (dir !== activeDir) {
        void loadDirectory(dir, {
          expectedSeq: nextSeq,
          hidden: showHiddenRef.current,
          allowFlatFallback: false,
        });
      }
    }
  }, [loadDirectory]);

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

  const handleCopyRowPath = useCallback(
    async (relPath: string) => {
      try {
        await navigator.clipboard.writeText(relPath);
        if (!mountedRef.current) return;
        setCopiedRowPath(relPath);
        if (copiedRowTimerRef.current !== null) {
          window.clearTimeout(copiedRowTimerRef.current);
        }
        copiedRowTimerRef.current = window.setTimeout(() => {
          copiedRowTimerRef.current = null;
          if (mountedRef.current) setCopiedRowPath(null);
        }, 1200);
      } catch {
        onNotify("Could not copy path to clipboard", "error");
      }
    },
    [onNotify],
  );

  const handleInsertRowMention = useCallback(
    (entry: SessionDirEntry) => {
      const normalized = entry.is_dir
        ? `${entry.path.replace(/\/+$/, "")}/`
        : entry.path;
      const mention = `@${normalized} `;
      dispatchInjectChatPrompt({
        sessionId: session.id,
        prompt: mention,
        autoSend: false,
      });
      const hasChatSurface =
        typeof document !== "undefined" &&
        Boolean(document.querySelector('[data-testid="session-chat-pane"]'));
      if (!hasChatSurface) {
        onInsertPathToAgent(mention);
      } else {
        onNotify(`Inserted @${normalized} into chat`, "info", session.tool);
      }
    },
    [session.id, session.tool, onInsertPathToAgent, onNotify],
  );

  const handleOpenInEditor = useCallback(async () => {
    if (!selectedFilePath || isRemoteSession) return;
    const full = joinWorkspacePath(session.project_path, selectedFilePath);
    try {
      await gatoIpc.openExternal(full, "cursor");
    } catch {
      try {
        await gatoIpc.openExternal(full, "vscode");
      } catch (err) {
        onNotify(
          `Could not open editor: ${err instanceof Error ? err.message : String(err)}`,
          "error",
        );
      }
    }
  }, [selectedFilePath, isRemoteSession, session.project_path, onNotify]);

  const handleOpenMediaExternally = useCallback(
    (path: string) => {
      if (isRemoteSession) return;
      const full = joinWorkspacePath(session.project_path, path);
      void gatoIpc.openExternal(full, "default").catch((err) => {
        onNotify(
          `Could not open media in default app: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      });
    },
    [isRemoteSession, session.project_path, session.tool, onNotify],
  );

  const handleRevealSelectedInFinder = useCallback(() => {
    if (!selectedFilePath || isRemoteSession) return;
    const full = joinWorkspacePath(session.project_path, selectedFilePath);
    void gatoIpc.openExternal(full, "finder").catch((err) => {
      onNotify(
        `Could not reveal file in Finder: ${err instanceof Error ? err.message : String(err)}`,
        "error",
        session.tool,
      );
    });
  }, [selectedFilePath, isRemoteSession, session.project_path, session.tool, onNotify]);

  const handleMediaNotify = useCallback(
    (message: string, tone?: "info" | "success" | "error") => {
      onNotify(message, tone, session.tool);
    },
    [onNotify, session.tool],
  );

  const rootLabel = useMemo(
    () =>
      formatWorkspaceRootLabel(
        resolvedDirRoot || session.project_path,
        session.title,
      ),
    [resolvedDirRoot, session.project_path, session.title],
  );

  const breadcrumbSegments = useMemo(() => {
    if (!currentDir) return [];
    const parts = currentDir.split("/").filter(Boolean);
    return parts.map((name, idx) => ({
      name,
      path: parts.slice(0, idx + 1).join("/"),
    }));
  }, [currentDir]);

  const rootEntryCount = dirCache[currentDir]?.length ?? 0;

  return (
    <div
      data-testid="file-preview-pane"
      className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden bg-[var(--gato-bg)]"
    >
      {/* Top File Preview Toolbar (100% solid opaque) */}
      <div
        className="shrink-0 h-9 px-3 flex items-center justify-between gap-2 border-b text-xs bg-[var(--gato-surface)]"
        style={{
          borderColor: "var(--gato-border-subtle)",
        }}
      >
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={handleToggleTree}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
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
            <span className="inline-flex items-center gap-1.5 truncate" style={{ color: "var(--gato-dimmed)" }}>
              <span className="truncate font-medium" style={{ color: "var(--gato-text)" }}>
                {rootLabel}
              </span>
              {remoteHostLabel && (
                <span
                  data-testid="file-preview-remote-badge"
                  className="inline-flex items-center gap-1 rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-elevated)] px-1.5 py-0.5 font-mono text-[10px]"
                  style={{ color: "var(--gato-accent)" }}
                >
                  <Server className="w-2.5 h-2.5 shrink-0" />
                  <span className="truncate max-w-[110px]">{remoteHostLabel}</span>
                </span>
              )}
              {rootEntryCount > 0 && (
                <span className="text-[10.5px] tabular-nums">
                  ({rootEntryCount})
                </span>
              )}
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
                  className="inline-flex shrink-0 items-center rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-bg)] p-0.5"
                >
                  <button
                    type="button"
                    onClick={() => setTexViewMode("source")}
                    aria-pressed={texViewMode === "source"}
                    className={`inline-flex h-5 items-center justify-center rounded-full px-2 text-[10.5px] font-medium transition-colors cursor-pointer ${
                      texViewMode === "source"
                        ? "bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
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
                        ? "bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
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
                className="inline-flex items-center gap-1 rounded-lg border border-[var(--gato-accent)] bg-[var(--gato-elevated)] px-2.5 py-0.5 text-[11px] font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                style={{ color: "var(--gato-text)" }}
                title="Insert @path into active agent"
              >
                <AtSign className="w-3 h-3" style={{ color: "var(--gato-accent)" }} />
                <span>Insert @path</span>
              </button>

              <button
                type="button"
                onClick={() => void handleCopyPath()}
                className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                title="Copy relative path"
                style={{ color: "var(--gato-dimmed)" }}
              >
                {copied ? (
                  <Check className="w-3.5 h-3.5" style={{ color: "var(--gato-running)" }} />
                ) : (
                  <Copy className="w-3.5 h-3.5" />
                )}
              </button>

              {/* Local-only external launchers (strictly hidden for remote/SSH sessions) */}
              {!isRemoteSession &&
                (selectedMediaKind !== null ? (
                  <>
                    <button
                      type="button"
                      onClick={() => handleOpenMediaExternally(selectedFilePath)}
                      className="inline-flex items-center gap-1 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-elevated)] px-2 py-0.5 text-[11px] font-medium cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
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
                      className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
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
                    className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
                    title="Open file in external editor"
                    aria-label="Open in Editor"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    <ExternalLink className="w-3.5 h-3.5" />
                  </button>
                ))}
            </>
          )}

          <button
            type="button"
            data-testid="folder-refresh-btn"
            onClick={handleRefreshTree}
            className="p-1 rounded-md cursor-pointer transition-colors hover:bg-[var(--gato-hover)]"
            title="Refresh workspace files"
            aria-label="Refresh workspace files"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw className={`w-3.5 h-3.5 ${rootLoading ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      {/* Main Content */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {showTree && (
          <div
            data-testid="folder-tree-sidebar"
            className="w-64 shrink-0 border-r flex flex-col overflow-hidden bg-[var(--gato-sidebar-bg)]"
            style={{
              borderColor: "var(--gato-border-subtle)",
            }}
          >
            {/* Filter + Tree Controls Toolbar */}
            <div
              className="p-2 border-b flex flex-col gap-1.5"
              style={{ borderColor: "var(--gato-border-subtle)" }}
            >
              <div className="flex items-center gap-1">
                <div
                  className="flex-1 min-w-0 flex items-center gap-1.5 px-2 py-1 rounded-lg border bg-[var(--gato-input-bg)]"
                  style={{
                    borderColor: "var(--gato-border-subtle)",
                  }}
                >
                  <Search
                    className="w-3 h-3 shrink-0"
                    style={{ color: "var(--gato-dimmed)" }}
                  />
                  <input
                    type="text"
                    value={filter}
                    onChange={(e) => handleFilterChange(e.target.value)}
                    placeholder="Filter files…"
                    className="w-full bg-transparent text-xs outline-none"
                    style={{ color: "var(--gato-text)" }}
                  />
                  {filter && (
                    <button
                      type="button"
                      onClick={() => handleFilterChange("")}
                      title="Clear filter"
                      aria-label="Clear filter"
                      className="p-0.5 rounded hover:bg-[var(--gato-hover)] cursor-pointer"
                      style={{ color: "var(--gato-dimmed)" }}
                    >
                      <X className="w-3 h-3" />
                    </button>
                  )}
                </div>

                {/* Show hidden dotfiles toggle */}
                <button
                  type="button"
                  data-testid="folder-toggle-hidden"
                  aria-pressed={showHidden}
                  onClick={handleToggleHidden}
                  title={showHidden ? "Hide dotfiles" : "Show hidden files (.)"}
                  aria-label={showHidden ? "Hide hidden files" : "Show hidden files"}
                  className={`h-7 w-7 shrink-0 inline-flex items-center justify-center rounded-lg border text-[11px] font-mono cursor-pointer transition-colors ${
                    showHidden
                      ? "border-[var(--gato-accent)] bg-[var(--gato-active-bg)] text-[var(--gato-accent)]"
                      : "border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  {showHidden ? (
                    <Eye className="w-3.5 h-3.5" />
                  ) : (
                    <EyeOff className="w-3.5 h-3.5" />
                  )}
                </button>

                {/* Collapse all expanded subfolders */}
                <button
                  type="button"
                  data-testid="folder-collapse-all"
                  onClick={handleCollapseAll}
                  disabled={expandedDirs.size === 0}
                  title="Collapse all folders"
                  aria-label="Collapse all folders"
                  className="h-7 w-7 shrink-0 inline-flex items-center justify-center rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] disabled:opacity-40 cursor-pointer disabled:cursor-default transition-colors"
                >
                  <FoldVertical className="w-3.5 h-3.5" />
                </button>
              </div>

              {/* Clickable Breadcrumb Bar + Up (..) navigation */}
              <div
                data-testid="folder-breadcrumbs"
                className="flex items-center gap-1 min-w-0 text-[11px] font-mono"
              >
                {currentDir !== "" && (
                  <button
                    type="button"
                    data-testid="folder-up-btn"
                    onClick={handleAscendDir}
                    title="Up to parent folder (..)"
                    aria-label="Parent folder"
                    className="shrink-0 inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-text)] hover:bg-[var(--gato-hover)] cursor-pointer transition-colors"
                  >
                    <ArrowUp className="w-3 h-3" />
                    <span>..</span>
                  </button>
                )}

                <div className="flex-1 min-w-0 flex items-center gap-0.5 overflow-x-auto whitespace-nowrap">
                  <button
                    type="button"
                    data-testid="folder-breadcrumb-root"
                    onClick={() => handleDrillIntoDir("")}
                    title={`Workspace root (${rootLabel})`}
                    className={`rounded px-1 py-0.5 truncate cursor-pointer transition-colors hover:bg-[var(--gato-hover)] ${
                      currentDir === ""
                        ? "font-semibold text-[var(--gato-text)]"
                        : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    {rootLabel}
                  </button>

                  {breadcrumbSegments.map((seg, idx) => {
                    const isLast = idx === breadcrumbSegments.length - 1;
                    return (
                      <React.Fragment key={seg.path}>
                        <span style={{ color: "var(--gato-hint)" }}>/</span>
                        <button
                          type="button"
                          data-testid={`folder-breadcrumb-${seg.path}`}
                          onClick={() => handleDrillIntoDir(seg.path)}
                          className={`rounded px-1 py-0.5 cursor-pointer transition-colors hover:bg-[var(--gato-hover)] ${
                            isLast
                              ? "font-semibold text-[var(--gato-text)]"
                              : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                          }`}
                        >
                          {seg.name}
                        </button>
                      </React.Fragment>
                    );
                  })}
                </div>
              </div>
            </div>

            {/* Directory Tree Scroll Container */}
            <div
              ref={fileTreeScrollRef}
              onScroll={handleTreeScroll}
              data-testid="file-preview-tree-scroll"
              className="flex-1 overflow-y-auto p-1.5 flex flex-col gap-0.5"
            >
              {rootError && !dirCache[currentDir] ? (
                <div className="p-2.5 flex flex-col gap-2 text-xs">
                  <span style={{ color: "var(--gato-error)" }}>{rootError}</span>
                  <button
                    type="button"
                    onClick={handleRefreshTree}
                    className="self-start inline-flex items-center gap-1 rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2 py-1 text-[11px] font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
                    style={{ color: "var(--gato-text)" }}
                  >
                    <RefreshCw className="w-3 h-3" />
                    <span>Retry</span>
                  </button>
                </div>
              ) : filter.trim() ? (
                filteredEntries.length === 0 ? (
                  <div
                    className="p-3 text-xs text-center"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    {rootLoading ? "Loading workspace…" : "No matching files"}
                  </div>
                ) : (
                  filteredEntries.map((entry) => {
                    const selected = !entry.is_dir && entry.path === selectedFilePath;
                    const { dir } = splitPath(entry.path);
                    const isCopiedRow = copiedRowPath === entry.path;
                    return (
                      <div
                        key={entry.path}
                        data-testid={`tree-row-${entry.path}`}
                        className="group relative flex items-center rounded-lg transition-colors"
                        style={{
                          backgroundColor: selected
                            ? "var(--gato-active-bg)"
                            : "transparent",
                        }}
                      >
                        <button
                          type="button"
                          onClick={() => {
                            if (entry.is_dir) {
                              handleFilterChange("");
                              handleDrillIntoDir(entry.path);
                            } else {
                              onSelectFile(entry.path);
                            }
                          }}
                          className="flex-1 min-w-0 text-left px-2 py-1 flex items-center gap-2 cursor-pointer"
                        >
                          {entry.is_dir ? (
                            <Folder
                              className="w-3.5 h-3.5 shrink-0"
                              style={{ color: "var(--gato-accent)" }}
                            />
                          ) : (
                            <span
                              className="w-1.5 h-1.5 rounded-full shrink-0"
                              style={{ backgroundColor: extensionDotColor(entry.path) }}
                            />
                          )}
                          <div className="min-w-0 flex-1">
                            <div
                              className="text-xs truncate"
                              style={{
                                color: selected
                                  ? "var(--gato-accent)"
                                  : "var(--gato-text)",
                              }}
                            >
                              {entry.name}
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

                        {/* Per-row quick hover actions */}
                        <div className="shrink-0 pr-1 flex items-center gap-0.5 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 transition-opacity">
                          <button
                            type="button"
                            data-testid={`tree-row-mention-${entry.path}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              handleInsertRowMention(entry);
                            }}
                            title={`Insert @${entry.is_dir ? `${entry.path}/` : entry.path} into chat`}
                            aria-label={`Insert @${entry.path} into chat`}
                            className="p-1 rounded hover:bg-[var(--gato-hover)] cursor-pointer"
                            style={{ color: "var(--gato-accent)" }}
                          >
                            <AtSign className="w-3 h-3" />
                          </button>
                          <button
                            type="button"
                            data-testid={`tree-row-copy-${entry.path}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleCopyRowPath(entry.path);
                            }}
                            title="Copy relative path"
                            aria-label={`Copy path ${entry.path}`}
                            className="p-1 rounded hover:bg-[var(--gato-hover)] cursor-pointer"
                            style={{ color: "var(--gato-dimmed)" }}
                          >
                            {isCopiedRow ? (
                              <Check
                                className="w-3 h-3"
                                style={{ color: "var(--gato-running)" }}
                              />
                            ) : (
                              <Copy className="w-3 h-3" />
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })
                )
              ) : flattenedTreeRows.length === 0 ? (
                <div
                  className="p-3 text-xs text-center"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  {rootLoading ? "Loading folder…" : "Empty folder"}
                </div>
              ) : (
                flattenedTreeRows.map((row) => {
                  const indentPx = 6 + row.depth * 14;
                  if (row.kind === "loading") {
                    return (
                      <div
                        key={`loading:${row.dirPath}`}
                        data-testid={`tree-loading-${row.dirPath}`}
                        className="flex items-center gap-1.5 py-1 pr-2 text-[11px]"
                        style={{
                          paddingLeft: `${indentPx + 14}px`,
                          color: "var(--gato-dimmed)",
                        }}
                      >
                        <RefreshCw className="w-3 h-3 animate-spin shrink-0" />
                        <span>Loading…</span>
                      </div>
                    );
                  }
                  if (row.kind === "error") {
                    return (
                      <div
                        key={`error:${row.dirPath}`}
                        data-testid={`tree-error-${row.dirPath}`}
                        className="flex items-center justify-between gap-1 py-1 pr-2 text-[11px]"
                        style={{
                          paddingLeft: `${indentPx + 14}px`,
                          color: "var(--gato-error)",
                        }}
                      >
                        <span className="truncate" title={row.message}>
                          {row.message}
                        </span>
                        <button
                          type="button"
                          onClick={() =>
                            void loadDirectory(row.dirPath, {
                              allowFlatFallback: false,
                            })
                          }
                          className="shrink-0 underline cursor-pointer"
                        >
                          Retry
                        </button>
                      </div>
                    );
                  }
                  if (row.kind === "empty") {
                    return (
                      <div
                        key={`empty:${row.dirPath}`}
                        className="py-0.5 pr-2 text-[11px] italic"
                        style={{
                          paddingLeft: `${indentPx + 18}px`,
                          color: "var(--gato-hint)",
                        }}
                      >
                        (empty)
                      </div>
                    );
                  }

                  const { entry, expanded } = row;
                  const selected = !entry.is_dir && entry.path === selectedFilePath;
                  const isRowLoading = entry.is_dir && Boolean(loadingDirs[entry.path]);
                  const isCopiedRow = copiedRowPath === entry.path;

                  return (
                    <div
                      key={entry.path}
                      data-testid={`tree-row-${entry.path}`}
                      data-entry-kind={entry.is_dir ? "dir" : "file"}
                      data-expanded={entry.is_dir ? (expanded ? "true" : "false") : undefined}
                      className="group relative flex items-center rounded-lg transition-colors hover:bg-[var(--gato-hover)]"
                      style={{
                        backgroundColor: selected
                          ? "var(--gato-active-bg)"
                          : undefined,
                      }}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          if (entry.is_dir) {
                            handleToggleFolder(entry.path);
                          } else {
                            onSelectFile(entry.path);
                          }
                        }}
                        onDoubleClick={() => {
                          if (entry.is_dir) {
                            handleDrillIntoDir(entry.path);
                          }
                        }}
                        title={
                          entry.is_dir
                            ? `${entry.path} (click to expand, double-click to open folder)`
                            : (() => {
                                const sizeStr = formatCompactBytes(entry.size);
                                return sizeStr
                                  ? `${entry.path} (${sizeStr})`
                                  : entry.path;
                              })()
                        }
                        className="flex-1 min-w-0 text-left py-1 pr-1 flex items-center gap-1.5 cursor-pointer"
                        style={{ paddingLeft: `${indentPx}px` }}
                      >
                        {entry.is_dir ? (
                          <>
                            <span
                              className="w-3.5 h-3.5 shrink-0 inline-flex items-center justify-center"
                              style={{ color: "var(--gato-dimmed)" }}
                            >
                              {isRowLoading ? (
                                <RefreshCw className="w-2.5 h-2.5 animate-spin" />
                              ) : expanded ? (
                                <ChevronDown className="w-3 h-3" />
                              ) : (
                                <ChevronRight className="w-3 h-3" />
                              )}
                            </span>
                            {expanded ? (
                              <FolderOpen
                                className="w-3.5 h-3.5 shrink-0"
                                style={{ color: "var(--gato-accent)" }}
                              />
                            ) : (
                              <Folder
                                className="w-3.5 h-3.5 shrink-0"
                                style={{ color: "var(--gato-accent)" }}
                              />
                            )}
                          </>
                        ) : (
                          <span className="w-3.5 h-3.5 shrink-0 inline-flex items-center justify-center">
                            <span
                              className="w-1.5 h-1.5 rounded-full"
                              style={{ backgroundColor: extensionDotColor(entry.path) }}
                            />
                          </span>
                        )}

                        <span
                          className="text-xs truncate flex-1 min-w-0"
                          style={{
                            color: selected
                              ? "var(--gato-accent)"
                              : entry.name.startsWith(".")
                                ? "var(--gato-dimmed)"
                                : "var(--gato-text)",
                            fontWeight: entry.is_dir ? 500 : 400,
                          }}
                        >
                          {entry.name}
                        </span>

                        {entry.is_symlink && (
                          <Link2
                            className="w-2.5 h-2.5 shrink-0"
                            style={{ color: "var(--gato-hint)" }}
                          />
                        )}
                      </button>

                      {/* Per-row hover quick actions (@mention & copy rel path) */}
                      <div className="shrink-0 pr-1 flex items-center gap-0.5 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 transition-opacity">
                        <button
                          type="button"
                          data-testid={`tree-row-mention-${entry.path}`}
                          onClick={(e) => {
                            e.stopPropagation();
                            handleInsertRowMention(entry);
                          }}
                          title={`Insert @${entry.is_dir ? `${entry.path}/` : entry.path} into chat`}
                          aria-label={`Insert @${entry.path} into chat`}
                          className="p-1 rounded hover:bg-[var(--gato-surface)] cursor-pointer"
                          style={{ color: "var(--gato-accent)" }}
                        >
                          <AtSign className="w-3 h-3" />
                        </button>
                        <button
                          type="button"
                          data-testid={`tree-row-copy-${entry.path}`}
                          onClick={(e) => {
                            e.stopPropagation();
                            void handleCopyRowPath(entry.path);
                          }}
                          title="Copy relative path"
                          aria-label={`Copy path ${entry.path}`}
                          className="p-1 rounded hover:bg-[var(--gato-surface)] cursor-pointer"
                          style={{ color: "var(--gato-dimmed)" }}
                        >
                          {isCopiedRow ? (
                            <Check
                              className="w-3 h-3"
                              style={{ color: "var(--gato-running)" }}
                            />
                          ) : (
                            <Copy className="w-3 h-3" />
                          )}
                        </button>
                      </div>
                    </div>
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
                Expand folders in the browser, double-click any subfolder to drill
                in, or click any line number to insert{" "}
                <span className="font-mono">@path:line</span> into your agent.
              </p>
            </div>
          ) : isRemoteSession && selectedMediaKind !== null ? (
            /* Strict remote-safe media info card: NEVER probes local disk or local media server */
            <div className="h-full flex items-center justify-center p-6">
              <div
                data-testid="remote-media-info-card"
                className="max-w-md w-full rounded-2xl border border-[var(--gato-border)] bg-[var(--gato-elevated)] p-5 flex flex-col gap-3 shadow-sm"
              >
                <div className="flex items-center gap-3">
                  <div className="w-10 h-10 shrink-0 rounded-xl border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] flex items-center justify-center">
                    {selectedMediaKind === "image" ? (
                      <FileImage
                        className="w-5 h-5"
                        style={{ color: "var(--gato-fresh-idle)" }}
                      />
                    ) : selectedMediaKind === "video" ? (
                      <Film
                        className="w-5 h-5"
                        style={{ color: "var(--gato-branch)" }}
                      />
                    ) : (
                      <FileText
                        className="w-5 h-5"
                        style={{ color: "var(--gato-error)" }}
                      />
                    )}
                  </div>
                  <div className="min-w-0 flex-1">
                    <div
                      className="text-sm font-semibold truncate"
                      style={{ color: "var(--gato-text)" }}
                    >
                      {extractMediaFilename(selectedFilePath)}
                    </div>
                    <div
                      className="text-[11px] font-mono truncate"
                      style={{ color: "var(--gato-dimmed)" }}
                    >
                      {remoteHostLabel ? `${remoteHostLabel}:` : ""}
                      {joinWorkspacePath(session.project_path, selectedFilePath)}
                    </div>
                  </div>
                </div>
                <p
                  className="text-xs leading-relaxed"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  Remote {selectedMediaKind} files are not streamed from local
                  disk. Copy the relative path or mention it directly in chat.
                </p>
                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <button
                    type="button"
                    onClick={() => onInsertPathToAgent(`@${selectedFilePath} `)}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--gato-accent)] bg-[var(--gato-surface)] px-3 py-1.5 text-xs font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
                    style={{ color: "var(--gato-text)" }}
                  >
                    <AtSign className="w-3.5 h-3.5" style={{ color: "var(--gato-accent)" }} />
                    <span>Insert @path</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleCopyPath()}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-3 py-1.5 text-xs font-medium cursor-pointer hover:bg-[var(--gato-hover)]"
                    style={{ color: "var(--gato-text)" }}
                  >
                    {copied ? (
                      <Check className="w-3.5 h-3.5" style={{ color: "var(--gato-running)" }} />
                    ) : (
                      <Copy className="w-3.5 h-3.5" />
                    )}
                    <span>{copied ? "Copied" : "Copy path"}</span>
                  </button>
                </div>
              </div>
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
                      activeFullPdf.targetRelOrAbsPath,
                    );
                    void gatoIpc.openExternal(full, "finder").catch((err) => {
                      onNotify(
                        `Could not reveal file in Finder: ${
                          err instanceof Error ? err.message : String(err)
                        }`,
                        "error",
                        session.tool,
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
            <div
              className="p-6 flex items-center gap-2 text-xs"
              style={{ color: "var(--gato-dimmed)" }}
            >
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
