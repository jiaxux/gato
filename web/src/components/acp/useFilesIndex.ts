// Helpers for the @-mention file picker. The hook fetches the
// session's workspace file list once per sessionId (with a short-TTL
// per-session cache + in-flight request deduplication) and memoizes it;
// the fuzzyFilter helper is used by both the file adapter and any other
// place that wants prefix-then-substring ordering.

import { useCallback, useEffect, useMemo, useState } from "react";

interface FuzzyFilterItem {
  label: string;
  description?: string;
  /** Optional precomputed lowercase label so hot-path filtering over
   *  thousands of paths avoids repeating `.toLowerCase()` per keystroke. */
  _labelLower?: string;
  /** Optional precomputed lowercase description. */
  _descLower?: string;
}

/** Lightweight 3-bucket fuzzy filter: prefer prefix matches, then label
 *  substring, then description substring, sorting only the buckets needed
 *  to fill `cap`. */
export function fuzzyFilter<T extends FuzzyFilterItem>(items: T[], query: string, cap = 30): T[] {
  const q = query.toLowerCase();
  if (!q) return items.slice(0, cap);

  const prefix: T[] = [];
  const labelSub: T[] = [];
  const descSub: T[] = [];

  for (const it of items) {
    const label = it._labelLower ?? it.label.toLowerCase();
    if (label.startsWith(q)) {
      prefix.push(it);
    } else if (prefix.length < cap) {
      if (label.includes(q)) {
        labelSub.push(it);
      } else if (prefix.length + labelSub.length < cap) {
        const hint = it._descLower ?? it.description?.toLowerCase() ?? "";
        if (hint.includes(q)) descSub.push(it);
      }
    }
  }

  const byLen = (a: T, b: T) => a.label.length - b.label.length;
  const out: T[] = [];

  if (prefix.length > 0) {
    prefix.sort(byLen);
    out.push(...prefix.slice(0, cap));
  }
  if (out.length < cap && labelSub.length > 0) {
    labelSub.sort(byLen);
    out.push(...labelSub.slice(0, cap - out.length));
  }
  if (out.length < cap && descSub.length > 0) {
    descSub.sort(byLen);
    out.push(...descSub.slice(0, cap - out.length));
  }
  return out;
}

interface FilesCacheEntry {
  files: string[];
  fetchedAt: number;
}

interface FetchScopedCache {
  entries: Map<string, FilesCacheEntry>;
  inflight: Map<string, Promise<string[]>>;
}

const FILES_CACHE_TTL_MS = 60_000;
const FILES_CACHE_MAX = 16;
// Keyed by `globalThis.fetch` so production shares one cache across Composer,
// FilesPane, and session switches while unit tests that stub `fetch` per test
// automatically get isolated cache state.
const cacheByFetch = new WeakMap<typeof fetch, FetchScopedCache>();

function getFetchCache(): FetchScopedCache | null {
  if (typeof globalThis.fetch !== "function") return null;
  let scoped = cacheByFetch.get(globalThis.fetch);
  if (!scoped) {
    scoped = { entries: new Map(), inflight: new Map() };
    cacheByFetch.set(globalThis.fetch, scoped);
  }
  return scoped;
}

/** Side-effect-free cache lookup, safe to call during render: never evicts
 *  an expired entry and never refreshes LRU order. */
function peekCachedFiles(sessionId: string): string[] | null {
  const entry = getFetchCache()?.entries.get(sessionId);
  if (!entry) return null;
  if (Date.now() - entry.fetchedAt > FILES_CACHE_TTL_MS) return null;
  return entry.files;
}

/** Cache lookup for effects/callbacks: evicts expired entries and refreshes
 *  the hit's LRU position. */
function readCachedFiles(sessionId: string): string[] | null {
  const scoped = getFetchCache();
  if (!scoped) return null;
  const entry = scoped.entries.get(sessionId);
  if (!entry) return null;
  if (Date.now() - entry.fetchedAt > FILES_CACHE_TTL_MS) {
    scoped.entries.delete(sessionId);
    return null;
  }
  // Refresh LRU position.
  scoped.entries.delete(sessionId);
  scoped.entries.set(sessionId, entry);
  return entry.files;
}

function writeCachedFiles(scoped: FetchScopedCache | null, sessionId: string, files: string[]): void {
  if (!scoped) return;
  scoped.entries.delete(sessionId);
  scoped.entries.set(sessionId, { files, fetchedAt: Date.now() });
  while (scoped.entries.size > FILES_CACHE_MAX) {
    const oldest = scoped.entries.keys().next().value;
    if (oldest === undefined) break;
    scoped.entries.delete(oldest);
  }
}

