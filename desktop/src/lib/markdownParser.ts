/**
 * Pure TypeScript, strictly O(N) Markdown + GFM + Chat-Token AST parser.
 *
 * Guarantees:
 * - Zero external dependencies, zero `dangerouslySetInnerHTML`, zero ReDoS.
 * - Pre-indexed backtick runs, balanced brackets/parens, and exhausted-delimiter
 *   tracking keep worst-case parsing linear even on 100 KB adversarial inputs.
 * - Strict URL scheme sanitizer blocking `javascript:`, `vbscript:`, and
 *   `data:text/html` everywhere.
 * - GFM pipe tables (escaped `\|`, pipes in inline code, alignments) +
 *   Markdown & RFC-4180 CSV exporters.
 * - Standalone & inline media extraction (images, PDFs, videos).
 * - Optional `chatTokens` mode (`@mention`, `#seq`, `gato chat ...`, workspace paths).
 */

import {
  detectMediaKind,
  extractMediaFilename,
  isDangerousMediaUrl,
  stripFileScheme,
  type MediaKind,
} from "./mediaUrl";

export type TableAlign = "left" | "center" | "right" | null;

export type CalloutKind = "note" | "tip" | "important" | "warning" | "caution";

export interface MediaAttachment {
  src: string;
  alt: string;
  kind: MediaKind;
  inferred?: boolean;
}

export type InlineNode =
  | { type: "text"; value: string }
  | { type: "strong"; children: InlineNode[] }
  | { type: "em"; children: InlineNode[] }
  | { type: "del"; children: InlineNode[] }
  | { type: "code"; value: string }
  | { type: "mathInline"; tex: string }
  | {
      type: "link";
      href: string;
      label: InlineNode[];
      mediaKind?: MediaKind | null;
    }
  | { type: "image"; src: string; alt: string; mediaKind: MediaKind }
  | { type: "break" }
  | { type: "mention"; value: string }
  | { type: "ref"; value: string; seq: number }
  | { type: "command"; value: string }
  | { type: "filepath"; value: string; line?: number; column?: number };

export interface ListItemNode {
  checked: boolean | null;
  inlines: InlineNode[];
  children: ListNode[];
  attachments: MediaAttachment[];
}

export interface ListNode {
  type: "list";
  ordered: boolean;
  start: number;
  items: ListItemNode[];
}

export interface TableNode {
  type: "table";
  headers: InlineNode[][];
  rawHeaders: string[];
  alignments: TableAlign[];
  rows: InlineNode[][][];
  rawRows: string[][];
}

export interface MediaBlockNode {
  type: "media";
  src: string;
  alt: string;
  kind: MediaKind;
  inferred?: boolean;
}

export interface ParagraphNode {
  type: "paragraph";
  children: InlineNode[];
  attachments: MediaAttachment[];
}

export interface MathBlockNode {
  type: "mathBlock";
  tex: string;
  closed?: boolean;
}

export type BlockNode =
  | { type: "heading"; depth: 1 | 2 | 3 | 4 | 5 | 6; children: InlineNode[] }
  | ParagraphNode
  | { type: "code"; lang: string; value: string; closed: boolean }
  | MathBlockNode
  | TableNode
  | {
      type: "blockquote";
      callout: CalloutKind | null;
      title?: string;
      children: BlockNode[];
    }
  | ListNode
  | { type: "hr" }
  | MediaBlockNode;

export interface ParseMarkdownOptions {
  chatTokens?: boolean;
}

const MAX_BLOCK_DEPTH = 8;
const MAX_INLINE_DEPTH = 6;

// ============================================================================
// URL Sanitization
// ============================================================================

function stripControlChars(input: string): string {
  let out = "";
  for (let i = 0; i < input.length; i += 1) {
    const code = input.charCodeAt(i);
    if (code >= 0x20 && code !== 0x7f) {
      out += input[i];
    }
  }
  return out;
}

function extractScheme(cleanedLower: string): string | null {
  // Windows drive path (e.g. C:\foo or C:/foo) is a local path, not a URI scheme.
  if (
    cleanedLower.length >= 3 &&
    cleanedLower[0] >= "a" &&
    cleanedLower[0] <= "z" &&
    cleanedLower[1] === ":" &&
    (cleanedLower[2] === "/" || cleanedLower[2] === "\\")
  ) {
    return null;
  }

  for (let i = 0; i < cleanedLower.length; i += 1) {
    const ch = cleanedLower[i];
    if (ch === ":") {
      return i > 0 ? cleanedLower.slice(0, i) : null;
    }
    if (ch === "/" || ch === "\\" || ch === "?" || ch === "#") {
      return null;
    }
    const isSchemeChar =
      (ch >= "a" && ch <= "z") ||
      (ch >= "0" && ch <= "9") ||
      ch === "+" ||
      ch === "-" ||
      ch === ".";
    if (!isSchemeChar) {
      return null;
    }
  }
  return null;
}

/**
 * Strict URL sanitizer for Markdown links `[text](href)`.
 * Allows ONLY `http:`, `https:`, `mailto:`, `file:`, fragment anchors (`#...`),
 * and relative/absolute local paths. Rejects `javascript:`, `vbscript:`, `data:`, etc.
 */
export function sanitizeHrefUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const cleaned = stripControlChars(trimmed).trim();
  if (!cleaned) return null;

  const lower = cleaned.toLowerCase();
  const scheme = extractScheme(lower);
  if (scheme === null) {
    return cleaned;
  }
  if (scheme === "http" || scheme === "https") {
    return lower.startsWith(`${scheme}://`) ? cleaned : null;
  }
  if (scheme === "mailto") {
    return cleaned;
  }
  if (scheme === "file") {
    return lower.startsWith("file://") ? cleaned : null;
  }
  return null;
}

/**
 * Strict source sanitizer for inline images / media cards.
 * Allows safe `http(s):`, `file:`, `blob:`, `data:image/` (excluding svg+xml
 * script vectors? Safe inside `<img>`, while rejecting `data:text/html`),
 * and local paths. Rejects `javascript:`, `vbscript:`, `data:text/html`.
 */
export function sanitizeMediaSrc(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || isDangerousMediaUrl(trimmed)) return null;
  const cleaned = stripControlChars(trimmed).trim();
  if (!cleaned) return null;

  const lower = cleaned.toLowerCase();
  if (lower.startsWith("data:image/")) {
    return cleaned;
  }
  if (lower.startsWith("blob:")) {
    return cleaned;
  }
  return sanitizeHrefUrl(cleaned);
}

// ============================================================================
// O(N) Pre-Pass Helpers (Backtick Runs & Balanced Brackets / Parens)
// ============================================================================

interface CodeSpanEntry {
  end: number;
  content: string;
}

function isPrecededByOddBackslashes(text: string, index: number): boolean {
  let count = 0;
  let i = index - 1;
  while (i >= 0 && text[i] === "\\") {
    count += 1;
    i -= 1;
  }
  return (count & 1) === 1;
}

/**
 * Single-pass O(N) CommonMark backtick code-span indexer.
 * Avoids quadratic scanning on adversarial repeated backtick sequences.
 */
function indexCodeSpans(text: string): Map<number, CodeSpanEntry> {
  const result = new Map<number, CodeSpanEntry>();
  if (!text.includes("`")) return result;

  const runsByLen = new Map<number, number[]>();
  const len = text.length;
  let i = 0;
  while (i < len) {
    if (text[i] === "`") {
      const start = i;
      while (i < len && text[i] === "`") i += 1;
      const runLen = i - start;
      let list = runsByLen.get(runLen);
      if (!list) {
        list = [];
        runsByLen.set(runLen, list);
      }
      list.push(start);
    } else {
      i += 1;
    }
  }

  const ptrByLen = new Map<number, number>();
  i = 0;
  while (i < len) {
    if (text[i] === "`") {
      const start = i;
      while (i < len && text[i] === "`") i += 1;
      const runLen = i - start;
      if (isPrecededByOddBackslashes(text, start)) {
        continue;
      }
      const starts = runsByLen.get(runLen);
      if (!starts) continue;

      let ptr = ptrByLen.get(runLen) ?? 0;
      while (ptr < starts.length && starts[ptr] < i) {
        ptr += 1;
      }
      ptrByLen.set(runLen, ptr);

      if (ptr < starts.length) {
        const closeStart = starts[ptr];
        const closeEnd = closeStart + runLen;
        let content = text.slice(i, closeStart);
        // Strip single space padding if content starts & ends with space and isn't all spaces
        if (
          content.length >= 2 &&
          content[0] === " " &&
          content[content.length - 1] === " " &&
          content.trim().length > 0
        ) {
          content = content.slice(1, -1);
        }
        result.set(start, { end: closeEnd, content });
        i = closeEnd;
      }
    } else {
      i += 1;
    }
  }

  return result;
}

interface MathSpanEntry {
  end: number;
  tex: string;
}

const PURE_CURRENCY_SPAN_RE =
  /^(?:\d{1,3}(?:,\d{3})+(?:\.\d+)?|\d+(?:,\d{3})*(?:\.\d+)?\s*(?:[kKmMbBtT]|\/(?:mo|month|yr|year|wk|week|day|hr|hour|user|seat|gb|tb|unit)))$/i;

const SHELL_BRACE_VAR_RE = /^\{[A-Z_][A-Z0-9_]+\}$/;

const ORDINAL_SUFFIX_RE = /^(?:th|st|nd|rd)(?![A-Za-z0-9_])/;

const INLINE_DOUBLE_DOLLAR_MATH_HINT_RE = /[\\=^_{}+\-*/<>()|0-9]/;

function isForbiddenClosingPrevChar(ch: string): boolean {
  return ch === "(" || ch === '"';
}

function isDanglingSeparatorChar(ch: string): boolean {
  return (
    ch === "/" ||
    ch === ":" ||
    ch === "@" ||
    ch === "=" ||
    ch === "," ||
    ch === ";" ||
    ch === '"' ||
    ch === "(" ||
    ch === "[" ||
    ch === "{"
  );
}

/**
 * Validate a candidate inline `$...$` span against currency & shell-variable
 * false positives in strictly O(tex.length) time.
 */
function isValidSingleDollarMath(
  text: string,
  open: number,
  close: number,
): boolean {
  if (close <= open + 1) return false;

  // Opening `$`: reject if preceded by ASCII alphanumeric (`foo$bar`) or followed by whitespace (`$ 5`)
  if (open > 0 && isAsciiAlnum(text.charCodeAt(open - 1))) return false;
  if (isWhitespaceChar(text[open + 1])) return false;

  // Closing `$`: reject if preceded by whitespace (`5 $`) or unmatched open delimiter/quote
  const prevClose = text[close - 1];
  if (isWhitespaceChar(prevClose) || isForbiddenClosingPrevChar(prevClose)) {
    return false;
  }

  // Closing `$`: reject if followed by digit (`$5$10`, `$5-$10`), `{` (`${A}/${B}`),
  // or letter (except English ordinal suffixes like `$n$th`, `$1$st`, `$2$nd`, `$3$rd`)
  const afterClose = text[close + 1];
  if (afterClose !== undefined) {
    const afterCode = afterClose.charCodeAt(0);
    if (isAsciiDigit(afterCode) || afterClose === "{") {
      return false;
    }
    if (isAsciiAlpha(afterCode)) {
      if (isDanglingSeparatorChar(prevClose)) {
        return false;
      }
      const tail = text.slice(close + 1, close + 4);
      if (!ORDINAL_SUFFIX_RE.test(tail)) {
        return false;
      }
    }
  }

  const tex = text.slice(open + 1, close);
  if (!tex || tex.includes("\n") || tex.includes("\r")) return false;

  // Reject explicit currency/price spans (`$100k$`, `$10M$`, `$20/mo$`, `$1,000$`)
  // and shell brace expansions (`${VAR}$`)
  if (PURE_CURRENCY_SPAN_RE.test(tex) || SHELL_BRACE_VAR_RE.test(tex)) {
    return false;
  }

  return true;
}

