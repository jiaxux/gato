import { getToken } from "./token";

export type MediaKind = "image" | "pdf" | "video";

const IMAGE_EXT_RE = /\.(?:png|jpe?g|webp|gif|svg|bmp|tiff?)$/i;
const PDF_EXT_RE = /\.pdf$/i;
const VIDEO_EXT_RE = /\.(?:mp4|mov|mkv|webm|avi|m4v)$/i;

const NON_FILE_SCHEME_RE = /^(?:https?|data|blob|mailto|tel|javascript|ftp|vscode|vscode-insiders):/i;
const ANY_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//;
const INVALID_PATH_CHARS_RE = /[\0*<>|\r\n]/;

const LEADING_WRAP_RE = /^["'`([{<,;:!?*（【《「]+/;
const TRAILING_WRAP_RE = /["'`)\]}>,;:!?*.，。；：、）】》」]+$/;

const DEVICE_BINDING_STORAGE_KEY = "aoe_device_binding_secret_v1";

/** Strip `file://localhost` / `file://` prefix if present. */
export function stripFileScheme(raw: string): string {
  if (/^file:\/\/localhost\//i.test(raw)) {
    return raw.slice("file://localhost".length);
  }
  if (/^file:\/\//i.test(raw)) {
    const rest = raw.slice("file://".length);
    // Windows `file:///C:/foo` -> `C:/foo`
    if (/^\/[a-zA-Z]:[/\\]/.test(rest)) return rest.slice(1);
    return rest;
  }
  return raw;
}

/** Normalize a candidate media path (trim, unescape `\ ` / `\t`, strip `file://`,
 *  strip `#fragment` and `?query`). Returns `null` for external URLs or non-media paths. */
export function normalizeMediaPath(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || INVALID_PATH_CHARS_RE.test(trimmed)) return null;
  if (NON_FILE_SCHEME_RE.test(trimmed) || trimmed.startsWith("//")) return null;

  let cleaned = stripFileScheme(trimmed);
  // Reject any remaining non-file URL scheme (`s3://`, `ssh://`, etc.).
  if (ANY_SCHEME_RE.test(cleaned)) return null;

  // Unescape POSIX shell-escaped spaces/tabs (e.g. from ChatComposer.escapePastePath).
  cleaned = cleaned.replace(/\\([ \t])/g, "$1");

  const withoutHash = cleaned.split("#")[0] ?? "";
  const withoutQuery = withoutHash.split("?")[0] ?? "";
  if (!withoutQuery || INVALID_PATH_CHARS_RE.test(withoutQuery)) return null;

  const base = mediaBasename(withoutQuery);
  const dotIdx = base.lastIndexOf(".");
  if (dotIdx <= 0) return null;
  const stem = base.slice(0, dotIdx);
  if (!stem || /^\.+$/.test(stem)) return null;

  const kind = classifyExtension(withoutQuery);
  if (!kind) return null;

  return withoutQuery;
}

function classifyExtension(cleanPath: string): MediaKind | null {
  if (IMAGE_EXT_RE.test(cleanPath)) return "image";
  if (PDF_EXT_RE.test(cleanPath)) return "pdf";
  if (VIDEO_EXT_RE.test(cleanPath)) return "video";
  return null;
}

/** Classify a path into `"image"`, `"pdf"`, `"video"`, or `null` if it does not match
 *  the server `/api/sessions/:id/media` allowlist. */
export function detectMediaKind(path: string): MediaKind | null {
  const normalized = normalizeMediaPath(path);
  return normalized ? classifyExtension(normalized) : null;
}

/** True when `path` is a local/relative media file supported by `/api/sessions/:id/media`. */
export function isMediaPath(path: string): boolean {
  return detectMediaKind(path) !== null;
}

/** Extract the filename from a path (stripping `file://`, `#hash`, and `?query`). */
export function mediaBasename(path: string): string {
  const stripped = stripFileScheme(path.trim());
  const clean = (stripped.split("#")[0] ?? stripped).split("?")[0] ?? stripped;
  const parts = clean.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] ?? clean;
}

