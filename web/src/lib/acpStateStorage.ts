// Storage layer for per-session structured view state. The structured view reducer state
// is mirrored into localStorage under `aoe:acp-state:v1:<id>` by
// useStructuredView's persistState so a reload rehydrates without replaying the
// whole transcript (see useStructuredView.ts and #1132). This module owns the
// key shape and TTL so both the writer (useStructuredView) and read-only
// consumers (the sidebar queued-prompt badge) share one source of truth,
// without the sidebar having to import the heavy structured view hook and its WS
// machinery just to read a count.
//
// It also exposes a small pub/sub (mirroring acpDrafts.ts) plus an
// in-memory queued-prompt count cache so the sidebar can render a live
// "N queued" badge via useSyncExternalStore. The cache keeps a snapshot
// read O(1) and avoids JSON.parsing the (potentially large) state blob
// during render: persistState already holds queuedPrompts.length and
// publishes it on every write, and cross-tab `storage` events parse the
// new value exactly once.

import type { AcpState, RateLimitInfo } from "./acpTypes";
import { safeRemoveItem, safeSetItem } from "./safeStorage";

export const STORAGE_KEY_PREFIX = "aoe:acp-state:v1:";
/** Lightweight metadata index storing `{ savedAt, queuedCount, rateLimit }`
 *  per session so sidebar badges and cross-tab sync avoid parsing multi-MB
 *  persisted transcript blobs. Legacy `aoe:acp-state:v1:*` keys remain a
 *  transparent read fallback. */
export const META_STORAGE_KEY = "aoe:acp-meta:v1";
export const STATE_TTL_MS = 7 * 24 * 60 * 60 * 1000;

export interface PersistedEntry {
  savedAt: number;
  state: AcpState;
}

interface PersistedSessionMeta {
  savedAt: number;
  queuedCount: number;
  rateLimit: RateLimitInfo | null;
}

function storageKey(sessionId: string): string {
  return STORAGE_KEY_PREFIX + sessionId;
}

function sessionIdFromKey(key: string): string | null {
  if (!key.startsWith(STORAGE_KEY_PREFIX)) return null;
  return key.slice(STORAGE_KEY_PREFIX.length);
}

function isValidRateLimit(rl: unknown): rl is RateLimitInfo {
  if (!rl || typeof rl !== "object") return false;
  const r = rl as Partial<RateLimitInfo>;
  return (typeof r.resets_at === "string" || r.resets_at === null) && typeof r.kind === "string";
}

function rateLimitEqual(a: RateLimitInfo | null | undefined, b: RateLimitInfo | null): boolean {
  if (a === undefined) return false;
  if (a === b) return true;
  if (a === null || b === null) return false;
  return a.status === b.status && a.resets_at === b.resets_at && a.kind === b.kind;
}

// Queued-prompt count per session id, kept in sync by setQueueCount
// (same-tab writes) and the cross-tab storage listener. A missing entry
// means "not yet known this page load"; getQueuedCount lazily fills it
// from localStorage on first read so inactive sessions (no mounted
// structured view hook writing) still resolve a count.
const queueCounts = new Map<string, number>();

// Last-known rate-limit info per session id, kept in sync alongside
// queueCounts by setRateLimit (same-tab writes) and the cross-tab
// storage listener. Mirrors the queued-prompt cache so the sidebar can
// render a rate-limited indicator for a session whose structured view is
// not mounted. A stored `null` means "known, not rate-limited"; a
// missing (`undefined`) entry means "not yet read this page load", which
// getRateLimit lazily fills from localStorage.
const rateLimits = new Map<string, RateLimitInfo | null>();

// Parsed in-memory mirror of `aoe:acp-meta:v1` so a cold sidebar mount reads
// and parses the lightweight index at most once across all session rows.
let metaLoaded = false;
let metaEntries = new Map<string, PersistedSessionMeta>();

