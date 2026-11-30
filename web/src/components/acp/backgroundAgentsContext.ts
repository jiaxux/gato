// Shares the session's background-agent list (and a "open the Sub agents
// pane" callback) with the transcript, so an inline async Task card can
// reflect its live panel entry and jump to it. StructuredView publishes
// `ctx.state.backgroundAgents` into a per-toolCallId external store plus the
// App-provided pane opener here; the panel itself reads the same data via the
// `useBackgroundAgents` store.

import { createContext, useCallback, useContext, useSyncExternalStore } from "react";

import type { BackgroundAgent } from "../../lib/acpTypes";

/** Per-toolCallId external store so updating one background agent's progress
 *  only notifies the matching `AsyncSubagentCard` instead of invalidating
 *  `BackgroundAgentsContext` and re-rendering every async card in the
 *  transcript. */
export class BackgroundAgentsStore {
  private byId = new Map<string, BackgroundAgent>();
  private listeners = new Map<string, Set<() => void>>();

  constructor(initial: readonly BackgroundAgent[] = []) {
    for (const a of initial) this.byId.set(a.toolCallId, a);
  }

  update(agents: readonly BackgroundAgent[]): void {
    const next = new Map<string, BackgroundAgent>();
    for (const a of agents) next.set(a.toolCallId, a);
    const changed: string[] = [];
    for (const [id, prev] of this.byId) {
      if (next.get(id) !== prev) changed.push(id);
    }
    for (const [id, cur] of next) {
      if (!this.byId.has(id) && cur !== undefined) changed.push(id);
    }
    this.byId = next;
    for (const id of changed) {
      const subs = this.listeners.get(id);
      if (subs) {
        for (const cb of subs) cb();
      }
    }
  }

  get(toolCallId: string): BackgroundAgent | undefined {
    return this.byId.get(toolCallId);
  }

  subscribe(toolCallId: string, cb: () => void): () => void {
    let subs = this.listeners.get(toolCallId);
    if (!subs) {
      subs = new Set();
      this.listeners.set(toolCallId, subs);
    }
    subs.add(cb);
    return () => {
      const s = this.listeners.get(toolCallId);
      if (!s) return;
      s.delete(cb);
      if (s.size === 0) this.listeners.delete(toolCallId);
    };
  }
}

export interface BackgroundAgentsContextValue {
  agents: BackgroundAgent[];
  /** Per-toolCallId store populated by `BackgroundAgentsBridge`. When set,
   *  `useBackgroundAgentFor` subscribes only to its own `toolCallId` rather
   *  than reading `agents`, avoiding broadcast re-renders. */
  store?: BackgroundAgentsStore;
  /** Open (or focus) the Sub agents dock pane. Absent when no opener is
   *  wired (e.g. tests, or a surface without docks). */
  openPane?: () => void;
}

const EMPTY_AGENTS: BackgroundAgent[] = [];

export const BackgroundAgentsContext = createContext<BackgroundAgentsContextValue>({ agents: EMPTY_AGENTS });

const noopUnsubscribe = () => {};

/** The background agent launched by a given Task tool call, if any. */
export function useBackgroundAgentFor(toolCallId: string | undefined): BackgroundAgent | undefined {
  const { agents, store } = useContext(BackgroundAgentsContext);
  const subscribe = useCallback(
    (cb: () => void) => (store && toolCallId ? store.subscribe(toolCallId, cb) : noopUnsubscribe),
    [store, toolCallId],
  );
  const getSnapshot = useCallback(
    () => (store && toolCallId ? store.get(toolCallId) : undefined),
    [store, toolCallId],
  );
  const fromStore = useSyncExternalStore(subscribe, getSnapshot);
  if (!toolCallId) return undefined;
  if (store) return fromStore;
  return agents.find((a) => a.toolCallId === toolCallId);
}

/** Callback to open the Sub agents pane, or undefined when not wired. */
export function useOpenBackgroundAgentsPane(): (() => void) | undefined {
  return useContext(BackgroundAgentsContext).openPane;
}