/**
 * Single-pass O(N) indexer for inline math spans outside backtick code spans:
 * - `\(...\)` and inline `\[...\]` (unambiguous LaTeX delimiters, never crossing blank lines)
 * - `$...$` (single-line only, with strict currency & shell-variable guards)
 * - inline `$$...$$` (single-line only, guarded against bash `$$` PID references)
 */
function indexInlineMath(
  text: string,
  codeSpans: Map<number, CodeSpanEntry>,
): Map<number, MathSpanEntry> {
  const result = new Map<number, MathSpanEntry>();
  const hasDollar = text.includes("$");
  const hasLatexDelim = text.includes("\\(") || text.includes("\\[");
  if (!hasDollar && !hasLatexDelim) return result;

  const len = text.length;

  // Pass 1: `\(...\)` and inline `\[...\]` (outside code spans, never crossing blank lines)
  if (hasLatexDelim) {
    let pendingParen = -1;
    let pendingBracket = -1;
    for (let i = 0; i < len; ) {
      const code = codeSpans.get(i);
      if (code) {
        pendingParen = -1;
        pendingBracket = -1;
        i = code.end;
        continue;
      }
      const ch = text[i];
      if (ch === "\n") {
        // Reset on blank line (`\n[ \t]*\n`)
        let j = i + 1;
        while (j < len && (text[j] === " " || text[j] === "\t")) j += 1;
        if (j < len && text[j] === "\n") {
          pendingParen = -1;
          pendingBracket = -1;
          i = j + 1;
          continue;
        }
        i += 1;
        continue;
      }
      if (ch === "\\" && i + 1 < len) {
        const next = text[i + 1];
        if (next === "(") {
          pendingParen = i;
          i += 2;
          continue;
        }
        if (next === ")") {
          if (pendingParen !== -1) {
            const tex = text.slice(pendingParen + 2, i).trim();
            if (tex.length > 0) {
              result.set(pendingParen, { end: i + 2, tex });
              pendingBracket = -1;
            }
            pendingParen = -1;
          }
          i += 2;
          continue;
        }
        if (next === "[") {
          pendingBracket = i;
          i += 2;
          continue;
        }
        if (next === "]") {
          if (pendingBracket !== -1) {
            const tex = text.slice(pendingBracket + 2, i).trim();
            if (tex.length > 0) {
              result.set(pendingBracket, { end: i + 2, tex });
              pendingParen = -1;
            }
            pendingBracket = -1;
          }
          i += 2;
          continue;
        }
        // Skip any other escaped character (`\\`, `\$`, etc.) so parity stays exact
        i += 2;
        continue;
      }
      i += 1;
    }
  }

  // Pass 2: `$...$` and inline `$$...$$` (outside code spans and Pass-1 math spans)
  if (hasDollar) {
    const singleDollars: Array<{ pos: number; segId: number }> = [];
    const doubleDollars: Array<{ pos: number; segId: number }> = [];
    let singleSegId = 0;
    let doubleSegId = 0;

    for (let i = 0; i < len; ) {
      const code = codeSpans.get(i);
      if (code) {
        singleSegId += 1;
        doubleSegId += 1;
        i = code.end;
        continue;
      }
      const existingMath = result.get(i);
      if (existingMath) {
        singleSegId += 1;
        doubleSegId += 1;
        i = existingMath.end;
        continue;
      }
      const ch = text[i];
      if (ch === "\n") {
        singleSegId += 1;
        doubleSegId += 1;
        i += 1;
        continue;
      }
      if (ch === "\\" && i + 1 < len) {
        // Skips `\$` (escaped dollar) and `\\` (escaped backslash, leaving following `$` unescaped)
        i += 2;
        continue;
      }
      if (ch === "$") {
        const start = i;
        while (i < len && text[i] === "$") i += 1;
        const runLen = i - start;
        if (runLen === 1) {
          singleDollars.push({ pos: start, segId: singleSegId });
        } else if (runLen === 2) {
          doubleDollars.push({ pos: start, segId: doubleSegId });
          singleSegId += 1;
        } else {
          singleSegId += 1;
          doubleSegId += 1;
        }
        continue;
      }
      i += 1;
    }

    // Pair inline `$$...$$` on the same line (strictly O(N))
    const doubleMathRanges: Array<{ start: number; end: number }> = [];
    for (let d = 0; d + 1 < doubleDollars.length; ) {
      const cur = doubleDollars[d];
      const next = doubleDollars[d + 1];
      if (cur.segId !== next.segId) {
        d += 1;
        continue;
      }
      const rawInner = text.slice(cur.pos + 2, next.pos);
      const trimmedInner = rawInner.trim();
      const quotedShellPid =
        cur.pos > 0 &&
        text[cur.pos - 1] === '"' &&
        cur.pos + 2 < len &&
        text[cur.pos + 2] === '"';
      const hasEdgeSpaces =
        rawInner.length > 0 &&
        isWhitespaceChar(rawInner[0]) &&
        isWhitespaceChar(rawInner[rawInner.length - 1]);
      if (
        trimmedInner.length > 0 &&
        !quotedShellPid &&
        (!hasEdgeSpaces || INLINE_DOUBLE_DOLLAR_MATH_HINT_RE.test(trimmedInner))
      ) {
        result.set(cur.pos, { end: next.pos + 2, tex: trimmedInner });
        doubleMathRanges.push({ start: cur.pos, end: next.pos + 2 });
        d += 2;
      } else {
        d += 1;
      }
    }

    // Pair adjacent single `$...$` on the same segment (strictly O(N))
    let rangePtr = 0;
    for (let s = 0; s + 1 < singleDollars.length; ) {
      const cur = singleDollars[s];
      while (
        rangePtr < doubleMathRanges.length &&
        doubleMathRanges[rangePtr].end <= cur.pos
      ) {
        rangePtr += 1;
      }
      if (
        rangePtr < doubleMathRanges.length &&
        cur.pos >= doubleMathRanges[rangePtr].start &&
        cur.pos < doubleMathRanges[rangePtr].end
      ) {
        s += 1;
        continue;
      }

      const next = singleDollars[s + 1];
      if (cur.segId !== next.segId) {
        s += 1;
        continue;
      }
      if (
        rangePtr < doubleMathRanges.length &&
        doubleMathRanges[rangePtr].start < next.pos
      ) {
        s += 1;
        continue;
      }

      if (isValidSingleDollarMath(text, cur.pos, next.pos)) {
        const tex = text.slice(cur.pos + 1, next.pos);
        result.set(cur.pos, { end: next.pos + 1, tex });
        s += 2;
      } else {
        s += 1;
      }
    }
  }

  return result;
}

interface LinkMatchEntry {
  isImage: boolean;
  labelStart: number;
  labelEnd: number;
  rawDest: string;
  end: number;
}

/**
 * Single-pass O(N) indexer for `[label](dest)` and `![alt](src)` constructs.
 * Uses stacks for `(`->`)` and `[`->`]` so nested unclosed brackets/parens
 * never cause quadratic scanning.
 */
function indexMarkdownLinks(
  text: string,
  codeSpans: Map<number, CodeSpanEntry>,
  mathSpans?: Map<number, MathSpanEntry>,
): Map<number, LinkMatchEntry> {
  const links = new Map<number, LinkMatchEntry>();
  if (!text.includes("[") || !text.includes("](")) return links;

  const len = text.length;

  // Pass 1: Match balanced parentheses on the same line (skipping code & math spans)
  const parenClose = new Map<number, number>();
  const parenStack: number[] = [];
  for (let i = 0; i < len; ) {
    const code = codeSpans.get(i);
    if (code) {
      i = code.end;
      continue;
    }
    const math = mathSpans?.get(i);
    if (math) {
      i = math.end;
      continue;
    }
    const ch = text[i];
    if (ch === "\\" && i + 1 < len) {
      i += 2;
      continue;
    }
    if (ch === "\n") {
      parenStack.length = 0;
      i += 1;
      continue;
    }
    if (ch === "(") {
      parenStack.push(i);
    } else if (ch === ")" && parenStack.length > 0) {
      const open = parenStack.pop()!;
      parenClose.set(open, i);
    }
    i += 1;
  }

  // Pass 2: Match brackets `[` -> `]` via stack; check O(1) `parenClose` lookup
  const bracketStack: number[] = [];
  for (let i = 0; i < len; ) {
    const code = codeSpans.get(i);
    if (code) {
      i = code.end;
      continue;
    }
    const math = mathSpans?.get(i);
    if (math) {
      i = math.end;
      continue;
    }
    const ch = text[i];
    if (ch === "\\" && i + 1 < len) {
      i += 2;
      continue;
    }
    if (ch === "[") {
      bracketStack.push(i);
    } else if (ch === "]" && bracketStack.length > 0) {
      const openBracket = bracketStack.pop()!;
      if (i + 1 < len && text[i + 1] === "(") {
        const closeParen = parenClose.get(i + 1);
        if (closeParen !== undefined) {
          const isImage =
            openBracket > 0 &&
            text[openBracket - 1] === "!" &&
            !isPrecededByOddBackslashes(text, openBracket - 1);
          const tokenStart = isImage ? openBracket - 1 : openBracket;
          const rawInside = text.slice(i + 2, closeParen).trim();
          const rawDest = extractDestinationFromParen(rawInside);
          if (rawDest !== null) {
            links.set(tokenStart, {
              isImage,
              labelStart: openBracket + 1,
              labelEnd: i,
              rawDest,
              end: closeParen + 1,
            });
          }
        }
      }
    }
    i += 1;
  }

  return links;
}

/** Extract the URL/path destination from inside `(...)`, stripping optional `"title"` / `'title'` in strictly O(N) time. */
function extractDestinationFromParen(rawInside: string): string | null {
  if (!rawInside) return null;
  if (rawInside.startsWith("<")) {
    const endAngle = rawInside.indexOf(">");
    if (endAngle <= 1) return null;
    return rawInside.slice(1, endAngle).trim();
  }
  // Check for optional trailing quoted title separated by whitespace (strictly O(N) backwards scan)
  const lastCh = rawInside[rawInside.length - 1];
  if ((lastCh === '"' || lastCh === "'") && rawInside.length >= 3) {
    for (let i = rawInside.length - 2; i >= 1; i -= 1) {
      if (rawInside[i] === lastCh && !isPrecededByOddBackslashes(rawInside, i)) {
        const prev = rawInside[i - 1];
        if (prev === " " || prev === "\t") {
          const dest = rawInside.slice(0, i).trim();
          return dest.length > 0 ? dest : null;
        }
        break;
      }
    }
  }
  const dest = rawInside.trim();
  return dest.length > 0 ? dest : null;
}

// ============================================================================
// O(N) Plain-Text Scanner (Autolinks, Media Paths, Optional Chat Tokens)
// ============================================================================

function isAsciiAlpha(code: number): boolean {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}

function isAsciiDigit(code: number): boolean {
  return code >= 48 && code <= 57;
}

function isAsciiAlnum(code: number): boolean {
  return isAsciiAlpha(code) || isAsciiDigit(code);
}

function isWordChar(code: number): boolean {
  return isAsciiAlnum(code) || code === 95; // _
}

function isPathBodyChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    isAsciiAlnum(code) ||
    ch === "_" ||
    ch === "." ||
    ch === "/" ||
    ch === "-" ||
    ch === "~" ||
    ch === "+" ||
    ch === "%" ||
    ch === "@"
  );
}

function isUrlChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  if (code <= 0x20 || code === 0x7f) return false;
  return ch !== "<" && ch !== ">" && ch !== '"' && ch !== "'" && ch !== "`";
}

