import { useCallback, useMemo, useRef, useState } from "react";
import type { ProjectInfo, Workspace, RepoGroup } from "../lib/types";
import { mergeRegisteredProjects, unpinnedSavedProjects } from "../lib/registeredProjects";
import { safeGetItem, safeRemoveItem, safeSetItem } from "../lib/safeStorage";
import {
  applyRepoAppearanceUpdate,
  loadRepoAppearances,
  persistRepoAppearances,
  type RepoAppearanceUpdate,
} from "../lib/repoAppearance";
import { loadRepoGroupOrder, persistRepoGroupOrder } from "../lib/repoGroupOrder";
import { compareSortValues, type PluginSortValue } from "../lib/pluginUi";
import {
  compareWorkspacesByAttention,
  compareWorkspacesByLastActivityDesc,
  compareWorkspacesByPluginSort,
  type PluginSortContext,
  repoGroupAttentionRank,
  repoGroupIsFavorited,
  repoGroupIsUrgent,
  repoGroupLastActivityMs,
  repoGroupPluginSortValue,
  workspaceTriageTier,
  type SidebarSortMode,
} from "../lib/sidebarSort";

const COLLAPSED_KEY_PREFIX = "aoe-repo-collapsed-";
export const MULTI_REPO_GROUP_ID = "__multi_repo__";
export const SCRATCH_GROUP_ID = "__scratch__";

function loadCollapsed(id: string): boolean {
  return safeGetItem(`${COLLAPSED_KEY_PREFIX}${id}`) === "1";
}

function loadAllCollapsed(): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (typeof window === "undefined") return out;
  try {
    const ls = window.localStorage;
    if (!ls) return out;
    for (let i = 0; i < ls.length; i++) {
      const k = ls.key(i);
      if (k && k.startsWith(COLLAPSED_KEY_PREFIX) && ls.getItem(k) === "1") {
        out[k.slice(COLLAPSED_KEY_PREFIX.length)] = true;
      }
    }
  } catch {
    // storage disabled; default all expanded
  }
  return out;
}

function isMultiRepoWorkspace(ws: Workspace): boolean {
  return ws.sessions.some((s) => (s.workspace_repos?.length ?? 0) > 1);
}

// Scratch sessions live under `<app_dir>/scratch/<id>/`, so bucketing
// by projectPath gives each its own one-session group. Collapse them
// into a synthetic "Scratch" group instead, mirroring the multi-repo
// pattern. Detection keys off `SessionResponse.scratch` (which the
// server already exposes for the recents filter), not the path, so a
// `--keep-scratch` rename or relocation does not break grouping.
function isScratchWorkspace(ws: Workspace): boolean {
  return ws.sessions.some((s) => s.scratch);
}

