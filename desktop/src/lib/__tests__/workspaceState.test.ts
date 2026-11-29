// @vitest-environment jsdom

import { beforeEach, describe, expect, it } from "vitest";
import {
  clampSidebarWidth,
  clampSplitRatio,
  createDefaultSessionViewState,
  createDefaultWorkspaceState,
  DEFAULT_SESSION_VIEW_STATE,
  DEFAULT_SIDEBAR_WIDTH,
  DEFAULT_SPLIT_RATIO,
  getSessionViewState,
  LEGACY_SELECTED_PROFILE_KEY,
  LEGACY_SELECTED_SESSION_KEY,
  LEGACY_SIDEBAR_COLLAPSED_KEY,
  LEGACY_SIDEBAR_WIDTH_KEY,
  LEGACY_SPLIT_OPEN_KEY,
  LEGACY_SPLIT_RATIO_KEY,
  loadWorkspaceState,
  MAX_SAVED_SESSION_VIEWS,
  MAX_SIDEBAR_WIDTH,
  MAX_SPLIT_RATIO,
  MIN_SIDEBAR_WIDTH,
  MIN_SPLIT_RATIO,
  normalizeSplitRightTab,
  normalizeStageTab,
  patchGlobalLayout,
  patchSessionViewState,
  persistSelectedProfile,
  persistSelectedSessionId,
  removeSessionViewState,
  resolveHydratedSelectedSessionId,
  saveWorkspaceState,
  WORKSPACE_STATE_STORAGE_KEY,
} from "../workspaceState";

function createMemoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear() {
      map.clear();
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null;
    },
    key(index: number) {
      return Array.from(map.keys())[index] ?? null;
    },
    removeItem(key: string) {
      map.delete(key);
    },
    setItem(key: string, value: string) {
      map.set(key, String(value));
    },
  };
}