/** Build the authenticated session media endpoint URL. */
export function buildSessionMediaUrl(sessionId: string, path: string): string {
  return `/api/sessions/${encodeURIComponent(sessionId)}/media?path=${encodeURIComponent(path)}`;
}

function formatScaledUnit(value: number): string {
  if (value >= 100) return String(Math.round(value));
  return String(Number(value.toFixed(1)));
}

/** Format a byte count into a compact human-readable string (e.g. `512 B`, `14.2 KB`, `3.4 MB`). */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${Math.floor(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${formatScaledUnit(kb)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${formatScaledUnit(mb)} MB`;
  const gb = mb / 1024;
  return `${formatScaledUnit(gb)} GB`;
}

/** Parse the total file size from an HTTP `Content-Range` header (e.g. `bytes 0-0/12345`). */
export function parseContentRangeTotal(header: string | null): number | null {
  if (!header) return null;
  const match = /\/(\d+)\s*$/.exec(header.trim());
  if (!match) return null;
  const total = Number(match[1]);
  return Number.isFinite(total) && total >= 0 ? total : null;
}

/** True when a device-binding secret is stored in localStorage (used to detect
 *  passphrase-wall auth where bare `<img>`/`<video>` tags need an authed `fetch` fallback). */
export function hasStoredDeviceBinding(): boolean {
  if (typeof window === "undefined") return false;
  try {
    const val = window.localStorage.getItem(DEVICE_BINDING_STORAGE_KEY);
    return Boolean(val && val.length >= 43 && val.length <= 44);
  } catch {
    return false;
  }
}

/** Build headers for authenticated `/media` fetches. */
export function buildMediaAuthHeaders(extra?: Record<string, string>): Record<string, string> {
  const headers: Record<string, string> = extra ? { ...extra } : {};
  const token = getToken();
  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }
  return headers;
}

/** Remove Markdown fenced code blocks (`` ``` `` and `~~~`), including unclosed
 *  trailing fences during live streaming. */
function stripFencedCodeBlocks(text: string): string {
  const lines = text.split("\n");
  const kept: string[] = [];
  let fenceChar: "`" | "~" | null = null;
  let fenceLen = 0;

  for (const line of lines) {
    if (fenceChar === null) {
      const open = /^\s{0,3}(`{3,}|~{3,})/.exec(line);
      if (open && open[1]) {
        fenceChar = open[1][0] as "`" | "~";
        fenceLen = open[1].length;
        continue;
      }
      kept.push(line);
    } else {
      const trimmed = line.trim();
      const closeRe = fenceChar === "`" ? /^`+$/ : /^~+$/;
      if (trimmed.length >= fenceLen && closeRe.test(trimmed)) {
        fenceChar = null;
        fenceLen = 0;
      }
    }
  }

  return kept.join("\n");
}

/** Parse a Markdown link/image destination starting at the opening `(` index.
 *  Handles `<path with spaces>` and balanced parentheses like `shot_(1).png`,
 *  plus optional `"title"` / `'title'`. */
function parseMarkdownDestination(text: string, openParenIdx: number): { target: string; endIdx: number } | null {
  if (text[openParenIdx] !== "(") return null;
  let i = openParenIdx + 1;
  while (i < text.length && (text[i] === " " || text[i] === "\t")) i += 1;
  if (i >= text.length) return null;

  let target: string;
  if (text[i] === "<") {
    const closeAngle = text.indexOf(">", i + 1);
    if (closeAngle === -1 || text.slice(i + 1, closeAngle).includes("\n")) return null;
    target = text.slice(i + 1, closeAngle).trim();
    i = closeAngle + 1;
  } else {
    let depth = 0;
    const start = i;
    while (i < text.length) {
      const ch = text[i]!;
      if (ch === "\n") return null;
      if (ch === "\\" && i + 1 < text.length) {
        i += 2;
        continue;
      }
      if (ch === "(") {
        depth += 1;
      } else if (ch === ")") {
        if (depth === 0) break;
        depth -= 1;
      } else if ((ch === " " || ch === "\t") && depth === 0) {
        break;
      }
      i += 1;
    }
    target = text.slice(start, i);
  }

  // Skip optional whitespace + title before closing `)`.
  while (i < text.length && (text[i] === " " || text[i] === "\t")) i += 1;
  if (i < text.length && (text[i] === '"' || text[i] === "'")) {
    const quote = text[i]!;
    i += 1;
    while (i < text.length && text[i] !== quote && text[i] !== "\n") {
      if (text[i] === "\\" && i + 1 < text.length) i += 2;
      else i += 1;
    }
    if (text[i] !== quote) return null;
    i += 1;
    while (i < text.length && (text[i] === " " || text[i] === "\t")) i += 1;
  }

  if (text[i] !== ")") return null;
  return { target: target.trim(), endIdx: i + 1 };
}

function dedupeKey(path: string): string {
  return path.replace(/^\.\//, "");
}

function looksLikeSinglePathWithSpaces(raw: string): boolean {
  const trimmed = raw.trim();
  if (!/^(?:\/|~\/|\.\.?\/|file:\/\/)/i.test(trimmed)) return false;
  // Reject shell commands, pipes/chaining, or multi-path sequences like `/a.png /b.png` or `open /a.png`.
  if (/(?:&&|\|\||[;`$])/.test(trimmed)) return false;
  if (/\s+(?:\/|~\/|\.\.?\/|file:\/\/|--?[a-zA-Z])/i.test(trimmed)) return false;
  return true;
}

/** Extract a normalized media path only when `raw` represents a single standalone
 *  media path (rejecting multi-token shell commands like `` `open /tmp/a.png` ``). */
export function extractSingleMediaPath(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/\s/.test(trimmed) && !looksLikeSinglePathWithSpaces(trimmed)) {
    return null;
  }
  return normalizeMediaPath(trimmed);
}

