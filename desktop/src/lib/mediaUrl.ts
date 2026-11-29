/**
 * Local & remote media URL utilities, extension detection, and bounded Tauri
 * `resolve_local_media` metadata cache for Gato Desktop rich chat surfaces.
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
const resolveCache = new Map<string, LocalMediaInfo>();
const inFlightResolutions = new Map<string, Promise<LocalMediaInfo>>();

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
 * Build a secure `gato-media://` URL for local files (or pass through safe
 * `http(s)://`, `blob:`, `data:image/` URLs unchanged). Returns `""` for
 * disallowed schemes such as `javascript:`, `vbscript:`, or `data:text/html`.
 */
export function buildGatoMediaUrl(
  path: string,
  root?: string,
  artifactDir?: string,
): string {
  const trimmed = path.trim();
  if (!trimmed || isDangerousMediaUrl(trimmed)) {
    return "";
  }

  if (isRemoteMediaUrl(trimmed)) {
    return trimmed;
  }

  const normalizedPath = stripFileScheme(trimmed);
  if (!normalizedPath) return "";

  const isWindows =
    typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent);
  const origin = isWindows
    ? "http://gato-media.localhost/file"
    : "gato-media://localhost/file";

  let url = `${origin}?path=${encodeURIComponent(normalizedPath)}`;
  if (root && root.trim().length > 0) {
    url += `&root=${encodeURIComponent(root.trim())}`;
  }
  if (artifactDir && artifactDir.trim().length > 0) {
    url += `&artifact_dir=${encodeURIComponent(artifactDir.trim())}`;
  }
  return url;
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
  if (resolveCache.has(key)) {
    resolveCache.delete(key);
  } else if (resolveCache.size >= MAX_CACHE_ENTRIES) {
    const oldestKey = resolveCache.keys().next().value;
    if (oldestKey !== undefined) {
      resolveCache.delete(oldestKey);
    }
  }
  resolveCache.set(key, info);
}

/**
 * Probe a local media path via Tauri's `resolve_local_media` command with a
 * bounded 256-entry LRU cache. Falls back cleanly outside Tauri (e.g. jsdom
 * tests or browser dev mode).
 */
export async function resolveLocalMediaSafe(
  path: string,
  root?: string,
  artifactDir?: string,
): Promise<LocalMediaInfo> {
  const cacheKey = `${root ?? ""}\0${artifactDir ?? ""}\0${path}`;
  const cached = resolveCache.get(cacheKey);
  if (cached) {
    // Refresh LRU recency
    resolveCache.delete(cacheKey);
    resolveCache.set(cacheKey, cached);
    return cached;
  }

  const existingPromise = inFlightResolutions.get(cacheKey);
  if (existingPromise) {
    return existingPromise;
  }

  const trimmed = path.trim();
  const filename = extractMediaFilename(trimmed);

  if (!trimmed || isDangerousMediaUrl(trimmed)) {
    const invalid: LocalMediaInfo = {
      exists: false,
      kind: null,
      mime: null,
      sizeBytes: 0,
      resolvedPath: null,
      filename,
    };
    setCachedMediaInfo(cacheKey, invalid);
    return invalid;
  }

  if (isRemoteMediaUrl(trimmed)) {
    const remoteKind = detectMediaKind(trimmed);
    const remoteInfo: LocalMediaInfo = {
      exists: true,
      kind: remoteKind ?? (trimmed.toLowerCase().startsWith("data:image/") ? "image" : null),
      mime: null,
      sizeBytes: 0,
      resolvedPath: trimmed,
      filename,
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
        };
        setCachedMediaInfo(cacheKey, normalized);
        return normalized;
      } catch {
        return {
          exists: false,
          kind: detectMediaKind(trimmed),
          mime: null,
          sizeBytes: 0,
          resolvedPath: null,
          filename,
        };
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
          }
        : {
            exists: false,
            kind,
            mime: null,
            sizeBytes: 0,
            resolvedPath: null,
            filename,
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
