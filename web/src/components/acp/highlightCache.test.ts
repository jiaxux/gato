import { beforeEach, describe, expect, it } from "vitest";

import { clearAcpCache } from "../../lib/acpStateCache";
import {
  clearHighlightCache,
  createHighlightCache,
  getHighlightCacheStats,
  makeHighlightCacheKey,
  readHighlightCache,
  writeHighlightCache,
} from "./highlightCache";

describe("highlightCache", () => {
  beforeEach(() => {
    clearHighlightCache();
  });

  it("builds compact hashed keys that distinguish lang, theme, appearance, and code", () => {
    const k1 = makeHighlightCacheKey("ts", "dark-plus", "dark", "const a = 1;");
    const k2 = makeHighlightCacheKey("js", "dark-plus", "dark", "const a = 1;");
    const k3 = makeHighlightCacheKey("ts", "github-light", "light", "const a = 1;");
    const k4 = makeHighlightCacheKey("ts", "dark-plus", "dark", "const a = 2;");
    expect(new Set([k1, k2, k3, k4]).size).toBe(4);

    // Key stays tiny even for large source strings (never retains full code).
    const big = "x".repeat(40_000);
    const kBig = makeHighlightCacheKey("ts", "dark-plus", "dark", big);
    expect(kBig.length).toBeLessThan(100);
  });

  it("evicts least-recently-used entries when exceeding the byte budget", () => {
    // 10 chars = 20 UTF-16 bytes per entry; budget = 50 bytes -> fits at most 2 entries.
    const cache = createHighlightCache({ maxBytes: 50, maxEntryBytes: 40 });
    const a = "a".repeat(10); // 20 B
    const b = "b".repeat(10); // 20 B
    const c = "c".repeat(10); // 20 B

    expect(cache.set("k1", a)).toBe(true);
    expect(cache.set("k2", b)).toBe(true);
    expect(cache.size).toBe(2);
    expect(cache.bytes).toBe(40);

    // Touch k1 so k2 becomes the oldest.
    expect(cache.get("k1")).toBe(a);

    // Inserting k3 evicts k2 (LRU) while keeping k1.
    expect(cache.set("k3", c)).toBe(true);
    expect(cache.get("k2")).toBeUndefined();
    expect(cache.get("k1")).toBe(a);
    expect(cache.get("k3")).toBe(c);
    expect(cache.bytes).toBe(40);
  });

  it("skips entries larger than maxEntryBytes without evicting existing entries", () => {
    const cache = createHighlightCache({ maxBytes: 200, maxEntryBytes: 40 });
    const small = "s".repeat(10); // 20 B
    const huge = "h".repeat(30); // 60 B > 40 B

    expect(cache.set("keep", small)).toBe(true);
    expect(cache.set("too-big", huge)).toBe(false);
    expect(cache.get("too-big")).toBeUndefined();
    expect(cache.get("keep")).toBe(small);
    expect(cache.size).toBe(1);
    expect(cache.bytes).toBe(20);
  });

  it("updates byte accounting when overwriting an existing key", () => {
    const cache = createHighlightCache({ maxBytes: 100, maxEntryBytes: 100 });
    expect(cache.set("k1", "a".repeat(10))).toBe(true); // 20 B
    expect(cache.bytes).toBe(20);
    expect(cache.set("k1", "a".repeat(25))).toBe(true); // 50 B
    expect(cache.size).toBe(1);
    expect(cache.bytes).toBe(50);
  });

  it("clears the shared cache when clearAcpCache() runs", () => {
    const key = makeHighlightCacheKey("ts", "dark-plus", "dark", "export const x = 1;");
    expect(writeHighlightCache(key, "<pre>x</pre>")).toBe(true);
    expect(readHighlightCache(key)).toBe("<pre>x</pre>");
    expect(getHighlightCacheStats().size).toBe(1);

    clearAcpCache();
    expect(readHighlightCache(key)).toBeUndefined();
    expect(getHighlightCacheStats()).toEqual({ size: 0, bytes: 0 });
  });
});