const URL_TOKEN_RE = /^(?:https?|data|blob|mailto|tel|javascript|ftp|vscode|vscode-insiders):/i;

function scanPlainSegment(segment: string, emit: (raw: string) => void): void {
  if (!segment.includes(".")) return;
  // Tokenize by whitespace or CJK punctuation, keeping backslash-escaped spaces intact.
  const tokenRe = /(?:\\[\t ]|[^\s，。；：、（）【】《》「」])+/g;
  let match: RegExpExecArray | null;
  while ((match = tokenRe.exec(segment)) !== null) {
    const raw = match[0];
    if (!raw.includes(".")) continue;
    const strippedLead = raw.replace(LEADING_WRAP_RE, "");
    const core = strippedLead.replace(TRAILING_WRAP_RE, "");
    if (!core || URL_TOKEN_RE.test(core)) continue;
    emit(core);
  }
}

export interface ExtractMediaPathsOptions {
  /** Maximum number of media paths to return (defaults to 6). */
  max?: number;
  /** Exclude paths already rendered as Markdown `![alt](path)` images (defaults to true). */
  excludeMarkdownImages?: boolean;
}

/**
 * Extract unique local/relative media paths (images, PDFs, videos) from a chat
 * message so they can be rendered as natural inline attachments.
 *
 * - Skips fenced code blocks (`` ``` `` / `~~~`).
 * - Skips external URLs (`http(s):`, `data:`, `blob:`, etc.).
 * - Excludes paths already rendered as Markdown `![alt](path)` (by default).
 * - Deduplicates (normalizing leading `./`) and caps at 6 per message.
 */
