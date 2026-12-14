/**
 * Modern Orca-style Rich Markdown + GFM Table + Inline Media + Chat-Token
 * message renderer for Gato Desktop (`SessionChatView` & `AgentChatDrawer`).
 *
 * Security & performance guarantees:
 * - Pure React AST rendering — NEVER uses `dangerouslySetInnerHTML`.
 * - Backed by the strictly O(N) `markdownParser.ts` AST parser.
 * - Theme-adaptive Liquid Glass styling using `--gato-*` CSS custom properties
 *   (zero `backdrop-blur` on inline tables or repeated rows for 60fps scroll).
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import {
  AlertCircle,
  AlertTriangle,
  ArrowDown,
  ArrowLeftRight,
  ArrowUp,
  ArrowUpDown,
  Check,
  Code2,
  Copy,
  FileCode2,
  FileText,
  Film,
  Image as ImageIcon,
  Info,
  Lightbulb,
  Maximize2,
  Minimize2,
  OctagonAlert,
  Search,
  Table2,
  X,
} from "lucide-react";
import { gatoIpc } from "../lib/ipc";
import {
  extractCodeSpanMedia,
  inlineNodesToPlainText,
  parseMarkdown,
  sanitizeHrefUrl,
  tableToCsv,
  tableToMarkdown,
  type BlockNode,
  type CalloutKind,
  type InlineNode,
  type ListItemNode,
  type ListNode,
  type MediaAttachment,
  type MediaBlockNode,
  type ParagraphNode,
  type TableAlign,
  type TableNode,
} from "../lib/markdownParser";
import {
  buildGatoMediaUrl,
  detectMediaKind,
  extractMediaFilename,
  formatFileSize,
  isRemoteMediaUrl,
  resolveLocalMediaSafe,
  splitMediaFragment,
  stripFileScheme,
  subscribeMediaServerConfig,
  type LocalMediaInfo,
  type MediaKind,
} from "../lib/mediaUrl";
import { InlineMediaCard, MediaLightboxModal } from "./InlineMediaCard";
import {
  DisplayMath,
  InlineMath,
  stripOuterMathDelimiters,
} from "./MathBlock";

export interface RichMessageContentProps {
  content: string;
  sessionRoot?: string;
  artifactDir?: string;
  chatTokens?: boolean;
  sshHost?: string;
  onInspectGallery?: (src: string) => void;
  onJumpToMessage?: (seq: number) => void;
  onMentionClick?: (mention: string, meta?: { shiftKey?: boolean }) => void;
  onOpenFile?: (path: string) => void;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
  className?: string;
}

export const MAX_INLINE_MEDIA_CARDS = 8;

const MAX_HIGHLIGHT_LINES = 400;
const MAX_HIGHLIGHT_LINE_LEN = 600;
const TABLE_FILTER_ROW_THRESHOLD = 8;

// ============================================================================
// Clipboard & Syntax Tinting Helpers (Strictly O(N), Zero External Deps)
// ============================================================================

async function copyToClipboard(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to execCommand fallback
  }
  try {
    if (typeof document !== "undefined") {
      const textarea = document.createElement("textarea");
      textarea.value = text;
      textarea.setAttribute("readonly", "");
      textarea.style.position = "fixed";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(textarea);
      return ok;
    }
  } catch {
    // Ignore clipboard error
  }
  return false;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Normalizes `file://` URLs and local file markdown links into a clean filesystem
 * path suitable for `onOpenFile` / `gatoIpc.openExternal` (stripping `file://`,
 * `#L10-L20` line fragments, and decoding percent-encoded characters).
 */