function trimTrailingPunctuation(raw: string): string {
  let end = raw.length;
  while (end > 0) {
    const last = raw[end - 1];
    if (
      last === "." ||
      last === "," ||
      last === ";" ||
      last === ":" ||
      last === "!" ||
      last === "?"
    ) {
      end -= 1;
      continue;
    }
    if (last === ")" || last === "]") {
      const opener = last === ")" ? "(" : "[";
      let opens = 0;
      let closes = 0;
      for (let i = 0; i < end; i += 1) {
        if (raw[i] === opener) opens += 1;
        else if (raw[i] === last) closes += 1;
      }
      if (closes > opens) {
        end -= 1;
        continue;
      }
    }
    break;
  }
  return raw.slice(0, end);
}

const GATO_CHAT_SUBCOMMANDS_WITH_TARGET = new Set([
  "send",
  "ask",
  "reply",
  "instruct",
]);

const GATO_CHAT_SIMPLE_SUBCOMMANDS = new Set([
  "peers",
  "broadcast",
  "history",
  "wait",
  "read",
  "status",
  "inbox",
  "whoami",
  "help",
]);

const GATO_CHAT_VALUE_FLAGS = new Set([
  "--from",
  "--to",
  "--peer",
  "--group",
  "--limit",
  "--timeout",
  "--kind",
  "--reply-to",
]);

function skipHorizSpaces(text: string, pos: number): number {
  let i = pos;
  while (i < text.length && (text[i] === " " || text[i] === "\t")) i += 1;
  return i;
}

function readSimpleToken(text: string, pos: number): { token: string; end: number } {
  let i = pos;
  while (i < text.length) {
    const ch = text[i];
    if (
      ch === " " ||
      ch === "\t" ||
      ch === "\n" ||
      ch === "\r" ||
      ch === ")" ||
      ch === "," ||
      ch === ";"
    ) {
      break;
    }
    i += 1;
  }
  return { token: text.slice(pos, i), end: i };
}

/**
 * Scan a `gato chat ...` CLI invocation at `start` in strictly linear time.
 * Returns end index if matched, or `-1` if not at a `gato chat` boundary.
 */
function scanGatoChatCommand(text: string, start: number): number {
  if (start > 0 && isWordChar(text.charCodeAt(start - 1))) return -1;
  if (!text.startsWith("gato", start)) return -1;
  let pos = start + 4;
  if (pos >= text.length || (text[pos] !== " " && text[pos] !== "\t")) return -1;
  pos = skipHorizSpaces(text, pos);
  if (!text.startsWith("chat", pos)) return -1;
  const afterChat = pos + 4;
  if (afterChat < text.length && isWordChar(text.charCodeAt(afterChat))) return -1;

  let end = afterChat;
  let cursor = skipHorizSpaces(text, end);

  // Optional subcommand
  if (cursor < text.length && text[cursor] !== "\n") {
    const sub = readSimpleToken(text, cursor);
    if (GATO_CHAT_SUBCOMMANDS_WITH_TARGET.has(sub.token)) {
      end = sub.end;
      cursor = skipHorizSpaces(text, end);
      // Optional target (@peer, <peer>, or bare identifier)
      if (cursor < text.length && text[cursor] !== "\n" && !text.startsWith("--", cursor)) {
        if (text[cursor] === "<") {
          const maxAngle = Math.min(text.length, cursor + 128);
          let closeAngle = -1;
          for (let j = cursor + 1; j < maxAngle && text[j] !== "\n"; j += 1) {
            if (text[j] === ">") {
              closeAngle = j;
              break;
            }
          }
          if (closeAngle !== -1) {
            end = closeAngle + 1;
            cursor = skipHorizSpaces(text, end);
          }
        } else {
          const target = readSimpleToken(text, cursor);
          if (target.token.length > 0 && /^[a-zA-Z0-9_@.:-]+$/.test(target.token)) {
            end = target.end;
            cursor = skipHorizSpaces(text, end);
          }
        }
      }
    } else if (GATO_CHAT_SIMPLE_SUBCOMMANDS.has(sub.token)) {
      end = sub.end;
      cursor = skipHorizSpaces(text, end);
    }
  }

  // Consume flags, quoted strings, angle placeholders, and integer args on the same line
  while (cursor < text.length && text[cursor] !== "\n") {
    const ch = text[cursor];
    if (ch === '"' || ch === "'") {
      const quote = ch;
      const maxQuote = Math.min(text.length, cursor + 512);
      let j = cursor + 1;
      while (j < maxQuote && text[j] !== quote && text[j] !== "\n") {
        if (text[j] === "\\" && j + 1 < maxQuote) {
          j += 2;
        } else {
          j += 1;
        }
      }
      if (j < maxQuote && text[j] === quote) {
        end = j + 1;
        cursor = skipHorizSpaces(text, end);
        continue;
      }
      break;
    }

    if (ch === "<") {
      const maxAngle = Math.min(text.length, cursor + 128);
      let closeAngle = -1;
      for (let j = cursor + 1; j < maxAngle && text[j] !== "\n"; j += 1) {
        if (text[j] === ">") {
          closeAngle = j;
          break;
        }
      }
      if (closeAngle !== -1) {
        end = closeAngle + 1;
        cursor = skipHorizSpaces(text, end);
        continue;
      }
      break;
    }

    if (ch === "-") {
      const flag = readSimpleToken(text, cursor);
      if (/^--?[a-zA-Z0-9_-]+(?:=[^\s),;]+)?$/.test(flag.token)) {
        end = flag.end;
        cursor = skipHorizSpaces(text, end);
        if (GATO_CHAT_VALUE_FLAGS.has(flag.token) && cursor < text.length && text[cursor] !== "\n") {
          const val = readSimpleToken(text, cursor);
          if (val.token.length > 0 && /^@?[a-zA-Z0-9_.:-]+$/.test(val.token)) {
            end = val.end;
            cursor = skipHorizSpaces(text, end);
          }
        }
        continue;
      }
      break;
    }

    if (isAsciiDigit(text.charCodeAt(cursor))) {
      const num = readSimpleToken(text, cursor);
      if (/^\d+$/.test(num.token)) {
        end = num.end;
        cursor = skipHorizSpaces(text, end);
        continue;
      }
    }

    break;
  }

  return end;
}

interface ScannedFilePath {
  raw: string;
  cleanPath: string;
  end: number;
  line?: number;
  column?: number;
  mediaKind: MediaKind | null;
  isBare?: boolean;
}

const MAX_MEDIA_CANDIDATE_LEN = 512;

const NON_PATH_PREFIX_WORDS = new Set([
  "open",
  "see",
  "check",
  "view",
  "show",
  "run",
  "read",
  "write",
  "save",
  "saved",
  "wrote",
  "created",
  "generated",
  "rendered",
  "exported",
  "updated",
  "deleted",
  "removed",
  "pass",
  "use",
  "using",
  "load",
  "import",
  "from",
  "with",
  "into",
  "cat",
  "ls",
  "cp",
  "mv",
  "rm",
  "cd",
  "echo",
  "git",
  "curl",
  "wget",
  "python",
  "python3",
  "node",
  "npm",
  "npx",
  "cargo",
  "ffmpeg",
  "ffprobe",
  "convert",
  "magick",
  "scp",
  "ssh",
  "gato",
  "xdg-open",
  "the",
  "this",
  "that",
  "here",
  "please",
  "try",
  "also",
  "and",
  "or",
  "for",
  "in",
  "on",
  "at",
  "to",
  "of",
  "is",
  "are",
  "was",
  "were",
  "be",
  "has",
  "have",
]);

function isMediaFragmentChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    isAsciiAlnum(code) ||
    ch === "=" ||
    ch === "&" ||
    ch === "-" ||
    ch === "_" ||
    ch === "." ||
    ch === "," ||
    ch === "/" ||
    ch === ":"
  );
}

function hasExplicitPathPrefix(pathPart: string): boolean {
  return (
    /^file:\/\//i.test(pathPart) ||
    pathPart.startsWith("/") ||
    pathPart.startsWith("./") ||
    pathPart.startsWith("../") ||
    pathPart.startsWith("~/") ||
    /^[a-zA-Z]:[\\/]/.test(pathPart)
  );
}

/**
 * Strictly O(N) validator for media paths/filenames inside backtick spans and
 * standalone lines. Supports bare filenames (`paper.pdf#page=4`, `loss.png`),
 * paths with spaces/parentheses (`/Users/me/Screen Recording 2026.mov`,
 * `plot (1).png`), and rejects shell commands, flags (`--`), and prose sentences.
 */
function extractCleanMediaCandidate(
  raw: string,
  opts: {
    allowBare: boolean;
    allowSpaces: boolean;
    strictStandaloneBareSpaces?: boolean;
  },
): { src: string; kind: MediaKind; isBare: boolean; hasExplicitPrefix: boolean } | null {
  const trimmed = raw.trim();
  const len = trimmed.length;
  if (len < 5 || len > MAX_MEDIA_CANDIDATE_LEN) return null;
  if (trimmed[0] === "-") return null;

  const isRemote =
    trimmed.startsWith("http://") ||
    trimmed.startsWith("https://") ||
    /^https?:\/\//i.test(trimmed.slice(0, 8));

  let hashIdx = -1;
  let spaceCount = 0;
  let hasSlash = false;
  let hasParens = false;

  for (let i = 0; i < len; i += 1) {
    const ch = trimmed[i];
    const code = ch.charCodeAt(0);
    if (code < 0x20 || code === 0x7f) return null;
    if (
      ch === ";" ||
      ch === "|" ||
      ch === "&" ||
      ch === ">" ||
      ch === "<" ||
      ch === "`" ||
      ch === "$" ||
      ch === '"' ||
      ch === "'" ||
      ch === "\t"
    ) {
      if (!(isRemote && ch === "&")) return null;
    }
    if (ch === "#" && hashIdx === -1) {
      hashIdx = i;
      continue;
    }
    if (ch === " ") {
      // Disallow spaces inside `#fragment` (e.g. `foo.png # comment`)
      if (hashIdx !== -1) return null;
      spaceCount += 1;
      // Reject prose punctuation immediately preceding space
      if (i > 0) {
        const prev = trimmed[i - 1];
        if (prev === "," || prev === ":" || prev === "!" || prev === "?") {
          return null;
        }
      }
      continue;
    }
    if (ch === "-" && i > 0 && trimmed[i - 1] === " " && i + 1 < len) {
      const next = trimmed[i + 1];
      if (next === "-") return null; // CLI `--flag`
      if (
        isAsciiAlpha(next.charCodeAt(0)) &&
        (i + 2 === len || trimmed[i + 2] === " " || trimmed[i + 2] === "=")
      ) {
        return null; // CLI `-f` short flag
      }
    }
    if (!isRemote && hashIdx === -1 && (ch === "?" || ch === "*" || ch === "=")) {
      return null;
    }
    if (hashIdx === -1 && (ch === "/" || ch === "\\")) {
      hasSlash = true;
    }
    if (hashIdx === -1 && (ch === "(" || ch === ")")) {
      hasParens = true;
    }
  }

  if (isRemote) {
    if (spaceCount > 0) return null;
    const kind = detectMediaKind(trimmed);
    if (!kind) return null;
    const safe = sanitizeMediaSrc(trimmed);
    if (!safe) return null;
    return { src: safe, kind, isBare: false, hasExplicitPrefix: true };
  }

  const pathPart = hashIdx >= 0 ? trimmed.slice(0, hashIdx) : trimmed;
  if (
    !pathPart ||
    pathPart.startsWith("//") ||
    pathPart.endsWith("/") ||
    pathPart.endsWith("\\") ||
    pathPart.endsWith(".")
  ) {
    return null;
  }

  const kind = detectMediaKind(trimmed);
  if (!kind) return null;
  const safe = sanitizeMediaSrc(trimmed);
  if (!safe) return null;

  const explicitPrefix = hasExplicitPathPrefix(pathPart);
  const isFileUri = /^file:\/\//i.test(pathPart);
  const isBare = !hasSlash && !isFileUri;

  if (isBare && !opts.allowBare) return null;

  if (spaceCount > 0) {
    if (!opts.allowSpaces || spaceCount > 6) return null;
    if (!explicitPrefix) {
      const firstSpace = pathPart.indexOf(" ");
      const firstWord = (firstSpace >= 0 ? pathPart.slice(0, firstSpace) : pathPart).toLowerCase();
      if (NON_PATH_PREFIX_WORDS.has(firstWord)) return null;

      if (isBare && opts.strictStandaloneBareSpaces) {
        if (!hasParens) {
          if (spaceCount > 3) return null;
          const words = pathPart.split(" ");
          for (let w = 0; w < words.length - 1; w += 1) {
            if (NON_PATH_PREFIX_WORDS.has(words[w].toLowerCase())) {
              return null;
            }
          }
        }
      }
    }
  }

  return { src: safe, kind, isBare, hasExplicitPrefix: explicitPrefix };
}

