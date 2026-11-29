// @vitest-environment jsdom

import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, renderHook, waitFor } from "@testing-library/react";
import { gatoIpc, type AppBootstrapInfo, type GatoSession } from "../ipc";
import { DEFAULT_THEME } from "../theme";
import { useGatoStore } from "../../state/useGatoStore";
import {
  clampSidebarWidth,
  clampSplitRatio,
  createDefaultSessionViewState,
  createDefaultWorkspaceState,
  DEFAULT_SESSION_VIEW_STATE,
  DEFAULT_SIDEBAR_WIDTH,
  DEFAULT_SPLIT_RATIO,
  deriveSessionResumeSummary,
  DISK_MIRROR_DEBOUNCE_MS,
  flushWorkspaceState,
  formatRelativeLeftAge,
  formatSessionBookmarkTooltip,
  getGlobalLayoutState,
  getSessionBookmarkSnapshot,
  getSessionViewState,
  LEGACY_SELECTED_PROFILE_KEY,
  LEGACY_SELECTED_SESSION_KEY,
  LEGACY_SIDEBAR_COLLAPSED_KEY,
  LEGACY_SIDEBAR_WIDTH_KEY,
  LEGACY_SPLIT_OPEN_KEY,
  LEGACY_SPLIT_RATIO_KEY,
  loadWorkspaceState,
  LOCAL_STORAGE_DEBOUNCE_MS,
  markSessionLeft,
  markSessionTransition,
  MAX_CHAT_DRAFT_CHARS,
  MAX_DIFF_COMMENT_BODY_CHARS,
  MAX_DIFF_COMMENTS,
  MAX_DISK_RESUME_STATE_BYTES,
  MAX_PEER_CHAT_DRAFT_CHARS,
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
  pruneStaleSessionViews,
  reconcileWorkspaceStateWithDisk,
  registerWorkspaceDiskSaver,
  removeSessionViewState,
  resetWorkspaceStateCacheForTests,
  resolveHydratedSelectedSessionId,
  saveWorkspaceState,
  subscribeSessionBookmark,
  updateSessionViewState,
  WORKSPACE_STATE_STORAGE_KEY,
} from "../workspaceState";
import { SessionResumeLine } from "../../components/WorkspaceSidebar";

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
    resetWorkspaceStateCacheForTests();
    storage = createMemoryStorage();
    Object.defineProperty(window, "localStorage", {
      value: storage,
      configurable: true,
      writable: true,
    });
  });

  afterEach(() => {
    cleanup();
    resetWorkspaceStateCacheForTests();
    vi.useRealTimers();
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
      chatDrawerWide: false,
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
      chatDrawerWide: false,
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

  it("enforces bounded 120-entry LRU while pinning the active selected session", () => {
    let state = createDefaultWorkspaceState();
    state.selectedSessionId = "sess-000";
    saveWorkspaceState(state, storage);

    // Seed MAX_SAVED_SESSION_VIEWS + 5 sessions with monotonically increasing
    // timestamps; sess-000 is oldest but pinned as selectedSessionId.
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
    const newestId = `sess-${String(MAX_SAVED_SESSION_VIEWS + 4).padStart(3, "0")}`;
    expect(loaded.sessions[newestId]).toBeDefined();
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

  it("migrates minimal v1 session view records seamlessly with safe defaults and derived summary", () => {
    storage.setItem(
      WORKSPACE_STATE_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        chatDefaultMigrated: true,
        selectedSessionId: "sess-old",
        selectedProfile: "work",
        layout: {
          sidebarWidth: 290,
          sidebarCollapsed: false,
          chatDrawerOpen: true,
        },
        defaultSplitOpen: false,
        defaultSplitRatio: 0.56,
        sessions: {
          "sess-old": {
            primaryTab: "files",
            secondaryTab: "terminal",
            splitOpen: false,
            splitRatio: 0.56,
            previewFilePath: "desktop/src/App.tsx",
            localhostUrl: null,
            updatedAt: 5000,
          },
        },
      })
    );

    const loaded = loadWorkspaceState();
    expect(loaded.layout.chatDrawerWide).toBe(false);
    const view = getSessionViewState("sess-old");
    expect(view).toMatchObject({
      primaryTab: "files",
      previewFilePath: "desktop/src/App.tsx",
      lastVisitedAt: 0,
      lastLeftAt: 0,
      fileScrollTop: 0,
      fileTreeScrollTop: 0,
      fileFilter: "",
      fileShowTree: null,
      diffFilePath: null,
      diffRepoName: null,
      diffScrollTop: 0,
      diffShowFileList: null,
      diffComments: [],
      diffComposerDraft: null,
      previewViewportMode: "desktop",
      previewUrlDraft: null,
      chatScroll: { atBottom: true, offsetFromBottom: 0 },
      chatSearchOpen: false,
      chatSearchQuery: "",
      hasChatDraft: false,
      chatDraft: "",
      terminalScrollByKind: {},
      peerChatSelectedPeerId: null,
      peerChatTarget: null,
      peerChatKind: "message",
      peerChatDraft: "",
      peerChatScroll: { atBottom: true, offsetFromBottom: 0 },
      lastSummary: "Files · App.tsx",
      summaryKind: "files",
    });

    // Global layout supports chatDrawerWide persistence
    patchGlobalLayout({ chatDrawerWide: true });
    expect(getGlobalLayoutState().chatDrawerWide).toBe(true);
    resetWorkspaceStateCacheForTests();
    expect(loadWorkspaceState().layout.chatDrawerWide).toBe(true);
  });

  it("debounces scroll/draft local writes (350ms) and Rust disk mirror writes (1200ms) and supports immediate flush", () => {
    vi.useFakeTimers();
    const diskSaver = vi.fn().mockResolvedValue(undefined);
    registerWorkspaceDiskSaver(diskSaver);

    // High-frequency scroll update: RAM updates synchronously, storage/disk debounced
    const view = updateSessionViewState("sess-scroll", { fileScrollTop: 420 });
    expect(view.fileScrollTop).toBe(420);
    expect(getSessionViewState("sess-scroll").fileScrollTop).toBe(420);
    expect(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)).toBeNull();
    expect(diskSaver).not.toHaveBeenCalled();

    // Advance 349ms: still not written
    vi.advanceTimersByTime(LOCAL_STORAGE_DEBOUNCE_MS - 1);
    expect(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)).toBeNull();
    expect(diskSaver).not.toHaveBeenCalled();

    // Advance 1ms (350ms total): localStorage flushed, disk still debounced
    vi.advanceTimersByTime(1);
    expect(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)).not.toBeNull();
    expect(
      JSON.parse(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)!).sessions["sess-scroll"]
        .fileScrollTop
    ).toBe(420);
    expect(diskSaver).not.toHaveBeenCalled();

    // Advance remaining disk debounce: disk mirror fires once
    vi.advanceTimersByTime(DISK_MIRROR_DEBOUNCE_MS - LOCAL_STORAGE_DEBOUNCE_MS);
    expect(diskSaver).toHaveBeenCalledTimes(1);

    // Structural tab change flushes localStorage synchronously, debounces disk
    updateSessionViewState("sess-scroll", {
      primaryTab: "files",
      previewFilePath: "src/main.rs",
    });
    expect(
      JSON.parse(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)!).sessions["sess-scroll"]
        .previewFilePath
    ).toBe("src/main.rs");
    expect(diskSaver).toHaveBeenCalledTimes(1);

    // Explicit debounced draft + manual flushWorkspaceState flushes both immediately
    updateSessionViewState(
      "sess-scroll",
      { chatDraft: "Draft message" },
      { immediate: false }
    );
    expect(
      JSON.parse(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)!).sessions["sess-scroll"]
        .chatDraft
    ).toBe("");

    flushWorkspaceState({ includeDisk: true });
    expect(
      JSON.parse(storage.getItem(WORKSPACE_STATE_STORAGE_KEY)!).sessions["sess-scroll"]
        .chatDraft
    ).toBe("Draft message");
    expect(diskSaver).toHaveBeenCalledTimes(2);
  });

  it("stamps lastLeftAt & lastVisitedAt on markSessionTransition and flushes immediately on markSessionLeft", () => {
    vi.useFakeTimers();
    const diskSaver = vi.fn().mockResolvedValue(undefined);
    registerWorkspaceDiskSaver(diskSaver);

    // Initial selection (null -> sess-a) stamps lastVisitedAt without false lastLeftAt
    markSessionTransition(null, "sess-a", 1_000_000);
    expect(getSessionViewState("sess-a").lastVisitedAt).toBe(1_000_000);
    expect(getSessionViewState("sess-a").lastLeftAt).toBe(0);

    // Re-selecting same session does NOT stamp lastLeftAt
    markSessionTransition("sess-a", "sess-a", 1_005_000);
    expect(getSessionViewState("sess-a").lastLeftAt).toBe(0);

    // Switching sess-a -> sess-b stamps lastLeftAt on sess-a and lastVisitedAt on sess-b
    markSessionTransition("sess-a", "sess-b", 1_060_000);
    expect(getSessionViewState("sess-a").lastLeftAt).toBe(1_060_000);
    expect(getSessionViewState("sess-b").lastVisitedAt).toBe(1_060_000);
    expect(getSessionViewState("sess-b").lastLeftAt).toBe(0);
    expect(loadWorkspaceState().selectedSessionId).toBe("sess-b");
    expect(diskSaver).not.toHaveBeenCalled();

    // markSessionLeft flushes BOTH localStorage and disk mirror immediately
    markSessionLeft("sess-b", 1_120_000);
    expect(getSessionViewState("sess-b").lastLeftAt).toBe(1_120_000);
    expect(diskSaver).toHaveBeenCalledTimes(1);
    const savedOnDisk = JSON.parse(diskSaver.mock.calls[0]![0] as string);
    expect(savedOnDisk.sessions["sess-b"].lastLeftAt).toBe(1_120_000);
  });

  it("derives crisp resume summaries, relative left-age strings, and rich tooltips", () => {
    expect(
      deriveSessionResumeSummary({
        primaryTab: "files",
        secondaryTab: "terminal",
        splitOpen: false,
        previewFilePath: "desktop/src/App.tsx",
        diffFilePath: null,
        localhostUrl: null,
      })
    ).toEqual({ summary: "Files · App.tsx", kind: "files" });

    expect(
      deriveSessionResumeSummary({
        primaryTab: "diff",
        secondaryTab: "terminal",
        splitOpen: false,
        previewFilePath: null,
        diffFilePath: "src/chat.rs",
        localhostUrl: null,
      })
    ).toEqual({ summary: "Diff · chat.rs", kind: "diff" });

    expect(
      deriveSessionResumeSummary({
        primaryTab: "preview",
        secondaryTab: "terminal",
        splitOpen: false,
        previewFilePath: null,
        diffFilePath: null,
        localhostUrl: "http://localhost:5173/settings",
      })
    ).toEqual({ summary: "Preview · :5173", kind: "preview" });

    expect(
      deriveSessionResumeSummary({
        primaryTab: "agent",
        secondaryTab: "terminal",
        splitOpen: false,
        previewFilePath: null,
        diffFilePath: null,
        localhostUrl: null,
      })
    ).toEqual({ summary: "Raw PTY", kind: "agent" });

    expect(
      deriveSessionResumeSummary({
        primaryTab: "chat",
        secondaryTab: "terminal",
        splitOpen: true,
        previewFilePath: null,
        diffFilePath: null,
        localhostUrl: null,
      })
    ).toEqual({ summary: "Chat + Shell", kind: "terminal" });

    expect(
      deriveSessionResumeSummary({
        primaryTab: "chat",
        secondaryTab: "files",
        splitOpen: true,
        previewFilePath: "src/lib/workspaceState.ts",
        diffFilePath: null,
        localhostUrl: null,
      })
    ).toEqual({ summary: "Files · workspaceState.ts", kind: "files" });

    const now = 1_750_000_000_000;
    expect(formatRelativeLeftAge(0, now)).toBe("");
    expect(formatRelativeLeftAge(now - 10_000, now)).toBe("Left just now");
    expect(formatRelativeLeftAge(now - 5 * 60_000, now)).toBe("Left 5m");
    expect(formatRelativeLeftAge(now - 3 * 3_600_000, now)).toBe("Left 3h");
    expect(formatRelativeLeftAge(now - 4 * 86_400_000, now)).toBe("Left 4d");
    expect(formatRelativeLeftAge(now - 45 * 86_400_000, now)).toMatch(/^Left /);

    const tooltip = formatSessionBookmarkTooltip({
      sessionId: "s1",
      lastLeftAt: now - 300_000,
      lastVisitedAt: now - 600_000,
      lastSummary: "Files · App.tsx",
      summaryKind: "files",
      hasDraft: true,
      diffCommentCount: 2,
      primaryTab: "chat",
      secondaryTab: "files",
      splitOpen: true,
      previewFilePath: "desktop/src/App.tsx",
      diffFilePath: null,
      localhostUrl: null,
    });
    expect(tooltip).toContain("Last left ");
    expect(tooltip).toContain("Split · Files · App.tsx");
    expect(tooltip).toContain("desktop/src/App.tsx");
    expect(tooltip).toContain("2 unsent review notes");
    expect(tooltip).toContain("Unsent draft");
  });

  it("isolates subscribeSessionBookmark notifications and suppresses noisy scroll & typing ticks", () => {
    updateSessionViewState("s1", { primaryTab: "files", previewFilePath: "src/a.ts" });
    updateSessionViewState("s2", { primaryTab: "diff", diffFilePath: "src/b.rs" });

    const s1Listener = vi.fn();
    const s2Listener = vi.fn();
    const unsub1 = subscribeSessionBookmark("s1", s1Listener);
    const unsub2 = subscribeSessionBookmark("s2", s2Listener);

    const initialSnap = getSessionBookmarkSnapshot("s1");
    expect(initialSnap?.lastSummary).toBe("Files · a.ts");

    // Noisy scroll / filter / terminal scroll updates emit ZERO notifications
    updateSessionViewState("s1", { fileScrollTop: 120 });
    updateSessionViewState("s1", { fileScrollTop: 340, fileTreeScrollTop: 88 });
    updateSessionViewState("s1", { fileFilter: "workspace" });
    updateSessionViewState("s1", {
      chatScroll: { atBottom: false, offsetFromBottom: 240 },
    });
    updateSessionViewState("s1", {
      terminalScrollByKind: { agent: { atBottom: false, offsetFromBottom: 42 } },
    });
    expect(s1Listener).not.toHaveBeenCalled();
    expect(s2Listener).not.toHaveBeenCalled();
    expect(getSessionBookmarkSnapshot("s1")).toBe(initialSnap);

    // First draft character flips hasDraft: false -> true (1 notification to s1 ONLY)
    updateSessionViewState("s1", { chatDraft: "H" });
    expect(s1Listener).toHaveBeenCalledTimes(1);
    expect(s2Listener).not.toHaveBeenCalled();
    expect(getSessionBookmarkSnapshot("s1")?.hasDraft).toBe(true);

    // Subsequent typing keeps hasDraft: true -> 0 additional notifications!
    updateSessionViewState("s1", { chatDraft: "Hello world, editing prompt" });
    expect(s1Listener).toHaveBeenCalledTimes(1);

    // Clearing draft flips hasDraft: true -> false -> 1 notification
    updateSessionViewState("s1", { chatDraft: "" });
    expect(s1Listener).toHaveBeenCalledTimes(2);
    expect(getSessionBookmarkSnapshot("s1")?.hasDraft).toBe(false);

    // Switching away stamps lastLeftAt -> notifies s1, never touches s2 unless s2 changed
    markSessionTransition("s1", "s3", 2_000_000);
    expect(s1Listener).toHaveBeenCalledTimes(3);
    expect(s2Listener).not.toHaveBeenCalled();

    unsub1();
    unsub2();
  });

  it("reconciles local state with disk mirror newest-wins and hydrates fresh localStorage cleanly", () => {
    // 1. Fresh empty localStorage hydrates completely from disk mirror
    const diskState = {
      version: 1,
      chatDefaultMigrated: true,
      selectedSessionId: "sess-disk",
      selectedProfile: "work",
      layout: {
        sidebarWidth: 310,
        sidebarCollapsed: false,
        chatDrawerOpen: true,
        chatDrawerWide: true,
      },
      defaultSplitOpen: true,
      defaultSplitRatio: 0.6,
      sessions: {
        "sess-disk": {
          primaryTab: "diff",
          secondaryTab: "files",
          splitOpen: false,
          splitRatio: 0.6,
          previewFilePath: null,
          diffFilePath: "src/bridge.rs",
          localhostUrl: null,
          lastLeftAt: 5000,
          lastVisitedAt: 4000,
          updatedAt: 5000,
        },
      },
    };

    const hydrated = reconcileWorkspaceStateWithDisk(JSON.stringify(diskState));
    expect(hydrated.selectedSessionId).toBe("sess-disk");
    expect(hydrated.selectedProfile).toBe("work");
    expect(hydrated.layout.sidebarWidth).toBe(310);
    expect(hydrated.layout.chatDrawerWide).toBe(true);
    expect(getSessionViewState("sess-disk").diffFilePath).toBe("src/bridge.rs");
    expect(getSessionViewState("sess-disk").lastLeftAt).toBe(5000);

    // 2. Conflict merge: newer per-session state wins while preserving monotonic timestamps
    updateSessionViewState(
      "sess-local-newer",
      { primaryTab: "files", previewFilePath: "local.ts" },
      { nowMs: 9000 }
    );
    updateSessionViewState(
      "sess-disk-newer",
      { primaryTab: "files", previewFilePath: "old.ts" },
      { nowMs: 2000 }
    );

    const diskMergePayload = JSON.stringify({
      version: 1,
      chatDefaultMigrated: true,
      selectedSessionId: "sess-disk-newer",
      selectedProfile: "other",
      layout: { sidebarWidth: 250, sidebarCollapsed: true, chatDrawerOpen: false },
      defaultSplitOpen: false,
      defaultSplitRatio: 0.5,
      sessions: {
        "sess-local-newer": {
          primaryTab: "files",
          previewFilePath: "stale.ts",
          lastLeftAt: 7777,
          updatedAt: 4000,
        },
        "sess-disk-newer": {
          primaryTab: "preview",
          localhostUrl: "http://localhost:8080",
          lastLeftAt: 8500,
          updatedAt: 8500,
        },
        "sess-disk-only": {
          primaryTab: "lazygit",
          lastLeftAt: 3000,
          updatedAt: 3000,
        },
      },
    });

    const merged = reconcileWorkspaceStateWithDisk(diskMergePayload);
    expect(merged.sessions["sess-local-newer"]?.previewFilePath).toBe("local.ts");
    // Preserves non-zero lastLeftAt from disk even when local won on updatedAt
    expect(merged.sessions["sess-local-newer"]?.lastLeftAt).toBe(7777);
    expect(merged.sessions["sess-disk-newer"]?.primaryTab).toBe("preview");
    expect(merged.sessions["sess-disk-newer"]?.localhostUrl).toBe(
      "http://localhost:8080"
    );
    expect(merged.sessions["sess-disk-only"]?.primaryTab).toBe("lazygit");

    // 3. Corrupt or >1 MiB disk JSON is ignored safely
    const beforeCorrupt = loadWorkspaceState();
    expect(reconcileWorkspaceStateWithDisk("{broken")).toEqual(beforeCorrupt);
    const oversized = "x".repeat(MAX_DISK_RESUME_STATE_BYTES + 16);
    expect(reconcileWorkspaceStateWithDisk(oversized)).toEqual(beforeCorrupt);
  });

  it("prunes permanently vanished sessions while protecting active/selected sessions and ignoring empty sets", () => {
    persistSelectedSessionId("sess-selected");
    updateSessionViewState("sess-live", { primaryTab: "diff" });
    updateSessionViewState("sess-selected", { primaryTab: "files" });
    updateSessionViewState("sess-active", { primaryTab: "preview" });
    updateSessionViewState("sess-vanished", { primaryTab: "terminal" });

    // Empty live set is a safe no-op (transient daemon outage protection)
    const afterEmpty = pruneStaleSessionViews(new Set(), "sess-active");
    expect(Object.keys(afterEmpty.sessions)).toHaveLength(4);

    // Non-empty live set prunes only sess-vanished
    const afterPrune = pruneStaleSessionViews(new Set(["sess-live"]), "sess-active");
    expect(afterPrune.sessions["sess-live"]).toBeDefined();
    expect(afterPrune.sessions["sess-selected"]).toBeDefined();
    expect(afterPrune.sessions["sess-active"]).toBeDefined();
    expect(afterPrune.sessions["sess-vanished"]).toBeUndefined();
  });

  it("sanitizes and bounds diffComments, drafts, composer drafts, and merges terminalScrollByKind per pane", () => {
    const hugeComments = Array.from({ length: MAX_DIFF_COMMENTS + 12 }, (_, i) => ({
      id: `c-${i}`,
      filePath: "src/app.ts",
      line: i + 1,
      side: (i % 2 === 0 ? "new" : "old") as "new" | "old",
      codeSnippet: "const x = 1;",
      body: "a".repeat(MAX_DIFF_COMMENT_BODY_CHARS + 50),
    }));

    const view = updateSessionViewState("sess-bounds", {
      diffComments: hugeComments,
      diffComposerDraft: {
        lineKey: "src/app.ts:new:12",
        filePath: "src/app.ts",
        line: 12,
        side: "new",
        codeSnippet: "return ok;",
        text: "Check edge case",
      },
      chatDraft: `hello\0${"z".repeat(MAX_CHAT_DRAFT_CHARS + 100)}`,
      peerChatDraft: "p".repeat(MAX_PEER_CHAT_DRAFT_CHARS + 100),
      terminalScrollByKind: {
        agent: { atBottom: false, offsetFromBottom: 35 },
      },
    });

    expect(view.diffComments).toHaveLength(MAX_DIFF_COMMENTS);
    expect(view.diffComments[0]!.body.length).toBe(MAX_DIFF_COMMENT_BODY_CHARS);
    expect(view.diffComposerDraft?.text).toBe("Check edge case");
    expect(view.chatDraft.length).toBe(MAX_CHAT_DRAFT_CHARS);
    expect(view.chatDraft.includes("\0")).toBe(false);
    expect(view.hasChatDraft).toBe(true);
    expect(view.peerChatDraft.length).toBe(MAX_PEER_CHAT_DRAFT_CHARS);

    // Patching terminal scroll for `terminal` merges without wiping `agent`
    const mergedTerm = updateSessionViewState("sess-bounds", {
      terminalScrollByKind: {
        terminal: { atBottom: false, offsetFromBottom: 14 },
      },
    });
    expect(mergedTerm.terminalScrollByKind.agent).toEqual({
      atBottom: false,
      offsetFromBottom: 35,
    });
    expect(mergedTerm.terminalScrollByKind.terminal).toEqual({
      atBottom: false,
      offsetFromBottom: 14,
    });

    // Empty composer draft normalizes to null
    const clearedComposer = updateSessionViewState("sess-bounds", {
      diffComposerDraft: {
        lineKey: "src/app.ts:new:12",
        filePath: "src/app.ts",
        line: 12,
        side: "new",
        codeSnippet: "return ok;",
        text: "",
      },
    });
    expect(clearedComposer.diffComposerDraft).toBeNull();
  });

  it("renders leaf SessionResumeLine with summary, notes, draft, relative left age, and ignores noisy scroll ticks", () => {
    const now = Date.now();
    updateSessionViewState("sess-card", {
      primaryTab: "chat",
      secondaryTab: "files",
      splitOpen: true,
      previewFilePath: "desktop/src/App.tsx",
      chatDraft: "Continue refactoring",
      diffComments: [
        {
          id: "n1",
          filePath: "desktop/src/App.tsx",
          line: 42,
          side: "new",
          codeSnippet: "const x = 1;",
          body: "Rename variable",
        },
        {
          id: "n2",
          filePath: "desktop/src/App.tsx",
          line: 88,
          side: "old",
          codeSnippet: "const y = 2;",
          body: "Keep fallback",
        },
      ],
    });
    markSessionTransition("sess-card", "sess-other", now - 5 * 60_000);

    const { getByTestId, queryByTestId, rerender } = render(
      React.createElement(SessionResumeLine, {
        sessionId: "sess-card",
        selected: false,
      })
    );

    const row = getByTestId("session-resume-sess-card");
    expect(row.textContent).toContain("Files · App.tsx");
    expect(getByTestId("session-resume-notes-sess-card").textContent).toBe("2 notes");
    expect(getByTestId("session-resume-draft-sess-card").textContent).toBe("draft");
    expect(row.textContent).toMatch(/Left \d+m/);
    expect(row.getAttribute("title")).toContain("desktop/src/App.tsx");

    // Noisy scroll update does not break or alter the rendered row
    act(() => {
      updateSessionViewState("sess-card", { fileScrollTop: 1280 });
    });
    expect(getByTestId("session-resume-sess-card").textContent).toContain(
      "Files · App.tsx"
    );

    // Selected card hides Line 3 to avoid clutter on the active session
    rerender(
      React.createElement(SessionResumeLine, {
        sessionId: "sess-card",
        selected: true,
      })
    );
    expect(queryByTestId("session-resume-sess-card")).toBeNull();
  });

  it("wires useGatoStore disk mirror reconciliation, session transitions, unload flush, and stale pruning", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    try {
      const makeSession = (id: string, title: string): GatoSession => ({
        id,
        title,
        project_path: `/Users/dev/${title}`,
        artifact_dir: "",
        group_path: "",
        tool: "claude",
        status: "Idle",
        dormant: false,
        yolo_mode: false,
        created_at: "2026-11-29T10:00:00Z",
        last_accessed_at: "2026-11-29T10:05:00Z",
        idle_entered_at: null,
        last_error: null,
        branch: "main",
        main_repo_path: null,
        base_branch: null,
        base_branch_override: null,
        is_sandboxed: false,
        ssh_host: null,
        ssh_remote_tmux: false,
        scratch: false,
        favorited: false,
        color: null,
        urgent: false,
        pinned_at: null,
        archived_at: null,
        snoozed_until: null,
        trashed_at: null,
        unread: false,
        has_managed_worktree: false,
        has_cleanable_worktree: false,
        tie_workdir_to_name: false,
        default_name: false,
        has_terminal: false,
        profile: "work",
        cleanup_defaults: {
          delete_worktree: false,
          delete_branch: false,
          delete_sandbox: false,
          delete_to_trash: true,
        },
        remote_owner: null,
        remote_owner_key: null,
        view: "terminal",
        acp_capable: false,
        acp_can_fork: false,
        acp_session_id: null,
        acp_agent: null,
        claude_fullscreen: false,
        workspace_repos: [],
        warnings: [],
        plan_summary: null,
        chat_unread: 0,
        chat_active: false,
        swarm_active: false,
      });

      const sessA = makeSession("sess-a", "alpha");
      const sessB = makeSession("sess-b", "beta");

      const diskResumeJson = JSON.stringify({
        version: 1,
        chatDefaultMigrated: true,
        selectedSessionId: "sess-a",
        selectedProfile: "work",
        layout: {
          sidebarWidth: 300,
          sidebarCollapsed: false,
          chatDrawerOpen: false,
          chatDrawerWide: true,
        },
        defaultSplitOpen: false,
        defaultSplitRatio: 0.56,
        sessions: {
          "sess-a": {
            primaryTab: "files",
            previewFilePath: "src/alpha.ts",
            lastLeftAt: 10_000,
            updatedAt: 10_000,
          },
          "sess-gone": {
            primaryTab: "diff",
            diffFilePath: "src/deleted.rs",
            lastLeftAt: 9_000,
            updatedAt: 9_000,
          },
        },
      });

      const bootPayload: AppBootstrapInfo = {
        app_dir: "/Users/dev/.gato",
        platform: "macos",
        daemon_url: null,
        daemon_running: true,
        daemon_error: null,
        gato_binary: "/Users/dev/.local/bin/gato",
        default_profile: "work",
        tmux_socket: null,
        mux_backend: "native",
        mux_socket: "/Users/dev/.gato/mux.sock",
        mux_vt_engine: "vt100",
        mux_daemon_running: true,
        tmux_available: true,
        active_theme: DEFAULT_THEME,
        available_themes: [],
        config: {
          default_profile: "work",
          theme_name: "kanagawa-wave",
          theme_overrides: {},
          tmux_socket_name: null,
          unread_indicator: true,
          favorites_first: true,
          delete_to_trash: true,
          yolo_mode_default: false,
          snooze_duration_minutes: 30,
          row_tag: "branch",
          idle_decay_minutes: 0,
          archived_section_collapsed: true,
          inactive_section_collapsed: true,
          recent_ssh_hosts: [],
        },
        remote_ssh_tools: ["claude"],
        initial_sessions: [sessA, sessB],
        initial_workspace_ordering: [],
        initial_profiles: [{ name: "work", is_default: true, description: null }],
        initial_resume_state: diskResumeJson,
      };

      vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(bootPayload);
      vi.spyOn(gatoIpc, "listSessions").mockResolvedValue({
        sessions: [sessA, sessB],
        workspace_ordering: [],
      });
      vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([
        { name: "work", is_default: true, description: null },
      ]);
      vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
      vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
      vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
      vi.spyOn(gatoIpc, "getGitQuickStatus").mockResolvedValue({
        is_git_repo: false,
        branch: null,
        base_branch: null,
        dirty_count: 0,
        insertions: 0,
        deletions: 0,
        ahead: 0,
        behind: 0,
        merged_into_base: false,
        pr: null,
      });
      const saveDiskSpy = vi
        .spyOn(gatoIpc, "saveDesktopResumeState")
        .mockResolvedValue(undefined);

      const { result } = renderHook(() => useGatoStore());

      await waitFor(() => {
        expect(result.current.loading).toBe(false);
        expect(result.current.selectedSessionId).toBe("sess-a");
        expect(result.current.selectedProfile).toBe("work");
      });

      // Live listSessions pruned vanished `sess-gone`, kept `sess-a`
      await waitFor(() => {
        expect(loadWorkspaceState().sessions["sess-gone"]).toBeUndefined();
      });
      expect(getSessionViewState("sess-a").previewFilePath).toBe("src/alpha.ts");
      expect(getSessionViewState("sess-a").lastVisitedAt).toBeGreaterThan(0);

      // Switching sess-a -> sess-b stamps lastLeftAt on sess-a & lastVisitedAt on sess-b
      const prevLeftA = getSessionViewState("sess-a").lastLeftAt;
      act(() => {
        result.current.selectSession("sess-b");
      });
      expect(result.current.selectedSessionId).toBe("sess-b");
      expect(getSessionViewState("sess-a").lastLeftAt).toBeGreaterThan(prevLeftA);
      expect(getSessionViewState("sess-b").lastVisitedAt).toBeGreaterThan(0);

      // Firing pagehide stamps lastLeftAt on active sess-b and flushes Rust disk mirror immediately
      act(() => {
        window.dispatchEvent(new Event("pagehide"));
      });
      expect(getSessionViewState("sess-b").lastLeftAt).toBeGreaterThan(0);
      expect(saveDiskSpy).toHaveBeenCalled();
      const persistedPayload = JSON.parse(
        saveDiskSpy.mock.calls[saveDiskSpy.mock.calls.length - 1]![0] as string
      );
      expect(persistedPayload.selectedSessionId).toBe("sess-b");
      expect(persistedPayload.sessions["sess-b"].lastLeftAt).toBeGreaterThan(0);
    } finally {
      vi.restoreAllMocks();
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });
});