export function stripLocalFileHref(href: string): string {
  let out = href.trim();
  if (/^file:\/\//i.test(out)) {
    out = out.replace(/^file:\/\/(?:localhost)?/i, "");
    if (/^\/[A-Za-z]:[\\/]/.test(out)) {
      out = out.slice(1);
    }
    out = out.replace(/[?#].*$/, "");
    try {
      out = decodeURIComponent(out);
    } catch {
      // Keep raw path if percent-encoding is malformed
    }
    return out;
  }
  return out.replace(/#L?\d+(?:-L?\d+)?$/i, "");
}

const CODE_TOKEN_RE =
  /(\/\/.*$|#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b(?:const|let|var|function|fn|pub|struct|enum|impl|trait|match|return|if|else|for|while|loop|async|await|import|export|from|type|interface|class|extends|implements|def|use|mod|where|mut|ref|try|catch|finally|throw|new|switch|case|default|break|continue|in|of|as|yield|package|func|go|defer|select|chan|true|false|null|undefined|None|Some|Ok|Err|self|Self|this|super)\b|\b(?:0x[0-9a-fA-F]+|\d+(?:\.\d+)?)\b)/g;

const CODE_KEYWORDS = new Set([
  "const",
  "let",
  "var",
  "function",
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
  "extends",
  "implements",
  "def",
  "use",
  "mod",
  "where",
  "mut",
  "ref",
  "try",
  "catch",
  "finally",
  "throw",
  "new",
  "switch",
  "case",
  "default",
  "break",
  "continue",
  "in",
  "of",
  "as",
  "yield",
  "package",
  "func",
  "go",
  "defer",
  "select",
  "chan",
  "self",
  "Self",
  "this",
  "super",
]);

const CODE_LITERALS = new Set([
  "true",
  "false",
  "null",
  "undefined",
  "None",
  "Some",
  "Ok",
  "Err",
]);

function renderSyntaxTintedLine(line: string): ReactNode {
  if (line.length === 0) return "\u00A0";
  if (line.length > MAX_HIGHLIGHT_LINE_LEN) return line;

  const nodes: ReactNode[] = [];
  CODE_TOKEN_RE.lastIndex = 0;
  let lastIdx = 0;
  let keyIdx = 0;
  let match: RegExpExecArray | null;

  while ((match = CODE_TOKEN_RE.exec(line)) !== null) {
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
    } else if (CODE_KEYWORDS.has(token)) {
      color = "var(--gato-branch)";
    } else if (CODE_LITERALS.has(token)) {
      color = "var(--gato-accent)";
    } else if (/^\d/.test(token)) {
      color = "var(--gato-waiting)";
    }

    if (color) {
      nodes.push(
        <span key={keyIdx} style={{ color }}>
          {token}
        </span>,
      );
      keyIdx += 1;
    } else {
      nodes.push(token);
    }
    lastIdx = match.index + token.length;
  }

  if (lastIdx < line.length) {
    nodes.push(line.slice(lastIdx));
  }
  return nodes.length > 0 ? nodes : line;
}

const LATEX_TOKEN_RE =
  /((?<!\\)%.*$|\\[a-zA-Z]+\*?|\\[\\{}[\]$%&#_^~]|[{}])/g;

function renderLatexSyntaxLine(line: string): ReactNode {
  if (line.length === 0) return "\u00A0";
  if (line.length > MAX_HIGHLIGHT_LINE_LEN) return line;

  const nodes: ReactNode[] = [];
  LATEX_TOKEN_RE.lastIndex = 0;
  let lastIdx = 0;
  let keyIdx = 0;
  let match: RegExpExecArray | null;

  while ((match = LATEX_TOKEN_RE.exec(line)) !== null) {
    if (match.index > lastIdx) {
      nodes.push(line.slice(lastIdx, match.index));
    }
    const token = match[0];
    let color: string | undefined;
    if (token.startsWith("%")) {
      color = "var(--gato-dimmed)";
    } else if (token.startsWith("\\")) {
      color = "var(--gato-branch)";
    } else if (token === "{" || token === "}") {
      color = "var(--gato-hint)";
    }

    if (color) {
      nodes.push(
        <span key={keyIdx} style={{ color }}>
          {token}
        </span>,
      );
      keyIdx += 1;
    } else {
      nodes.push(token);
    }
    lastIdx = match.index + token.length;
  }

  if (lastIdx < line.length) {
    nodes.push(line.slice(lastIdx));
  }
  return nodes.length > 0 ? nodes : line;
}

const LATEX_DOCUMENT_CMD_RE =
  /\\(?:documentclass|usepackage|begin\{document\}|end\{document\}|section\*?|subsection\*?|subsubsection\*?|chapter\*?|part\*?|paragraph\*?|maketitle|title|author|date|bibliography|bibliographystyle|tableofcontents|newcommand|renewcommand|newtheorem|input|include|begin\{(?:figure|table|itemize|enumerate|tabular|tikzpicture|verbatim|lstlisting)\*?\})\b/;

const LATEX_MATH_ENV_RE =
  /\\begin\{(?:equation|align|gather|multline|eqnarray|cases|dcases|rcases|matrix|bmatrix|pmatrix|vmatrix|Bmatrix|Vmatrix|aligned|gathered|split|array)\*?\}/;

const LATEX_MATH_MACRO_RE =
  /\\(?:frac|dfrac|tfrac|sqrt|sum|prod|int|iint|iiint|oint|lim|inf|sup|max|min|arg|log|ln|exp|sin|cos|tan|alpha|beta|gamma|delta|epsilon|varepsilon|theta|lambda|mu|nu|pi|rho|sigma|tau|phi|varphi|psi|omega|Gamma|Delta|Theta|Lambda|Pi|Sigma|Phi|Psi|Omega|partial|nabla|infty|cdot|cdots|ldots|times|otimes|oplus|pm|mp|leq|geq|le|ge|neq|ne|approx|equiv|sim|simeq|propto|subset|subseteq|in|notin|forall|exists|rightarrow|leftarrow|Rightarrow|Leftarrow|iff|mapsto|to|mathbb|mathcal|mathbf|mathrm|mathsf|mathfrak|boldsymbol|bm|hat|bar|tilde|vec|dot|ddot|overline|underline|operatorname|left|right)\b/;

/**
 * Returns true when a fenced `latex` / `tex` snippet represents pure renderable
 * math rather than a full LaTeX document (`\documentclass`, `\section`, etc.).
 */
export function looksLikePureLatexMath(value: string): boolean {
  const trimmed = value.trim();
  if (!trimmed) return false;
  if (LATEX_DOCUMENT_CMD_RE.test(trimmed)) return false;
  if (LATEX_MATH_ENV_RE.test(trimmed)) return true;
  if (LATEX_MATH_MACRO_RE.test(trimmed)) return true;
  if (
    trimmed.length > 4 &&
    ((trimmed.startsWith("$$") && trimmed.endsWith("$$")) ||
      (trimmed.startsWith("\\[") && trimmed.endsWith("\\]")))
  ) {
    return true;
  }
  return false;
}

// ============================================================================
// GFM Table Sorting, Filtering & Card (Zero backdrop-blur on inline rows)
// ============================================================================

const NUMERIC_CELL_RE =
  /^[+-]?[$€£¥]?[\d,]+(?:\.\d+)?(?:\s?(?:%|ms|s|us|µs|μs|ns|px|B|KB|MB|GB|TB|KiB|MiB|GiB|TiB|x))?$/i;

const NATURAL_COLLATOR = new Intl.Collator(undefined, {
  numeric: true,
  sensitivity: "base",
});

type ParsedCellValue =
  | { category: "number"; value: number }
  | { category: "duration"; value: number }
  | { category: "bytes"; value: number };

const DURATION_UNITS: Record<string, number> = {
  ns: 1e-6,
  us: 1e-3,
  "µs": 1e-3,
  "μs": 1e-3,
  ms: 1,
  s: 1000,
  sec: 1000,
  secs: 1000,
  m: 60_000,
  min: 60_000,
  mins: 60_000,
  h: 3_600_000,
  hr: 3_600_000,
  hrs: 3_600_000,
};

const BYTE_UNITS: Record<string, number> = {
  b: 1,
  kb: 1024,
  kib: 1024,
  mb: 1024 ** 2,
  mib: 1024 ** 2,
  gb: 1024 ** 3,
  gib: 1024 ** 3,
  tb: 1024 ** 4,
  tib: 1024 ** 4,
};

const COMPARABLE_VALUE_RE =
  /^([+-]?)\s*[$€£¥]?\s*([\d,]+(?:\.\d+)?)\s*(%|x|px|ns|us|µs|μs|ms|secs?|mins?|hrs?|s|m|h|kib|mib|gib|tib|kb|mb|gb|tb|b)?$/i;

function parseComparableCell(raw: string): ParsedCellValue | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 40) return null;
  const match = COMPARABLE_VALUE_RE.exec(trimmed);
  if (!match) return null;
  const sign = match[1] === "-" ? -1 : 1;
  const num = Number(match[2].replace(/,/g, ""));
  if (!Number.isFinite(num)) return null;
  const signed = sign * num;
  const unit = (match[3] ?? "").toLowerCase();
  if (!unit || unit === "%" || unit === "x" || unit === "px") {
    return { category: "number", value: signed };
  }
  if (unit in DURATION_UNITS) {
    return { category: "duration", value: signed * DURATION_UNITS[unit] };
  }
  if (unit in BYTE_UNITS) {
    return { category: "bytes", value: signed * BYTE_UNITS[unit] };
  }
  return { category: "number", value: signed };
}

function compareTableCellText(aRaw: string, bRaw: string): number {
  const a = aRaw.trim();
  const b = bRaw.trim();
  if (a === b) return 0;

  const parsedA = parseComparableCell(a);
  const parsedB = parseComparableCell(b);
  if (parsedA && parsedB && parsedA.category === parsedB.category) {
    if (parsedA.value !== parsedB.value) {
      return parsedA.value - parsedB.value;
    }
  }
  return NATURAL_COLLATOR.compare(a, b);
}

function alignmentClass(align: TableAlign): string {
  switch (align) {
    case "center":
      return "text-center";
    case "right":
      return "text-right";
    case "left":
    default:
      return "text-left";
  }
}

function alignmentJustifyClass(align: TableAlign): string {
  switch (align) {
    case "center":
      return "justify-center";
    case "right":
      return "justify-end";
    case "left":
    default:
      return "justify-start";
  }
}

interface RichTableCardProps {
  node: TableNode;
  renderInlines: (nodes: InlineNode[]) => ReactNode;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
}

type SortState = { col: number; dir: "asc" | "desc" } | null;

const RichTableCard = memo(function RichTableCard({
  node,
  renderInlines,
  onNotify,
}: RichTableCardProps) {
  const [wide, setWide] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);
  const [copiedMode, setCopiedMode] = useState<"md" | "csv" | null>(null);
  const [sortState, setSortState] = useState<SortState>(null);
  const [filterQuery, setFilterQuery] = useState("");
  const [scrollEdges, setScrollEdges] = useState<{ left: boolean; right: boolean }>({
    left: false,
    right: false,
  });

  const scrollElRef = useRef<HTMLDivElement | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  // Close fullscreen table modal on Escape
  useEffect(() => {
    if (!fullscreen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setFullscreen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fullscreen]);

  const updateScrollEdges = useCallback(() => {
    const el = scrollElRef.current;
    if (!el) return;
    const maxScrollLeft = el.scrollWidth - el.clientWidth;
    if (maxScrollLeft <= 2) {
      setScrollEdges((prev) =>
        prev.left || prev.right ? { left: false, right: false } : prev,
      );
      return;
    }
    const left = el.scrollLeft > 2;
    const right = el.scrollLeft < maxScrollLeft - 2;
    setScrollEdges((prev) =>
      prev.left === left && prev.right === right ? prev : { left, right },
    );
  }, []);

  useEffect(() => {
    updateScrollEdges();
    const el = scrollElRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => updateScrollEdges());
    ro.observe(el);
    return () => ro.disconnect();
  }, [updateScrollEdges, wide, node]);

  const rowCount = node.rows.length;
  const colCount = node.headers.length;
  const showInlineFilter = rowCount > TABLE_FILTER_ROW_THRESHOLD;

  // Precompute plain cell strings once per table AST for O(R*C) sorting & filtering
  const indexedRows = useMemo(
    () =>
      node.rows.map((cells, originalIndex) => {
        const plainCells = cells.map((cell) => inlineNodesToPlainText(cell).trim());
        const searchBlob = plainCells.join("\0").toLowerCase();
        return { originalIndex, cells, plainCells, searchBlob };
      }),
    [node.rows],
  );

  const visibleRows = useMemo(() => {
    const query = filterQuery.trim().toLowerCase();
    const filtered = query
      ? indexedRows.filter((row) => row.searchBlob.includes(query))
      : indexedRows;

    if (!sortState) return filtered;

    const { col, dir } = sortState;
    const factor = dir === "asc" ? 1 : -1;
    return [...filtered].sort((a, b) => {
      const aText = a.plainCells[col] ?? "";
      const bText = b.plainCells[col] ?? "";
      const aEmpty = aText.length === 0;
      const bEmpty = bText.length === 0;
      if (aEmpty && bEmpty) return a.originalIndex - b.originalIndex;
      if (aEmpty) return 1;
      if (bEmpty) return -1;
      const cmp = compareTableCellText(aText, bText);
      return cmp !== 0 ? cmp * factor : a.originalIndex - b.originalIndex;
    });
  }, [indexedRows, filterQuery, sortState]);

  const handleToggleSort = useCallback((colIdx: number) => {
    setSortState((prev) => {
      if (!prev || prev.col !== colIdx) {
        return { col: colIdx, dir: "asc" };
      }
      if (prev.dir === "asc") {
        return { col: colIdx, dir: "desc" };
      }
      return null;
    });
  }, []);

  const handleCopy = useCallback(
    (mode: "md" | "csv") => {
      const payload = mode === "md" ? tableToMarkdown(node) : tableToCsv(node);
      void copyToClipboard(payload).then((ok) => {
        if (ok) {
          setCopiedMode(mode);
          onNotify?.(
            mode === "md" ? "Copied table as Markdown" : "Copied table as CSV",
            "success",
          );
          if (timerRef.current) clearTimeout(timerRef.current);
          timerRef.current = setTimeout(() => setCopiedMode(null), 1600);
        } else {
          onNotify?.("Failed to copy table", "error");
        }
      });
    },
    [node, onNotify],
  );

  const toolbarBtnClass =
    "inline-flex h-6 items-center gap-1 rounded-full border border-transparent px-2 text-[10.5px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-border-rgb)/0.28)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer";

  const isFiltered = filterQuery.trim().length > 0;
  const countSummary = isFiltered
    ? `${visibleRows.length} / ${rowCount} ${rowCount === 1 ? "row" : "rows"} × ${colCount} ${colCount === 1 ? "col" : "cols"}`
    : `${rowCount} ${rowCount === 1 ? "row" : "rows"} × ${colCount} ${colCount === 1 ? "col" : "cols"}`;

  const renderTableElement = (isFullscreenView: boolean) => (
    <table className="w-full border-collapse text-[13px] leading-snug tabular-nums">
      <thead className="sticky top-0 z-[1] bg-[var(--gato-surface)]">
        <tr className="border-b border-[rgb(var(--gato-border-rgb)/0.24)]">
          {node.headers.map((headerCell, colIdx) => {
            const align = node.alignments[colIdx] ?? null;
            const isSorted = sortState?.col === colIdx;
            const sortDir = isSorted ? sortState.dir : null;
            return (
              <th
                key={colIdx}
                scope="col"
                data-align={align ?? "left"}
                aria-sort={
                  sortDir === "asc"
                    ? "ascending"
                    : sortDir === "desc"
                      ? "descending"
                      : "none"
                }
                className={`whitespace-nowrap px-3.5 py-2 text-[11.5px] font-semibold tracking-tight text-[var(--gato-dimmed)] ${alignmentClass(
                  align,
                )}`}
              >
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    handleToggleSort(colIdx);
                  }}
                  className={`inline-flex w-full items-center gap-1.5 rounded-md py-0.5 text-left transition-colors hover:text-[var(--gato-text)] cursor-pointer ${alignmentJustifyClass(
                    align,
                  )} ${isSorted ? "text-[var(--gato-accent)]" : ""}`}
                  title={
                    sortDir === "asc"
                      ? "Sorted ascending — click for descending"
                      : sortDir === "desc"
                        ? "Sorted descending — click to clear sort"
                        : "Click to sort column"
                  }
                >
                  <span>{renderInlines(headerCell)}</span>
                  {sortDir === "asc" ? (
                    <ArrowUp className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
                  ) : sortDir === "desc" ? (
                    <ArrowDown className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
                  ) : (
                    <ArrowUpDown className="h-3 w-3 shrink-0 opacity-35 transition-opacity group-hover/table:opacity-65" />
                  )}
                </button>
              </th>
            );
          })}
        </tr>
      </thead>
      <tbody className="divide-y divide-[rgb(var(--gato-border-rgb)/0.14)]">
        {visibleRows.length === 0 ? (
          <tr>
            <td
              colSpan={Math.max(1, colCount)}
              className="px-4 py-6 text-center font-mono text-xs text-[var(--gato-dimmed)]"
            >
              No rows matching &ldquo;{filterQuery.trim()}&rdquo;
            </td>
          </tr>
        ) : (
          visibleRows.map((row) => (
            <tr
              key={row.originalIndex}
              className="odd:bg-transparent even:bg-[var(--gato-surface)] transition-colors hover:bg-[var(--gato-hover)]"
            >
              {row.cells.map((cell, colIdx) => {
                const align = node.alignments[colIdx] ?? null;
                const plain = row.plainCells[colIdx] ?? "";
                const isNumeric =
                  align === "right" ||
                  (plain.length > 0 &&
                    plain.length <= 28 &&
                    NUMERIC_CELL_RE.test(plain));
                return (
                  <td
                    key={colIdx}
                    data-align={align ?? "left"}
                    className={`px-3.5 py-2 align-top text-[var(--gato-text)] ${alignmentClass(
                      align,
                    )} ${isNumeric ? "font-mono text-[12px] tabular-nums" : ""} ${
                      isFullscreenView || wide ? "whitespace-nowrap" : ""
                    }`}
                  >
                    {renderInlines(cell)}
                  </td>
                );
              })}
            </tr>
          ))
        )}
      </tbody>
    </table>
  );

  const renderFilterInput = (compact: boolean) => (
    <div
      className={`relative flex items-center ${compact ? "w-36 sm:w-44" : "w-56"}`}
      onClick={(e) => e.stopPropagation()}
    >
      <Search className="pointer-events-none absolute left-2 h-3 w-3 text-[var(--gato-hint)]" />
      <input
        type="search"
        value={filterQuery}
        onChange={(e) => setFilterQuery(e.target.value)}
        placeholder="Filter rows…"
        aria-label="Filter table rows"
        className="h-6 w-full rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[var(--gato-bg)] pl-6 pr-6 font-mono text-[11px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[rgb(var(--gato-accent-rgb)/0.5)] focus:outline-none"
      />
      {filterQuery && (
        <button
          type="button"
          onClick={() => setFilterQuery("")}
          aria-label="Clear table filter"
          className="absolute right-1.5 inline-flex h-4 w-4 items-center justify-center rounded-full text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
        >
          <X className="h-2.5 w-2.5" />
        </button>
      )}
    </div>
  );

  return (
    <>
      <div className="gato-table-shell my-3">
        <div
          data-rich-table="true"
          data-table-wide={wide ? "true" : "false"}
          className="group/table w-full overflow-hidden rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[var(--gato-surface)] transition-[border-color,box-shadow] duration-200 hover:border-[rgb(var(--gato-border-rgb)/0.38)]"
        >
          {/* Slim Editorial Table Header */}
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.18)] bg-[var(--gato-surface)] px-3.5 py-1.5">
            <div className="flex flex-wrap items-center gap-2">
              <div className="flex items-center gap-1.5 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                <Table2 className="h-3 w-3 opacity-75" />
                <span>{countSummary}</span>
              </div>
              {showInlineFilter && renderFilterInput(true)}
            </div>

            <div className="flex items-center gap-0.5 opacity-75 transition-opacity duration-150 group-hover/table:opacity-100 focus-within:opacity-100">
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  handleCopy("md");
                }}
                aria-label="Copy table as Markdown"
                className={toolbarBtnClass}
              >
                {copiedMode === "md" ? (
                  <Check className="h-3 w-3 text-[var(--gato-running)]" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                <span>Copy MD</span>
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  handleCopy("csv");
                }}
                aria-label="Copy table as CSV"
                className={toolbarBtnClass}
              >
                {copiedMode === "csv" ? (
                  <Check className="h-3 w-3 text-[var(--gato-running)]" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                <span>Copy CSV</span>
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setWide((w) => !w);
                }}
                aria-label={wide ? "Reset table width" : "Expand table width"}
                aria-pressed={wide}
                className={`${toolbarBtnClass} ${
                  wide
                    ? "!border-[rgb(var(--gato-accent-rgb)/0.42)] !bg-[rgb(var(--gato-accent-rgb)/0.14)] !text-[var(--gato-accent)]"
                    : ""
                }`}
              >
                {wide ? (
                  <Minimize2 className="h-3 w-3" />
                ) : (
                  <ArrowLeftRight className="h-3 w-3" />
                )}
                <span>{wide ? "Compact" : "Wide"}</span>
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setFullscreen(true);
                }}
                aria-label="Fullscreen table"
                title="Fullscreen table"
                className={toolbarBtnClass}
              >
                <Maximize2 className="h-3 w-3" />
              </button>
            </div>
          </div>

          {/* Scrollable Table Body with Edge Fade Indicators (zero backdrop-blur) */}
          <div className="relative">
            {scrollEdges.left && (
              <div
                aria-hidden="true"
                data-scroll-fade-left="true"
                className="gato-table-scroll-fade-left pointer-events-none absolute inset-y-0 left-0 z-[2] w-6"
              />
            )}
            {scrollEdges.right && (
              <div
                aria-hidden="true"
                data-scroll-fade-right="true"
                className="gato-table-scroll-fade-right pointer-events-none absolute inset-y-0 right-0 z-[2] w-6"
              />
            )}
            <div
              ref={scrollElRef}
              onScroll={updateScrollEdges}
              className={`${wide ? "max-h-[680px]" : "max-h-[520px]"} overflow-auto`}
            >
              {renderTableElement(false)}
            </div>
          </div>
        </div>
      </div>

      {/* Portaled Fullscreen Table Modal (solid opaque surface, zero blur) */}
      {fullscreen &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            role="dialog"
            aria-modal="true"
            aria-label="Fullscreen table"
            data-testid="table-fullscreen-modal"
            onClick={() => setFullscreen(false)}
            className="fixed inset-0 z-[100] flex items-center justify-center bg-black/75 p-4 sm:p-6"
          >
            <div
              onClick={(e) => e.stopPropagation()}
              className="flex max-h-[92vh] w-full max-w-[min(96vw,1360px)] flex-col overflow-hidden rounded-2xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] shadow-[var(--glass-shadow)]"
            >
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-4 py-2.5">
                <div className="flex flex-wrap items-center gap-3">
                  <div className="flex items-center gap-1.5 font-mono text-xs tabular-nums text-[var(--gato-text)]">
                    <Table2 className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                    <span>{countSummary}</span>
                  </div>
                  {rowCount > 0 && renderFilterInput(false)}
                </div>

                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => handleCopy("md")}
                    aria-label="Copy fullscreen table as Markdown"
                    className={toolbarBtnClass}
                  >
                    {copiedMode === "md" ? (
                      <Check className="h-3 w-3 text-[var(--gato-running)]" />
                    ) : (
                      <Copy className="h-3 w-3" />
                    )}
                    <span>Copy MD</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => handleCopy("csv")}
                    aria-label="Copy fullscreen table as CSV"
                    className={toolbarBtnClass}
                  >
                    {copiedMode === "csv" ? (
                      <Check className="h-3 w-3 text-[var(--gato-running)]" />
                    ) : (
                      <Copy className="h-3 w-3" />
                    )}
                    <span>Copy CSV</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setFullscreen(false)}
                    aria-label="Close fullscreen table"
                    title="Close (Esc)"
                    className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.36)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-error-rgb)/0.5)] hover:text-[var(--gato-text)] cursor-pointer"
                  >
                    <X className="h-4 w-4" />
                  </button>
                </div>
              </div>

              <div className="max-h-[82vh] flex-1 overflow-auto">
                {renderTableElement(true)}
              </div>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
});

