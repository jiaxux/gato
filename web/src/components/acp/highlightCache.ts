// Shared byte-budgeted LRU cache for Shiki-highlighted HTML blocks.
// Used by both `Markdown.tsx` and `ToolCards.tsx` so re-mounting or
// re-rendering completed code blocks never re-invokes Shiki WASM, while
// capping memory by UTF-16 byte weight rather than storing raw source
// strings as unbounded Map keys.

import { registerAcpCacheCleanup } from "../../lib/acpStateCache";

/** Total UTF-16 byte budget across all cached highlighted blocks (~4 MB). */
export const HIGHLIGHT_CACHE_MAX_BYTES = 4 * 1024 * 1024;

/** Skip caching single HTML outputs larger than 200 KB so one huge file
 *  read cannot evict the entire working set. */
export const HIGHLIGHT_CACHE_MAX_ENTRY_BYTES = 200 * 1024;

interface CacheEntry {
  html: string;
  bytes: number;
}

export interface HighlightCache {
  get(key: string): string | undefined;
  set(key: string, html: string): boolean;
  clear(): void;
  readonly size: number;
  readonly bytes: number;
}

function fnv1a32(input: string, seed = 0x811c9dc5): string {
  let h = seed >>> 0;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h.toString(36);
}

/** Compact, fixed-size cache key derived from theme, appearance, language,
 *  two independent FNV-1a hashes of `code`, and `code.length`. Avoids
 *  retaining full source payloads inside Map keys. */
export function makeHighlightCacheKey(
  lang: string,
  theme: string,
  appearance: string,
  code: string,
): string {
  return `${lang}\0${theme}\0${appearance}\0${code.length}\0${fnv1a32(code)}-${fnv1a32(code, 0x9e3779b1)}`;
}

export function createHighlightCache(options?: {
  maxBytes?: number;
  maxEntryBytes?: number;
}): HighlightCache {
  const maxBytes = options?.maxBytes ?? HIGHLIGHT_CACHE_MAX_BYTES;
  const maxEntryBytes = options?.maxEntryBytes ?? HIGHLIGHT_CACHE_MAX_ENTRY_BYTES;
  const entries = new Map<string, CacheEntry>();
  let totalBytes = 0;

  return {
    get(key: string): string | undefined {
      const hit = entries.get(key);
      if (hit === undefined) return undefined;
      entries.delete(key);
      entries.set(key, hit);
      return hit.html;
    },

    set(key: string, html: string): boolean {
      const bytes = html.length * 2;
      const existing = entries.get(key);
      if (existing !== undefined) {
        entries.delete(key);
        totalBytes -= existing.bytes;
      }
      if (bytes > maxEntryBytes || bytes > maxBytes) {
        return false;
      }
      while (totalBytes + bytes > maxBytes && entries.size > 0) {
        const oldestKey = entries.keys().next().value;
        if (oldestKey === undefined) break;
        const oldest = entries.get(oldestKey);
        entries.delete(oldestKey);
        if (oldest !== undefined) totalBytes -= oldest.bytes;
      }
      entries.set(key, { html, bytes });
      totalBytes += bytes;
      return true;
    },

    clear(): void {
      entries.clear();
      totalBytes = 0;
    },

    get size(): number {
      return entries.size;
    },

    get bytes(): number {
      return totalBytes;
    },
  };
}

const sharedHighlightCache = createHighlightCache();

export function readHighlightCache(key: string): string | undefined {
  return sharedHighlightCache.get(key);
}

export function writeHighlightCache(key: string, html: string): boolean {
  return sharedHighlightCache.set(key, html);
}

export function clearHighlightCache(): void {
  sharedHighlightCache.clear();
}

export function getHighlightCacheStats(): { size: number; bytes: number } {
  return { size: sharedHighlightCache.size, bytes: sharedHighlightCache.bytes };
}

try {
  registerAcpCacheCleanup(clearHighlightCache);
} catch {
  // ignore in partial test mocks
}
