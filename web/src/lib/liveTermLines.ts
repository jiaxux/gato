import { parseAnsi, parseAnsiFrom, type AnsiSegment, type AnsiStyle } from "./ansi";

// Frame helpers for the mobile live terminal: turn one `capture-pane -e`
// snapshot into per-line styled segments the component can render as DOM
// rows. SGR state legitimately spans lines (tmux emits a reset only when
// the style changes), so the split happens AFTER parsing, carrying each
// segment's style across the newline.

export function ansiToLines(content: string): AnsiSegment[][] {
  const segs = parseAnsi(content);
  const lines: AnsiSegment[][] = [[]];
  for (const seg of segs) {
    const parts = seg.text.split("\n");
    parts.forEach((part, i) => {
      if (i > 0) lines.push([]);
      if (part.length > 0) {
        lines[lines.length - 1]!.push({ text: part, style: seg.style });
      }
    });
  }
  // capture-pane terminates every line, including the last, with `\n`;
  // drop the phantom empty line that trailing terminator creates so the
  // last rendered row is the pane's real bottom row.
  if (lines.length > 1 && lines[lines.length - 1]!.length === 0) {
    lines.pop();
  }
  return lines;
}

interface CachedLine {
  segs: AnsiSegment[];
  /** SGR state left in effect after this line, threaded into the next. */
  exit: AnsiStyle;
}

/** Key for the SGR state a line is entered with. Two identical raw lines
 *  parsed under different carried styles are different render results, so
 *  the entry state is part of the cache key. */
function styleKey(s: AnsiStyle): string {
  return `${s.fg ?? ""}|${s.bg ?? ""}|${+!!s.bold}${+!!s.dim}${+!!s.italic}${+!!s.underline}${+!!s.inverse}`;
}

/**
 * Frame-to-frame parse cache for [`ansiToLines`]-equivalent output.
 *
 * A streamed capture frame is byte-identical to the previous one on almost
 * every line (only the tail moves), yet re-parsing the whole window per
 * frame made every line's segment arrays fresh objects, which both burned
 * main-thread time on multi-thousand-line reading windows and defeated the
 * row memoization downstream (every mounted row re-rendered per frame, the
 * scroll-jank driver on phones). `lines()` parses per line, keyed on
 * (entry SGR state, raw line), and returns the SAME segment arrays for
 * unchanged lines, so identity-based memo and WeakMap caches hold.
 *
 * Two-generation eviction: entries used by the current frame move to the
 * live generation; the rest are dropped when the next frame arrives.
 * Memory is bounded to two frames' unique lines, and re-running on the
 * same content (React StrictMode double-invoke) converges to identical
 * output and identities.
 */
export class LineParseCache {
  private live = new Map<string, CachedLine>();
  private prev = new Map<string, CachedLine>();

  lines(content: string): AnsiSegment[][] {
    this.prev = this.live;
    this.live = new Map();
    const raw = content.split("\n");
    const lines: AnsiSegment[][] = [];
    let entry: AnsiStyle = {};
    for (const r of raw) {
      // NUL separator: it appears in neither a style key (CSS color
      // strings) nor capture-pane text, so the key cannot be ambiguous.
      const key = styleKey(entry) + "\u0000" + r;
      let hit = this.live.get(key) ?? this.prev.get(key);
      if (!hit) {
        const parsed = parseAnsiFrom(r, entry);
        hit = { segs: parsed.segs, exit: parsed.exit };
      }
      this.live.set(key, hit);
      lines.push(hit.segs);
      entry = hit.exit;
    }
    // Mirror ansiToLines: capture-pane terminates every line, including
    // the last, with `\n`; drop the phantom empty line that creates.
    if (lines.length > 1 && lines[lines.length - 1]!.length === 0) {
      lines.pop();
    }
    return lines;
  }
}

/** Plain text of one rendered line (for tests / cursor math). */
export function lineText(line: AnsiSegment[]): string {
  return line.map((s) => s.text).join("");
}