/**
 * Validate whether an inline backtick code span represents a clean local/remote
 * media path or filename (e.g. `` `~/Code/gato/desktop/assets/rico-icon.png` ``,
 * `` `figures/loss.png` ``, `` `paper.pdf#page=4` ``) while rejecting shell
 * commands, CLI flags, and prose sentences.
 */
export function extractCodeSpanMedia(
  codeValue: string,
): { src: string; kind: MediaKind; isBare: boolean; hasExplicitPrefix: boolean } | null {
  return extractCleanMediaCandidate(codeValue, {
    allowBare: true,
    allowSpaces: true,
  });
}

function isPathLeftBoundary(text: string, pos: number): boolean {
  if (pos === 0) return true;
  return !isPathBodyChar(text[pos - 1]);
}

/**
 * Scan a local/workspace file path at `start` (e.g. `src/foo.rs:42`, `./bar.ts`,
 * `/tmp/demo.mp4`, `~/report.pdf`, `paper.pdf#page=4`, `file:///Users/a/chart.png`) in O(len).
 */
function scanFilePathToken(text: string, start: number): ScannedFilePath | null {
  if (!isPathLeftBoundary(text, start)) return null;

  // `file://...` URI
  if (
    text.startsWith("file://", start) ||
    text.startsWith("FILE://", start)
  ) {
    let i = start + 7;
    while (i < text.length && isUrlChar(text[i])) i += 1;
    const raw = trimTrailingPunctuation(text.slice(start, i));
    if (raw.length <= 7) return null;
    return {
      raw,
      cleanPath: raw,
      end: start + raw.length,
      mediaKind: detectMediaKind(raw),
    };
  }

  const ch = text[start];
  const isDotSlash =
    text.startsWith("./", start) ||
    text.startsWith("../", start) ||
    text.startsWith("~/", start);
  const isAbsSlash = ch === "/" && start + 1 < text.length && text[start + 1] !== "/";
  const isAlphaStart = isAsciiAlnum(text.charCodeAt(start)) || ch === "_";

  if (!isDotSlash && !isAbsSlash && !isAlphaStart) return null;

  let i = start;
  let slashCount = 0;
  let dotCount = 0;
  let hasAt = false;
  while (i < text.length && isPathBodyChar(text[i])) {
    const c = text[i];
    if (c === "/") slashCount += 1;
    else if (c === ".") dotCount += 1;
    else if (c === "@") hasAt = true;
    i += 1;
  }

  // Bare filename without `/`: only accept if it's a valid media filename (e.g. `paper.pdf`, `loss.png`)
  if (slashCount === 0) {
    if (dotCount === 0 || hasAt || !isAlphaStart) return null;
    const rawBody = trimTrailingPunctuation(text.slice(start, i));
    if (rawBody.length < 5) return null;
    const mediaKind = detectMediaKind(rawBody);
    if (!mediaKind) return null;

    // Optional `#fragment` (e.g. `paper.pdf#page=4`)
    let endPos = start + rawBody.length;
    let cleanPath = rawBody;
    if (
      rawBody.length === i - start &&
      i < text.length &&
      text[i] === "#" &&
      i + 1 < text.length &&
      isMediaFragmentChar(text[i + 1])
    ) {
      let f = i + 1;
      while (f < text.length && f - i < 128 && isMediaFragmentChar(text[f])) {
        f += 1;
      }
      const frag = trimTrailingPunctuation(text.slice(i, f));
      if (frag.length > 1) {
        cleanPath = rawBody + frag;
        endPos = i + frag.length;
      }
    }

    return {
      raw: cleanPath,
      cleanPath,
      end: endPos,
      mediaKind,
      isBare: true,
    };
  }

  // Optionally consume trailing `:line` or `:line:col` without allowing arbitrary `:` in body
  let line: number | undefined;
  let column: number | undefined;
  let fullEnd = i;
  if (i < text.length && text[i] === ":" && i + 1 < text.length && isAsciiDigit(text.charCodeAt(i + 1))) {
    let j = i + 1;
    while (j < text.length && j - (i + 1) < 8 && isAsciiDigit(text.charCodeAt(j))) j += 1;
    line = Number(text.slice(i + 1, j));
    fullEnd = j;
    if (j < text.length && text[j] === ":" && j + 1 < text.length && isAsciiDigit(text.charCodeAt(j + 1))) {
      let k = j + 1;
      while (k < text.length && k - (j + 1) < 8 && isAsciiDigit(text.charCodeAt(k))) k += 1;
      column = Number(text.slice(j + 1, k));
      fullEnd = k;
    }
  }

  const rawBody = trimTrailingPunctuation(text.slice(start, i));
  const hasLineSuffix = line !== undefined && rawBody.length === i - start;
  let cleanPath = rawBody;
  let raw = hasLineSuffix ? text.slice(start, fullEnd) : rawBody;
  if (!hasLineSuffix) {
    line = undefined;
    column = undefined;
  }
  if (cleanPath.length < 3) return null;

  // Reject bare slashes or `//` comments
  if (cleanPath.startsWith("//") || cleanPath.endsWith("/")) return null;

  const lastSlash = cleanPath.lastIndexOf("/");
  if (lastSlash < 0 || lastSlash === cleanPath.length - 1) return null;
  const basename = cleanPath.slice(lastSlash + 1);
  if (!basename || basename === "." || basename === "..") return null;

  const dotIdx = basename.lastIndexOf(".");
  const hasValidExt =
    dotIdx > 0 &&
    dotIdx < basename.length - 1 &&
    /^[a-zA-Z][a-zA-Z0-9]{0,7}$/.test(basename.slice(dotIdx + 1));

  if (isAbsSlash) {
    // Require at least 2 path segments (`/dir/file`) so `/foo` doesn't false-trigger
    const segs = cleanPath.split("/").filter(Boolean);
    if (segs.length < 2) return null;
    // Reject obvious ratios/dates like `2026/05` unless it has an extension
    if (!hasValidExt && segs.every((s) => /^\d+$/.test(s))) return null;
  } else {
    // Relative / workspace path (`./foo.ts`, `src/foo.rs:42`, `artifacts/chart.png`)
    if (!hasValidExt) return null;
  }

  const mediaKind = detectMediaKind(cleanPath);
  // Optionally consume trailing `#fragment` on media paths (e.g. `./docs/paper.pdf#page=4`)
  if (
    mediaKind &&
    !hasLineSuffix &&
    rawBody.length === i - start &&
    i < text.length &&
    text[i] === "#" &&
    i + 1 < text.length &&
    isMediaFragmentChar(text[i + 1])
  ) {
    let f = i + 1;
    while (f < text.length && f - i < 128 && isMediaFragmentChar(text[f])) {
      f += 1;
    }
    const frag = trimTrailingPunctuation(text.slice(i, f));
    if (frag.length > 1) {
      cleanPath = rawBody + frag;
      raw = cleanPath;
    }
  }

  return {
    raw,
    cleanPath,
    end: start + raw.length,
    line,
    column,
    mediaKind,
  };
}

function pushText(nodes: InlineNode[], value: string): void {
  if (!value) return;
  const last = nodes[nodes.length - 1];
  if (last && last.type === "text") {
    last.value += value;
  } else {
    nodes.push({ type: "text", value });
  }
}

/**
 * Scan plain text (outside Markdown syntax & code spans) in a single O(N) pass:
 * - Always autolinks `http(s)://...` URLs
 * - Always detects local media paths (`.png`, `.pdf`, `.mp4`, etc.) to populate
 *   inline media trays underneath paragraphs
 * - When `chatTokens` is enabled, also emits `command`, `filepath`, `mention`, `ref`.
 */