describe("desktop/src/lib/workspaceState", () => {
  let storage: Storage;

  beforeEach(() => {
    storage = createMemoryStorage();
    Object.defineProperty(window, "localStorage", {
      value: storage,
      configurable: true,
      writable: true,
    });
  });

  it("clamps layout dimensions and normalizes tab names including aliases", () => {
    expect(clampSidebarWidth(100)).toBe(MIN_SIDEBAR_WIDTH);
    expect(clampSidebarWidth(900)).toBe(MAX_SIDEBAR_WIDTH);
    expect(clampSidebarWidth(Number.NaN)).toBe(DEFAULT_SIDEBAR_WIDTH);
    expect(clampSidebarWidth(312.6)).toBe(313);

    expect(clampSplitRatio(0.05)).toBe(MIN_SPLIT_RATIO);
    expect(clampSplitRatio(0.95)).toBe(MAX_SPLIT_RATIO);
    expect(clampSplitRatio("not-a-number")).toBe(DEFAULT_SPLIT_RATIO);
    expect(clampSplitRatio(0.61234)).toBe(0.6123);

    expect(normalizeStageTab("agent")).toBe("agent");
    expect(normalizeStageTab("raw")).toBe("agent");
    expect(normalizeStageTab("shell")).toBe("terminal");
    expect(normalizeStageTab("file")).toBe("files");
    expect(normalizeStageTab("localhost")).toBe("preview");
    expect(normalizeStageTab("lazygit")).toBe("lazygit");
    expect(normalizeStageTab("diff")).toBe("diff");
    expect(normalizeStageTab("chat")).toBe("chat");
    expect(normalizeStageTab("invalid")).toBe("chat");

    expect(normalizeSplitRightTab("agent")).toBe("agent");
    expect(normalizeSplitRightTab("raw")).toBe("agent");
    expect(normalizeSplitRightTab("chat")).toBe("chat");
    expect(normalizeSplitRightTab("shell")).toBe("terminal");
    expect(normalizeSplitRightTab("file")).toBe("files");
    expect(normalizeSplitRightTab("localhost")).toBe("preview");
    expect(normalizeSplitRightTab("invalid")).toBe("terminal");
  });

  it("persists and restores full per-session view and global layout across restarts", () => {
    persistSelectedProfile("work", storage);
    persistSelectedSessionId("sess-alpha", undefined, storage);
    patchGlobalLayout(
      {
        sidebarWidth: 320,
        sidebarCollapsed: true,
        chatDrawerOpen: true,
      },
      storage
    );
    patchSessionViewState(
      "sess-alpha",
      {
        primaryTab: "diff",
        secondaryTab: "files",
        splitOpen: true,
        splitRatio: 0.64,
        previewFilePath: "src/components/MainStage.tsx",
        localhostUrl: "http://localhost:5173/dashboard",
      },
      storage,
      1000
    );
    patchSessionViewState(
      "sess-beta",
      {
        primaryTab: "terminal",
        secondaryTab: "preview",
        splitOpen: false,
        splitRatio: 0.5,
        previewFilePath: null,
        localhostUrl: "http://localhost:3000",
      },
      storage,
      2000
    );

    // Reload fresh as on app restart
    const reloaded = loadWorkspaceState(storage);
    expect(reloaded.version).toBe(1);
    expect(reloaded.selectedProfile).toBe("work");
    expect(reloaded.selectedSessionId).toBe("sess-alpha");
    expect(reloaded.layout).toEqual({
      sidebarWidth: 320,
      sidebarCollapsed: true,
      chatDrawerOpen: true,
    });

    const alphaView = getSessionViewState(reloaded, "sess-alpha");
    expect(alphaView).toMatchObject({
      primaryTab: "diff",
      secondaryTab: "files",
      splitOpen: true,
      splitRatio: 0.64,
      previewFilePath: "src/components/MainStage.tsx",
      localhostUrl: "http://localhost:5173/dashboard",
    });

    const betaView = getSessionViewState(reloaded, "sess-beta");
    expect(betaView).toMatchObject({
      primaryTab: "terminal",
      secondaryTab: "preview",
      splitOpen: false,
      splitRatio: 0.5,
      previewFilePath: null,
      localhostUrl: "http://localhost:3000",
    });

    // Legacy keys stay synced for backwards compatibility
    expect(storage.getItem(LEGACY_SELECTED_SESSION_KEY)).toBe("sess-alpha");
    expect(storage.getItem(LEGACY_SELECTED_PROFILE_KEY)).toBe("work");
    expect(storage.getItem(LEGACY_SIDEBAR_WIDTH_KEY)).toBe("320");
    expect(storage.getItem(LEGACY_SIDEBAR_COLLAPSED_KEY)).toBe("true");
    expect(storage.getItem(LEGACY_SPLIT_OPEN_KEY)).toBe("true");
    expect(storage.getItem(LEGACY_SPLIT_RATIO_KEY)).toBe("0.6400");
  });

  it("migrates legacy keys seamlessly when v1 key does not yet exist", () => {
    storage.setItem(LEGACY_SELECTED_SESSION_KEY, "legacy-sess-9");
    storage.setItem(LEGACY_SELECTED_PROFILE_KEY, "personal");
    storage.setItem(LEGACY_SIDEBAR_WIDTH_KEY, "304");
    storage.setItem(LEGACY_SIDEBAR_COLLAPSED_KEY, "true");
    storage.setItem(LEGACY_SPLIT_OPEN_KEY, "true");
    storage.setItem(LEGACY_SPLIT_RATIO_KEY, "0.62");

    const migrated = loadWorkspaceState(storage);
    expect(migrated.selectedSessionId).toBe("legacy-sess-9");
    expect(migrated.selectedProfile).toBe("personal");
    expect(migrated.layout).toEqual({
      sidebarWidth: 304,
      sidebarCollapsed: true,
      chatDrawerOpen: false,
    });
    expect(migrated.defaultSplitOpen).toBe(true);
    expect(migrated.defaultSplitRatio).toBe(0.62);
    expect(migrated.chatDefaultMigrated).toBe(true);
    expect(getSessionViewState(migrated, "legacy-sess-9")).toMatchObject({
      primaryTab: "chat",
      secondaryTab: "terminal",
      splitOpen: true,
      splitRatio: 0.62,
    });

    // Migration persists the v1 blob automatically
    const rawV1 = storage.getItem(WORKSPACE_STATE_STORAGE_KEY);
    expect(rawV1).not.toBeNull();
    expect(JSON.parse(rawV1!).version).toBe(1);
    expect(JSON.parse(rawV1!).chatDefaultMigrated).toBe(true);
  });

  it("defaults new sessions to chat and runs one-time migration from legacy agent while preserving future explicit raw switches", () => {
    expect(DEFAULT_SESSION_VIEW_STATE.primaryTab).toBe("chat");
    expect(createDefaultSessionViewState().primaryTab).toBe("chat");
    expect(getSessionViewState(createDefaultWorkspaceState(), "new-sess").primaryTab).toBe(
      "chat"
    );

    // Seed an older v1 state written before the Chat-default upgrade (no chatDefaultMigrated)
    storage.setItem(
      WORKSPACE_STATE_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        selectedSessionId: "sess-legacy-agent",
        selectedProfile: "default",
        layout: {
          sidebarWidth: 276,
          sidebarCollapsed: false,
          chatDrawerOpen: false,
        },
        defaultSplitOpen: false,
        defaultSplitRatio: 0.56,
        sessions: {
          "sess-legacy-agent": {
            primaryTab: "agent",
            secondaryTab: "terminal",
            splitOpen: false,
            splitRatio: 0.56,
            previewFilePath: null,
            localhostUrl: null,
            updatedAt: 1000,
          },
          "sess-legacy-split": {
            primaryTab: "agent",
            secondaryTab: "chat",
            splitOpen: true,
            splitRatio: 0.6,
            previewFilePath: null,
            localhostUrl: null,
            updatedAt: 2000,
          },
          "sess-legacy-diff": {
            primaryTab: "diff",
            secondaryTab: "files",
            splitOpen: false,
            splitRatio: 0.56,
            previewFilePath: null,
            localhostUrl: null,
            updatedAt: 3000,
          },
        },
      })
    );

    // First load migrates legacy `"agent"` -> `"chat"` once and persists `chatDefaultMigrated: true`
    const firstLoad = loadWorkspaceState(storage);
    expect(firstLoad.chatDefaultMigrated).toBe(true);
    expect(getSessionViewState(firstLoad, "sess-legacy-agent").primaryTab).toBe("chat");
    // Older `Agent | Chat` split smoothly becomes `Chat | Raw PTY` (never `Chat | Chat`)
    expect(getSessionViewState(firstLoad, "sess-legacy-split")).toMatchObject({
      primaryTab: "chat",
      secondaryTab: "agent",
      splitOpen: true,
    });
    // Non-agent tabs are untouched
    expect(getSessionViewState(firstLoad, "sess-legacy-diff").primaryTab).toBe("diff");
    expect(
      JSON.parse(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)!).chatDefaultMigrated
    ).toBe(true);

    // Subsequent explicit switch to Raw PTY (`"agent"`) and `Chat | Raw PTY` split are faithfully persisted
    patchSessionViewState("sess-legacy-agent", { primaryTab: "agent" }, storage, 4000);
    patchSessionViewState(
      "sess-chat-raw-split",
      { primaryTab: "chat", secondaryTab: "agent", splitOpen: true },
      storage,
      5000
    );

    const secondLoad = loadWorkspaceState(storage);
    expect(getSessionViewState(secondLoad, "sess-legacy-agent").primaryTab).toBe("agent");
    expect(getSessionViewState(secondLoad, "sess-chat-raw-split")).toMatchObject({
      primaryTab: "chat",
      secondaryTab: "agent",
      splitOpen: true,
    });
  });

  it("recovers cleanly from corrupt JSON and rejects unsafe localhost URLs", () => {
    storage.setItem(WORKSPACE_STATE_STORAGE_KEY, "{not-valid-json");
    expect(loadWorkspaceState(storage)).toEqual(createDefaultWorkspaceState());

    const next = patchSessionViewState(
      "sess-xss",
      {
        localhostUrl: "javascript:alert(1)",
        previewFilePath: "bad\0path.ts",
      },
      storage
    );
    expect(getSessionViewState(next, "sess-xss").localhostUrl).toBeNull();
    expect(getSessionViewState(next, "sess-xss").previewFilePath).toBeNull();
  });

  it("enforces bounded 60-entry LRU while pinning the active selected session", () => {
    let state = createDefaultWorkspaceState();
    state.selectedSessionId = "sess-000";
    saveWorkspaceState(state, storage);

    // Seed 65 sessions with monotonically increasing timestamps; sess-000 is oldest
    // but pinned as selectedSessionId.
    for (let i = 0; i < MAX_SAVED_SESSION_VIEWS + 5; i += 1) {
      const id = `sess-${String(i).padStart(3, "0")}`;
      patchSessionViewState(
        id,
        { primaryTab: i % 2 === 0 ? "diff" : "terminal" },
        storage,
        10_000 + i
      );
    }

    const loaded = loadWorkspaceState(storage);
    const keys = Object.keys(loaded.sessions);
    expect(keys.length).toBe(MAX_SAVED_SESSION_VIEWS);
    // Pinned selectedSessionId survives eviction
    expect(loaded.sessions["sess-000"]).toBeDefined();
    // Most recent session survives
    expect(loaded.sessions["sess-064"]).toBeDefined();
    // Oldest non-pinned sessions were evicted
    expect(loaded.sessions["sess-001"]).toBeUndefined();
    expect(loaded.sessions["sess-002"]).toBeUndefined();
  });

  it("never overwrites persisted selectedSessionId during empty hydration", () => {
    persistSelectedSessionId("sess-remembered", undefined, storage);

    // Passive null persist (e.g. before daemon loads) is ignored
    const afterPassiveNull = persistSelectedSessionId(null, undefined, storage);
    expect(afterPassiveNull.selectedSessionId).toBe("sess-remembered");
    expect(storage.getItem(LEGACY_SELECTED_SESSION_KEY)).toBe("sess-remembered");

    // Empty-session hydration preserves persisted selection and requests no persist
    const emptyHydration = resolveHydratedSelectedSessionId({
      currentId: null,
      persistedId: "sess-remembered",
      sessions: [],
    });
    expect(emptyHydration).toEqual({
      nextId: "sess-remembered",
      shouldPersist: false,
    });

    // Once sessions arrive (even if stopped!), exact saved session is restored
    const arrived = resolveHydratedSelectedSessionId({
      currentId: null,
      persistedId: "sess-remembered",
      sessions: [
        { id: "sess-other" },
        { id: "sess-remembered", archived_at: null, trashed_at: null },
      ],
    });
    expect(arrived).toEqual({
      nextId: "sess-remembered",
      shouldPersist: false,
    });

    // If saved session genuinely vanished from a non-empty list, fall back to first live
    const vanished = resolveHydratedSelectedSessionId({
      currentId: "sess-gone",
      persistedId: "sess-gone",
      sessions: [
        { id: "sess-trashed", trashed_at: "2026-01-01T00:00:00Z" },
        { id: "sess-live" },
      ],
    });
    expect(vanished).toEqual({
      nextId: "sess-live",
      shouldPersist: true,
    });

    // Explicit clear (e.g., user deleted the last session) is honored
    const afterExplicitClear = persistSelectedSessionId(
      null,
      { allowClear: true },
      storage
    );
    expect(afterExplicitClear.selectedSessionId).toBeNull();
    expect(storage.getItem(LEGACY_SELECTED_SESSION_KEY)).toBeNull();
  });

  it("removes deleted session views cleanly without touching sibling sessions", () => {
    persistSelectedSessionId("sess-del", undefined, storage);
    patchSessionViewState("sess-del", { primaryTab: "files" }, storage, 100);
    patchSessionViewState("sess-keep", { primaryTab: "diff" }, storage, 200);

    const after = removeSessionViewState("sess-del", storage);
    expect(after.selectedSessionId).toBeNull();
    expect(after.sessions["sess-del"]).toBeUndefined();
    expect(after.sessions["sess-keep"]?.primaryTab).toBe("diff");
  });

  it("handles throwing or unavailable localStorage without crashing", () => {
    const throwingStorage: Storage = {
      length: 0,
      clear() {
        throw new Error("denied");
      },
      getItem() {
        throw new Error("denied");
      },
      key() {
        return null;
      },
      removeItem() {
        throw new Error("denied");
      },
      setItem() {
        throw new Error("QuotaExceededError");
      },
    };

    expect(loadWorkspaceState(throwingStorage)).toEqual(createDefaultWorkspaceState());
    expect(() =>
      patchSessionViewState("s1", { primaryTab: "diff" }, throwingStorage)
    ).not.toThrow();
    expect(loadWorkspaceState(null)).toEqual(createDefaultWorkspaceState());
  });
});