function fetchSessionFiles(sessionId: string, forceRefresh: boolean): Promise<string[]> {
  const scoped = getFetchCache();
  if (scoped && !forceRefresh) {
    const existing = scoped.inflight.get(sessionId);
    if (existing) return existing;
  }
  const req = fetch(`/api/sessions/${encodeURIComponent(sessionId)}/acp/files`)
    .then((r) => {
      if (!r.ok) throw new Error(`files list failed: ${r.status}`);
      return r.json();
    })
    .then((data: { files?: string[] }) => {
      const list = data.files ?? [];
      writeCachedFiles(scoped, sessionId, list);
      return list;
    })
    .finally(() => {
      if (scoped && scoped.inflight.get(sessionId) === req) {
        scoped.inflight.delete(sessionId);
      }
    });
  if (scoped) scoped.inflight.set(sessionId, req);
  return req;
}

interface FilesFetchState {
  key: string;
  files: string[];
  loading: boolean;
  error: boolean;
}

const EMPTY_FILES: string[] = [];

/**
 * Subscribe to the workspace file index once per sessionId. Backed by
 * `GET /api/sessions/:id/acp/files` which walks the session's
 * project_path tree (capped at 5k entries). Results are cached per session
 * (60s TTL, LRU cap 16) and concurrent mounts coalesce into a single fetch.
 */
export function useFilesIndex(sessionId: string): {
  files: string[];
  loading: boolean;
  /** True when the last fetch failed. Lets a caller distinguish "this session
   *  has no files" from "we could not read the list". See #3088 review. */
  error: boolean;
  /** Re-run the fetch, so a failed list is not a dead end. */
  reload: () => void;
} {
  // Reload counter scoped to the session it was bumped for, reset as soon as
  // sessionId changes so one Refresh never makes another session (or a later
  // return to this session) bypass the cache / in-flight dedupe.
  const [reloads, setReloads] = useState<{ sessionId: string; count: number }>(() => ({ sessionId, count: 0 }));
  if (reloads.sessionId !== sessionId) {
    setReloads({ sessionId, count: 0 });
  }
  const attempt = reloads.sessionId === sessionId ? reloads.count : 0;
  const requestKey = `${sessionId}\0${attempt}`;
  // Pure peek: render must not evict entries or reorder the LRU.
  const cached = sessionId && attempt === 0 ? peekCachedFiles(sessionId) : null;

  const [state, setState] = useState<FilesFetchState>(() =>
    cached !== null
      ? { key: requestKey, files: cached, loading: false, error: false }
      : { key: "", files: EMPTY_FILES, loading: true, error: false },
  );

  // Adopt a cache hit into state as soon as it is observed (React's
  // "adjust state while rendering" pattern) so the resolved list is pinned to
  // this requestKey. Without this a cached session switch only lived in the
  // render-time `cached` fallback, and once the 60s TTL expired the next
  // rerender flipped to `files: [], loading: true` with no effect left to
  // re-fetch (the deps never changed).
  if (cached !== null && state.key !== requestKey) {
    setState({ key: requestKey, files: cached, loading: false, error: false });
  }

  const reload = useCallback(() => {
    if (!sessionId) return;
    getFetchCache()?.entries.delete(sessionId);
    setReloads((prev) => ({ sessionId, count: prev.sessionId === sessionId ? prev.count + 1 : 1 }));
  }, [sessionId]);

  useEffect(() => {
    // No session yet: nothing to list, and `/api/sessions//acp/files` is
    // never a valid request.
    if (!sessionId) return;
    let cancelled = false;
    if (attempt === 0) {
      // Refreshes LRU position on hit. Render already adopted the hit in the
      // common case; the microtask sync covers a sibling populating the cache
      // between render and effect without tripping set-state-in-effect.
      const hit = readCachedFiles(sessionId);
      if (hit !== null) {
        void Promise.resolve(hit).then((list) => {
          if (cancelled) return;
          setState((prev) =>
            prev.key === requestKey ? prev : { key: requestKey, files: list, loading: false, error: false },
          );
        });
        return () => {
          cancelled = true;
        };
      }
    }
    fetchSessionFiles(sessionId, attempt > 0)
      .then((list) => {
        if (cancelled) return;
        setState({ key: requestKey, files: list, loading: false, error: false });
      })
      .catch(() => {
        if (cancelled) return;
        setState({ key: requestKey, files: EMPTY_FILES, loading: false, error: true });
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, attempt, requestKey]);

  const current = state.key === requestKey;
  const files = !sessionId ? EMPTY_FILES : current ? state.files : (cached ?? EMPTY_FILES);
  const loading = !sessionId ? false : current ? state.loading : cached === null;
  const error = !sessionId ? false : current ? state.error : false;

  return useMemo(() => ({ files, loading, error, reload }), [files, loading, error, reload]);
}
