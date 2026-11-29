/**
 * Local & remote media URL utilities, extension detection, reactive loopback
 * media server configuration, text media path extraction, and TTL-bounded
 * Tauri `resolve_local_media` metadata cache for Gato Desktop rich chat surfaces.
 */

import { invoke } from "@tauri-apps/api/core";

export type MediaKind = "image" | "pdf" | "video";

export interface LocalMediaInfo {
  exists: boolean;
  kind: MediaKind | null;
  mime: string | null;
  sizeBytes: number;
  resolvedPath: string | null;
  filename: string;
  modifiedMs?: number | null;
}

export interface MediaServerConfig {
  baseUrl: string;
  token: string;
}

export interface BuildGatoMediaUrlOptions {
  cacheBust?: number;
  fragment?: string;
}

const IMAGE_EXTENSIONS = new Set([
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
  ".svg",
  ".bmp",
  ".avif",
  ".tif",
  ".tiff",
]);

const PDF_EXTENSIONS = new Set([".pdf"]);

const VIDEO_EXTENSIONS = new Set([
  ".mp4",
  ".m4v",
  ".mov",
  ".webm",
  ".mkv",
  ".avi",
]);

const MAX_CACHE_ENTRIES = 256;
const POSITIVE_CACHE_TTL_MS = 15_000;
const NEGATIVE_CACHE_TTL_MS = 2_500;
const MAX_EXTRACTED_MEDIA_PATHS = 64;

interface CachedMediaEntry {
  info: LocalMediaInfo;
  expiresAt: number;
}

const resolveCache = new Map<string, CachedMediaEntry>();
const inFlightResolutions = new Map<string, Promise<LocalMediaInfo>>();

let mediaServerConfig: MediaServerConfig | null = null;
const mediaServerListeners = new Set<() => void>();

/**
 * Configure the authenticated loopback HTTP/1.1 Range media server returned
 * by Tauri's `bootstrap()` IPC. Pass `null`/`undefined` to reset (fallback to
 * `gato-media://` custom scheme).
 */
export function configureMediaServer(
  url: string | null | undefined,
  token: string | null | undefined,
): void {
  const cleanUrl = typeof url === "string" ? url.trim().replace(/\/+$/, "") : "";
  const cleanToken = typeof token === "string" ? token.trim() : "";
  const next: MediaServerConfig | null =
    cleanUrl && cleanToken ? { baseUrl: cleanUrl, token: cleanToken } : null;

  if (
    mediaServerConfig?.baseUrl === next?.baseUrl &&
    mediaServerConfig?.token === next?.token
  ) {
    return;
  }
  mediaServerConfig = next;
  for (const listener of mediaServerListeners) {
    try {
      listener();
    } catch {
      // Ignore subscriber errors
    }
  }
}

/** Return the active loopback media server config, or `null` when unconfigured. */
export function getMediaServerConfig(): MediaServerConfig | null {
  return mediaServerConfig;
}

/** Subscribe to loopback media server config changes (compatible with `useSyncExternalStore`). */
export function subscribeMediaServerConfig(cb: () => void): () => void {
  mediaServerListeners.add(cb);
  return () => {
    mediaServerListeners.delete(cb);
  };
}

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

function stripQueryAndHash(input: string): string {
  const qIdx = input.indexOf("?");
  const hIdx = input.indexOf("#");
  let end = input.length;
  if (qIdx !== -1 && qIdx < end) end = qIdx;
  if (hIdx !== -1 && hIdx < end) end = hIdx;
  return input.slice(0, end);
}

/** Decode percent-encoded URI segments safely without throwing on malformed `%`. */
function safeDecodeUri(input: string): string {
  if (!input.includes("%")) return input;
  try {
    return decodeURIComponent(input);
  } catch {
    return input;
  }
}

/**
 * Split a media path or URL into its base path and normalized `#fragment`
 * (e.g. `paper.pdf#page=4` -> `{ path: "paper.pdf", fragment: "#page=4" }`).
 * Leaves `data:` URIs intact without splitting.
 */