function scanPlainTextTokens(
  text: string,
  options: ParseMarkdownOptions,
  out: InlineNode[],
  attachments?: MediaAttachment[],
  seenAttachments?: Set<string>,
): void {
  const chatTokens = Boolean(options.chatTokens);
  const len = text.length;
  let i = 0;
  let plainStart = 0;

  const flushPlain = (end: number) => {
    if (end > plainStart) {
      pushText(out, text.slice(plainStart, end));
    }
  };

  while (i < len) {
    const ch = text[i];

    // 1. Bare `http://` or `https://` autolink
    if (
      (ch === "h" || ch === "H") &&
      (text.startsWith("http://", i) ||
        text.startsWith("https://", i) ||
        /^https?:\/\//i.test(text.slice(i, i + 8))) &&
      (i === 0 || !isAsciiAlnum(text.charCodeAt(i - 1)))
    ) {
      let j = i;
      while (j < len && isUrlChar(text[j])) j += 1;
      const rawUrl = trimTrailingPunctuation(text.slice(i, j));
      const safe = sanitizeHrefUrl(rawUrl);
      if (safe && rawUrl.length > 8) {
        flushPlain(i);
        const mediaKind = detectMediaKind(safe);
        out.push({
          type: "link",
          href: safe,
          label: [{ type: "text", value: rawUrl }],
          mediaKind,
        });
        i += rawUrl.length;
        plainStart = i;
        continue;
      }
    }

    // 2. `gato chat ...` command chip (chatTokens mode only)
    if (chatTokens && ch === "g" && text.startsWith("gato", i)) {
      const cmdEnd = scanGatoChatCommand(text, i);
      if (cmdEnd > i) {
        flushPlain(i);
        out.push({ type: "command", value: text.slice(i, cmdEnd) });
        i = cmdEnd;
        plainStart = i;
        continue;
      }
    }

    // 3. `@mention` (chatTokens mode only)
    if (chatTokens && ch === "@") {
      const prev = i > 0 ? text[i - 1] : "";
      const blockedPrev =
        prev !== "" &&
        (isAsciiAlnum(prev.charCodeAt(0)) ||
          prev === "." ||
          prev === "_" ||
          prev === "%" ||
          prev === "+" ||
          prev === "-");
      if (!blockedPrev && i + 1 < len && isAsciiAlnum(text.charCodeAt(i + 1))) {
        let j = i + 2;
        while (j < len) {
          const c = text[j];
          if (
            isAsciiAlnum(c.charCodeAt(0)) ||
            c === "_" ||
            c === "." ||
            c === ":" ||
            c === "-"
          ) {
            j += 1;
          } else {
            break;
          }
        }
        // Strip trailing `.` or `:` so `@backend.` doesn't include sentence period
        while (j > i + 2 && (text[j - 1] === "." || text[j - 1] === ":")) {
          j -= 1;
        }
        flushPlain(i);
        out.push({ type: "mention", value: text.slice(i, j) });
        i = j;
        plainStart = i;
        continue;
      }
    }

    // 4. `#seq` message reference (chatTokens mode only)
    if (chatTokens && ch === "#") {
      const prev = i > 0 ? text[i - 1] : "";
      const blockedPrev =
        prev !== "" &&
        (isAsciiAlnum(prev.charCodeAt(0)) ||
          prev === "_" ||
          prev === "/" ||
          prev === "&");
      if (
        !blockedPrev &&
        i + 1 < len &&
        text[i + 1] >= "1" &&
        text[i + 1] <= "9"
      ) {
        let j = i + 2;
        while (j < len && j - (i + 1) < 6 && isAsciiDigit(text.charCodeAt(j))) {
          j += 1;
        }
        // Word boundary after digits
        if (j === len || !isWordChar(text.charCodeAt(j))) {
          const raw = text.slice(i, j);
          const seq = Number(raw.slice(1));
          flushPlain(i);
          out.push({ type: "ref", value: raw, seq });
          i = j;
          plainStart = i;
          continue;
        }
      }
    }

    // 5. Local / workspace file paths (and inline local media path extraction)
    if (
      ch === "/" ||
      ch === "." ||
      ch === "~" ||
      ch === "f" ||
      ch === "F" ||
      isAsciiAlnum(text.charCodeAt(i)) ||
      ch === "_"
    ) {
      const shouldTryPath =
        ch === "/" ||
        text.startsWith("./", i) ||
        text.startsWith("../", i) ||
        text.startsWith("~/", i) ||
        text.startsWith("file://", i) ||
        text.startsWith("FILE://", i) ||
        isPathLeftBoundary(text, i);

      if (shouldTryPath) {
        const scanned = scanFilePathToken(text, i);
        if (scanned) {
          if (scanned.mediaKind && attachments && seenAttachments) {
            recordAttachment(
              attachments,
              seenAttachments,
              scanned.cleanPath,
              extractMediaFilename(scanned.cleanPath),
              scanned.mediaKind,
              scanned.isBare ? true : undefined,
            );
          }

          if (!scanned.isBare && (chatTokens || scanned.mediaKind)) {
            flushPlain(i);
            out.push({
              type: "filepath",
              value: scanned.raw,
              line: scanned.line,
              column: scanned.column,
            });
            i = scanned.end;
            plainStart = i;
            continue;
          }
          // Skip past scanned characters quickly
          i = scanned.end;
          continue;
        }
      }
    }

    i += 1;
  }

  flushPlain(len);
}

function recordAttachment(
  attachments: MediaAttachment[],
  seen: Set<string>,
  src: string,
  alt: string,
  kind: MediaKind,
  inferred?: boolean,
): void {
  const key = src.trim();
  if (!key) return;
  const dedupKey = stripFileScheme(key);
  if (seen.has(dedupKey)) {
    if (!inferred) {
      const existing = attachments.find((a) => stripFileScheme(a.src) === dedupKey);
      if (existing && existing.inferred) {
        existing.inferred = false;
        if (alt) existing.alt = alt;
      }
    }
    return;
  }
  seen.add(dedupKey);
  attachments.push({
    src: key,
    alt: alt || extractMediaFilename(key),
    kind,
    ...(inferred ? { inferred: true } : {}),
  });
}

// ============================================================================
// Inline Markdown Parser (O(N))
// ============================================================================

const ESCAPABLE_PUNCT = new Set([
  "\\",
  "`",
  "*",
  "_",
  "{",
  "}",
  "[",
  "]",
  "(",
  ")",
  "#",
  "+",
  "-",
  ".",
  "!",
  "|",
  "~",
  ">",
  "$",
]);

function isWhitespaceChar(ch: string | undefined): boolean {
  return ch === " " || ch === "\t" || ch === "\n" || ch === "\r";
}

/**
 * Find the matching closing delimiter (`**`, `~~`, `*`, `_`) within `[from, end)`.
 * Jumps over code spans and math spans in O(1). Returns index of closer or `-1`.
 */
function findClosingDelimiter(
  text: string,
  delim: "**" | "~~" | "*" | "_",
  from: number,
  end: number,
  codeSpans: Map<number, CodeSpanEntry>,
  mathSpans: Map<number, MathSpanEntry>,
): number {
  const dLen = delim.length;
  for (let i = from; i <= end - dLen; ) {
    const code = codeSpans.get(i);
    if (code) {
      i = code.end;
      continue;
    }
    const math = mathSpans.get(i);
    if (math) {
      i = math.end;
      continue;
    }
    if (text[i] === "\\" && i + 1 < end) {
      i += 2;
      continue;
    }
    if (
      (dLen === 2 && text[i] === delim[0] && text[i + 1] === delim[1]) ||
      (dLen === 1 && text[i] === delim[0])
    ) {
      // For single `*`, don't split a `**` closer prematurely unless it's `***`
      if (dLen === 1 && delim === "*" && i + 1 < end && text[i + 1] === "*") {
        // Allow closing `*` at end of `***` (e.g. `***bold italic***`)
        if (!(i + 2 < end && text[i + 2] === "*")) {
          i += 2;
          continue;
        }
      }
      // Closer cannot immediately follow whitespace
      if (i > from && !isWhitespaceChar(text[i - 1])) {
        // For `_`, don't close intraword (e.g., `foo_bar_baz`)
        if (
          delim === "_" &&
          i + 1 < end &&
          isAsciiAlnum(text.charCodeAt(i + 1))
        ) {
          i += 1;
          continue;
        }
        return i;
      }
    }
    i += 1;
  }
  return -1;
}

function parseInlineRange(
  text: string,
  start: number,
  end: number,
  depth: number,
  options: ParseMarkdownOptions,
  codeSpans: Map<number, CodeSpanEntry>,
  mathSpans: Map<number, MathSpanEntry>,
  links: Map<number, LinkMatchEntry>,
  attachments?: MediaAttachment[],
  seenAttachments?: Set<string>,
): InlineNode[] {
  const nodes: InlineNode[] = [];
  if (start >= end) return nodes;

  if (depth >= MAX_INLINE_DEPTH) {
    scanPlainTextTokens(
      text.slice(start, end),
      options,
      nodes,
      attachments,
      seenAttachments,
    );
    return nodes;
  }

  // Per-range exhausted delimiter set guarantees at most 1 failed scan per delimiter!
  const exhausted = new Set<string>();
  let plainBuf = "";

  const flushPlainBuf = () => {
    if (!plainBuf) return;
    scanPlainTextTokens(plainBuf, options, nodes, attachments, seenAttachments);
    plainBuf = "";
  };

  let i = start;
  while (i < end) {
    // 1. Pre-indexed code span (highest precedence, strictly literal)
    const codeSpan = codeSpans.get(i);
    if (codeSpan && codeSpan.end <= end) {
      flushPlainBuf();
      nodes.push({ type: "code", value: codeSpan.content });
      if (attachments && seenAttachments) {
        const candidate = extractCleanMediaCandidate(codeSpan.content, {
          allowBare: true,
          allowSpaces: true,
        });
        if (candidate) {
          recordAttachment(
            attachments,
            seenAttachments,
            candidate.src,
            extractMediaFilename(candidate.src),
            candidate.kind,
            true,
          );
        }
      }
      i = codeSpan.end;
      continue;
    }

    // 2. Pre-indexed inline math (`\(...\)`, inline `\[...\]`, guarded `$...$`)
    const mathSpan = mathSpans.get(i);
    if (mathSpan && mathSpan.end <= end) {
      flushPlainBuf();
      nodes.push({ type: "mathInline", tex: mathSpan.tex });
      i = mathSpan.end;
      continue;
    }

    // 3. Pre-indexed Markdown link or image `[label](dest)` / `![alt](src)`
    const linkMatch = links.get(i);
    if (linkMatch && linkMatch.end <= end) {
      flushPlainBuf();
      if (linkMatch.isImage) {
        const altText = text.slice(linkMatch.labelStart, linkMatch.labelEnd);
        const safeSrc = sanitizeMediaSrc(linkMatch.rawDest);
        if (safeSrc) {
          const mediaKind = detectMediaKind(safeSrc) ?? "image";
          nodes.push({
            type: "image",
            src: safeSrc,
            alt: altText,
            mediaKind,
          });
          if (attachments && seenAttachments) {
            recordAttachment(attachments, seenAttachments, safeSrc, altText, mediaKind);
          }
        } else {
          // Unsafe scheme (e.g. javascript:) -> render alt inertly as plain text
          pushText(nodes, altText);
        }
      } else {
        const labelNodes = parseInlineRange(
          text,
          linkMatch.labelStart,
          linkMatch.labelEnd,
          depth + 1,
          options,
          codeSpans,
          mathSpans,
          links,
          attachments,
          seenAttachments,
        );
        const safeHref = sanitizeHrefUrl(linkMatch.rawDest);
        if (safeHref) {
          const mediaKind = detectMediaKind(safeHref);
          nodes.push({
            type: "link",
            href: safeHref,
            label:
              labelNodes.length > 0
                ? labelNodes
                : [{ type: "text", value: safeHref }],
            mediaKind,
          });
          if (mediaKind && attachments && seenAttachments) {
            const altLabel =
              inlineNodesToPlainText(labelNodes) || extractMediaFilename(safeHref);
            recordAttachment(attachments, seenAttachments, safeHref, altLabel, mediaKind);
          }
        } else {
          // Unsafe link href (e.g. `javascript:alert(1)`) -> unwrap label inertly
          for (const child of labelNodes) {
            nodes.push(child);
          }
        }
      }
      i = linkMatch.end;
      continue;
    }

    const ch = text[i];

    // 4. Backslash escapes & hard line break `\\\n`
    if (ch === "\\" && i + 1 < end) {
      const next = text[i + 1];
      if (next === "\n") {
        flushPlainBuf();
        nodes.push({ type: "break" });
        i += 2;
        continue;
      }
      if (ESCAPABLE_PUNCT.has(next)) {
        // Flush before escaped char so escaped `@`/`#`/`*` don't merge unpredictably
        plainBuf += next;
        i += 2;
        continue;
      }
    }

    // 5. Hard line break (`  \n`) or soft newline (`\n`)
    if (ch === "\n") {
      if (plainBuf.endsWith("  ")) {
        plainBuf = plainBuf.slice(0, -2);
        flushPlainBuf();
        nodes.push({ type: "break" });
      } else {
        flushPlainBuf();
        nodes.push({ type: "break" });
      }
      i += 1;
      continue;
    }

    // 6. Bold `**...**`
    if (
      ch === "*" &&
      i + 1 < end &&
      text[i + 1] === "*" &&
      !exhausted.has("**") &&
      i + 2 < end &&
      !isWhitespaceChar(text[i + 2])
    ) {
      const closeIdx = findClosingDelimiter(
        text,
        "**",
        i + 2,
        end,
        codeSpans,
        mathSpans,
      );
      if (closeIdx !== -1) {
        flushPlainBuf();
        const children = parseInlineRange(
          text,
          i + 2,
          closeIdx,
          depth + 1,
          options,
          codeSpans,
          mathSpans,
          links,
          attachments,
          seenAttachments,
        );
        nodes.push({ type: "strong", children });
        i = closeIdx + 2;
        continue;
      }
      exhausted.add("**");
    }

    // 7. Strikethrough `~~...~~`
    if (
      ch === "~" &&
      i + 1 < end &&
      text[i + 1] === "~" &&
      !exhausted.has("~~") &&
      i + 2 < end &&
      !isWhitespaceChar(text[i + 2])
    ) {
      const closeIdx = findClosingDelimiter(
        text,
        "~~",
        i + 2,
        end,
        codeSpans,
        mathSpans,
      );
      if (closeIdx !== -1) {
        flushPlainBuf();
        const children = parseInlineRange(
          text,
          i + 2,
          closeIdx,
          depth + 1,
          options,
          codeSpans,
          mathSpans,
          links,
          attachments,
          seenAttachments,
        );
        nodes.push({ type: "del", children });
        i = closeIdx + 2;
        continue;
      }
      exhausted.add("~~");
    }

    // 8. Italic `*...*`
    if (
      ch === "*" &&
      !(i + 1 < end && text[i + 1] === "*") &&
      !exhausted.has("*") &&
      i + 1 < end &&
      !isWhitespaceChar(text[i + 1])
    ) {
      const closeIdx = findClosingDelimiter(
        text,
        "*",
        i + 1,
        end,
        codeSpans,
        mathSpans,
      );
      if (closeIdx !== -1) {
        flushPlainBuf();
        const children = parseInlineRange(
          text,
          i + 1,
          closeIdx,
          depth + 1,
          options,
          codeSpans,
          mathSpans,
          links,
          attachments,
          seenAttachments,
        );
        nodes.push({ type: "em", children });
        i = closeIdx + 1;
        continue;
      }
      exhausted.add("*");
    }

    // 9. Italic `_..._` (never triggers intraword like `foo_bar_baz`)
    if (
      ch === "_" &&
      !exhausted.has("_") &&
      i + 1 < end &&
      !isWhitespaceChar(text[i + 1]) &&
      (i === start || !isAsciiAlnum(text.charCodeAt(i - 1)))
    ) {
      const closeIdx = findClosingDelimiter(
        text,
        "_",
        i + 1,
        end,
        codeSpans,
        mathSpans,
      );
      if (closeIdx !== -1) {
        flushPlainBuf();
        const children = parseInlineRange(
          text,
          i + 1,
          closeIdx,
          depth + 1,
          options,
          codeSpans,
          mathSpans,
          links,
          attachments,
          seenAttachments,
        );
        nodes.push({ type: "em", children });
        i = closeIdx + 1;
        continue;
      }
      exhausted.add("_");
    }

    plainBuf += ch;
    i += 1;
  }

  flushPlainBuf();
  return nodes;
}

/** Parse inline Markdown spans (and optional chat tokens) in strictly O(N) time. */
export function parseInlines(
  text: string,
  options: ParseMarkdownOptions = {},
  attachments?: MediaAttachment[],
  seenAttachments?: Set<string>,
): InlineNode[] {
  if (!text) return [];
  const codeSpans = indexCodeSpans(text);
  const mathSpans = indexInlineMath(text, codeSpans);
  const links = indexMarkdownLinks(text, codeSpans, mathSpans);
  return parseInlineRange(
    text,
    0,
    text.length,
    0,
    options,
    codeSpans,
    mathSpans,
    links,
    attachments,
    seenAttachments,
  );
}

/** Extract clean plain text from an array of `InlineNode`s (used for CSV export & alt text). */
export function inlineNodesToPlainText(nodes: InlineNode[]): string {
  let out = "";
  for (const node of nodes) {
    switch (node.type) {
      case "text":
      case "code":
      case "mention":
      case "ref":
      case "command":
      case "filepath":
        out += node.value;
        break;
      case "mathInline":
        out += node.tex;
        break;
      case "strong":
      case "em":
      case "del":
        out += inlineNodesToPlainText(node.children);
        break;
      case "link":
        out += inlineNodesToPlainText(node.label);
        break;
      case "image":
        out += node.alt;
        break;
      case "break":
        out += " ";
        break;
    }
  }
  return out;
}

// ============================================================================
// GFM Table Parsing & Export Helpers (O(N))
// ============================================================================

/**
 * Split a GFM table row into raw cell strings, respecting:
 * - escaped pipes `\|` (unescaped to `|` outside code & math spans)
 * - pipes inside backtick inline code spans (`` `a | b` ``)
 * - pipes inside inline math spans (`$|x|$`, `$\|x\|_2$`)
 */
function splitTableRow(line: string): string[] {
  const trimmed = line.trim();
  if (!trimmed) return [];

  const codeSpans = indexCodeSpans(trimmed);
  const mathSpans = indexInlineMath(trimmed, codeSpans);
  const pipePositions: number[] = [];

  for (let i = 0; i < trimmed.length; ) {
    const code = codeSpans.get(i);
    if (code) {
      i = code.end;
      continue;
    }
    const math = mathSpans.get(i);
    if (math) {
      i = math.end;
      continue;
    }
    if (trimmed[i] === "\\" && i + 1 < trimmed.length) {
      i += 2;
      continue;
    }
    if (trimmed[i] === "|") {
      pipePositions.push(i);
    }
    i += 1;
  }

  if (pipePositions.length === 0) {
    return [unescapeTablePipes(trimmed)];
  }

  let sliceStart = 0;
  let pipeStartIdx = 0;
  let pipeEndIdx = pipePositions.length;
  let sliceEnd = trimmed.length;

  if (pipePositions[0] === 0) {
    sliceStart = 1;
    pipeStartIdx = 1;
  }
  if (
    pipeEndIdx > pipeStartIdx &&
    pipePositions[pipeEndIdx - 1] === trimmed.length - 1
  ) {
    sliceEnd = trimmed.length - 1;
    pipeEndIdx -= 1;
  }

  const cells: string[] = [];
  let cursor = sliceStart;
  for (let p = pipeStartIdx; p < pipeEndIdx; p += 1) {
    const pipePos = pipePositions[p];
    cells.push(unescapeTablePipes(trimmed.slice(cursor, pipePos).trim()));
    cursor = pipePos + 1;
  }
  cells.push(unescapeTablePipes(trimmed.slice(cursor, sliceEnd).trim()));
  return cells;
}

function unescapeTablePipes(cell: string): string {
  if (!cell.includes("\\|")) return cell;
  const codeSpans = indexCodeSpans(cell);
  const mathSpans = indexInlineMath(cell, codeSpans);
  let out = "";
  for (let i = 0; i < cell.length; ) {
    const code = codeSpans.get(i);
    if (code) {
      out += cell.slice(i, code.end);
      i = code.end;
      continue;
    }
    const math = mathSpans.get(i);
    if (math) {
      out += cell.slice(i, math.end);
      i = math.end;
      continue;
    }
    if (cell[i] === "\\" && i + 1 < cell.length && cell[i + 1] === "|") {
      out += "|";
      i += 2;
    } else {
      out += cell[i];
      i += 1;
    }
  }
  return out;
}

function parseTableSeparatorLine(line: string): TableAlign[] | null {
  const trimmed = line.trim();
  if (!trimmed || !trimmed.includes("-") || !trimmed.includes("|")) {
    return null;
  }
  // Quick O(N) character whitelist check
  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i];
    if (ch !== "|" && ch !== "-" && ch !== ":" && ch !== " " && ch !== "\t") {
      return null;
    }
  }
  const cells = splitTableRow(trimmed);
  if (cells.length === 0) return null;

  const alignments: TableAlign[] = [];
  for (const cell of cells) {
    if (!cell || !/^:?-{1,}:?$/.test(cell)) {
      return null;
    }
    const left = cell.startsWith(":");
    const right = cell.endsWith(":");
    if (left && right) alignments.push("center");
    else if (right) alignments.push("right");
    else if (left) alignments.push("left");
    else alignments.push(null);
  }
  return alignments;
}

