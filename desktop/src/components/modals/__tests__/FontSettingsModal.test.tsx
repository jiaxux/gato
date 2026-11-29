// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

vi.mock("../../../lib/fonts", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../lib/fonts")>();
  return {
    ...actual,
    detectInstalledFonts: vi.fn(() => ["JetBrains Mono", "Inter"]),
  };
});

import { FontSettingsModal } from "../FontSettingsModal";
import {
  DEFAULT_DESKTOP_FONT_SETTINGS,
  DESKTOP_FONTS_STORAGE_KEY,
  setNativeFontBackendForTests,
  type InstalledFontInfo,
} from "../../../lib/fonts";
import {
  getDesktopFontSettings,
  reloadDesktopFontSettings,
  resetDesktopFontSettings,
} from "../../../hooks/useFontSettings";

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

describe("FontSettingsModal", () => {
  beforeEach(() => {
    installMemoryLocalStorage();
    document.documentElement.style.removeProperty("--font-sans");
    document.documentElement.style.removeProperty("--font-mono");
    reloadDesktopFontSettings();
    resetDesktopFontSettings();
  });

  afterEach(() => {
    setNativeFontBackendForTests(null);
    cleanup();
  });

  it("returns null when closed and renders dialog, presets, installed badges, and live preview when open", () => {
    const closed = render(<FontSettingsModal open={false} onClose={vi.fn()} />);
    expect(closed.queryByRole("dialog")).toBeNull();
    closed.unmount();

    const { getByRole, getByTestId, getByText } = render(
      <FontSettingsModal open={true} isMac={true} onClose={vi.fn()} />,
    );

    expect(getByRole("dialog", { name: /Fonts & Typography/i })).toBeTruthy();
    expect(getByTestId("font-preview-ui")).toBeTruthy();
    expect(getByTestId("font-preview-terminal")).toBeTruthy();
    expect(getByTestId("installed-badge-JetBrains Mono").textContent).toBe("Installed");
    expect(getByTestId("installed-badge-Inter").textContent).toBe("Installed");
    expect(getByText("13.5px")).toBeTruthy();
    expect(getByText("1.32")).toBeTruthy();
  });

  it("live-updates terminal font, size, line height, and UI font, persists, and resets defaults", () => {
    const { getByRole, getByLabelText, getByTestId } = render(
      <FontSettingsModal open={true} isMac={true} onClose={vi.fn()} />,
    );

    // Pick a terminal preset
    fireEvent.click(getByRole("button", { name: /FiraCode Nerd Font/i }));
    expect(getDesktopFontSettings().terminalFontFamily).toBe("FiraCode Nerd Font");
    expect(document.documentElement.style.getPropertyValue("--font-mono")).toContain(
      '"FiraCode Nerd Font"',
    );
    expect(getByTestId("font-preview-terminal").style.fontFamily).toContain(
      "FiraCode Nerd Font",
    );

    // Adjust size via stepper & slider
    fireEvent.click(getByRole("button", { name: "Increase terminal font size" }));
    expect(getDesktopFontSettings().terminalFontSize).toBe(14);
    expect(getByTestId("terminal-font-size-value").textContent).toBe("14px");

    const sizeSlider = getByLabelText("Terminal Size") as HTMLInputElement;
    fireEvent.change(sizeSlider, { target: { value: "16.5" } });
    expect(getDesktopFontSettings().terminalFontSize).toBe(16.5);
    expect(getByTestId("font-preview-terminal").style.fontSize).toBe("16.5px");

    // Adjust line height via slider
    const lhSlider = getByLabelText("Line Height") as HTMLInputElement;
    fireEvent.change(lhSlider, { target: { value: "1.52" } });
    expect(getDesktopFontSettings().terminalLineHeight).toBe(1.52);
    expect(getByTestId("terminal-line-height-value").textContent).toBe("1.52");

    // Pick a UI preset & type custom UI font with spaces
    fireEvent.click(getByRole("button", { name: /^Inter/i }));
    expect(getDesktopFontSettings().uiFontFamily).toBe("Inter");
    expect(document.documentElement.style.getPropertyValue("--font-sans")).toContain(
      '"Inter"',
    );

    const customTermInput = getByLabelText(
      "Custom terminal font family",
    ) as HTMLInputElement;
    fireEvent.change(customTermInput, { target: { value: "Berkeley Mono" } });
    expect(getDesktopFontSettings().terminalFontFamily).toBe("Berkeley Mono");

    const persisted = JSON.parse(
      window.localStorage.getItem(DESKTOP_FONTS_STORAGE_KEY) || "{}",
    );
    expect(persisted).toEqual({
      terminalFontFamily: "Berkeley Mono",
      terminalFontSize: 16.5,
      terminalLineHeight: 1.52,
      uiFontFamily: "Inter",
    });

    // Reset defaults
    const resetBtn = getByRole("button", { name: /Reset defaults/i }) as HTMLButtonElement;
    expect(resetBtn.disabled).toBe(false);
    fireEvent.click(resetBtn);
    expect(getDesktopFontSettings()).toEqual(DEFAULT_DESKTOP_FONT_SETTINGS);
    expect(resetBtn.disabled).toBe(true);
  });

  it("closes on Escape key and backdrop click", () => {
    const onClose = vi.fn();
    const { getByTestId } = render(
      <FontSettingsModal open={true} isMac={false} onClose={onClose} />,
    );

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.mouseDown(getByTestId("font-settings-backdrop"));
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("shows native OS user & system installed fonts, dynamic user chips, and autocomplete suggestions", async () => {
    const nativeFonts: InstalledFontInfo[] = [
      { family: "Cascadia Code", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Fira Sans", monospace: false, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Iosevka Nerd Font", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Iosevka Nerd Font Mono", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Iosevka Nerd Font Propo", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "JetBrains Mono", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Maple Mono", monospace: true, source: "user", needs_font_face: true, symbol_only: false },
      { family: "Menlo", monospace: true, source: "system", needs_font_face: false, symbol_only: false },
      { family: "Monaco", monospace: true, source: "system", needs_font_face: false, symbol_only: false },
      { family: "PT Mono", monospace: true, source: "system", needs_font_face: false, symbol_only: false },
      { family: "SF Mono", monospace: true, source: "system", needs_font_face: false, symbol_only: false },
      { family: "SF Pro Text", monospace: false, source: "system", needs_font_face: false, symbol_only: false },
      { family: "Symbols Nerd Font Mono", monospace: true, source: "user", needs_font_face: true, symbol_only: true },
    ];

    const loadFontFamilyFaces = vi.fn(async () => []);
    setNativeFontBackendForTests({
      listInstalledFonts: vi.fn(async () => nativeFonts),
      loadFontFamilyFaces,
      loadFontFaceBytes: vi.fn(async () => new ArrayBuffer(0)),
    });

    const { getByLabelText, getByTestId, queryByTestId } = render(
      <FontSettingsModal open={true} isMac={true} onClose={vi.fn()} />,
    );

    // Every installed user + system preset gets its Installed badge
    await waitFor(() => {
      expect(getByTestId("installed-badge-Maple Mono").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-Cascadia Code").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-SF Mono").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-Menlo").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-Monaco").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-SF Pro Text").textContent).toBe("Installed");
      // Dynamic user-installed coding font surfaced cleanly; symbol-only & Propo duplicates hidden
      expect(getByTestId("installed-badge-Iosevka Nerd Font Mono").textContent).toBe("Installed");
      expect(getByTestId("installed-badge-Fira Sans").textContent).toBe("Installed");
    });

    expect(queryByTestId("installed-badge-Symbols Nerd Font Mono")).toBeNull();
    expect(queryByTestId("installed-badge-Iosevka Nerd Font Propo")).toBeNull();

    // Focusing custom terminal input displays installed monospace suggestions (e.g. PT Mono)
    const input = getByLabelText("Custom terminal font family") as HTMLInputElement;
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "PT" } });

    const list = getByTestId("terminal-font-suggestions");
    expect(list.textContent).toContain("PT Mono");
    fireEvent.mouseDown(list.querySelector('[role="option"]')!);
    expect(getDesktopFontSettings().terminalFontFamily).toBe("PT Mono");

    // Picking a user-installed font triggers native FontFace loader
    fireEvent.click(getByTestId("installed-badge-Maple Mono").closest("button")!);
    await waitFor(() => {
      expect(loadFontFamilyFaces).toHaveBeenCalledWith("Maple Mono");
    });
  });
});