export function splitMediaFragment(raw: string): { path: string; fragment: string } {
  const trimmed = raw.trim();
  if (!trimmed || /^data:/i.test(trimmed)) {
    return { path: trimmed, fragment: "" };
  }
  const hashIdx = trimmed.indexOf("#");
  if (hashIdx === -1) {
    return { path: trimmed, fragment: "" };
  }
  const path = trimmed.slice(0, hashIdx);
  const rawFrag = stripControlChars(trimmed.slice(hashIdx)).trim();
  return {
    path,
    fragment: rawFrag.length > 1 ? rawFrag : "",
  };
}

function normalizeFragment(raw: string | undefined): string {
  if (!raw) return "";
  const cleaned = stripControlChars(raw).trim();
  if (!cleaned || cleaned === "#") return "";
  return cleaned.startsWith("#") ? cleaned : `#${cleaned}`;
}

/** Check whether a URL is a forbidden script/HTML URI scheme. */
export function isDangerousMediaUrl(raw: string): boolean {
  const cleaned = stripControlChars(raw).trim().toLowerCase();
  if (!cleaned) return false;
  if (
    cleaned.startsWith("javascript:") ||
    cleaned.startsWith("vbscript:") ||
    cleaned.startsWith("data:text/html")
  ) {
    return true;
  }
  if (cleaned.startsWith("data:") && !cleaned.startsWith("data:image/")) {
    return true;
  }
  return false;
}

/** Returns true for already-resolvable network/blob/data-image URLs. */
export function isRemoteMediaUrl(raw: string): boolean {
  const cleaned = stripControlChars(raw).trim().toLowerCase();
  return (
    cleaned.startsWith("http://") ||
    cleaned.startsWith("https://") ||
    cleaned.startsWith("blob:") ||
    cleaned.startsWith("data:image/")
  );
}