function escapeCellForMarkdownExport(raw: string): string {
  const clean = raw.replace(/\r?\n/g, " ");
  const codeSpans = indexCodeSpans(clean);
  let out = "";
  for (let i = 0; i < clean.length; ) {
    const code = codeSpans.get(i);
    if (code) {
      out += clean.slice(i, code.end);
      i = code.end;
      continue;
    }
    if (clean[i] === "|" && !isPrecededByOddBackslashes(clean, i)) {
      out += "\\|";
    } else {
      out += clean[i];
    }
    i += 1;
  }
  return out;
}

/** Serialize a `TableNode` back into clean GFM pipe-table Markdown. */
export function tableToMarkdown(node: TableNode): string {
  const colCount = node.rawHeaders.length;
  const headerLine =
    "| " +
    node.rawHeaders.map((h) => escapeCellForMarkdownExport(h)).join(" | ") +
    " |";

  const sepCells: string[] = [];
  for (let c = 0; c < colCount; c += 1) {
    const align = node.alignments[c] ?? null;
    if (align === "center") sepCells.push(":---:");
    else if (align === "right") sepCells.push("---:");
    else if (align === "left") sepCells.push(":---");
    else sepCells.push("---");
  }
  const sepLine = "| " + sepCells.join(" | ") + " |";

  const bodyLines = node.rawRows.map(
    (row) =>
      "| " +
      Array.from({ length: colCount }, (_, c) =>
        escapeCellForMarkdownExport(row[c] ?? ""),
      ).join(" | ") +
      " |",
  );

  return [headerLine, sepLine, ...bodyLines].join("\n");
}

function csvEscapeCell(value: string): string {
  if (
    value.includes(",") ||
    value.includes('"') ||
    value.includes("\n") ||
    value.includes("\r")
  ) {
    return `"${value.replace(/"/g, '""')}"`;
  }
  return value;
}

/** Serialize a `TableNode` into RFC-4180 compliant CSV (with CRLF row delimiters). */
export function tableToCsv(node: TableNode): string {
  const colCount = node.headers.length;
  const headerRow = node.headers
    .map((cell, idx) => {
      const text = inlineNodesToPlainText(cell);
      return csvEscapeCell(text || node.rawHeaders[idx] || "");
    })
    .join(",");

  const dataRows = node.rows.map((row, rowIdx) =>
    Array.from({ length: colCount }, (_, c) => {
      const cell = row[c];
      const text = cell ? inlineNodesToPlainText(cell) : node.rawRows[rowIdx]?.[c] ?? "";
      return csvEscapeCell(text);
    }).join(","),
  );

  return [headerRow, ...dataRows].join("\r\n");
}

// ============================================================================
// Block-Level Helpers (Fences, HR, Headings, Lists, Callouts, Standalone Media)
// ============================================================================

interface FenceOpen {
  char: "`" | "~";
  len: number;
  lang: string;
}

function matchFenceOpen(line: string): FenceOpen | null {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  const ch = line[i];
  if (ch !== "`" && ch !== "~") return null;
  let count = 0;
  while (i + count < line.length && line[i + count] === ch) count += 1;
  if (count < 3) return null;
  const info = line.slice(i + count).trim();
  // CommonMark: backtick fence info string cannot contain backticks
  if (ch === "`" && info.includes("`")) return null;
  const firstToken = info.split(/\s+/)[0] ?? "";
  return {
    char: ch,
    len: count,
    lang: firstToken.toLowerCase(),
  };
}

function isFenceClose(line: string, open: FenceOpen): boolean {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  let count = 0;
  while (i + count < line.length && line[i + count] === open.char) count += 1;
  if (count < open.len) return false;
  return line.slice(i + count).trim().length === 0;
}

function isHorizontalRule(line: string): boolean {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  const ch = line[i];
  if (ch !== "-" && ch !== "*" && ch !== "_") return false;
  let count = 0;
  for (; i < line.length; i += 1) {
    if (line[i] === ch) {
      count += 1;
    } else if (line[i] !== " " && line[i] !== "\t") {
      return false;
    }
  }
  return count >= 3;
}

function matchHeading(line: string): { depth: 1 | 2 | 3 | 4 | 5 | 6; text: string } | null {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  if (line[i] !== "#") return null;
  let depth = 0;
  while (i + depth < line.length && line[i + depth] === "#" && depth <= 6) {
    depth += 1;
  }
  if (depth < 1 || depth > 6) return null;
  const after = i + depth;
  if (after < line.length && line[after] !== " " && line[after] !== "\t") {
    return null;
  }
  let text = line.slice(after).trim();
  // Strip optional closing `###` preceded by whitespace
  const closingMatch = /\s+#+\s*$/.exec(text);
  if (closingMatch) {
    text = text.slice(0, closingMatch.index).trim();
  }
  return { depth: depth as 1 | 2 | 3 | 4 | 5 | 6, text };
}

function isBlockquoteLine(line: string): boolean {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  return line[i] === ">";
}

