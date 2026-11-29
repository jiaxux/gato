import { useSyncExternalStore } from "react";
import { readCachedResolvedTheme, THEME_CHANGED_EVENT, type ResolvedTheme } from "../lib/theme";
import { DEFAULT_SHIKI_THEME } from "../lib/highlighter";

export interface ShikiThemeState {
  /** Bundled Shiki theme name to pass to ensureThemeLoaded. */
  theme: string;
  /** Appearance of the active AoE theme; passed to ensureThemeLoaded
   *  so a light AoE theme that names an unbundled Shiki theme falls
   *  back to `github-light` instead of `github-dark`. */
  appearance: "dark" | "light";
}

const DEFAULT_SHIKI_STATE: ShikiThemeState = {
  theme: DEFAULT_SHIKI_THEME,
  appearance: "dark",
};

let snapshot: ShikiThemeState = DEFAULT_SHIKI_STATE;
const subscribers = new Set<() => void>();
let listenerAttached = false;

function syncFromCache(): void {
  const cached = readCachedResolvedTheme();
  const nextTheme = cached?.syntax.shikiTheme ?? DEFAULT_SHIKI_THEME;
  const nextAppearance = cached?.appearance ?? "dark";
  if (nextTheme !== snapshot.theme || nextAppearance !== snapshot.appearance) {
    snapshot = { theme: nextTheme, appearance: nextAppearance };
  }
}

function onThemeChanged(event: Event): void {
  const next = (event as CustomEvent<ResolvedTheme>).detail;
  if (!next) return;
  const nextTheme = next.syntax.shikiTheme;
  const nextAppearance = next.appearance;
  if (nextTheme === snapshot.theme && nextAppearance === snapshot.appearance) return;
  snapshot = { theme: nextTheme, appearance: nextAppearance };
  for (const cb of subscribers) cb();
}

function subscribe(cb: () => void): () => void {
  if (subscribers.size === 0) {
    syncFromCache();
    if (!listenerAttached && typeof window !== "undefined") {
      window.addEventListener(THEME_CHANGED_EVENT, onThemeChanged);
      listenerAttached = true;
    }
  }
  subscribers.add(cb);
  return () => {
    subscribers.delete(cb);
    if (subscribers.size === 0 && listenerAttached && typeof window !== "undefined") {
      window.removeEventListener(THEME_CHANGED_EVENT, onThemeChanged);
      listenerAttached = false;
    }
  };
}

function getSnapshot(): ShikiThemeState {
  if (subscribers.size === 0) {
    syncFromCache();
  }
  return snapshot;
}

function getServerSnapshot(): ShikiThemeState {
  return DEFAULT_SHIKI_STATE;
}

/** Current Shiki theme + appearance from the resolved theme. Shared via a
 *  ref-counted module-level singleton so dozens of mounted code/diff blocks
 *  reuse a single THEME_CHANGED_EVENT window listener. Components that
 *  highlight code should put both fields in their effect dependency list so
 *  blocks re-render against the new theme. */
export function useShikiTheme(): ShikiThemeState {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
