// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  applyDesktopFontsToDocument,
  buildTerminalFontStack,
  buildUiFontStack,
  clampTerminalFontSize,
  clampTerminalLineHeight,
  DEFAULT_DESKTOP_FONT_SETTINGS,
  DEFAULT_TERMINAL_FONT_SIZE,
  DEFAULT_TERMINAL_LINE_HEIGHT,
  DEFAULT_UI_FONT_STACK,
  DESKTOP_FONTS_STORAGE_KEY,
  detectInstalledFonts,
  ensureFontFamilyLoaded,
  ensureFontsForSettings,
  fetchInstalledFonts,
  findInstalledFont,
  FONT_FACE_LOADED_EVENT,
  isFontFamilyFaceLoaded,
  LEGACY_TERMINAL_FONT_SIZE_KEY,
  loadDesktopFontSettings,
  normalizeDesktopFontSettings,
  parseCustomFontFamilies,
  sanitizeFontFamilyInput,
  saveDesktopFontSettings,
  setNativeFontBackendForTests,
  type InstalledFontInfo,
} from "../fonts";
import {
  getDesktopFontSettings,
  reloadDesktopFontSettings,
  resetDesktopFontSettings,
  subscribeDesktopFontSettings,
  updateDesktopFontSettings,
} from "../../hooks/useFontSettings";