// ============================================================================
// Syntax-Tinted Fenced Code Block
// ============================================================================

interface RichCodeBlockProps {
  lang: string;
  value: string;
  closed: boolean;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
}

const RichCodeBlock = memo(function RichCodeBlock({
  lang,
  value,
  closed,
  onNotify,
}: RichCodeBlockProps) {
  const normalizedLang = lang.toLowerCase();
  const isMathFence = normalizedLang === "math";
  const isLatexFence = normalizedLang === "latex" || normalizedLang === "tex";
  const canRenderMath = useMemo(
    () => isMathFence || (isLatexFence && looksLikePureLatexMath(value)),
    [isMathFence, isLatexFence, value],
  );

  const [viewMode, setViewMode] = useState<"rendered" | "source">(() =>
    isMathFence ? "rendered" : "source",
  );
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  const showRendered = canRenderMath && viewMode === "rendered";

  const lines = useMemo(() => (value.length === 0 ? [""] : value.split("\n")), [value]);
  const lineCount = lines.length;
  const shouldHighlight = lineCount <= MAX_HIGHLIGHT_LINES;
  const useLatexTint = isMathFence || isLatexFence;

  const handleCopy = useCallback(() => {
    void copyToClipboard(value).then((ok) => {
      if (ok) {
        setCopied(true);
        onNotify?.("Copied code", "success");
        if (timerRef.current) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => setCopied(false), 1600);
      } else {
        onNotify?.("Failed to copy code", "error");
      }
    });
  }, [value, onNotify]);

  const renderMathModePill = () => {
    if (!canRenderMath) return null;
    if (isMathFence) {
      return (
        <div
          role="group"
          aria-label="Math display mode"
          className="inline-flex h-6 items-center rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[var(--gato-bg)] p-0.5 text-[10.5px] font-medium"
        >
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              setViewMode("source");
            }}
            aria-pressed={!showRendered}
            className={`inline-flex h-5 items-center rounded-full px-2 transition-colors cursor-pointer ${
              !showRendered
                ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)]"
                : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
            }`}
          >
            Source
          </button>
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              setViewMode("rendered");
            }}
            aria-pressed={showRendered}
            className={`inline-flex h-5 items-center rounded-full px-2 transition-colors cursor-pointer ${
              showRendered
                ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)]"
                : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
            }`}
          >
            Rendered
          </button>
        </div>
      );
    }

    return (
      <button
        type="button"
        onClick={(e) => {
          e.stopPropagation();
          setViewMode((prev) => (prev === "rendered" ? "source" : "rendered"));
        }}
        aria-label={showRendered ? "Show LaTeX source" : "Render LaTeX math"}
        aria-pressed={showRendered}
        className="inline-flex h-6 items-center rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[var(--gato-bg)] px-2 text-[10.5px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.4)] hover:text-[var(--gato-text)] cursor-pointer"
      >
        {showRendered ? "Source" : "Render"}
      </button>
    );
  };

  if (showRendered) {
    return (
      <DisplayMath
        tex={stripOuterMathDelimiters(value)}
        copyText={value}
        streaming={!closed}
        headerAction={renderMathModePill()}
        onNotify={onNotify}
      />
    );
  }

  return (
    <div
      data-rich-code="true"
      data-code-lang={lang || "text"}
      data-code-streaming={!closed ? "true" : undefined}
      className="my-3 overflow-hidden rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[var(--gato-bg)]"
    >
      <div className="flex items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.16)] bg-[var(--gato-surface)] px-4 py-1.5">
        <div className="flex items-center gap-2">
          <span className="inline-flex items-center gap-1.5 font-mono text-[11px] font-medium text-[var(--gato-dimmed)]">
            <Code2 className="h-3 w-3 opacity-70" />
            {lang || "text"}
          </span>
          <span className="font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
            {lineCount} {lineCount === 1 ? "line" : "lines"}
          </span>
          {!closed && (
            <span className="inline-flex items-center gap-1 font-mono text-[10px] text-[var(--gato-waiting)]">
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--gato-waiting)]" />
              streaming
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          {renderMathModePill()}
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              handleCopy();
            }}
            aria-label="Copy code"
            className="inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            {copied ? (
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
        </div>
      </div>

      <pre className="m-0 overflow-x-auto px-4 py-3 font-mono text-[12.5px] leading-[1.6] text-[var(--gato-text)]">
        <code>
          {shouldHighlight
            ? lines.map((line, idx) => (
                <span key={idx} className="block">
                  {useLatexTint
                    ? renderLatexSyntaxLine(line)
                    : renderSyntaxTintedLine(line)}
                </span>
              ))
            : value}
        </code>
      </pre>
    </div>
  );
});

