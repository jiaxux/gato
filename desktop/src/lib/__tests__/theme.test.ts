import { describe, expect, it, beforeEach } from "vitest";
import {
  applyPlatformToDocument,
  applyThemeToDocument,
  DEFAULT_THEME,
  detectInitialPlatform,
  hexToRgb,
} from "../theme";

describe("theme & platform glass material tokens", () => {
  beforeEach(() => {
    document.documentElement.removeAttribute("data-platform");
    document.documentElement.removeAttribute("data-theme-appearance");
    document.documentElement.removeAttribute("data-theme-name");
  });

  it("syncs normalized data-platform attribute onto documentElement", () => {
    applyPlatformToDocument("linux");
    expect(document.documentElement.getAttribute("data-platform")).toBe("linux");

    applyPlatformToDocument("MacOS");
    expect(document.documentElement.getAttribute("data-platform")).toBe("macos");

    applyPlatformToDocument("");
    expect(document.documentElement.getAttribute("data-platform")).toBe("linux");
  });

  it("detects initial platform synchronously from navigator.platform", () => {
    const originalPlatform = navigator.platform;
    try {
      Object.defineProperty(navigator, "platform", {
        value: "Linux x86_64",
        configurable: true,
      });
      expect(detectInitialPlatform()).toBe("linux");

      Object.defineProperty(navigator, "platform", {
        value: "MacIntel",
        configurable: true,
      });
      expect(detectInitialPlatform()).toBe("macos");
    } finally {
      Object.defineProperty(navigator, "platform", {
        value: originalPlatform,
        configurable: true,
      });
    }
  });

  it("derives elevated dark and subtly shaded light --gato-sidebar tokens", () => {
    applyThemeToDocument(DEFAULT_THEME);
    const darkBg = hexToRgb(
      document.documentElement.style.getPropertyValue("--gato-bg")
    )!;
    const darkSidebar = hexToRgb(
      document.documentElement.style.getPropertyValue("--gato-sidebar")
    )!;
    expect(
      document.documentElement.style.getPropertyValue("--gato-sidebar-rgb")
    ).toBe(`${darkSidebar.r} ${darkSidebar.g} ${darkSidebar.b}`);
    // Dark sidebar is slightly lifted above background to match macOS Sidebar vibrancy
    expect(darkSidebar.r).toBeGreaterThan(darkBg.r);

    applyThemeToDocument({
      ...DEFAULT_THEME,
      name: "alabaster",
      appearance: "light",
      background: "#f7f7fa",
    });
    const lightBg = hexToRgb(
      document.documentElement.style.getPropertyValue("--gato-bg")
    )!;
    const lightSidebar = hexToRgb(
      document.documentElement.style.getPropertyValue("--gato-sidebar")
    )!;
    expect(
      document.documentElement.style.getPropertyValue("--gato-sidebar-rgb")
    ).toBe(`${lightSidebar.r} ${lightSidebar.g} ${lightSidebar.b}`);
    // Light sidebar is slightly shaded below background to match macOS light Sidebar material
    expect(lightSidebar.r).toBeLessThan(lightBg.r);
  });
});
