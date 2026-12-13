// @vitest-environment jsdom

import { describe, expect, it } from "vitest";
import { applyThemeToDocument, DEFAULT_THEME } from "../../lib/theme";
import tauriConfRaw from "../../../src-tauri/tauri.conf.json?raw";
import cargoTomlRaw from "../../../src-tauri/Cargo.toml?raw";

const componentSources = import.meta.glob<string>(
  ["../**/*.{ts,tsx}", "!../**/__tests__/**"],
  { query: "?raw", import: "default", eager: true },
);

async function readTextRelative(relPath: string): Promise<string> {
  const fsMod = (await import(
    /* @vite-ignore */ ["node", "fs"].join(":")
  )) as { readFileSync: (url: URL, enc: string) => string };
  return fsMod.readFileSync(new URL(relPath, import.meta.url), "utf8");
}

describe("Zero GUI transparency & solid opaque surfaces invariant", () => {
  it("disables native window transparency and macOS vibrancy in Tauri config & Cargo.toml", () => {
    const tauriConf = JSON.parse(tauriConfRaw) as {
      app: { macOSPrivateApi?: boolean; windows: Array<{ transparent?: boolean }> };
    };
    expect(tauriConf.app.macOSPrivateApi).toBe(false);
    for (const win of tauriConf.app.windows) {
      expect(win.transparent).toBe(false);
    }

    expect(cargoTomlRaw).not.toContain("window-vibrancy");
    expect(cargoTomlRaw).not.toContain("macos-private-api");
  });

  it("removes all backdrop-filter and transparent root rules from index.css and components", async () => {
    const indexCssRaw = await readTextRelative("../../index.css");
    expect(indexCssRaw.length).toBeGreaterThan(1000);
    expect(indexCssRaw).not.toMatch(/backdrop-filter\s*:/i);
    expect(indexCssRaw).not.toMatch(
      /html,\s*body,\s*#root\s*\{[^}]*background:\s*transparent/i,
    );
    expect(indexCssRaw).toContain("--glass-sidebar-bg: var(--gato-sidebar-bg);");
    expect(indexCssRaw).toContain("--glass-stage-bg: var(--gato-bg);");
    expect(indexCssRaw).toContain("--glass-menu-bg: var(--gato-elevated);");

    const entries = Object.entries(componentSources);
    expect(entries.length).toBeGreaterThan(10);
    for (const [file, content] of entries) {
      const stripped = content
        .replace(/\/\*[\s\S]*?\*\//g, "")
        .replace(/\/\/[^\n]*/g, "");
      expect(stripped, `backdrop-blur found in ${file}`).not.toMatch(
        /backdrop-blur|backdropFilter|WebkitBackdropFilter/,
      );
      expect(stripped, `translucent bg-rgb surface found in ${file}`).not.toMatch(
        /bg-\[rgb\(var\(--gato-(bg|surface)-rgb\)\//,
      );
    }
  });

  it("applies solid opaque hex surface tokens for both dark and light themes", () => {
    const root = document.documentElement;
    applyThemeToDocument(DEFAULT_THEME);
    const opaqueVars = [
      "--gato-bg",
      "--gato-sidebar-bg",
      "--gato-surface",
      "--gato-elevated",
      "--gato-pill-bg",
      "--gato-input-bg",
      "--gato-kbd-bg",
      "--gato-hover",
      "--gato-active-bg",
      "--gato-border-subtle",
    ];
    for (const v of opaqueVars) {
      expect(root.style.getPropertyValue(v), `dark ${v}`).toMatch(
        /^#[0-9a-f]{6}$/i,
      );
    }

    applyThemeToDocument({
      ...DEFAULT_THEME,
      name: "light-test",
      appearance: "light",
      background: "#f5f5f7",
      border: "#cbd5e1",
      text: "#0f172a",
    });
    for (const v of opaqueVars) {
      expect(root.style.getPropertyValue(v), `light ${v}`).toMatch(
        /^#[0-9a-f]{6}$/i,
      );
    }
  });
});