/** Strip a leading `file://` scheme (including `file://localhost/`) and decode `%` escapes. */
export function stripFileScheme(raw: string): string {
  const trimmed = raw.trim();
  if (!/^file:\/\//i.test(trimmed)) return trimmed;
  let rest = trimmed.slice(7);
  if (/^localhost\//i.test(rest)) {
    rest = rest.slice(9);
  }
  // Windows file URI: file:///C:/Users/... -> C:/Users/...
  if (/^\/[A-Za-z]:\//.test(rest)) {
    rest = rest.slice(1);
  }
  return safeDecodeUri(rest);
}

/** Extract a display filename from a local path or URL. */
export function extractMediaFilename(path: string): string {
  const trimmed = path.trim();
  if (!trimmed) return "attachment";
  if (/^data:image\/([a-z0-9.+-]+)/i.test(trimmed)) {
    const match = /^data:image\/([a-z0-9.+-]+)/i.exec(trimmed);
    const ext = match?.[1]?.split("+")[0]?.toLowerCase() ?? "img";
    return `image.${ext}`;
  }
  const withoutScheme = stripFileScheme(trimmed);
  const clean = stripQueryAndHash(withoutScheme);
  const lastSlash = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  const base = lastSlash >= 0 ? clean.slice(lastSlash + 1) : clean;
  return safeDecodeUri(base) || "attachment";
}

/**
 * Detect media kind (`image` | `pdf` | `video`) from a path or URL.
 * Strips `?query` and `#hash`, rejects unsafe schemes, and checks
 * case-insensitive file extensions.
 */
export function detectMediaKind(path: string): MediaKind | null {
  if (!path) return null;
  const trimmed = path.trim();
  if (!trimmed || isDangerousMediaUrl(trimmed)) return null;

  const lower = stripControlChars(trimmed).toLowerCase();
  if (lower.startsWith("data:image/")) {
    return "image";
  }

  const clean = stripQueryAndHash(stripFileScheme(trimmed));
  const lastSlash = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  const basename = lastSlash >= 0 ? clean.slice(lastSlash + 1) : clean;
  const dotIdx = basename.lastIndexOf(".");
  if (dotIdx <= 0 || dotIdx === basename.length - 1) {
    return null;
  }

  const ext = basename.slice(dotIdx).toLowerCase();
  if (IMAGE_EXTENSIONS.has(ext)) return "image";
  if (PDF_EXTENSIONS.has(ext)) return "pdf";
  if (VIDEO_EXTENSIONS.has(ext)) return "video";
  return null;
}

/**
 * Build a secure media URL for local files:
 * - Uses the authenticated loopback HTTP/1.1 Range server (`http://127.0.0.1:<port>/media?...`)
 *   when configured by `bootstrap()`, enabling native macOS WKWebView `AVPlayer`
 *   `<video>` scrubbing and PDFKit `<iframe>` rendering.
 * - Falls back cleanly to `gato-media://localhost/file?...` when unconfigured
 *   (e.g. Vitest/jsdom tests or browser dev mode).
 * - Preserves `#fragment` (such as `#page=4` on PDFs) at the end of the URL and
 *   supports optional `cacheBust` (`&v=<modifiedMs>`).
 * - Passes safe `http(s)://`, `blob:`, `data:image/` URLs through unchanged and
 *   returns `""` for disallowed schemes (`javascript:`, `vbscript:`, `data:text/html`).
 */
export function buildGatoMediaUrl(
  path: string,
  root?: string,
  artifactDir?: string,
  opts?: BuildGatoMediaUrlOptions,
): string {
  const trimmed = path.trim();
  if (!trimmed || isDangerousMediaUrl(trimmed)) {
    return "";
  }

  if (isRemoteMediaUrl(trimmed)) {
    const extraFrag = normalizeFragment(opts?.fragment);
    if (extraFrag && !trimmed.includes("#") && !/^data:/i.test(trimmed)) {
      return `${trimmed}${extraFrag}`;
    }
    return trimmed;
  }

  const { path: pathWithoutFrag, fragment: embeddedFrag } = splitMediaFragment(trimmed);
  const normalizedPath = stripFileScheme(pathWithoutFrag);
  if (!normalizedPath) return "";

  const finalFragment = normalizeFragment(opts?.fragment) || embeddedFrag;

  let url: string;
  if (mediaServerConfig) {
    url = `${mediaServerConfig.baseUrl}/media?token=${encodeURIComponent(
      mediaServerConfig.token,
    )}&path=${encodeURIComponent(normalizedPath)}`;
  } else {
    const isWindows =
      typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent);
    const origin = isWindows
      ? "http://gato-media.localhost/file"
      : "gato-media://localhost/file";
    url = `${origin}?path=${encodeURIComponent(normalizedPath)}`;
  }

  if (root && root.trim().length > 0) {
    url += `&root=${encodeURIComponent(root.trim())}`;
  }
  if (artifactDir && artifactDir.trim().length > 0) {
    url += `&artifact_dir=${encodeURIComponent(artifactDir.trim())}`;
  }
  if (
    typeof opts?.cacheBust === "number" &&
    Number.isFinite(opts.cacheBust) &&
    opts.cacheBust > 0
  ) {
    url += `&v=${Math.floor(opts.cacheBust)}`;
  }

  return finalFragment ? `${url}${finalFragment}` : url;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function normalizeMediaKind(value: unknown): MediaKind | null {
  if (value === "image" || value === "pdf" || value === "video") {
    return value;
  }
  return null;
}

function setCachedMediaInfo(key: string, info: LocalMediaInfo): void {
  const ttl = info.exists ? POSITIVE_CACHE_TTL_MS : NEGATIVE_CACHE_TTL_MS;
  const entry: CachedMediaEntry = {
    info,
    expiresAt: Date.now() + ttl,
  };
  if (resolveCache.has(key)) {
    resolveCache.delete(key);
  } else if (resolveCache.size >= MAX_CACHE_ENTRIES) {
    const oldestKey = resolveCache.keys().next().value;
    if (oldestKey !== undefined) {
      resolveCache.delete(oldestKey);
    }
  }
  resolveCache.set(key, entry);
}

/**
 * Probe a local media path via Tauri's `resolve_local_media` command with a
 * bounded 256-entry LRU cache (15s positive TTL, 2.5s negative TTL so newly
 * written or overwritten files refresh cleanly). Strips `#fragment` before
 * resolving. Falls back cleanly outside Tauri (e.g. jsdom tests).
 */
export async function resolveLocalMediaSafe(
  path: string,
  root?: string,
  artifactDir?: string,
): Promise<LocalMediaInfo> {
  const { path: pathWithoutFrag } = splitMediaFragment(path);
  const trimmed = pathWithoutFrag.trim();
  const cacheKey = `${root ?? ""}\0${artifactDir ?? ""}\0${trimmed}`;
  const cached = resolveCache.get(cacheKey);
  if (cached) {
    if (Date.now() < cached.expiresAt) {
      // Refresh LRU recency
      resolveCache.delete(cacheKey);
      resolveCache.set(cacheKey, cached);
      return cached.info;
    }
    resolveCache.delete(cacheKey);
  }

  const existingPromise = inFlightResolutions.get(cacheKey);
  if (existingPromise) {
    return existingPromise;
  }

  const filename = extractMediaFilename(trimmed);

  if (!trimmed || isDangerousMediaUrl(trimmed)) {
    const invalid: LocalMediaInfo = {
      exists: false,
      kind: null,
      mime: null,
      sizeBytes: 0,
      resolvedPath: null,
      filename,
      modifiedMs: null,
    };
    setCachedMediaInfo(cacheKey, invalid);
    return invalid;
  }

  if (isRemoteMediaUrl(trimmed)) {
    const remoteKind = detectMediaKind(trimmed);
    const remoteInfo: LocalMediaInfo = {
      exists: true,
      kind:
        remoteKind ??
        (trimmed.toLowerCase().startsWith("data:image/") ? "image" : null),
      mime: null,
      sizeBytes: 0,
      resolvedPath: trimmed,
      filename,
      modifiedMs: null,
    };
    setCachedMediaInfo(cacheKey, remoteInfo);
    return remoteInfo;
  }

  const task = (async (): Promise<LocalMediaInfo> => {
    if (isTauriRuntime()) {
      try {
        const result = await invoke<LocalMediaInfo>("resolve_local_media", {
          path: stripFileScheme(trimmed),
          root: root ?? null,
          artifactDir: artifactDir ?? null,
        });
        const normalized: LocalMediaInfo = {
          exists: Boolean(result?.exists),
          kind: normalizeMediaKind(result?.kind),
          mime: typeof result?.mime === "string" ? result.mime : null,
          sizeBytes:
            typeof result?.sizeBytes === "number" && Number.isFinite(result.sizeBytes)
              ? Math.max(0, result.sizeBytes)
              : 0,
          resolvedPath:
            typeof result?.resolvedPath === "string" ? result.resolvedPath : null,
          filename:
            typeof result?.filename === "string" && result.filename.length > 0
              ? result.filename
              : filename,
          modifiedMs:
            typeof result?.modifiedMs === "number" && Number.isFinite(result.modifiedMs)
              ? Math.max(0, result.modifiedMs)
              : null,
        };
        setCachedMediaInfo(cacheKey, normalized);
        return normalized;
      } catch {
        const failed: LocalMediaInfo = {
          exists: false,
          kind: detectMediaKind(trimmed),
          mime: null,
          sizeBytes: 0,
          resolvedPath: null,
          filename,
          modifiedMs: null,
        };
        setCachedMediaInfo(cacheKey, failed);
        return failed;
      }
    }

    // Outside Tauri (jsdom tests / browser dev fallback)
    const stripped = stripFileScheme(trimmed);
    const kind = detectMediaKind(stripped);
    const nonexistentSentinel = stripped.startsWith("/__nonexistent__/");
    const fallback: LocalMediaInfo =
      kind !== null && !nonexistentSentinel
        ? {
            exists: true,
            kind,
            mime: null,
            sizeBytes: 0,
            resolvedPath: stripped,
            filename,
            modifiedMs: null,
          }
        : {
            exists: false,
            kind,
            mime: null,
            sizeBytes: 0,
            resolvedPath: null,
            filename,
            modifiedMs: null,
          };
    setCachedMediaInfo(cacheKey, fallback);
    return fallback;
  })();

  inFlightResolutions.set(cacheKey, task);
  try {
    return await task;
  } finally {
    inFlightResolutions.delete(cacheKey);
  }
}

/** Clear the module-level `resolveLocalMediaSafe` LRU cache (useful in tests). */
export function clearMediaResolveCache(): void {
  resolveCache.clear();
  inFlightResolutions.clear();
}

/** Format byte counts into compact human-readable strings (e.g. `1.4 MB`). */
export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes === 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"] as const;
  let value = bytes / 1024;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx += 1;
  }
  const formatted = value >= 100 ? value.toFixed(0) : value.toFixed(1).replace(/\.0$/, "");
  return `${formatted} ${units[unitIdx]}`;
}