function installMemoryLocalStorage(): Storage {
  const map = new Map<string, string>();
  const storage: Storage = {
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
  Object.defineProperty(window, "localStorage", {
    value: storage,
    configurable: true,
    writable: true,
  });
  return storage;
}

describe("desktop/src/lib/fonts", () => {
  beforeEach(() => {
    installMemoryLocalStorage();
    document.documentElement.style.removeProperty("--font-sans");
    document.documentElement.style.removeProperty("--font-mono");
    reloadDesktopFontSettings();
  });

  afterEach(() => {
    setNativeFontBackendForTests(null);
    vi.restoreAllMocks();
  });

  it("clamps terminal font size [10..24] in 0.5 steps and line height [1.0..1.8]", () => {
    expect(clampTerminalFontSize(6)).toBe(10);
    expect(clampTerminalFontSize(30)).toBe(24);
    expect(clampTerminalFontSize(14.3)).toBe(14.5);
    expect(clampTerminalFontSize(13.5)).toBe(13.5);
    expect(clampTerminalFontSize(Number.NaN)).toBe(DEFAULT_TERMINAL_FONT_SIZE);

    expect(clampTerminalLineHeight(0.5)).toBe(1);
    expect(clampTerminalLineHeight(2.4)).toBe(1.8);
    expect(clampTerminalLineHeight(1.364)).toBe(1.36);
    expect(clampTerminalLineHeight("bad")).toBe(DEFAULT_TERMINAL_LINE_HEIGHT);
  });

  it("sanitizes unsafe CSS characters while allowing comma-separated font lists", () => {
    expect(sanitizeFontFamilyInput('  "JetBrains Mono"; } body {  ')).toBe(
      "JetBrains Mono body",
    );
    expect(sanitizeFontFamilyInput("Maple Mono, Symbols Nerd Font Mono")).toBe(
      "Maple Mono, Symbols Nerd Font Mono",
    );
    expect(sanitizeFontFamilyInput(null)).toBe("");
  });

  it("builds safe CSS stacks for terminal (macOS & Linux) and UI fonts", () => {
    const macDefault = buildTerminalFontStack("", true);
    expect(macDefault.startsWith("ui-monospace,")).toBe(true);
    expect(macDefault).toContain('"Symbols Nerd Font Mono"');

    const macCustom = buildTerminalFontStack("Maple Mono", true);
    expect(macCustom.startsWith('"Maple Mono", ui-monospace,')).toBe(true);
    expect(macCustom).toContain('"Symbols Nerd Font Mono"');

    const linuxDefault = buildTerminalFontStack("", false);
    expect(linuxDefault.startsWith('"JetBrains Mono",')).toBe(true);

    expect(buildUiFontStack("")).toBe(DEFAULT_UI_FONT_STACK);
    expect(buildUiFontStack("Inter")).toBe(`"Inter", ${DEFAULT_UI_FONT_STACK}`);
    expect(buildUiFontStack("system-ui")).toBe(`system-ui, ${DEFAULT_UI_FONT_STACK}`);
  });

  it("persists to gato.desktop.fonts.v1 and handles corrupt JSON cleanly", () => {
    const saved = saveDesktopFontSettings({
      terminalFontFamily: "Fira Code",
      terminalFontSize: 16,
      terminalLineHeight: 1.44,
      uiFontFamily: "Inter",
    });
    expect(saved).toEqual({
      terminalFontFamily: "Fira Code",
      terminalFontSize: 16,
      terminalLineHeight: 1.44,
      uiFontFamily: "Inter",
    });
    expect(loadDesktopFontSettings()).toEqual(saved);

    window.localStorage.setItem(DESKTOP_FONTS_STORAGE_KEY, "{not valid json");
    expect(loadDesktopFontSettings()).toEqual(DEFAULT_DESKTOP_FONT_SETTINGS);
  });

  it("seamlessly migrates legacy gato-desktop:terminal-font-size once", () => {
    window.localStorage.setItem(LEGACY_TERMINAL_FONT_SIZE_KEY, "16.5");
    const migrated = loadDesktopFontSettings();
    expect(migrated).toEqual({
      ...DEFAULT_DESKTOP_FONT_SETTINGS,
      terminalFontSize: 16.5,
    });
    const persistedRaw = window.localStorage.getItem(DESKTOP_FONTS_STORAGE_KEY);
    expect(persistedRaw).not.toBeNull();
    expect(JSON.parse(persistedRaw!)).toEqual(migrated);
  });

  it("applies --font-sans and --font-mono to document.documentElement", () => {
    const settings = normalizeDesktopFontSettings({
      terminalFontFamily: "Iosevka",
      terminalFontSize: 15,
      terminalLineHeight: 1.4,
      uiFontFamily: "Plus Jakarta Sans",
    });
    applyDesktopFontsToDocument(settings, true);

    expect(document.documentElement.style.getPropertyValue("--font-sans")).toContain(
      '"Plus Jakarta Sans"',
    );
    expect(document.documentElement.style.getPropertyValue("--font-mono")).toContain(
      '"Iosevka"',
    );
  });

  it("detectInstalledFonts gracefully returns [] without Canvas 2D and detects width deltas when available", () => {
    const origCreate = document.createElement.bind(document);
    vi.spyOn(document, "createElement").mockImplementationOnce(((tagName: string) => {
      if (tagName.toLowerCase() === "canvas") {
        return { getContext: () => null } as unknown as HTMLCanvasElement;
      }
      return origCreate(tagName);
    }) as typeof document.createElement);
    expect(detectInstalledFonts(["JetBrains Mono", "NonExistentFont"])).toEqual([]);

    const fakeCtx = {
      font: "",
      measureText: () => ({
        width: fakeCtx.font.includes('"JetBrains Mono"') ? 312 : 280,
      }),
    };
    vi.spyOn(document, "createElement").mockImplementation(((tagName: string) => {
      if (tagName.toLowerCase() === "canvas") {
        return { getContext: () => fakeCtx } as unknown as HTMLCanvasElement;
      }
      return origCreate(tagName);
    }) as typeof document.createElement);

    expect(
      detectInstalledFonts(["JetBrains Mono", "Missing Font", "system-ui"]),
    ).toEqual(["JetBrains Mono"]);
  });

  it("synchronizes shared useFontSettings store subscribers and CSS properties live", () => {
    const listenerA = vi.fn();
    const listenerB = vi.fn();
    const unsubA = subscribeDesktopFontSettings(listenerA);
    const unsubB = subscribeDesktopFontSettings(listenerB);

    updateDesktopFontSettings({
      terminalFontFamily: "Hack Nerd Font",
      terminalFontSize: 15,
      terminalLineHeight: 1.4,
      uiFontFamily: "Geist Sans",
    });

    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(listenerB).toHaveBeenCalledTimes(1);
    expect(getDesktopFontSettings().terminalFontFamily).toBe("Hack Nerd Font");
    expect(document.documentElement.style.getPropertyValue("--font-mono")).toContain(
      '"Hack Nerd Font"',
    );
    expect(document.documentElement.style.getPropertyValue("--font-sans")).toContain(
      '"Geist Sans"',
    );

    // Identical update is a no-op
    updateDesktopFontSettings({ terminalFontSize: 15 });
    expect(listenerA).toHaveBeenCalledTimes(1);

    resetDesktopFontSettings();
    expect(listenerA).toHaveBeenCalledTimes(2);
    expect(getDesktopFontSettings()).toEqual(DEFAULT_DESKTOP_FONT_SETTINGS);

    unsubA();
    unsubB();
  });

  it("parses custom font family lists and skips CSS generics", () => {
    expect(
      parseCustomFontFamilies("Maple Mono, ui-monospace, JetBrains Mono, maple mono"),
    ).toEqual(["Maple Mono", "JetBrains Mono"]);
    expect(parseCustomFontFamilies("system-ui, sans-serif")).toEqual([]);
  });

  it("fetches native installed fonts and loads WKWebView FontFace bytes only for user fonts", async () => {
    const catalog: InstalledFontInfo[] = [
      {
        family: "Menlo",
        monospace: true,
        source: "system",
        needs_font_face: false,
        symbol_only: false,
      },
      {
        family: "Maple Mono",
        monospace: true,
        source: "user",
        needs_font_face: true,
        symbol_only: false,
      },
    ];

    const listInstalledFonts = vi.fn(async () => catalog);
    const loadFontFamilyFaces = vi.fn(async (family: string) =>
      family === "Maple Mono"
        ? [
            {
              id: "face-normal",
              family: "Maple Mono",
              weight: "100 800",
              style: "normal",
              variable: true,
              size_bytes: 16,
            },
            {
              id: "face-italic",
              family: "Maple Mono",
              weight: "100 800",
              style: "italic",
              variable: true,
              size_bytes: 16,
            },
          ]
        : [],
    );
    const loadFontFaceBytes = vi.fn(async () => new Uint8Array([0, 1, 0, 0]).buffer);

    setNativeFontBackendForTests({
      listInstalledFonts,
      loadFontFamilyFaces,
      loadFontFaceBytes,
    });

    const addedFaces: Array<{ family: string; weight: string; style: string }> = [];
    const origFontFace = (globalThis as Record<string, unknown>).FontFace;
    class FakeFontFace {
      family: string;
      weight: string;
      style: string;
      constructor(
        family: string,
        _src: ArrayBuffer,
        desc: { weight?: string; style?: string } = {},
      ) {
        this.family = family;
        this.weight = desc.weight ?? "400";
        this.style = desc.style ?? "normal";
      }
      async load() {
        return this;
      }
    }
    (globalThis as Record<string, unknown>).FontFace = FakeFontFace;
    const origFonts = document.fonts;
    Object.defineProperty(document, "fonts", {
      value: {
        add: (face: FakeFontFace) =>
          addedFaces.push({
            family: face.family,
            weight: face.weight,
            style: face.style,
          }),
      },
      configurable: true,
    });

    const loadedEvents: string[] = [];
    const onLoaded = (ev: Event) => {
      loadedEvents.push((ev as CustomEvent<{ family: string }>).detail.family);
    };
    window.addEventListener(FONT_FACE_LOADED_EVENT, onLoaded);

    try {
      const fetched = await fetchInstalledFonts();
      expect(fetched).toHaveLength(2);
      expect(findInstalledFont(fetched, "maple mono")?.family).toBe("Maple Mono");

      // System font must NOT invoke face loading
      expect(await ensureFontFamilyLoaded("Menlo")).toBe(false);
      expect(loadFontFamilyFaces).not.toHaveBeenCalled();

      // User font loads both variable normal + italic faces and dispatches events
      expect(
        await ensureFontsForSettings({
          ...DEFAULT_DESKTOP_FONT_SETTINGS,
          terminalFontFamily: "maple mono",
        }),
      ).toBe(true);
      expect(loadFontFamilyFaces).toHaveBeenCalledWith("Maple Mono");
      expect(loadFontFaceBytes).toHaveBeenCalledTimes(2);
      expect(addedFaces).toEqual([
        { family: "Maple Mono", weight: "100 800", style: "normal" },
        { family: "Maple Mono", weight: "100 800", style: "italic" },
      ]);
      expect(isFontFamilyFaceLoaded("Maple Mono")).toBe(true);
      expect(loadedEvents.length).toBeGreaterThanOrEqual(1);

      // Second call is cached and makes zero additional IPC calls
      expect(await ensureFontFamilyLoaded("Maple Mono")).toBe(true);
      expect(loadFontFamilyFaces).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener(FONT_FACE_LOADED_EVENT, onLoaded);
      (globalThis as Record<string, unknown>).FontFace = origFontFace;
      Object.defineProperty(document, "fonts", {
        value: origFonts,
        configurable: true,
      });
    }
  });
});