function parseMetaBlob(raw: string | null): Map<string, PersistedSessionMeta> {
  const map = new Map<string, PersistedSessionMeta>();
  if (!raw) return map;
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown> | null;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return map;
    const now = Date.now();
    for (const [sid, val] of Object.entries(parsed)) {
      if (!val || typeof val !== "object" || Array.isArray(val)) continue;
      const rec = val as Partial<PersistedSessionMeta>;
      if (typeof rec.savedAt !== "number" || Number.isNaN(rec.savedAt) || now - rec.savedAt > STATE_TTL_MS) {
        continue;
      }
      const queuedCount = typeof rec.queuedCount === "number" && Number.isFinite(rec.queuedCount) ? rec.queuedCount : 0;
      const rateLimit = isValidRateLimit(rec.rateLimit) ? rec.rateLimit : null;
      map.set(sid, { savedAt: rec.savedAt, queuedCount, rateLimit });
    }
  } catch {
    // corrupt metadata blob; fall back to legacy keys
  }
  return map;
}

/** Lazily load `aoe:acp-meta:v1` into memory. Throws if `localStorage.getItem`
 *  throws so callers preserve the "do not memoize transient storage failures"
 *  contract. */
function ensureMetaLoaded(): Map<string, PersistedSessionMeta> {
  if (metaLoaded) return metaEntries;
  const raw = window.localStorage.getItem(META_STORAGE_KEY);
  metaEntries = parseMetaBlob(raw);
  metaLoaded = true;
  return metaEntries;
}

/** Persist lightweight metadata `{ savedAt, queuedCount, rateLimit }` for a
 *  session into the shared `aoe:acp-meta:v1` index. Called from `persistState`
 *  after the main state write succeeds so cross-tab listeners and cold sidebar
 *  mounts can read sidebar badges without JSON.parsing multi-MB transcript
 *  blobs. */
export function persistAcpMeta(
  sessionId: string,
  savedAt: number,
  queuedCount: number,
  rateLimit: RateLimitInfo | null,
): void {
  if (typeof window === "undefined") return;
  try {
    const map = ensureMetaLoaded();
    map.set(sessionId, { savedAt, queuedCount, rateLimit });
    const now = Date.now();
    const out: Record<string, PersistedSessionMeta> = {};
    for (const [sid, entry] of map) {
      if (now - entry.savedAt <= STATE_TTL_MS) {
        out[sid] = entry;
      } else {
        map.delete(sid);
      }
    }
    safeSetItem(META_STORAGE_KEY, JSON.stringify(out));
  } catch {
    // Storage blocked/unavailable; in-memory cache still serves this tab.
  }
}

type Listener = () => void;

// Each listener may register an optional id filter; null means "fire for
// any acp-state change" (used for a cross-tab localStorage.clear()).
const listeners = new Map<Listener, ReadonlySet<string> | null>();

function notify(sessionId: string | null): void {
  for (const [cb, filter] of listeners) {
    if (filter === null || sessionId === null || filter.has(sessionId)) cb();
  }
}

// Parse both queuedCount and rateLimit from a raw legacy `aoe:acp-state:v1:*`
// blob in a single JSON.parse pass, honoring the TTL.
function parseLegacyEntry(raw: string | null): { queuedCount: number; rateLimit: RateLimitInfo | null } {
  if (raw === null) return { queuedCount: 0, rateLimit: null };
  try {
    const parsed = JSON.parse(raw) as PersistedEntry | null;
    if (
      !parsed ||
      typeof parsed.savedAt !== "number" ||
      Number.isNaN(parsed.savedAt) ||
      Date.now() - parsed.savedAt > STATE_TTL_MS
    ) {
      return { queuedCount: 0, rateLimit: null };
    }
    const st = parsed.state as Partial<AcpState> | undefined;
    const q = st?.queuedPrompts;
    const queuedCount = Array.isArray(q) ? q.length : 0;
    const rl = st?.rateLimit;
    // `resets_at` is null when the agent reported no reset time; the session
    // is still rate-limited and still belongs in the sidebar, so accepting
    // only a string would drop the row on reload or in another tab (#3152).
    const rateLimit = isValidRateLimit(rl) ? rl : null;
    return { queuedCount, rateLimit };
  } catch {
    return { queuedCount: 0, rateLimit: null };
  }
}