export function extractMediaPathsFromText(text: string, options: ExtractMediaPathsOptions = {}): string[] {
  const max = options.max ?? 6;
  const excludeMarkdownImages = options.excludeMarkdownImages ?? true;
  if (max <= 0 || !text || !text.includes(".")) return [];

  const body = stripFencedCodeBlocks(text);
  if (!body.includes(".")) return [];

  const candidates: string[] = [];
  const excludedKeys = new Set<string>();

  const emit = (raw: string) => {
    const normalized = normalizeMediaPath(raw);
    if (normalized) candidates.push(normalized);
  };

  let i = 0;
  let plainStart = 0;
  const flushPlain = (end: number) => {
    if (end > plainStart) {
      scanPlainSegment(body.slice(plainStart, end), emit);
    }
  };

  while (i < body.length) {
    const ch = body[i]!;

    // 1. Markdown image `![alt](target)` or link `[label](target)`
    if (ch === "!" && body[i + 1] === "[") {
      const closeBracket = body.indexOf("]", i + 2);
      if (closeBracket !== -1 && body[closeBracket + 1] === "(" && !body.slice(i + 2, closeBracket).includes("\n")) {
        const parsed = parseMarkdownDestination(body, closeBracket + 1);
        if (parsed) {
          flushPlain(i);
          const normalized = normalizeMediaPath(parsed.target);
          if (normalized) {
            if (excludeMarkdownImages) {
              excludedKeys.add(dedupeKey(normalized));
            } else {
              candidates.push(normalized);
            }
          }
          i = parsed.endIdx;
          plainStart = i;
          continue;
        }
      }
    } else if (ch === "[") {
      const closeBracket = body.indexOf("]", i + 1);
      if (closeBracket !== -1 && body[closeBracket + 1] === "(" && !body.slice(i + 1, closeBracket).includes("\n")) {
        const parsed = parseMarkdownDestination(body, closeBracket + 1);
        if (parsed) {
          flushPlain(i);
          const normalized = normalizeMediaPath(parsed.target);
          if (normalized) {
            candidates.push(normalized);
          }
          i = parsed.endIdx;
          plainStart = i;
          continue;
        }
      }
    }

    // 2. Inline code span `` `...` ``
    if (ch === "`") {
      const closeTick = body.indexOf("`", i + 1);
      if (closeTick !== -1 && !body.slice(i + 1, closeTick).includes("\n")) {
        flushPlain(i);
        const inner = body.slice(i + 1, closeTick).trim();
        if (inner.includes(".")) {
          if (looksLikeSinglePathWithSpaces(inner)) {
            emit(inner);
          } else {
            const direct = !/\s/.test(inner) ? normalizeMediaPath(inner) : null;
            if (direct) {
              candidates.push(direct);
            } else {
              scanPlainSegment(inner, emit);
            }
          }
        }
        i = closeTick + 1;
        plainStart = i;
        continue;
      }
    }

    // 3. Double/single-quoted path with spaces (`"/path/to/my file.png"`)
    if (ch === '"' || ch === "'") {
      const prev = i > 0 ? body[i - 1]! : " ";
      if (/[\s([{:,-]/.test(prev)) {
        const closeQuote = body.indexOf(ch, i + 1);
        if (closeQuote !== -1 && !body.slice(i + 1, closeQuote).includes("\n")) {
          const inner = body.slice(i + 1, closeQuote).trim();
          if (inner.includes(".") && looksLikeSinglePathWithSpaces(inner)) {
            const normalized = normalizeMediaPath(inner);
            if (normalized) {
              flushPlain(i);
              candidates.push(normalized);
              i = closeQuote + 1;
              plainStart = i;
              continue;
            }
          }
        }
      }
    }

    i += 1;
  }

  flushPlain(body.length);

  const seen = new Set<string>();
  const results: string[] = [];
  for (const path of candidates) {
    const key = dedupeKey(path);
    if (excludedKeys.has(key) || seen.has(key)) continue;
    seen.add(key);
    results.push(path);
    if (results.length >= max) break;
  }

  return results;
}