// ============================================================================
// Callout Styling Helper
// ============================================================================

function getCalloutStyle(callout: CalloutKind): {
  label: string;
  Icon: typeof Info;
  containerClass: string;
  titleClass: string;
} {
  switch (callout) {
    case "note":
      return {
        label: "Note",
        Icon: Info,
        containerClass:
          "border-l-[var(--gato-accent)] bg-[rgb(var(--gato-accent-rgb)/0.09)] border-[rgb(var(--gato-accent-rgb)/0.24)]",
        titleClass: "text-[var(--gato-accent)]",
      };
    case "tip":
      return {
        label: "Tip",
        Icon: Lightbulb,
        containerClass:
          "border-l-[var(--gato-running)] bg-[rgb(var(--gato-running-rgb)/0.09)] border-[rgb(var(--gato-running-rgb)/0.24)]",
        titleClass: "text-[var(--gato-running)]",
      };
    case "important":
      return {
        label: "Important",
        Icon: AlertCircle,
        containerClass:
          "border-l-[var(--gato-branch)] bg-[rgb(var(--gato-accent-rgb)/0.09)] border-[rgb(var(--gato-border-rgb)/0.38)]",
        titleClass: "text-[var(--gato-branch)]",
      };
    case "warning":
      return {
        label: "Warning",
        Icon: AlertTriangle,
        containerClass:
          "border-l-[var(--gato-waiting)] bg-[rgb(var(--gato-waiting-rgb)/0.1)] border-[rgb(var(--gato-waiting-rgb)/0.28)]",
        titleClass: "text-[var(--gato-waiting)]",
      };
    case "caution":
      return {
        label: "Caution",
        Icon: OctagonAlert,
        containerClass:
          "border-l-[var(--gato-error)] bg-[rgb(var(--gato-error-rgb)/0.1)] border-[rgb(var(--gato-error-rgb)/0.28)]",
        titleClass: "text-[var(--gato-error)]",
      };
  }
}

// ============================================================================
// Recursive Media Deduplication & Per-Message Cap Plan
// ============================================================================

interface BlockMediaPlan {
  standaloneStatus: Map<MediaBlockNode, "card" | "overflow" | "duplicate">;
  paragraphCards: Map<ParagraphNode, MediaAttachment[]>;
  paragraphOverflow: Map<ParagraphNode, MediaAttachment[]>;
  listItemCards: Map<ListItemNode, MediaAttachment[]>;
  listItemOverflow: Map<ListItemNode, MediaAttachment[]>;
}