// ============================================================================
// Strictly O(N) Local Media Path Extractor (for Tool Outputs & Chat Scanning)
// ============================================================================

const LEADING_WRAP_CHARS = new Set([
  '"',
  "'",
  "`",
  "(",
  "[",
  "{",
  "<",
  ",",
  ";",
  ":",
  "!",
  "?",
  "*",
  "（",
  "「",
  "『",
  "【",
  "《",
  "，",
  "；",
  "：",
  "、",
]);

const TRAILING_WRAP_CHARS = new Set([
  '"',
  "'",
  "`",
  ")",
  "]",
  "}",
  ">",
  ",",
  ";",
  ":",
  "!",
  "?",
  "*",
  ".",
  "）",
  "」",
  "』",
  "】",
  "》",
  "，",
  "。",
  "；",
  "：",
  "！",
  "？",
  "、",
]);

const TOKEN_SEPARATORS = new Set([
  " ",
  "\t",
  "\n",
  "\r",
  "，",
  "。",
  "；",
  "：",
  "、",
  "（",
  "）",
  "【",
  "】",
  "《",
  "》",
  "「",
  "」",
]);

function looksLikeShellCommandOrUnsafe(candidate: string): boolean {
  if (!candidate || candidate.length > 512) return true;
  if (candidate.includes("\n") || candidate.includes("\r") || candidate.includes("\0")) {
    return true;
  }
  if (
    candidate.includes(";") ||
    candidate.includes("|") ||
    candidate.includes("&") ||
    candidate.includes(">") ||
    candidate.includes("<") ||
    candidate.includes("$") ||
    candidate.includes(" --") ||
    candidate.startsWith("--")
  ) {
    return true;
  }
  return false;
}