// Parse the newest `queuedAt` (epoch ms) out of a raw persisted entry,
// honoring the TTL. Returns null when the entry is missing, expired,
// corrupt, has no queued rows, or carries no parseable timestamp.
function parseNewestQueuedAt(raw: string | null): number | null {
  if (raw === null) return null;
  try {
    const parsed = JSON.parse(raw) as PersistedEntry | null;
    if (
      !parsed ||
      typeof parsed.savedAt !== "number" ||
      Number.isNaN(parsed.savedAt) ||
      Date.now() - parsed.savedAt > STATE_TTL_MS
    ) {
      return null;
    }
    const q = (parsed.state as Partial<AcpState> | undefined)?.queuedPrompts;
    if (!Array.isArray(q)) return null;
    let newest: number | null = null;
    for (const row of q) {
      const at = Date.parse(row?.queuedAt ?? "");
      if (Number.isNaN(at)) continue;
      if (newest === null || at > newest) newest = at;
    }
    return newest;
  } catch {
    return null;
  }
}

// Publish a session's current queued-prompt count. Called by useStructuredView's
// cacheSet / persistState; value-equality guarded so repeated writes during
// streaming do not trigger redundant notifications.
export function setQueueCount(sessionId: string, count: number): void {
  if (queueCounts.get(sessionId) === count) return;
  queueCounts.set(sessionId, count);
  notify(sessionId);
}

// Publish a session's current rate-limit info (null when not rate
// limited). Value-equality guarded so unchanged streaming writes are no-ops.
export function setRateLimit(sessionId: string, info: RateLimitInfo | null): void {
  if (rateLimitEqual(rateLimits.get(sessionId), info)) return;
  rateLimits.set(sessionId, info);
  notify(sessionId);
}

// Drop a session's cached count and rate-limit (session delete / cache
// clear). With no argument, clears the whole cache.
export function clearQueueCount(sessionId?: string): void {
  if (sessionId === undefined) {
    queueCounts.clear();
    rateLimits.clear();
    metaLoaded = false;
    metaEntries.clear();
    safeRemoveItem(META_STORAGE_KEY);
    notify(null);
    return;
  }
  queueCounts.delete(sessionId);
  rateLimits.delete(sessionId);
  if (metaEntries.delete(sessionId)) {
    if (metaEntries.size === 0) {
      safeRemoveItem(META_STORAGE_KEY);
    } else {
      const out: Record<string, PersistedSessionMeta> = {};
      for (const [sid, entry] of metaEntries) out[sid] = entry;
      safeSetItem(META_STORAGE_KEY, JSON.stringify(out));
    }
  }
  notify(sessionId);
}

function hydrateSessionMetaFromStorage(sessionId: string): { queuedCount: number; rateLimit: RateLimitInfo | null } | null {
  try {
    const meta = ensureMetaLoaded().get(sessionId);
    if (meta && Date.now() - meta.savedAt <= STATE_TTL_MS) {
      return { queuedCount: meta.queuedCount, rateLimit: meta.rateLimit };
    }
    return parseLegacyEntry(window.localStorage.getItem(storageKey(sessionId)));
  } catch {
    // localStorage blocked/threw: don't memoise a transient failure.
    return null;
  }
}

// Side-effect-free read of a session's queued-prompt count. Safe to call
// from a useSyncExternalStore snapshot during render: it never mutates
// localStorage (unlike useStructuredView's loadPersistedState, which prunes
// expired entries) and returns a primitive. Reads the in-memory cache
// first; on a miss it reads the lightweight meta index (falling back to the
// legacy per-session key) once and memoises both count and rate limit.
export function getQueuedCount(sessionId: string): number {
  const cached = queueCounts.get(sessionId);
  if (cached !== undefined) return cached;
  if (typeof window === "undefined") return 0;
  const hydrated = hydrateSessionMetaFromStorage(sessionId);
  if (!hydrated) return 0;
  queueCounts.set(sessionId, hydrated.queuedCount);
  if (!rateLimits.has(sessionId)) rateLimits.set(sessionId, hydrated.rateLimit);
  return hydrated.queuedCount;
}