function buildBlockMediaPlan(blocks: BlockNode[]): BlockMediaPlan {
  const seen = new Set<string>();
  const standaloneStatus = new Map<MediaBlockNode, "card" | "overflow" | "duplicate">();
  const paragraphCards = new Map<ParagraphNode, MediaAttachment[]>();
  const paragraphOverflow = new Map<ParagraphNode, MediaAttachment[]>();
  const listItemCards = new Map<ListItemNode, MediaAttachment[]>();
  const listItemOverflow = new Map<ListItemNode, MediaAttachment[]>();
  let cardCount = 0;

  const allocateAttachments = (
    attachments: MediaAttachment[],
  ): { cards: MediaAttachment[]; overflow: MediaAttachment[] } => {
    const cards: MediaAttachment[] = [];
    const overflow: MediaAttachment[] = [];
    for (const att of attachments) {
      const key = stripFileScheme(att.src.trim());
      if (!key || seen.has(key)) continue;
      seen.add(key);
      if (cardCount < MAX_INLINE_MEDIA_CARDS) {
        cards.push(att);
        cardCount += 1;
      } else {
        overflow.push(att);
      }
    }
    return { cards, overflow };
  };

  const walkList = (list: ListNode) => {
    for (const item of list.items) {
      if (item.attachments.length > 0) {
        const { cards, overflow } = allocateAttachments(item.attachments);
        if (cards.length > 0) listItemCards.set(item, cards);
        if (overflow.length > 0) listItemOverflow.set(item, overflow);
      }
      for (const childList of item.children) {
        walkList(childList);
      }
    }
  };

  const walkBlocks = (list: BlockNode[]) => {
    for (const block of list) {
      if (block.type === "media") {
        const key = stripFileScheme(block.src.trim());
        if (!key || seen.has(key)) {
          standaloneStatus.set(block, "duplicate");
        } else {
          seen.add(key);
          if (cardCount < MAX_INLINE_MEDIA_CARDS) {
            standaloneStatus.set(block, "card");
            cardCount += 1;
          } else {
            standaloneStatus.set(block, "overflow");
          }
        }
      } else if (block.type === "paragraph" && block.attachments.length > 0) {
        const { cards, overflow } = allocateAttachments(block.attachments);
        if (cards.length > 0) paragraphCards.set(block, cards);
        if (overflow.length > 0) paragraphOverflow.set(block, overflow);
      } else if (block.type === "list") {
        walkList(block);
      } else if (block.type === "blockquote") {
        walkBlocks(block.children);
      }
    }
  };

  walkBlocks(blocks);

  return {
    standaloneStatus,
    paragraphCards,
    paragraphOverflow,
    listItemCards,
    listItemOverflow,
  };
}

function OverflowMediaPill({
  attachment,
  onInspectMedia,
  onOpenFile,
}: {
  attachment: MediaAttachment;
  onInspectMedia?: (src: string, kind: MediaKind, title: string) => void;
  onOpenFile?: (path: string) => void;
}) {
  const Icon =
    attachment.kind === "pdf"
      ? FileText
      : attachment.kind === "video"
        ? Film
        : ImageIcon;
  const label = attachment.alt || extractMediaFilename(attachment.src);
  const pillClass =
    "inline-flex max-w-full items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.34)] bg-[var(--gato-surface)] px-2 py-1 font-mono text-[11px] text-[var(--gato-fresh-idle)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.45)] hover:bg-[var(--gato-hover)]";

  if (onInspectMedia || onOpenFile) {
    return (
      <button
        type="button"
        data-media-overflow="true"
        onClick={(e) => {
          e.stopPropagation();
          if (onInspectMedia) {
            onInspectMedia(attachment.src, attachment.kind, label);
          } else {
            onOpenFile?.(attachment.src);
          }
        }}
        title={onInspectMedia ? `Preview ${attachment.src}` : attachment.src}
        className={`${pillClass} cursor-pointer`}
      >
        <Icon className="h-3 w-3 shrink-0 opacity-80" />
        <span className="truncate">{label}</span>
      </button>
    );
  }

  return (
    <span data-media-overflow="true" title={attachment.src} className={pillClass}>
      <Icon className="h-3 w-3 shrink-0 opacity-80" />
      <span className="truncate">{label}</span>
    </span>
  );
}

// ============================================================================
// RichMessageContent Component
// ============================================================================