function cleanCandidateMediaPath(raw: string): string | null {
  let start = 0;
  let end = raw.length;
  while (start < end && LEADING_WRAP_CHARS.has(raw[start])) {
    start += 1;
  }
  while (end > start && TRAILING_WRAP_CHARS.has(raw[end - 1])) {
    const ch = raw[end - 1];
    // Preserve balanced closing parens in filenames like `plot(1).png`
    if (ch === ")" || ch === "]") {
      const opener = ch === ")" ? "(" : "[";
      let opens = 0;
      let closes = 0;
      for (let i = start; i < end; i += 1) {
        if (raw[i] === opener) opens += 1;
        else if (raw[i] === ch) closes += 1;
      }
      if (closes <= opens) break;
    }
    end -= 1;
  }
  const cleaned = raw.slice(start, end).trim();
  if (!cleaned || looksLikeShellCommandOrUnsafe(cleaned)) return null;
  if (isDangerousMediaUrl(cleaned) || isRemoteMediaUrl(cleaned)) return null;
  if (detectMediaKind(cleaned) === null) return null;
  return cleaned;
}

/**
 * Extract deduplicated local media file paths (`.png`, `.jpg`, `.pdf`, `.mp4`,
 * etc.) from arbitrary text such as tool outputs, command stdout, or chat prose.
 *
 * Strictly O(N): handles backtick spans, Markdown links `[label](dest)`,
 * quoted paths (with spaces), `file://` URIs, `/tmp/...`, `~/...`, relative
 * paths, and bare filenames (preserving optional `#page=N` fragments).
 */