// Read the epoch-ms timestamp of the newest queued prompt persisted for
// a session, or null when there is none. Used by the background drain
// arming check to tell a queue this browser just parked from one
// restored out of storage days later. Uncached: the arming check
// memoises its own verdict and only asks once per session per page load.
export function getNewestQueuedAt(sessionId: string): number | null {
  if (typeof window === "undefined") return null;
  try {
    return parseNewestQueuedAt(window.localStorage.getItem(storageKey(sessionId)));
  } catch {
    return null;
  }
}

// Side-effect-free read of a session's last-known rate-limit info (null
// when not rate limited). Same contract as getQueuedCount: cache first,
// read lightweight meta (or legacy key fallback) once on a miss and memoise.
export function getRateLimit(sessionId: string): RateLimitInfo | null {
  const cached = rateLimits.get(sessionId);
  if (cached !== undefined) return cached;
  if (typeof window === "undefined") return null;
  const hydrated = hydrateSessionMetaFromStorage(sessionId);
  if (!hydrated) return null;
  rateLimits.set(sessionId, hydrated.rateLimit);
  if (!queueCounts.has(sessionId)) queueCounts.set(sessionId, hydrated.queuedCount);
  return hydrated.rateLimit;
}

// Single module-level cross-tab `storage` listener shared across all
// subscribers so a cross-tab write parses the changed key at most once instead
// of O(subscribers) times.
let storageListenerAttached = false;

function handleStorageEvent(e: StorageEvent): void {
  // localStorage.clear() in another tab leaves e.key null; drop the
  // whole cache and fire unconditionally.
  if (e.key === null) {
    queueCounts.clear();
    rateLimits.clear();
    metaEntries.clear();
    metaLoaded = true;
    notify(null);
    return;
  }
  if (e.key === META_STORAGE_KEY) {
    const nextMeta = parseMetaBlob(e.newValue);
    const prevMeta = metaEntries;
    metaEntries = nextMeta;
    metaLoaded = true;
    if (e.newValue === null) {
      queueCounts.clear();
      rateLimits.clear();
      notify(null);
      return;
    }
    const changedSids = new Set<string>();
    for (const [sid, entry] of nextMeta) {
      const prevCount = queueCounts.get(sid);
      const prevRl = rateLimits.get(sid);
      if (prevCount !== entry.queuedCount) {
        queueCounts.set(sid, entry.queuedCount);
        changedSids.add(sid);
      }
      if (!rateLimitEqual(prevRl, entry.rateLimit)) {
        rateLimits.set(sid, entry.rateLimit);
        changedSids.add(sid);
      }
    }
    for (const sid of prevMeta.keys()) {
      if (!nextMeta.has(sid)) {
        queueCounts.delete(sid);
        rateLimits.delete(sid);
        changedSids.add(sid);
      }
    }
    for (const sid of changedSids) {
      notify(sid);
    }
    return;
  }
  const sid = sessionIdFromKey(e.key);
  if (sid === null) return;
  // Legacy per-session blob from another tab (or unit test): parse ONCE to
  // refresh both caches, then notify subscribers in scope.
  const parsed = parseLegacyEntry(e.newValue);
  queueCounts.set(sid, parsed.queuedCount);
  rateLimits.set(sid, parsed.rateLimit);
  notify(sid);
}

// Subscribe to acp-state changes. `filter` scopes the listener to a
// set of session ids; null receives every change. Fires for same-tab
// writes (via the notify in setQueueCount / setRateLimit) and cross-tab
// writes (shared module-level storage listener). Returns an unsubscribe
// function. Mirrors subscribeDrafts.
export function subscribeAcpState(cb: Listener, filter: ReadonlySet<string> | null = null): () => void {
  if (!storageListenerAttached && typeof window !== "undefined") {
    window.addEventListener("storage", handleStorageEvent);
    storageListenerAttached = true;
  }
  listeners.set(cb, filter);
  return () => {
    listeners.delete(cb);
    if (listeners.size === 0 && storageListenerAttached && typeof window !== "undefined") {
      window.removeEventListener("storage", handleStorageEvent);
      storageListenerAttached = false;
    }
  };
}
