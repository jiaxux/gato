// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest";
import {
  DEFAULT_TERMINAL_LINE_HEIGHT,
  DEFAULT_WEB_MONO_STACK,
  DEFAULT_WEB_SANS_STACK,
  applyWebFontsToDocument,
  buildMonoFontStack,
  buildUiFontStack,
  normalizeTerminalLineHeight,
  sanitizeFontFamilyName,
} from "../fontConfig";

afterEach(() => {
  const root = document.documentElement;
  root.style.removeProperty("--font-sans");
  root.style.removeProperty("--font-mono");
  root.style.removeProperty("--diffs-font-family");
  root.style.removeProperty("--diffs-header-font-family");
});

describe("fontConfig", () => {
  it("sanitizes unsafe CSS characters and trims whitespace", () => {
    expect(sanitizeFontFamilyName('  "JetBrains Mono"; } body {  ')).toBe("JetBrains Mono  body");
    expect(sanitizeFontFamilyName("Fira\nCode\r")).toBe("FiraCode");
    expect(sanitizeFontFamilyName(null)).toBe("");
    expect(sanitizeFontFamilyName(42)).toBe("");
    expect(sanitizeFontFamilyName("a".repeat(200)).length).toBe(120);
  });

  it("builds mono and UI font stacks with bundled fallbacks and unquoted generic keywords", () => {
    expect(buildMonoFontStack("")).toBe(DEFAULT_WEB_MONO_STACK);
    expect(buildMonoFontStack("JetBrains Mono")).toBe(`"JetBrains Mono", ${DEFAULT_WEB_MONO_STACK}`);
    expect(buildMonoFontStack("ui-monospace")).toBe(`ui-monospace, ${DEFAULT_WEB_MONO_STACK}`);

    expect(buildUiFontStack("")).toBe(DEFAULT_WEB_SANS_STACK);
    expect(buildUiFontStack("Inter")).toBe(`"Inter", ${DEFAULT_WEB_SANS_STACK}`);
    expect(buildUiFontStack("system-ui")).toBe(`system-ui, ${DEFAULT_WEB_SANS_STACK}`);
  });

  it("clamps and normalizes terminal line height values", () => {
    expect(normalizeTerminalLineHeight(undefined)).toBe(DEFAULT_TERMINAL_LINE_HEIGHT);
    expect(normalizeTerminalLineHeight(null)).toBe(DEFAULT_TERMINAL_LINE_HEIGHT);
    expect(normalizeTerminalLineHeight("")).toBe(DEFAULT_TERMINAL_LINE_HEIGHT);
    expect(normalizeTerminalLineHeight("bad")).toBe(DEFAULT_TERMINAL_LINE_HEIGHT);
    expect(normalizeTerminalLineHeight(0.5)).toBe(1.0);
    expect(normalizeTerminalLineHeight(2.5)).toBe(1.8);
    expect(normalizeTerminalLineHeight("1.35")).toBe(1.35);
    expect(normalizeTerminalLineHeight(1.3333)).toBe(1.33);
  });

  it("applies --font-sans, --font-mono, and Pierre diff variables live on documentElement", () => {
    applyWebFontsToDocument({ uiFontFamily: "Inter", terminalFontFamily: "JetBrains Mono" });
    const root = document.documentElement;
    expect(root.style.getPropertyValue("--font-sans")).toBe(`"Inter", ${DEFAULT_WEB_SANS_STACK}`);
    expect(root.style.getPropertyValue("--font-mono")).toBe(`"JetBrains Mono", ${DEFAULT_WEB_MONO_STACK}`);
    expect(root.style.getPropertyValue("--diffs-font-family")).toBe(`"JetBrains Mono", ${DEFAULT_WEB_MONO_STACK}`);
    expect(root.style.getPropertyValue("--diffs-header-font-family")).toBe(`"Inter", ${DEFAULT_WEB_SANS_STACK}`);

    applyWebFontsToDocument({ uiFontFamily: "", terminalFontFamily: "" });
    expect(root.style.getPropertyValue("--font-sans")).toBe(DEFAULT_WEB_SANS_STACK);
    expect(root.style.getPropertyValue("--font-mono")).toBe(DEFAULT_WEB_MONO_STACK);
  });
});