// Match http(s) URLs so agent output in the terminal view can be linkified.
// ponytail: plain per-line regex, no OSC 8 / reflow tracking (there is no
// xterm here). A URL split across wrapped visual rows linkifies only its
// first part; upgrade to reflow-aware matching only if that proves painful.
const URL_RE = /https?:\/\/\S+/g;
// Trailing punctuation that is usually sentence/wrapping syntax, not the URL
// (e.g. `see https://x.com/a).`). Stripped from the match; re-emitted as text.
const URL_TRAILING = /[.,;:!?)\]}'">]+$/;

export interface UrlPart {
  text: string;
  /** The href when this part is a link, else null. */
  url: string | null;
}

export interface TerminalLinkPart {
  text: string;
  /** HTTP(S) URL when this part is an external link, else null. */
  url: string | null;
  /** Media file path (image/PDF/video) when this part is a clickable local/remote media preview, else null. */
  mediaPath: string | null;
}

const MEDIA_EXT_RE = /\.(?:png|jpe?g|webp|gif|svg|bmp|tiff?|pdf|mp4|mov|mkv|webm|avi|m4v)(?:[#?]\S*)?$/i;
const LEADING_WRAP_RE = /^["'`(\[{<,;:!?*（【《「]+/;
const TRAILING_WRAP_RE = /["'`)\]}>,;:!?*.，。；：、）】》」]+$/;

function extractMediaPathFromToken(raw: string): { leading: string; core: string; trailing: string; path: string } | null {
  if (!raw.includes(".")) return null;
  const leadMatch = raw.match(LEADING_WRAP_RE);
  const leading = leadMatch ? leadMatch[0] : "";
  const afterLead = raw.slice(leading.length);
  const trailMatch = afterLead.match(TRAILING_WRAP_RE);
  const trailing = trailMatch ? trailMatch[0] : "";
  const core = trailing ? afterLead.slice(0, -trailing.length) : afterLead;
  if (!core) return null;

  let cleaned = core;
  if (cleaned.startsWith("file://localhost/")) {
    cleaned = cleaned.slice("file://localhost".length);
  } else if (cleaned.startsWith("file://")) {
    cleaned = cleaned.slice("file://".length);
  } else if (cleaned.includes("://")) {
    return null;
  }
  if (!MEDIA_EXT_RE.test(cleaned)) return null;
  // Require at least one filename character before the extension dot.
  const noQuery = cleaned.split("#")[0]!.split("?")[0]!;
  const base = noQuery.slice(noQuery.lastIndexOf("/") + 1);
  if (base.startsWith(".") || base.length < 5) return null;
  return { leading, core, trailing, path: noQuery };
}

/** Split one line of plain text into external HTTP(S) links, clickable media
 *  file paths (images/PDFs/videos), and plain text segments. Fast-paths when
 *  no dot or scheme is present so 99% of terminal spans allocate nothing. */
export function splitUrlsAndMedia(text: string): TerminalLinkPart[] {
  if (!text.includes("://") && !text.includes(".")) {
    return [{ text, url: null, mediaPath: null }];
  }
  const urlParts = splitUrls(text);
  const out: TerminalLinkPart[] = [];
  const pushPlain = (s: string) => {
    if (!s) return;
    const prev = out[out.length - 1];
    if (prev && prev.url === null && prev.mediaPath === null) {
      prev.text += s;
    } else {
      out.push({ text: s, url: null, mediaPath: null });
    }
  };

  for (const part of urlParts) {
    if (part.url) {
      out.push({ text: part.text, url: part.url, mediaPath: null });
      continue;
    }
    if (!part.text.includes(".")) {
      pushPlain(part.text);
      continue;
    }
    // Split on whitespace and CJK separators while preserving exact delimiters.
    const tokens = part.text.split(/(\s+|[，。；：、（）【】《》「」])/);
    for (const tok of tokens) {
      if (!tok) continue;
      const media = extractMediaPathFromToken(tok);
      if (media) {
        if (media.leading) pushPlain(media.leading);
        out.push({ text: media.core, url: null, mediaPath: media.path });
        if (media.trailing) pushPlain(media.trailing);
      } else {
        pushPlain(tok);
      }
    }
  }
  return out.length > 0 ? out : [{ text, url: null, mediaPath: null }];
}

/** Split one line of plain text into link and non-link parts. Returns a
 *  single non-link part when there are no URLs. */
export function splitUrls(text: string): UrlPart[] {
  const parts: UrlPart[] = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    const start = m.index;
    const raw = m[0];
    const trimmed = raw.replace(URL_TRAILING, "");
    // Keep the trimmed form only if a host character survives; otherwise the
    // match was scheme + punctuation and the original stands.
    const url = /^https?:\/\/\S/.test(trimmed) ? trimmed : raw;
    if (start > last) parts.push({ text: text.slice(last, start), url: null });
    parts.push({ text: url, url });
    last = start + url.length;
  }
  if (parts.length === 0) return [{ text, url: null }];
  if (last < text.length) parts.push({ text: text.slice(last), url: null });
  return parts;
}

// Terminal cell widths, wcwidth-style: combining marks and zero-width
// joiners take no cell; East Asian Wide/Fullwidth and emoji take two.
// tmux wraps by cells, so wrapping (and the cursor math built on it)
// must count the same way, not in UTF-16 code units.
const ZERO_WIDTH = /[\u200B-\u200D\uFEFF]|\p{M}/u;
const WIDE =
  /[\u1100-\u115F\u2E80-\u303E\u3041-\u33FF\u3400-\u4DBF\u4E00-\u9FFF\uA000-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE30-\uFE4F\uFF00-\uFF60\uFFE0-\uFFE6\u{1F300}-\u{1FAFF}]|\p{Emoji_Presentation}/u;
const ASCII_PRINTABLE_ONLY = /^[\x20-\x7E]*$/;

export function cellWidth(codePoint: string): number {
  if (ZERO_WIDTH.test(codePoint)) return 0;
  return WIDE.test(codePoint) ? 2 : 1;
}

export function textWidth(text: string): number {
  if (ASCII_PRINTABLE_ONLY.test(text)) return text.length;
  let width = 0;
  for (const ch of text) width += cellWidth(ch);
  return width;
}

/** Find the code point in `text` whose terminal cell range contains `col`
 *  (cell units from the start of `text`), or null if `col` falls at or
 *  past the end. Iterates code points (an emoji's surrogate pair never
 *  splits) and counts cells the same way `textWidth`/`wrapLine` do, so a
 *  cursor column from tmux (already cell-based) lands on the right glyph
 *  even when wide CJK or zero-width characters precede it. */
export function findCursorCharIndex(text: string, col: number): number | null {
  if (ASCII_PRINTABLE_ONLY.test(text)) {
    return col >= 0 && col < text.length ? col : null;
  }
  let c = 0;
  let i = 0;
  for (const ch of text) {
    const w = cellWidth(ch);
    if (col >= c && col < c + w) return i;
    c += w;
    i++;
  }
  return null;
}

/** Hard-wrap one styled line at `cols` terminal cells, preserving
 *  segment styles across the breaks. Lines at or under the limit return
 *  a single visual row (the normal case: the pane is sized to the
 *  viewer's grid, so this is the identity). Wider lines appear when
 *  another writer resized the tmux window out from under the viewer;
 *  wrapping keeps them readable until the server re-asserts the grid.
 *  Iterates code points (an emoji's surrogate pair never splits) and
 *  counts cells, so CJK and emoji wrap where tmux would wrap them. */
export function wrapLine(line: AnsiSegment[], cols: number): AnsiSegment[][] {
  if (!Number.isFinite(cols) || cols <= 0) return [line];
  const total = line.reduce((n, s) => n + textWidth(s.text), 0);
  if (total <= cols) return [line];
  const rows: AnsiSegment[][] = [];
  let current: AnsiSegment[] = [];
  let used = 0;
  for (const seg of line) {
    let chunk = "";
    const flushChunk = () => {
      if (chunk.length > 0) {
        current.push({ text: chunk, style: seg.style });
        chunk = "";
      }
    };
    for (const ch of seg.text) {
      const w = cellWidth(ch);
      // A wide char that doesn't fit wraps whole (terminals leave the
      // last cell empty); zero-width marks stay with their base char.
      if (used + w > cols && used > 0) {
        flushChunk();
        rows.push(current);
        current = [];
        used = 0;
      }
      chunk += ch;
      used += w;
    }
    flushChunk();
  }
  if (current.length > 0 || rows.length === 0) rows.push(current);
  return rows;
}