function stripBlockquotePrefix(line: string): string {
  let i = 0;
  while (i < line.length && i < 3 && line[i] === " ") i += 1;
  if (line[i] !== ">") return line;
  i += 1;
  if (line[i] === " ") i += 1;
  return line.slice(i);
}

interface ListLineMatch {
  indent: number;
  ordered: boolean;
  start: number;
  checked: boolean | null;
  content: string;
}

function measureIndent(line: string): { indent: number; index: number } {
  let indent = 0;
  let index = 0;
  while (index < line.length) {
    if (line[index] === " ") {
      indent += 1;
      index += 1;
    } else if (line[index] === "\t") {
      indent += 2;
      index += 1;
    } else {
      break;
    }
  }
  return { indent, index };
}

function matchListLine(line: string): ListLineMatch | null {
  if (isHorizontalRule(line)) return null;
  const { indent, index } = measureIndent(line);
  if (index >= line.length) return null;

  let ordered = false;
  let start = 1;
  let restIdx = -1;

  const ch = line[index];
  if (
    (ch === "-" || ch === "*" || ch === "+") &&
    index + 1 < line.length &&
    (line[index + 1] === " " || line[index + 1] === "\t")
  ) {
    ordered = false;
    restIdx = index + 2;
  } else if (isAsciiDigit(line.charCodeAt(index))) {
    let j = index;
    while (j < line.length && j - index < 9 && isAsciiDigit(line.charCodeAt(j))) {
      j += 1;
    }
    if (
      j > index &&
      j + 1 < line.length &&
      (line[j] === "." || line[j] === ")") &&
      (line[j + 1] === " " || line[j + 1] === "\t")
    ) {
      ordered = true;
      start = Number(line.slice(index, j));
      restIdx = j + 2;
    }
  }

  if (restIdx === -1) return null;

  let content = line.slice(restIdx);
  let checked: boolean | null = null;
  if (
    content.length >= 4 &&
    content[0] === "[" &&
    (content[1] === " " || content[1] === "x" || content[1] === "X") &&
    content[2] === "]" &&
    (content[3] === " " || content[3] === "\t")
  ) {
    checked = content[1] !== " ";
    content = content.slice(4);
  }

  return { indent, ordered, start, checked, content };
}

/**
 * Detect whether a single trimmed line is purely a standalone media block:
 * - `![alt](src)`
 * - `[label](path.pdf|mp4|png)`
 * - `/path/to/demo.mp4`, `./report.pdf`, `file:///.../chart.png`
 */
function matchStandaloneMediaLine(line: string): MediaBlockNode | null {
  const trimmed = line.trim();
  if (!trimmed) return null;

  // 1. Standalone markdown image `![alt](src)` or link `[label](mediaPath)`
  if (trimmed.startsWith("![") || trimmed.startsWith("[")) {
    const codeSpans = indexCodeSpans(trimmed);
    const links = indexMarkdownLinks(trimmed, codeSpans);
    const entry = links.get(0);
    if (entry && entry.end === trimmed.length) {
      const label = trimmed.slice(entry.labelStart, entry.labelEnd).trim();
      if (entry.isImage) {
        const safeSrc = sanitizeMediaSrc(entry.rawDest);
        if (!safeSrc) return null;
        const kind = detectMediaKind(safeSrc) ?? "image";
        return {
          type: "media",
          src: safeSrc,
          alt: label || extractMediaFilename(safeSrc),
          kind,
        };
      }
      const safeHref = sanitizeHrefUrl(entry.rawDest);
      if (!safeHref) return null;
      const kind = detectMediaKind(safeHref);
      if (!kind) return null;
      return {
        type: "media",
        src: safeHref,
        alt: label || extractMediaFilename(safeHref),
        kind,
      };
    }
  }

  // 2. Standalone local media path, bare media filename (with optional #page=N),
  //    space/paren-containing path, or `file://` URI (optionally wrapped in `<...>`)
  let candidate = trimmed;
  if (candidate.startsWith("<") && candidate.endsWith(">") && candidate.length > 2) {
    candidate = candidate.slice(1, -1).trim();
  }

  const clean = extractCleanMediaCandidate(candidate, {
    allowBare: true,
    allowSpaces: true,
    strictStandaloneBareSpaces: true,
  });
  if (!clean) return null;

  const isInferred =
    clean.isBare || (!clean.hasExplicitPrefix && clean.src.includes(" "));

  return {
    type: "media",
    src: clean.src,
    alt: extractMediaFilename(clean.src),
    kind: clean.kind,
    ...(isInferred ? { inferred: true } : {}),
  };
}

// ============================================================================
// Recursive Block Parser (O(N))
// ============================================================================

function parseListBlock(
  lines: string[],
  startIdx: number,
  baseIndent: number,
  ordered: boolean,
  options: ParseMarkdownOptions,
  depth: number,
): { node: ListNode; nextIdx: number } {
  const firstMatch = matchListLine(lines[startIdx])!;
  const items: ListItemNode[] = [];
  const itemSeenSets: Set<string>[] = [];
  let i = startIdx;

  while (i < lines.length) {
    const line = lines[i];
    if (line.trim() === "") {
      // Peek ahead: if next non-blank line continues this list at >= baseIndent, keep going
      let peek = i + 1;
      while (peek < lines.length && lines[peek].trim() === "") peek += 1;
      if (peek < lines.length) {
        const nextList = matchListLine(lines[peek]);
        if (
          nextList &&
          nextList.indent >= baseIndent &&
          (nextList.indent > baseIndent || nextList.ordered === ordered)
        ) {
          i = peek;
          continue;
        }
      }
      break;
    }

    const matched = matchListLine(line);
    if (!matched) {
      // Indented continuation line belonging to the current item
      const { indent } = measureIndent(line);
      if (items.length > 0 && indent > baseIndent) {
        const prevItem = items[items.length - 1];
        const prevSeen = itemSeenSets[itemSeenSets.length - 1];
        const contNodes = parseInlines(
          line.trim(),
          options,
          prevItem.attachments,
          prevSeen,
        );
        if (prevItem.inlines.length > 0) {
          prevItem.inlines.push({ type: "break" });
        }
        prevItem.inlines.push(...contNodes);
        i += 1;
        continue;
      }
      break;
    }

    if (matched.indent < baseIndent) {
      break;
    }

    if (matched.indent > baseIndent) {
      if (items.length === 0 || depth >= MAX_BLOCK_DEPTH) {
        // Fallback: attach as flat item if depth cap hit
        const attachments: MediaAttachment[] = [];
        const seen = new Set<string>();
        items.push({
          checked: matched.checked,
          inlines: parseInlines(matched.content.trim(), options, attachments, seen),
          children: [],
          attachments,
        });
        itemSeenSets.push(seen);
        i += 1;
        continue;
      }
      const sub = parseListBlock(
        lines,
        i,
        matched.indent,
        matched.ordered,
        options,
        depth + 1,
      );
      items[items.length - 1].children.push(sub.node);
      i = sub.nextIdx;
      continue;
    }

    // Same indentation level: stop if list type switches (ul <-> ol)
    if (matched.ordered !== ordered) {
      break;
    }

    const attachments: MediaAttachment[] = [];
    const seen = new Set<string>();
    items.push({
      checked: matched.checked,
      inlines: parseInlines(matched.content.trim(), options, attachments, seen),
      children: [],
      attachments,
    });
    itemSeenSets.push(seen);
    i += 1;
  }

  return {
    node: {
      type: "list",
      ordered,
      start: firstMatch.start,
      items,
    },
    nextIdx: i,
  };
}

const MATH_BLOCK_ENVIRONMENTS = new Set([
  "equation",
  "equation*",
  "align",
  "align*",
  "gather",
  "gather*",
  "multline",
  "multline*",
  "eqnarray",
  "eqnarray*",
  "cases",
  "dcases",
  "rcases",
  "matrix",
  "bmatrix",
  "pmatrix",
  "vmatrix",
  "Bmatrix",
  "Vmatrix",
  "aligned",
  "gathered",
  "split",
]);

const BEGIN_ENV_RE = /^\\begin\{([a-zA-Z]+\*?)\}/;

interface MathBlockScanState {
  exhaustedDoubleDollar: boolean;
  exhaustedBracket: boolean;
}

function endsWithUnescapedDoubleDollar(s: string): boolean {
  return (
    s.length >= 2 &&
    s.endsWith("$$") &&
    !s.endsWith("$$$") &&
    !isPrecededByOddBackslashes(s, s.length - 2)
  );
}

function containsUnescapedDoubleDollar(s: string): boolean {
  for (let i = 0; i < s.length; ) {
    if (s[i] === "\\" && i + 1 < s.length) {
      i += 2;
      continue;
    }
    if (s[i] === "$" && i + 1 < s.length && s[i + 1] === "$") {
      return true;
    }
    i += 1;
  }
  return false;
}

function endsWithUnescapedCloseBracket(s: string): boolean {
  return (
    s.length >= 2 &&
    s.endsWith("\\]") &&
    !isPrecededByOddBackslashes(s, s.length - 2)
  );
}

function containsUnescapedCloseBracket(s: string): boolean {
  for (let i = 0; i < s.length; ) {
    if (s[i] === "\\" && i + 1 < s.length) {
      if (s[i + 1] === "]") return true;
      i += 2;
      continue;
    }
    i += 1;
  }
  return false;
}

function advanceEnvDepthOnLine(
  line: string,
  beginToken: string,
  endToken: string,
  startDepth: number,
): { depth: number; closedAt: number } {
  let depth = startDepth;
  let idx = 0;
  while (idx < line.length) {
    if (line[idx] === "\\" && idx + 1 < line.length && line[idx + 1] === "\\") {
      idx += 2;
      continue;
    }
    if (line.startsWith(beginToken, idx)) {
      depth += 1;
      idx += beginToken.length;
      continue;
    }
    if (line.startsWith(endToken, idx)) {
      depth -= 1;
      idx += endToken.length;
      if (depth === 0) {
        return { depth: 0, closedAt: idx };
      }
      continue;
    }
    idx += 1;
  }
  return { depth, closedAt: -1 };
}

/**
 * Strictly O(N) block-level display math parser supporting:
 * - `$$ ... $$` (single-line, multi-line, and streaming unclosed at EOF)
 * - `\[ ... \]` (single-line, multi-line, and streaming unclosed at EOF)
 * - Standalone LaTeX math environments (`\begin{equation|align|gather|multline|eqnarray|cases|bmatrix|pmatrix|vmatrix...}`)
 */