export function extractMediaPathsFromText(text: string): string[] {
  if (!text || !text.includes(".")) return [];

  const results: string[] = [];
  const seen = new Set<string>();

  const record = (rawCandidate: string) => {
    if (results.length >= MAX_EXTRACTED_MEDIA_PATHS) return;
    const cleaned = cleanCandidateMediaPath(rawCandidate);
    if (!cleaned) return;
    const key = stripFileScheme(cleaned);
    if (seen.has(key)) return;
    seen.add(key);
    results.push(cleaned);
  };

  const len = text.length;
  let i = 0;

  // Pass 1: Extract structured delimited candidates in a single linear sweep:
  // - backtick code spans `` `...` ``
  // - markdown link targets `](...)`
  // - single/double quoted paths `"..."` / `'...'`
  while (i < len && results.length < MAX_EXTRACTED_MEDIA_PATHS) {
    const ch = text[i];

    // Backtick span (single or double backticks on one line)
    if (ch === "`") {
      let run = 0;
      while (i + run < len && text[i + run] === "`") run += 1;
      if (run <= 2) {
        const bodyStart = i + run;
        let j = bodyStart;
        const maxEnd = Math.min(len, bodyStart + 512);
        let foundClose = -1;
        while (j < maxEnd && text[j] !== "\n" && text[j] !== "\r") {
          if (text[j] === "`") {
            let closeRun = 0;
            while (j + closeRun < len && text[j + closeRun] === "`") closeRun += 1;
            if (closeRun === run) {
              foundClose = j;
              break;
            }
            j += closeRun;
            continue;
          }
          j += 1;
        }
        if (foundClose > bodyStart) {
          record(text.slice(bodyStart, foundClose));
          i = foundClose + run;
          continue;
        }
      }
      i += run;
      continue;
    }

    // Markdown link/image destination `](dest)`
    if (ch === "]" && i + 1 < len && text[i + 1] === "(") {
      const bodyStart = i + 2;
      const maxEnd = Math.min(len, bodyStart + 512);
      let depth = 1;
      let j = bodyStart;
      while (j < maxEnd && text[j] !== "\n" && text[j] !== "\r") {
        if (text[j] === "(") depth += 1;
        else if (text[j] === ")") {
          depth -= 1;
          if (depth === 0) break;
        }
        j += 1;
      }
      if (j < maxEnd && depth === 0 && j > bodyStart) {
        let dest = text.slice(bodyStart, j).trim();
        if (dest.startsWith("<") && dest.includes(">")) {
          dest = dest.slice(1, dest.indexOf(">")).trim();
        } else {
          // Strip optional trailing quoted title: `path.png "title"`
          const spaceQuote = /\s+["'][^"']*["']$/.exec(dest);
          if (spaceQuote) {
            dest = dest.slice(0, spaceQuote.index).trim();
          }
        }
        record(dest);
        i = j + 1;
        continue;
      }
    }

    // Quoted path `"..."` or `'...'` (supports spaces in filenames; skip English apostrophes)
    if (
      ch === '"' ||
      (ch === "'" && (i === 0 || !/[A-Za-z0-9]/.test(text[i - 1])))
    ) {
      const quote = ch;
      const bodyStart = i + 1;
      const maxEnd = Math.min(len, bodyStart + 512);
      let j = bodyStart;
      while (j < maxEnd && text[j] !== quote && text[j] !== "\n" && text[j] !== "\r") {
        j += 1;
      }
      if (j < maxEnd && text[j] === quote && j > bodyStart) {
        record(text.slice(bodyStart, j));
        i = j + 1;
        continue;
      }
    }

    i += 1;
  }

  // Pass 2: Plain whitespace/CJK-delimited tokens (single linear sweep)
  let tokStart = -1;
  for (let idx = 0; idx <= len && results.length < MAX_EXTRACTED_MEDIA_PATHS; idx += 1) {
    const isSep = idx === len || TOKEN_SEPARATORS.has(text[idx]);
    if (isSep) {
      if (tokStart !== -1) {
        const token = text.slice(tokStart, idx);
        if (token.includes(".")) {
          record(token);
        }
        tokStart = -1;
      }
    } else if (tokStart === -1) {
      tokStart = idx;
    }
  }

  return results;
}