// Workspaces and their groups both sort by their position in
// `workspaceOrdering` (the persisted user order, prepended by App.tsx
// whenever a new workspace appears). For groups, "position" is the best
// (lowest) rank held by any of the group's workspaces, newest workspace
// in the group pulls the group up. See #1169.
//
// When `sortMode === "lastActivity"` (opt-in, per-browser, #1418), the
// manual rank is bypassed in favour of a recency comparator that keys on
// max(last_accessed_at, idle_entered_at, created_at) across each
// workspace's sessions. When `sortMode === "attention"` (#1640) it is
// bypassed in favour of the status-triage comparator (urgent, then
// Waiting / Error first). The synthetic multi-repo and scratch groups stay
// pinned to the bottom in every computed mode so their position is
// predictable across toggles.
export function useRepoGroups(
  workspaces: Workspace[],
  workspaceOrdering: readonly string[] = [],
  sortMode: SidebarSortMode = "manual",
  projects: readonly ProjectInfo[] = [],
  // When set, an active plugin sort (#2401) overrides the built-in `sortMode`
  // for both within-group workspace order and group order. It is a computed
  // mode like `lastActivity`, so manual drag order does not apply; synthetic
  // and registered-empty groups stay pinned to the bottom as in every computed
  // mode.
  pluginSort?: PluginSortContext,
): {
  groups: RepoGroup[];
  /** Saved (registered) projects that are not pinned and have no live
   *  session, for the dedicated sidebar "Projects" section. See #2212. */
  savedProjects: RepoGroup[];
  toggleRepoCollapsed: (repoId: string) => void;
  updateRepoAppearance: (repoId: string, update: RepoAppearanceUpdate) => void;
  reorderRepoGroups: (orderedGroupIds: string[]) => void;
} {
  const [collapsedMap, setCollapsedMap] = useState<Record<string, boolean>>(loadAllCollapsed);
  const collapsedMapRef = useRef<Record<string, boolean>>(collapsedMap);
  const [appearanceMap, setAppearanceMap] = useState(loadRepoAppearances);
  const appearanceMapRef = useRef(appearanceMap);
  const [groupOrder, setGroupOrder] = useState<string[]>(loadRepoGroupOrder);

  const { groups, savedProjects } = useMemo(() => {
    const rank = new Map(workspaceOrdering.map((id, i) => [id, i] as const));
    const rankOf = (id: string) => rank.get(id) ?? Infinity;
    // Manual per-browser group order (#1644). A group's position in this
    // list is the primary sort key in manual mode; groups absent from it
    // (a project added since the last reorder) sort ahead of ranked ones
    // so brand-new projects float to the top, matching how a new
    // workspace prepends to workspaceOrdering. Synthetic groups never
    // appear here and stay pinned to the bottom below.
    const groupRank = new Map(groupOrder.map((id, i) => [id, i] as const));
    // Triage tier (pinned at top, sunk at bottom) wins over every sort
    // mode, so both rank-based and activity-based comparators apply it
    // first and fall back to their respective within-tier comparison.
    // See #1581.
    const sortByRank = (list: Workspace[]) =>
      [...list].sort((a, b) => {
        const aTier = workspaceTriageTier(a);
        const bTier = workspaceTriageTier(b);
        if (aTier !== bTier) return aTier - bTier;
        // Two unranked workspaces both yield `Infinity`, and
        // `Infinity - Infinity` is `NaN`; `Array.sort` treats NaN
        // like equality and silently skips the tie-break, leaving
        // ordering at the mercy of input order. Compare with `<`/`>`
        // and fall through to a deterministic id tie-break so the
        // render order is stable across re-renders.
        const ar = rankOf(a.id);
        const br = rankOf(b.id);
        if (ar < br) return -1;
        if (ar > br) return 1;
        return a.id.localeCompare(b.id);
      });
    const pluginCompare = pluginSort ? compareWorkspacesByPluginSort(pluginSort) : null;
    const sortWorkspaces = (list: Workspace[]) => {
      if (pluginCompare) {
        return [...list].sort(pluginCompare);
      }
      if (sortMode === "attention") {
        return [...list].sort(compareWorkspacesByAttention);
      }
      if (sortMode === "lastActivity") {
        return [...list].sort(compareWorkspacesByLastActivityDesc);
      }
      return sortByRank(list);
    };

    const byRepo = new Map<string, Workspace[]>();
    const multiRepo: Workspace[] = [];
    const scratch: Workspace[] = [];

    for (const ws of workspaces) {
      // Check scratch before multi-repo: a scratch session is
      // single-repo by construction (no worktrees, no extra repos), so
      // the order is defensive rather than load-bearing, but it makes
      // the precedence explicit if someone later widens scratch to
      // allow extras.
      if (isScratchWorkspace(ws)) {
        scratch.push(ws);
        continue;
      }
      if (isMultiRepoWorkspace(ws)) {
        multiRepo.push(ws);
        continue;
      }
      const existing = byRepo.get(ws.projectPath);
      if (existing) existing.push(ws);
      else byRepo.set(ws.projectPath, [ws]);
    }

    const repoGroups: RepoGroup[] = [];

    for (const [repoPath, repoWorkspaces] of byRepo) {
      const sorted = sortWorkspaces(repoWorkspaces);
      const hasActive = sorted.some((ws) => ws.status === "active");
      const collapsed = collapsedMap[repoPath] ?? false;
      const remoteOwner = sorted[0]?.sessions[0]?.remote_owner ?? null;
      const remoteOwnerKey = sorted[0]?.sessions[0]?.remote_owner_key ?? null;
      const appearance = appearanceMap[repoPath];
      const defaultDisplayName = repoPath.split("/").pop() ?? repoPath;

      repoGroups.push({
        id: repoPath,
        repoPath,
        displayName: appearance?.alias ?? defaultDisplayName,
        defaultDisplayName,
        alias: appearance?.alias ?? null,
        color: appearance?.color ?? null,
        remoteOwner,
        remoteOwnerKey,
        workspaces: sorted,
        status: hasActive ? "active" : "idle",
        collapsed,
        // Filled by mergeRegisteredProjects below; populated groups get
        // their registry entries (if any) keyed by path there.
        registeredProjects: [],
      });
    }

    if (multiRepo.length > 0) {
      const sorted = sortWorkspaces(multiRepo);
      const hasActive = sorted.some((ws) => ws.status === "active");
      const collapsed = collapsedMap[MULTI_REPO_GROUP_ID] ?? false;
      const appearance = appearanceMap[MULTI_REPO_GROUP_ID];
      const defaultDisplayName = "Multi-repo";
      repoGroups.push({
        id: MULTI_REPO_GROUP_ID,
        repoPath: MULTI_REPO_GROUP_ID,
        displayName: appearance?.alias ?? defaultDisplayName,
        defaultDisplayName,
        alias: appearance?.alias ?? null,
        color: appearance?.color ?? null,
        remoteOwner: null,
        remoteOwnerKey: null,
        workspaces: sorted,
        status: hasActive ? "active" : "idle",
        collapsed,
        // Filled by mergeRegisteredProjects below; populated groups get
        // their registry entries (if any) keyed by path there.
        registeredProjects: [],
      });
    }

    if (scratch.length > 0) {
      const sorted = sortWorkspaces(scratch);
      const hasActive = sorted.some((ws) => ws.status === "active");
      const collapsed = collapsedMap[SCRATCH_GROUP_ID] ?? false;
      const appearance = appearanceMap[SCRATCH_GROUP_ID];
      const defaultDisplayName = "Scratch";
      repoGroups.push({
        id: SCRATCH_GROUP_ID,
        repoPath: SCRATCH_GROUP_ID,
        displayName: appearance?.alias ?? defaultDisplayName,
        defaultDisplayName,
        alias: appearance?.alias ?? null,
        color: appearance?.color ?? null,
        remoteOwner: null,
        remoteOwnerKey: null,
        workspaces: sorted,
        status: hasActive ? "active" : "idle",
        collapsed,
        // Filled by mergeRegisteredProjects below; populated groups get
        // their registry entries (if any) keyed by path there.
        registeredProjects: [],
      });
    }

    // Fold the registry in: populated groups gain their entries, and every
    // registered repo with no live group is appended as a zero-workspace
    // header. Appended groups inherit the per-browser alias/color/collapse
    // for their path, so a repo that empties out but stays pinned keeps its
    // look. See #2047.
    const merged = mergeRegisteredProjects(repoGroups, [...projects], {
      alias: (repoPath) => appearanceMap[repoPath]?.alias ?? null,
      color: (repoPath) => appearanceMap[repoPath]?.color ?? null,
      collapsed: (repoPath) => collapsedMap[repoPath] ?? false,
    });

    const isSyntheticGroup = (id: string) => id === MULTI_REPO_GROUP_ID || id === SCRATCH_GROUP_ID;
    const isRegisteredEmpty = (g: RepoGroup) => g.workspaces.length === 0 && g.registeredProjects.length > 0;
    const SYNTHETIC_BOTTOM = Number.MAX_SAFE_INTEGER;

    // Precompute sort keys once in O(N) instead of recomputing across every
    // comparison in the O(N log N) comparator.
    interface GroupSortKey {
      registeredEmpty: boolean;
      pluginVal: PluginSortValue | undefined;
      urgent: boolean;
      attentionRank: number;
      favorited: boolean;
      lastActivityMs: number;
      manualKey: number;
      minWorkspaceRank: number;
    }
    const sortKeys = new Map<string, GroupSortKey>();
    for (const g of merged) {
      const registeredEmpty = isRegisteredEmpty(g);
      const storedRank = groupRank.get(g.id);
      const fallbackRank = isSyntheticGroup(g.id) ? SYNTHETIC_BOTTOM : registeredEmpty ? SYNTHETIC_BOTTOM - 1 : -1;
      let minWorkspaceRank = Infinity;
      if (!pluginSort && sortMode === "manual") {
        for (const w of g.workspaces) {
          const r = rankOf(w.id);
          if (r < minWorkspaceRank) minWorkspaceRank = r;
        }
      }
      sortKeys.set(g.id, {
        registeredEmpty,
        pluginVal: pluginSort ? repoGroupPluginSortValue(g.workspaces, pluginSort) : undefined,
        urgent: !pluginSort && sortMode === "attention" ? repoGroupIsUrgent(g.workspaces) : false,
        attentionRank: !pluginSort && sortMode === "attention" ? repoGroupAttentionRank(g.workspaces) : 99,
        favorited: !pluginSort && sortMode === "attention" ? repoGroupIsFavorited(g.workspaces) : false,
        lastActivityMs:
          pluginSort || sortMode === "attention" || sortMode === "lastActivity"
            ? repoGroupLastActivityMs(g.workspaces)
            : 0,
        manualKey: storedRank != null ? storedRank : fallbackRank,
        minWorkspaceRank,
      });
    }

    merged.sort((a, b) => {
      const ka = sortKeys.get(a.id)!;
      const kb = sortKeys.get(b.id)!;
      if (pluginSort) {
        if (a.id === SCRATCH_GROUP_ID) return 1;
        if (b.id === SCRATCH_GROUP_ID) return -1;
        if (a.id === MULTI_REPO_GROUP_ID) return 1;
        if (b.id === MULTI_REPO_GROUP_ID) return -1;
        if (ka.registeredEmpty !== kb.registeredEmpty) return ka.registeredEmpty ? 1 : -1;
        const cmp = compareSortValues(ka.pluginVal, kb.pluginVal, pluginSort.direction);
        if (cmp !== 0) return cmp;
        if (ka.lastActivityMs !== kb.lastActivityMs) return kb.lastActivityMs - ka.lastActivityMs;
        return a.repoPath.localeCompare(b.repoPath);
      }
      if (sortMode === "attention") {
        if (a.id === SCRATCH_GROUP_ID) return 1;
        if (b.id === SCRATCH_GROUP_ID) return -1;
        if (a.id === MULTI_REPO_GROUP_ID) return 1;
        if (b.id === MULTI_REPO_GROUP_ID) return -1;
        if (ka.registeredEmpty !== kb.registeredEmpty) return ka.registeredEmpty ? 1 : -1;
        if (ka.urgent !== kb.urgent) return ka.urgent ? -1 : 1;
        if (ka.attentionRank !== kb.attentionRank) return ka.attentionRank - kb.attentionRank;
        if (ka.favorited !== kb.favorited) return ka.favorited ? -1 : 1;
        if (ka.lastActivityMs !== kb.lastActivityMs) return kb.lastActivityMs - ka.lastActivityMs;
        return a.repoPath.localeCompare(b.repoPath);
      }
      if (sortMode === "lastActivity") {
        if (a.id === SCRATCH_GROUP_ID) return 1;
        if (b.id === SCRATCH_GROUP_ID) return -1;
        if (a.id === MULTI_REPO_GROUP_ID) return 1;
        if (b.id === MULTI_REPO_GROUP_ID) return -1;
        if (ka.registeredEmpty !== kb.registeredEmpty) return ka.registeredEmpty ? 1 : -1;
        if (ka.lastActivityMs !== kb.lastActivityMs) return kb.lastActivityMs - ka.lastActivityMs;
        return a.repoPath.localeCompare(b.repoPath);
      }
      if (ka.manualKey !== kb.manualKey) return ka.manualKey - kb.manualKey;
      if (ka.manualKey === SYNTHETIC_BOTTOM) {
        if (a.id === MULTI_REPO_GROUP_ID) return -1;
        if (b.id === MULTI_REPO_GROUP_ID) return 1;
        return 0;
      }
      if (ka.minWorkspaceRank !== kb.minWorkspaceRank) return ka.minWorkspaceRank - kb.minWorkspaceRank;
      return a.repoPath.localeCompare(b.repoPath);
    });

    // Non-pinned saved projects with no live session, for the dedicated
    // Projects section. Derived from the raw session-built repoGroups (not
    // `merged`, which already appended pinned-empty headers). See #2212.
    const savedProjects = unpinnedSavedProjects(repoGroups, [...projects], {
      alias: (repoPath) => appearanceMap[repoPath]?.alias ?? null,
      color: (repoPath) => appearanceMap[repoPath]?.color ?? null,
    });

    return { groups: merged, savedProjects };
  }, [workspaces, workspaceOrdering, sortMode, pluginSort, projects, collapsedMap, appearanceMap, groupOrder]);

  // Persist outside state updaters so React StrictMode double-invoking state
  // updaters never writes storage on pass 1 and reads back the mutated value
  // on pass 2 (which previously caused the first collapse click to no-op).
  const toggleRepoCollapsed = useCallback((repoId: string) => {
    const current = collapsedMapRef.current[repoId] ?? loadCollapsed(repoId);
    const next = !current;
    if (next) {
      safeSetItem(`${COLLAPSED_KEY_PREFIX}${repoId}`, "1");
    } else {
      safeRemoveItem(`${COLLAPSED_KEY_PREFIX}${repoId}`);
    }
    const updated = { ...collapsedMapRef.current, [repoId]: next };
    collapsedMapRef.current = updated;
    setCollapsedMap(updated);
  }, []);

  const updateRepoAppearance = useCallback((repoId: string, update: RepoAppearanceUpdate) => {
    const next = applyRepoAppearanceUpdate(appearanceMapRef.current, repoId, update);
    appearanceMapRef.current = next;
    persistRepoAppearances(next);
    setAppearanceMap(next);
  }, []);

  // Persist the full ordered list of real repo-group ids handed up by the
  // sidebar drag. Synthetic ids are pinned to the bottom and never
  // ranked, so the caller filters them out before calling this.
  const reorderRepoGroups = useCallback((orderedGroupIds: string[]) => {
    setGroupOrder(orderedGroupIds);
    persistRepoGroupOrder(orderedGroupIds);
  }, []);

  return {
    groups,
    savedProjects,
    toggleRepoCollapsed,
    updateRepoAppearance,
    reorderRepoGroups,
  };
}