function tryParseMathBlock(
  lines: string[],
  startIdx: number,
  state: MathBlockScanState,
): { node: MathBlockNode; nextIdx: number } | null {
  const trimmed = lines[startIdx].trim();
  if (!trimmed) return null;

  const first = trimmed[0];
  if (first !== "$" && first !== "\\") return null;

  // 1. `$$ ... $$` display math block
  if (trimmed.startsWith("$$") && !trimmed.startsWith("$$$")) {
    // 1a. Standalone opening `$$`
    if (trimmed === "$$") {
      const bodyLines: string[] = [];
      for (let j = startIdx + 1; j < lines.length; j += 1) {
        const curTrimmed = lines[j].trim();
        if (curTrimmed === "$$") {
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        const curTrimEnd = lines[j].trimEnd();
        if (endsWithUnescapedDoubleDollar(curTrimEnd)) {
          const beforeClose = curTrimEnd.slice(0, -2);
          if (beforeClose.trim().length > 0) {
            bodyLines.push(beforeClose);
          }
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        bodyLines.push(lines[j]);
      }
      // Graceful streaming close at EOF if content has arrived
      const streamingTex = bodyLines.join("\n").trim();
      if (streamingTex.length > 0) {
        return {
          node: { type: "mathBlock", tex: streamingTex, closed: false },
          nextIdx: lines.length,
        };
      }
      return null;
    }

    // 1b. Single-line `$$ ... $$`
    if (trimmed.length > 4 && endsWithUnescapedDoubleDollar(trimmed)) {
      const inner = trimmed.slice(2, -2);
      if (inner.trim().length > 0 && !containsUnescapedDoubleDollar(inner)) {
        return {
          node: { type: "mathBlock", tex: inner.trim(), closed: true },
          nextIdx: startIdx + 1,
        };
      }
    }

    // 1c. Multi-line `$$<content>\n...\n$$` (only when a closing `$$` exists)
    if (!state.exhaustedDoubleDollar) {
      const bodyLines: string[] = [trimmed.slice(2)];
      for (let j = startIdx + 1; j < lines.length; j += 1) {
        if (matchFenceOpen(lines[j])) break;
        const curTrimmed = lines[j].trim();
        if (curTrimmed === "$$") {
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        const curTrimEnd = lines[j].trimEnd();
        if (endsWithUnescapedDoubleDollar(curTrimEnd)) {
          const beforeClose = curTrimEnd.slice(0, -2);
          if (beforeClose.trim().length > 0) {
            bodyLines.push(beforeClose);
          }
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        bodyLines.push(lines[j]);
      }
      state.exhaustedDoubleDollar = true;
    }
    return null;
  }

  // 2. `\[ ... \]` display math block
  if (trimmed.startsWith("\\[")) {
    // 2a. Standalone opening `\[`
    if (trimmed === "\\[") {
      const bodyLines: string[] = [];
      for (let j = startIdx + 1; j < lines.length; j += 1) {
        const curTrimmed = lines[j].trim();
        if (curTrimmed === "\\]") {
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        const curTrimEnd = lines[j].trimEnd();
        if (endsWithUnescapedCloseBracket(curTrimEnd)) {
          const beforeClose = curTrimEnd.slice(0, -2);
          if (beforeClose.trim().length > 0) {
            bodyLines.push(beforeClose);
          }
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        bodyLines.push(lines[j]);
      }
      const streamingTex = bodyLines.join("\n").trim();
      if (streamingTex.length > 0) {
        return {
          node: { type: "mathBlock", tex: streamingTex, closed: false },
          nextIdx: lines.length,
        };
      }
      return null;
    }

    // 2b. Single-line `\[ ... \]`
    if (trimmed.length > 4 && endsWithUnescapedCloseBracket(trimmed)) {
      const inner = trimmed.slice(2, -2);
      if (inner.trim().length > 0 && !containsUnescapedCloseBracket(inner)) {
        return {
          node: { type: "mathBlock", tex: inner.trim(), closed: true },
          nextIdx: startIdx + 1,
        };
      }
    }

    // 2c. Multi-line `\[<content>\n...\n\]`
    if (!state.exhaustedBracket) {
      const bodyLines: string[] = [trimmed.slice(2)];
      for (let j = startIdx + 1; j < lines.length; j += 1) {
        if (matchFenceOpen(lines[j])) break;
        const curTrimmed = lines[j].trim();
        if (curTrimmed === "\\]") {
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        const curTrimEnd = lines[j].trimEnd();
        if (endsWithUnescapedCloseBracket(curTrimEnd)) {
          const beforeClose = curTrimEnd.slice(0, -2);
          if (beforeClose.trim().length > 0) {
            bodyLines.push(beforeClose);
          }
          const tex = bodyLines.join("\n").trim();
          if (tex.length === 0) return null;
          return {
            node: { type: "mathBlock", tex, closed: true },
            nextIdx: j + 1,
          };
        }
        bodyLines.push(lines[j]);
      }
      state.exhaustedBracket = true;
    }
    return null;
  }

  // 3. Standalone LaTeX math environment `\begin{env}...\end{env}`
  if (trimmed.startsWith("\\begin{")) {
    const m = BEGIN_ENV_RE.exec(trimmed);
    if (!m) return null;
    const env = m[1];
    if (!MATH_BLOCK_ENVIRONMENTS.has(env)) return null;

    const beginToken = `\\begin{${env}}`;
    const endToken = `\\end{${env}}`;

    const firstPass = advanceEnvDepthOnLine(trimmed, beginToken, endToken, 0);
    if (firstPass.depth === 0 && firstPass.closedAt !== -1) {
      // Single-line environment must have only optional whitespace after `\end{env}`
      if (trimmed.slice(firstPass.closedAt).trim().length !== 0) {
        return null;
      }
      return {
        node: { type: "mathBlock", tex: trimmed, closed: true },
        nextIdx: startIdx + 1,
      };
    }

    let depth = firstPass.depth;
    for (let j = startIdx + 1; j < lines.length; j += 1) {
      const step = advanceEnvDepthOnLine(lines[j], beginToken, endToken, depth);
      depth = step.depth;
      if (depth === 0 && step.closedAt !== -1) {
        if (lines[j].slice(step.closedAt).trim().length !== 0) {
          return null;
        }
        return {
          node: {
            type: "mathBlock",
            tex: lines.slice(startIdx, j + 1).join("\n").trim(),
            closed: true,
          },
          nextIdx: j + 1,
        };
      }
    }

    // Graceful streaming close at EOF
    return {
      node: {
        type: "mathBlock",
        tex: lines.slice(startIdx).join("\n").trim(),
        closed: false,
      },
      nextIdx: lines.length,
    };
  }

  return null;
}

function isBlockStart(
  lines: string[],
  idx: number,
  mathState: MathBlockScanState,
): boolean {
  const line = lines[idx];
  if (line.trim() === "") return true;
  if (matchFenceOpen(line)) return true;
  if (tryParseMathBlock(lines, idx, mathState) !== null) return true;
  if (isHorizontalRule(line)) return true;
  if (matchHeading(line)) return true;
  if (isBlockquoteLine(line)) return true;
  if (matchListLine(line)) return true;
  if (matchStandaloneMediaLine(line)) return true;
  if (
    idx + 1 < lines.length &&
    line.includes("|") &&
    parseTableSeparatorLine(lines[idx + 1]) !== null
  ) {
    return true;
  }
  return false;
}

function parseBlocks(
  lines: string[],
  options: ParseMarkdownOptions,
  depth: number,
): BlockNode[] {
  const blocks: BlockNode[] = [];
  const mathState: MathBlockScanState = {
    exhaustedDoubleDollar: false,
    exhaustedBracket: false,
  };
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Skip blank lines
    if (line.trim() === "") {
      i += 1;
      continue;
    }

    // 1. Fenced code block (gracefully closes unclosed streaming fences at EOF)
    const fence = matchFenceOpen(line);
    if (fence) {
      i += 1;
      const codeLines: string[] = [];
      let closed = false;
      while (i < lines.length) {
        if (isFenceClose(lines[i], fence)) {
          closed = true;
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({
        type: "code",
        lang: fence.lang,
        value: codeLines.join("\n"),
        closed,
      });
      continue;
    }

    // 2. Display Math Block (`$$...$$`, `\[...\]`, standalone `\begin{env}...\end{env}`)
    const mathBlock = tryParseMathBlock(lines, i, mathState);
    if (mathBlock) {
      blocks.push(mathBlock.node);
      i = mathBlock.nextIdx;
      continue;
    }

    // 3. GFM Pipe Table
    if (
      i + 1 < lines.length &&
      line.includes("|") &&
      parseTableSeparatorLine(lines[i + 1]) !== null
    ) {
      const alignments = parseTableSeparatorLine(lines[i + 1])!;
      const rawHeaders = splitTableRow(line);
      const colCount = Math.max(rawHeaders.length, alignments.length);
      const paddedHeaders = Array.from(
        { length: colCount },
        (_, c) => rawHeaders[c] ?? "",
      );
      const paddedAlignments: TableAlign[] = Array.from(
        { length: colCount },
        (_, c) => alignments[c] ?? null,
      );

      i += 2;
      const rawRows: string[][] = [];
      while (i < lines.length) {
        const rowLine = lines[i];
        if (
          rowLine.trim() === "" ||
          !rowLine.includes("|") ||
          matchFenceOpen(rowLine) ||
          isHorizontalRule(rowLine) ||
          matchHeading(rowLine) ||
          isBlockquoteLine(rowLine)
        ) {
          break;
        }
        const rawCells = splitTableRow(rowLine);
        rawRows.push(
          Array.from({ length: colCount }, (_, c) => rawCells[c] ?? ""),
        );
        i += 1;
      }

      blocks.push({
        type: "table",
        headers: paddedHeaders.map((cell) => parseInlines(cell, options)),
        rawHeaders: paddedHeaders,
        alignments: paddedAlignments,
        rows: rawRows.map((row) =>
          row.map((cell) => parseInlines(cell, options)),
        ),
        rawRows,
      });
      continue;
    }

    // 3. Horizontal rule
    if (isHorizontalRule(line)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    // 4. ATX Heading
    const heading = matchHeading(line);
    if (heading) {
      blocks.push({
        type: "heading",
        depth: heading.depth,
        children: parseInlines(heading.text, options),
      });
      i += 1;
      continue;
    }

    // 5. Blockquote & GitHub Callout
    if (isBlockquoteLine(line)) {
      const innerLines: string[] = [];
      while (i < lines.length && isBlockquoteLine(lines[i])) {
        innerLines.push(stripBlockquotePrefix(lines[i]));
        i += 1;
      }

      let callout: CalloutKind | null = null;
      let title: string | undefined;

      if (innerLines.length > 0) {
        const firstTrimmed = innerLines[0].trim();
        const ghCallout = /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\s+(.*))?$/i.exec(
          firstTrimmed,
        );
        if (ghCallout) {
          callout = ghCallout[1].toLowerCase() as CalloutKind;
          const customTitle = ghCallout[2]?.trim();
          if (customTitle) {
            title = customTitle;
          }
          innerLines.shift();
        } else if (firstTrimmed.startsWith("⚠️") || firstTrimmed.startsWith("⚠")) {
          callout = "warning";
        }
      }

      const children =
        depth < MAX_BLOCK_DEPTH
          ? parseBlocks(innerLines, options, depth + 1)
          : innerLines
              .filter((l) => l.trim().length > 0)
              .map<ParagraphNode>((l) => {
                const attachments: MediaAttachment[] = [];
                const seen = new Set<string>();
                return {
                  type: "paragraph",
                  children: parseInlines(l, options, attachments, seen),
                  attachments,
                };
              });

      blocks.push({
        type: "blockquote",
        callout,
        title,
        children,
      });
      continue;
    }

    // 6. Ordered / Unordered / Task List (with nested indentation)
    const listMatch = matchListLine(line);
    if (listMatch) {
      const parsed = parseListBlock(
        lines,
        i,
        listMatch.indent,
        listMatch.ordered,
        options,
        depth,
      );
      blocks.push(parsed.node);
      i = parsed.nextIdx;
      continue;
    }

    // 7. Standalone Media Block
    const mediaBlock = matchStandaloneMediaLine(line);
    if (mediaBlock) {
      blocks.push(mediaBlock);
      i += 1;
      continue;
    }

    // 8. Paragraph (collect contiguous non-block lines)
    const paraLines: string[] = [line];
    i += 1;
    while (i < lines.length && !isBlockStart(lines, i, mathState)) {
      paraLines.push(lines[i]);
      i += 1;
    }
    const paraText = paraLines.join("\n");
    const attachments: MediaAttachment[] = [];
    const seenAttachments = new Set<string>();
    const children = parseInlines(
      paraText,
      options,
      attachments,
      seenAttachments,
    );
    blocks.push({
      type: "paragraph",
      children,
      attachments,
    });
  }

  return blocks;
}

/**
 * Parse a Markdown document into an array of typed `BlockNode` AST entries.
 * Strictly O(N) time and memory; safe for untrusted/streaming agent output.
 */
export function parseMarkdown(
  content: string,
  options: ParseMarkdownOptions = {},
): BlockNode[] {
  if (!content) return [];
  const normalized = content.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  return parseBlocks(lines, options, 0);
}