export const RichMessageContent = memo(function RichMessageContent({
  content,
  sessionRoot,
  artifactDir,
  chatTokens = false,
  sshHost,
  onInspectGallery,
  onJumpToMessage,
  onMentionClick,
  onOpenFile,
  onNotify,
  resolveMedia,
  className,
}: RichMessageContentProps) {
  const [chipLightbox, setChipLightbox] = useState<{
    src: string;
    kind: MediaKind;
    title: string;
  } | null>(null);
  const [chipLightboxInfo, setChipLightboxInfo] = useState<LocalMediaInfo | null>(null);

  const [mediaServerRev, setMediaServerRev] = useState(0);
  useEffect(() => {
    if (!chipLightbox) return;
    return subscribeMediaServerConfig(() => {
      setMediaServerRev((v) => v + 1);
    });
  }, [chipLightbox]);

  // Enrich opened path-chip lightbox with canonical resolved path, file size,
  // and `modifiedMs` cache-bust (typically hits the 15s LRU cache in 0ms).
  useEffect(() => {
    if (!chipLightbox || isRemoteMediaUrl(chipLightbox.src)) {
      setChipLightboxInfo(null);
      return;
    }
    let cancelled = false;
    setChipLightboxInfo(null);
    const { path: cleanPath } = splitMediaFragment(chipLightbox.src);
    const resolver = resolveMedia ?? resolveLocalMediaSafe;
    void resolver(cleanPath, sessionRoot, artifactDir)
      .then((info) => {
        if (!cancelled) {
          setChipLightboxInfo(info);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setChipLightboxInfo(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [chipLightbox, sessionRoot, artifactDir, resolveMedia]);

  const blocks = useMemo(
    () => parseMarkdown(content, { chatTokens }),
    [content, chatTokens],
  );

  const mediaPlan = useMemo(() => buildBlockMediaPlan(blocks), [blocks]);

  const handleInspectMedia = useCallback(
    (src: string, kind: MediaKind, title: string) => {
      if (onInspectGallery) {
        onInspectGallery(src);
        return;
      }
      setChipLightbox({ src, kind, title });
    },
    [onInspectGallery],
  );

  const renderInlineNodes = useCallback(
    (nodes: InlineNode[], inTableCell = false): ReactNode => {
      return nodes.map((node, idx) => {
        switch (node.type) {
          case "text":
            return node.value;

          case "break":
            return <br key={idx} />;

          case "strong":
            return (
              <strong key={idx} className="font-semibold text-[var(--gato-text)]">
                {renderInlineNodes(node.children, inTableCell)}
              </strong>
            );

          case "em":
            return (
              <em key={idx} className="italic">
                {renderInlineNodes(node.children, inTableCell)}
              </em>
            );

          case "del":
            return (
              <del key={idx} className="text-[var(--gato-dimmed)] line-through">
                {renderInlineNodes(node.children, inTableCell)}
              </del>
            );

          case "code": {
            const codeMedia = !sshHost ? extractCodeSpanMedia(node.value) : null;
            if (codeMedia) {
              const ChipIcon =
                codeMedia.kind === "pdf"
                  ? FileText
                  : codeMedia.kind === "video"
                    ? Film
                    : ImageIcon;
              const chipTitle = extractMediaFilename(codeMedia.src);
              return (
                <button
                  key={idx}
                  type="button"
                  data-table-media-chip={inTableCell ? "true" : undefined}
                  data-media-path-link="true"
                  data-media-kind={codeMedia.kind}
                  data-media-src={codeMedia.src}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    handleInspectMedia(codeMedia.src, codeMedia.kind, chipTitle);
                  }}
                  title={`Preview ${codeMedia.src}`}
                  className={
                    inTableCell
                      ? "inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.1)] px-1.5 py-0.5 font-mono text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.2)] cursor-pointer"
                      : "inline-flex max-w-full items-baseline gap-1 rounded-[5px] border border-[rgb(var(--gato-accent-rgb)/0.32)] bg-[rgb(var(--gato-accent-rgb)/0.1)] px-1.5 py-[1px] font-mono text-[0.86em] text-[var(--gato-accent)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.58)] hover:bg-[rgb(var(--gato-accent-rgb)/0.18)] cursor-pointer"
                  }
                >
                  <ChipIcon className="h-3 w-3 shrink-0 self-center opacity-80" />
                  <code
                    data-chat-token="code"
                    className="bg-transparent p-0 font-mono text-inherit"
                  >
                    {node.value}
                  </code>
                </button>
              );
            }
            return (
              <code
                key={idx}
                data-chat-token="code"
                className="rounded-[5px] border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[0.86em] text-[var(--gato-accent)]"
              >
                {node.value}
              </code>
            );
          }

          case "mathInline":
            return <InlineMath key={idx} tex={node.tex} />;

          case "mention":
            if (onMentionClick) {
              return (
                <button
                  key={idx}
                  type="button"
                  data-chat-token="mention"
                  data-chat-mention={node.value}
                  onClick={(event) => {
                    event.stopPropagation();
                    onMentionClick(node.value, { shiftKey: event.shiftKey });
                  }}
                  title={`Open ${node.value} (Shift+click to insert mention)`}
                  className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-accent-rgb)/0.38)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1 py-0 font-mono text-[0.88em] font-medium text-[var(--gato-branch)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.65)] hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
                >
                  {node.value}
                </button>
              );
            }
            return (
              <span
                key={idx}
                data-chat-token="mention"
                className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-accent-rgb)/0.36)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1 py-0 font-mono text-[0.88em] font-medium text-[var(--gato-branch)]"
              >
                {node.value}
              </span>
            );

          case "ref":
            return (
              <button
                key={idx}
                type="button"
                data-chat-token="ref"
                data-chat-ref={node.seq}
                onClick={(event) => {
                  event.stopPropagation();
                  onJumpToMessage?.(node.seq);
                }}
                title={`Jump to #${node.seq}`}
                aria-label={`Jump to message #${node.seq}`}
                className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-waiting-rgb)/0.45)] bg-[rgb(var(--gato-waiting-rgb)/0.16)] px-1 py-0 font-mono text-[0.86em] font-semibold text-[var(--gato-waiting)] transition-colors hover:bg-[rgb(var(--gato-waiting-rgb)/0.28)] cursor-pointer"
              >
                {node.value}
              </button>
            );

          case "command":
            return (
              <span
                key={idx}
                data-chat-token="command"
                className="inline-flex items-baseline rounded-md border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-1.5 py-0.5 font-mono text-[0.85em] font-medium text-[var(--gato-accent)]"
              >
                {node.value}
              </span>
            );

          case "filepath": {
            const pathMediaKind = detectMediaKind(node.value);
            if (pathMediaKind && !sshHost) {
              const ChipIcon =
                pathMediaKind === "pdf"
                  ? FileText
                  : pathMediaKind === "video"
                    ? Film
                    : ImageIcon;
              const chipTitle = extractMediaFilename(node.value);
              if (inTableCell) {
                return (
                  <button
                    key={idx}
                    type="button"
                    data-table-media-chip="true"
                    data-media-path-link="true"
                    data-media-kind={pathMediaKind}
                    data-media-src={node.value}
                    onClick={(event) => {
                      event.stopPropagation();
                      handleInspectMedia(node.value, pathMediaKind, chipTitle);
                    }}
                    title={`Preview ${node.value}`}
                    className="inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.1)] px-1.5 py-0.5 font-mono text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.2)] cursor-pointer"
                  >
                    <ChipIcon className="h-3 w-3 shrink-0" />
                    <span>{chipTitle}</span>
                  </button>
                );
              }
              return (
                <button
                  key={idx}
                  type="button"
                  data-chat-token="path"
                  data-media-path-link="true"
                  data-media-kind={pathMediaKind}
                  data-media-src={node.value}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    handleInspectMedia(node.value, pathMediaKind, chipTitle);
                  }}
                  title={`Preview ${node.value}`}
                  className="inline-flex items-baseline gap-1 rounded px-1 py-0 font-mono text-[0.88em] text-[var(--gato-fresh-idle)] underline decoration-[var(--gato-fresh-idle)]/45 underline-offset-2 transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-accent)] cursor-pointer"
                >
                  <ChipIcon className="h-3 w-3 shrink-0 self-center opacity-80" />
                  <span>{node.value}</span>
                </button>
              );
            }
            if (onOpenFile) {
              return (
                <button
                  key={idx}
                  type="button"
                  data-chat-token="path"
                  onClick={(event) => {
                    event.stopPropagation();
                    onOpenFile(node.value);
                  }}
                  title={`Open ${node.value}`}
                  className="inline-flex items-baseline gap-0.5 rounded px-1 py-0 font-mono text-[0.88em] text-[var(--gato-fresh-idle)] underline decoration-[var(--gato-fresh-idle)]/45 underline-offset-2 transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-accent)] cursor-pointer"
                >
                  {node.value}
                </button>
              );
            }
            return (
              <span
                key={idx}
                data-chat-token="path"
                className="font-mono text-[0.88em] text-[var(--gato-fresh-idle)] underline decoration-[var(--gato-fresh-idle)]/45 underline-offset-2"
              >
                {node.value}
              </span>
            );
          }

          case "image": {
            const chipLabel = node.alt || extractMediaFilename(node.src);
            if (!sshHost) {
              return (
                <button
                  key={idx}
                  type="button"
                  data-table-media-chip={inTableCell ? "true" : undefined}
                  data-media-path-link="true"
                  data-media-kind={node.mediaKind}
                  data-media-src={node.src}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    handleInspectMedia(node.src, node.mediaKind, chipLabel);
                  }}
                  title={`Preview ${node.src}`}
                  className={
                    inTableCell
                      ? "inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.1)] px-1.5 py-0.5 font-mono text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.2)] cursor-pointer"
                      : "inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-border-rgb)/0.35)] bg-[var(--gato-surface)] px-1.5 py-0.5 font-mono text-[0.84em] text-[var(--gato-fresh-idle)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.45)] hover:text-[var(--gato-accent)] cursor-pointer"
                  }
                >
                  <ImageIcon className="h-3 w-3 shrink-0 opacity-80" />
                  <span>{chipLabel}</span>
                </button>
              );
            }
            // Remote SSH inline chip (full Remote SSH media pill renders in the tray)
            return (
              <span
                key={idx}
                className="inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-border-rgb)/0.35)] bg-[var(--gato-surface)] px-1.5 py-0.5 font-mono text-[0.84em] text-[var(--gato-fresh-idle)]"
              >
                <ImageIcon className="h-3 w-3 shrink-0 opacity-80" />
                <span>{chipLabel}</span>
              </span>
            );
          }

          case "link": {
            const safeHref = sanitizeHrefUrl(node.href);
            if (!safeHref) {
              return <span key={idx}>{renderInlineNodes(node.label, inTableCell)}</span>;
            }
            if (safeHref.startsWith("#")) {
              return (
                <span
                  key={idx}
                  className="text-[var(--gato-accent)] underline decoration-[rgb(var(--gato-accent-rgb)/0.4)] underline-offset-[3px]"
                >
                  {renderInlineNodes(node.label, inTableCell)}
                </span>
              );
            }
            const isWebOrMail =
              /^https?:\/\//i.test(safeHref) || /^mailto:/i.test(safeHref);
            if (isWebOrMail) {
              return (
                <a
                  key={idx}
                  href={safeHref}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={(event) => {
                    event.stopPropagation();
                    if (/^https?:\/\//i.test(safeHref) && isTauriRuntime()) {
                      event.preventDefault();
                      void gatoIpc.openExternal(safeHref, "browser").catch(() => {
                        onNotify?.("Could not open link in browser", "error");
                      });
                    }
                  }}
                  className="text-[var(--gato-accent)] underline decoration-[rgb(var(--gato-accent-rgb)/0.42)] underline-offset-[3px] transition-colors hover:decoration-[var(--gato-accent)]"
                >
                  {renderInlineNodes(node.label, inTableCell)}
                </a>
              );
            }

            const localPath = stripLocalFileHref(safeHref);
            // Clickable media links (both table cells and prose/lists) open the in-app lightbox
            if (node.mediaKind && !sshHost) {
              const ChipIcon =
                node.mediaKind === "pdf"
                  ? FileText
                  : node.mediaKind === "video"
                    ? Film
                    : ImageIcon;
              const chipTitle =
                inlineNodesToPlainText(node.label) || extractMediaFilename(safeHref);
              if (inTableCell) {
                return (
                  <button
                    key={idx}
                    type="button"
                    data-table-media-chip="true"
                    data-media-path-link="true"
                    data-media-kind={node.mediaKind}
                    data-media-src={safeHref}
                    onClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      handleInspectMedia(safeHref, node.mediaKind!, chipTitle);
                    }}
                    title={`Preview ${safeHref}`}
                    className="inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.1)] px-1.5 py-0.5 font-mono text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.2)] cursor-pointer"
                  >
                    <ChipIcon className="h-3 w-3 shrink-0" />
                    <span>{renderInlineNodes(node.label, true)}</span>
                  </button>
                );
              }
              return (
                <button
                  key={idx}
                  type="button"
                  data-local-file-link="true"
                  data-media-path-link="true"
                  data-media-kind={node.mediaKind}
                  data-media-src={safeHref}
                  data-file-path={localPath}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    handleInspectMedia(safeHref, node.mediaKind!, chipTitle);
                  }}
                  title={`Preview ${localPath}`}
                  className="inline-flex items-baseline gap-1 rounded px-0.5 font-mono text-[0.91em] text-[var(--gato-accent)] underline decoration-[rgb(var(--gato-accent-rgb)/0.38)] underline-offset-[3px] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.1)] hover:decoration-[var(--gato-accent)] cursor-pointer"
                >
                  <ChipIcon className="h-3 w-3 shrink-0 self-center opacity-75" />
                  <span>{renderInlineNodes(node.label, inTableCell)}</span>
                </button>
              );
            }

            if (onOpenFile || isTauriRuntime()) {
              return (
                <button
                  key={idx}
                  type="button"
                  data-local-file-link="true"
                  data-file-path={localPath}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    if (onOpenFile) {
                      onOpenFile(localPath);
                    } else if (isTauriRuntime()) {
                      void gatoIpc.openExternal(localPath, "finder").catch(() => {
                        onNotify?.("Could not open file", "error");
                      });
                    }
                  }}
                  title={`Open ${localPath}`}
                  className="inline-flex items-baseline gap-1 rounded px-0.5 font-mono text-[0.91em] text-[var(--gato-accent)] underline decoration-[rgb(var(--gato-accent-rgb)/0.38)] underline-offset-[3px] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.1)] hover:decoration-[var(--gato-accent)] cursor-pointer"
                >
                  <FileCode2 className="h-3 w-3 shrink-0 self-center opacity-70" />
                  <span>{renderInlineNodes(node.label, inTableCell)}</span>
                </button>
              );
            }
            return (
              <span
                key={idx}
                data-local-file-link="true"
                data-file-path={localPath}
                title={localPath}
                className="inline-flex items-baseline gap-1 font-mono text-[0.91em] text-[var(--gato-accent)] underline decoration-[rgb(var(--gato-accent-rgb)/0.38)] underline-offset-[3px]"
              >
                <FileCode2 className="h-3 w-3 shrink-0 self-center opacity-70" />
                <span>{renderInlineNodes(node.label, inTableCell)}</span>
              </span>
            );
          }
        }
      });
    },
    [
      handleInspectMedia,
      onJumpToMessage,
      onMentionClick,
      onNotify,
      onOpenFile,
      sshHost,
    ],
  );

  const renderTableInlines = useCallback(
    (nodes: InlineNode[]) => renderInlineNodes(nodes, true),
    [renderInlineNodes],
  );

  const renderAttachmentTray = useCallback(
    (cards: MediaAttachment[], overflow: MediaAttachment[]) => {
      if (cards.length === 0 && overflow.length === 0) return null;
      return (
        <>
          {cards.length > 0 && (
            <div
              data-media-tray="true"
              className={`mt-2.5 grid gap-2.5 empty:hidden ${
                cards.length > 1 && cards.every((c) => c.kind === "image")
                  ? "grid-cols-1 sm:grid-cols-2"
                  : "grid-cols-1"
              }`}
            >
              {cards.map((att) => (
                <InlineMediaCard
                  key={att.src}
                  src={att.src}
                  alt={att.alt}
                  kind={att.kind}
                  sessionRoot={sessionRoot}
                  artifactDir={artifactDir}
                  hideIfMissing={att.inferred}
                  sshHost={sshHost}
                  onInspectGallery={onInspectGallery}
                  onOpenFile={onOpenFile}
                  onNotify={onNotify}
                  resolveMedia={resolveMedia}
                />
              ))}
            </div>
          )}
          {overflow.length > 0 && (
            <div
              data-media-overflow-tray="true"
              className="mt-2 flex flex-wrap gap-1.5"
            >
              {overflow.map((att) => (
                <OverflowMediaPill
                  key={att.src}
                  attachment={att}
                  onInspectMedia={!sshHost ? handleInspectMedia : undefined}
                  onOpenFile={onOpenFile}
                />
              ))}
            </div>
          )}
        </>
      );
    },
    [
      artifactDir,
      handleInspectMedia,
      onInspectGallery,
      onNotify,
      onOpenFile,
      resolveMedia,
      sessionRoot,
      sshHost,
    ],
  );

  const renderList = useCallback(
    (list: ListNode, key: string | number): ReactNode => {
      const Tag = list.ordered ? "ol" : "ul";
      const hasTasks = list.items.some((item) => item.checked !== null);
      const listClass = hasTasks
        ? "my-2.5 space-y-1.5 pl-1 list-none"
        : list.ordered
          ? "my-2.5 space-y-1.5 pl-5 list-decimal marker:font-mono marker:text-[11.5px] marker:text-[var(--gato-hint)]"
          : "my-2.5 space-y-1.5 pl-5 list-disc marker:text-[var(--gato-hint)]";

      return (
        <Tag
          key={key}
          start={list.ordered && list.start !== 1 ? list.start : undefined}
          className={listClass}
        >
          {list.items.map((item, idx) => {
            const itemCards = mediaPlan.listItemCards.get(item) ?? [];
            const itemOverflow = mediaPlan.listItemOverflow.get(item) ?? [];
            return (
              <li
                key={idx}
                data-task-checked={
                  item.checked !== null ? String(item.checked) : undefined
                }
                className="leading-[inherit] text-[var(--gato-text)]"
              >
                {item.checked !== null ? (
                  <div className="flex items-start gap-2">
                    <span
                      aria-hidden="true"
                      className={`mt-1 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded border transition-colors ${
                        item.checked
                          ? "border-[rgb(var(--gato-running-rgb)/0.6)] bg-[rgb(var(--gato-running-rgb)/0.2)] text-[var(--gato-running)]"
                          : "border-[rgb(var(--gato-border-rgb)/0.65)] bg-[var(--gato-bg)]"
                      }`}
                    >
                      {item.checked && <Check className="h-3 w-3 stroke-[2.5]" />}
                    </span>
                    <span
                      className={
                        item.checked
                          ? "text-[var(--gato-dimmed)] line-through"
                          : "text-[var(--gato-text)]"
                      }
                    >
                      {renderInlineNodes(item.inlines)}
                    </span>
                  </div>
                ) : (
                  <span>{renderInlineNodes(item.inlines)}</span>
                )}
                {renderAttachmentTray(itemCards, itemOverflow)}
                {item.children.length > 0 && (
                  <div className="mt-1 pl-3">
                    {item.children.map((sub, subIdx) =>
                      renderList(sub, `${key}-${idx}-${subIdx}`),
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </Tag>
      );
    },
    [mediaPlan, renderAttachmentTray, renderInlineNodes],
  );

  const renderBlockSequence = useCallback(
    (seq: BlockNode[], keyPrefix: string): ReactNode[] => {
      const rendered: ReactNode[] = [];
      let i = 0;

      while (i < seq.length) {
        const block = seq[i];

        // Group 2+ consecutive standalone images into a crisp responsive 2-up gallery grid
        if (
          block.type === "media" &&
          block.kind === "image" &&
          mediaPlan.standaloneStatus.get(block) === "card"
        ) {
          const imageRun: MediaBlockNode[] = [block];
          let j = i + 1;
          while (j < seq.length) {
            const candidate = seq[j];
            if (candidate.type !== "media" || candidate.kind !== "image") break;
            const st = mediaPlan.standaloneStatus.get(candidate) ?? "card";
            if (st === "card") {
              imageRun.push(candidate);
              j += 1;
            } else if (st === "duplicate") {
              j += 1;
            } else {
              break;
            }
          }
          if (imageRun.length >= 2) {
            rendered.push(
              <div
                key={`${keyPrefix}-gallery-${i}`}
                data-media-gallery-grid="true"
                className="my-2.5 grid grid-cols-1 gap-3 empty:hidden sm:grid-cols-2"
              >
                {imageRun.map((imgBlock, runIdx) => (
                  <InlineMediaCard
                    key={`${imgBlock.src}-${runIdx}`}
                    src={imgBlock.src}
                    alt={imgBlock.alt}
                    kind={imgBlock.kind}
                    sessionRoot={sessionRoot}
                    artifactDir={artifactDir}
                    hideIfMissing={imgBlock.inferred}
                    sshHost={sshHost}
                    onInspectGallery={onInspectGallery}
                    onOpenFile={onOpenFile}
                    onNotify={onNotify}
                    resolveMedia={resolveMedia}
                  />
                ))}
              </div>,
            );
            i = j;
            continue;
          }
        }

        const key = `${keyPrefix}-${i}`;
        switch (block.type) {
          case "heading": {
            const contentNodes = renderInlineNodes(block.children);
            switch (block.depth) {
              case 1:
                rendered.push(
                  <h1
                    key={key}
                    className="mt-5 mb-2 border-b border-[rgb(var(--gato-border-rgb)/0.22)] pb-1.5 text-[18px] font-semibold tracking-[-0.02em] text-[var(--gato-text)] first:mt-0"
                  >
                    {contentNodes}
                  </h1>,
                );
                break;
              case 2:
                rendered.push(
                  <h2
                    key={key}
                    className="mt-5 mb-2 text-[16px] font-semibold tracking-[-0.015em] text-[var(--gato-text)] first:mt-0"
                  >
                    {contentNodes}
                  </h2>,
                );
                break;
              case 3:
                rendered.push(
                  <h3
                    key={key}
                    className="mt-4 mb-1.5 text-[14.5px] font-semibold tracking-[-0.01em] text-[var(--gato-text)] first:mt-0"
                  >
                    {contentNodes}
                  </h3>,
                );
                break;
              case 4:
                rendered.push(
                  <h4
                    key={key}
                    className="mt-3 mb-1 text-[13.5px] font-semibold text-[var(--gato-title)] first:mt-0"
                  >
                    {contentNodes}
                  </h4>,
                );
                break;
              case 5:
                rendered.push(
                  <h5
                    key={key}
                    className="mt-2.5 mb-0.5 text-[13px] font-semibold text-[var(--gato-dimmed)] first:mt-0"
                  >
                    {contentNodes}
                  </h5>,
                );
                break;
              case 6:
                rendered.push(
                  <h6
                    key={key}
                    className="mt-2.5 mb-0.5 text-[12px] font-medium uppercase tracking-wider text-[var(--gato-hint)] first:mt-0"
                  >
                    {contentNodes}
                  </h6>,
                );
                break;
            }
            break;
          }

          case "hr":
            rendered.push(
              <hr
                key={key}
                className="my-3 h-px border-0 bg-gradient-to-r from-transparent via-[rgb(var(--gato-border-rgb)/0.48)] to-transparent"
              />,
            );
            break;

          case "code":
            rendered.push(
              <RichCodeBlock
                key={key}
                lang={block.lang}
                value={block.value}
                closed={block.closed}
                onNotify={onNotify}
              />,
            );
            break;

          case "mathBlock":
            rendered.push(
              <DisplayMath
                key={key}
                tex={block.tex}
                streaming={block.closed === false}
                onNotify={onNotify}
              />,
            );
            break;

          case "table":
            rendered.push(
              <RichTableCard
                key={key}
                node={block}
                renderInlines={renderTableInlines}
                onNotify={onNotify}
              />,
            );
            break;

          case "blockquote": {
            if (block.callout) {
              const style = getCalloutStyle(block.callout);
              const Icon = style.Icon;
              rendered.push(
                <aside
                  key={key}
                  data-callout={block.callout}
                  className={`my-2.5 rounded-xl border border-l-[3px] px-3.5 py-2.5 ${style.containerClass}`}
                >
                  <div
                    className={`mb-1 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider ${style.titleClass}`}
                  >
                    <Icon className="h-3.5 w-3.5 shrink-0" />
                    <span>{block.title || style.label}</span>
                  </div>
                  <div className="space-y-1.5 text-[13px] leading-relaxed text-[var(--gato-text)]">
                    {renderBlockSequence(block.children, `${key}-bq`)}
                  </div>
                </aside>,
              );
            } else {
              rendered.push(
                <blockquote
                  key={key}
                  className="my-3 space-y-1.5 border-l-2 border-[rgb(var(--gato-border-rgb)/0.48)] pl-3.5 py-0.5 text-[var(--gato-dimmed)]"
                >
                  {renderBlockSequence(block.children, `${key}-bq`)}
                </blockquote>,
              );
            }
            break;
          }

          case "list":
            rendered.push(renderList(block, key));
            break;

          case "media": {
            const status = mediaPlan.standaloneStatus.get(block) ?? "card";
            if (status === "duplicate") {
              break;
            }
            if (status === "overflow") {
              rendered.push(
                <div key={key} className="my-1.5">
                  <OverflowMediaPill
                    attachment={{
                      src: block.src,
                      alt: block.alt,
                      kind: block.kind,
                      inferred: block.inferred,
                    }}
                    onInspectMedia={!sshHost ? handleInspectMedia : undefined}
                    onOpenFile={onOpenFile}
                  />
                </div>,
              );
              break;
            }
            rendered.push(
              <div key={key} className="my-2.5 empty:hidden">
                <InlineMediaCard
                  src={block.src}
                  alt={block.alt}
                  kind={block.kind}
                  sessionRoot={sessionRoot}
                  artifactDir={artifactDir}
                  hideIfMissing={block.inferred}
                  sshHost={sshHost}
                  onInspectGallery={onInspectGallery}
                  onOpenFile={onOpenFile}
                  onNotify={onNotify}
                  resolveMedia={resolveMedia}
                />
              </div>,
            );
            break;
          }

          case "paragraph": {
            const cards = mediaPlan.paragraphCards.get(block) ?? [];
            const overflow = mediaPlan.paragraphOverflow.get(block) ?? [];
            rendered.push(
              <div key={key} className="my-2.5 first:mt-0 last:mb-0">
                <p className="whitespace-pre-wrap break-words leading-[inherit] text-[var(--gato-text)]">
                  {renderInlineNodes(block.children)}
                </p>
                {renderAttachmentTray(cards, overflow)}
              </div>,
            );
            break;
          }
        }

        i += 1;
      }

      return rendered;
    },
    [
      artifactDir,
      handleInspectMedia,
      mediaPlan,
      onInspectGallery,
      onNotify,
      onOpenFile,
      renderAttachmentTray,
      renderInlineNodes,
      renderList,
      renderTableInlines,
      resolveMedia,
      sessionRoot,
      sshHost,
    ],
  );

  const chipLightboxUrl = useMemo(() => {
    if (!chipLightbox) return "";
    void mediaServerRev;
    const { path: cleanPath, fragment } = splitMediaFragment(chipLightbox.src);
    const targetPath =
      chipLightboxInfo?.exists && chipLightboxInfo.resolvedPath
        ? chipLightboxInfo.resolvedPath
        : cleanPath;
    return buildGatoMediaUrl(targetPath, sessionRoot, artifactDir, {
      cacheBust: chipLightboxInfo?.modifiedMs ?? undefined,
      fragment: fragment || undefined,
    });
  }, [chipLightbox, chipLightboxInfo, sessionRoot, artifactDir, mediaServerRev]);

  const chipLightboxDisplayPath = useMemo(() => {
    if (!chipLightbox) return "";
    if (chipLightboxInfo?.exists && chipLightboxInfo.resolvedPath) {
      return chipLightboxInfo.resolvedPath;
    }
    return stripFileScheme(splitMediaFragment(chipLightbox.src).path);
  }, [chipLightbox, chipLightboxInfo]);

  const chipLightboxSizeLabel = useMemo(() => {
    if (!chipLightboxInfo?.exists || chipLightboxInfo.sizeBytes <= 0) {
      return undefined;
    }
    return formatFileSize(chipLightboxInfo.sizeBytes);
  }, [chipLightboxInfo]);

  const resolveChipExternalTarget = useCallback(
    (overridePath?: string): string => {
      const raw = overridePath ?? chipLightbox?.src ?? "";
      if (!raw) return "";
      if (isRemoteMediaUrl(raw)) return raw;
      if (
        !overridePath &&
        chipLightboxInfo?.exists &&
        chipLightboxInfo.resolvedPath
      ) {
        return chipLightboxInfo.resolvedPath;
      }
      const clean = stripFileScheme(splitMediaFragment(raw).path).trim();
      if (
        !clean ||
        clean.startsWith("/") ||
        clean === "~" ||
        clean.startsWith("~/") ||
        /^[A-Za-z]:[\\/]/.test(clean)
      ) {
        return clean;
      }
      if (sessionRoot && sessionRoot.trim().length > 0) {
        return `${sessionRoot.trim().replace(/[\\/]+$/, "")}/${clean.replace(/^\.\//, "")}`;
      }
      return clean;
    },
    [chipLightbox, chipLightboxInfo, sessionRoot],
  );

  const handleChipOpenExternal = useCallback(
    (overridePath?: string) => {
      const target = resolveChipExternalTarget(overridePath);
      if (!target) return;
      if (isTauriRuntime()) {
        void gatoIpc
          .openExternal(target, isRemoteMediaUrl(target) ? "browser" : "default")
          .catch(() => {
            onNotify?.("Could not open file externally", "error");
          });
        return;
      }
      if (onOpenFile) {
        onOpenFile(target);
      }
    },
    [resolveChipExternalTarget, onNotify, onOpenFile],
  );

  const handleChipRevealInFinder = useCallback(
    (overridePath?: string) => {
      const target = resolveChipExternalTarget(overridePath);
      if (!target || isRemoteMediaUrl(target)) return;
      if (isTauriRuntime()) {
        void gatoIpc.openExternal(target, "finder").catch(() => {
          onNotify?.("Could not reveal file in Finder", "error");
        });
      } else if (onOpenFile) {
        onOpenFile(target);
      }
    },
    [resolveChipExternalTarget, onNotify, onOpenFile],
  );

  if (!content) {
    return null;
  }

  const hasCustomProseClass = Boolean(
    className && /\bgato-chat-(?:user-)?prose\b/.test(className),
  );

  return (
    <>
      <div
        data-rich-message="true"
        className={`min-w-0 text-[var(--gato-text)] [font-family:var(--gato-ui-font,var(--font-sans))] ${
          hasCustomProseClass ? "" : "text-[13px] leading-relaxed"
        } ${className ?? ""}`}
      >
        {renderBlockSequence(blocks, "b")}
      </div>

      {chipLightbox && (
        <MediaLightboxModal
          open
          kind={chipLightboxInfo?.kind ?? chipLightbox.kind}
          mediaUrl={chipLightboxUrl}
          filename={chipLightboxInfo?.filename || chipLightbox.title}
          displayPath={chipLightboxDisplayPath}
          sizeLabel={chipLightboxSizeLabel}
          onClose={() => setChipLightbox(null)}
          onOpenExternal={handleChipOpenExternal}
          onRevealInFinder={handleChipRevealInFinder}
        />
      )}
    </>
  );
});
