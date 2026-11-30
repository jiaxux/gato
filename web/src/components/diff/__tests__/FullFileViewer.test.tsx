// @vitest-environment jsdom
//
// FullFileViewer contract (#1810): the full-file fallback shown when an
// agent-cited file has no diff against the base. Verifies it
//   - highlights the file via the shared shiki highlighter for a known
//     language and injects the resulting markup,
//   - falls back to a plain <pre> with the raw content for an unknown
//     extension (highlighter never runs),
//   - drops stale highlighted markup when the rendered file changes, so a
//     switch can't keep painting the previous file's html.

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, waitFor } from "@testing-library/react";
import { FullFileViewer } from "../FullFileViewer";

const shikiMocks = vi.hoisted(() => ({
  codeToHtml: vi.fn((code: string) => `<pre class="shiki"><code>${code}</code></pre>`),
  ensureThemeLoaded: vi.fn().mockResolvedValue("github-dark"),
  loadLanguage: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../../../hooks/useShikiTheme", () => ({
  useShikiTheme: () => ({ theme: "github-dark", appearance: "dark" }),
}));

vi.mock("../../../lib/highlighter", () => ({
  ensureThemeLoaded: (...args: unknown[]) => shikiMocks.ensureThemeLoaded(...args),
  getHighlighter: vi.fn().mockResolvedValue({
    codeToHtml: (code: string, opts: unknown) => shikiMocks.codeToHtml(code, opts),
  }),
  langKeyForExt: (s: string) => s,
  loadLanguage: (...args: unknown[]) => shikiMocks.loadLanguage(...args),
}));

afterEach(() => {
  cleanup();
  shikiMocks.codeToHtml.mockClear();
  shikiMocks.ensureThemeLoaded.mockReset().mockResolvedValue("github-dark");
  shikiMocks.loadLanguage.mockClear();
});

describe("FullFileViewer", () => {
  it("highlights a known-language file and injects the markup", async () => {
    const { container } = render(<FullFileViewer content="export const a = 1;\n" filePath="src/a.ts" />);
    await waitFor(() => {
      expect(container.querySelector("pre.shiki")).toBeTruthy();
    });
    expect(container.textContent).toContain("export const a = 1;");
  });

  it("renders a plain pre for an unknown extension", async () => {
    const { container } = render(<FullFileViewer content="just text" filePath="notes.unknownext" />);
    // No grammar resolves, so the highlighter never produces markup.
    await waitFor(() => {
      expect(container.querySelector("pre")).toBeTruthy();
    });
    expect(container.querySelector("pre.shiki")).toBeNull();
    expect(container.textContent).toContain("just text");
  });

  it("drops stale highlighted markup when the file changes", async () => {
    const { container, rerender } = render(<FullFileViewer content="export const a = 1;\n" filePath="src/a.ts" />);
    await waitFor(() => {
      expect(container.querySelector("pre.shiki")).toBeTruthy();
    });
    // Switch to an unknown-language file: the retained markup must clear so the
    // viewer doesn't paint the previous file's contents.
    rerender(<FullFileViewer content="plain b" filePath="src/b.unknownext" />);
    expect(container.querySelector("pre.shiki")).toBeNull();
    expect(container.textContent).toContain("plain b");
  });

  it("skips Shiki and falls back to plain <pre> above the line or char cap", async () => {
    const tooManyLines = Array.from({ length: 505 }, (_, i) => `const x${i} = ${i};`).join("\n");
    const { container, rerender } = render(<FullFileViewer content={tooManyLines} filePath="src/big.ts" />);
    await new Promise((r) => setTimeout(r, 10));
    expect(shikiMocks.codeToHtml).not.toHaveBeenCalled();
    expect(container.querySelector("pre.shiki")).toBeNull();
    expect(container.querySelector("pre")?.textContent).toContain("const x0 = 0;");

    const tooManyChars = "a".repeat(50_001);
    rerender(<FullFileViewer content={tooManyChars} filePath="src/wide.ts" />);
    await new Promise((r) => setTimeout(r, 10));
    expect(shikiMocks.codeToHtml).not.toHaveBeenCalled();
    expect(container.querySelector("pre.shiki")).toBeNull();
  });

  it("clears stale HTML immediately on a same-length content change for the same filePath", async () => {
    const { container, rerender } = render(<FullFileViewer content="export const a = 1;" filePath="src/a.ts" />);
    await waitFor(() => {
      expect(container.querySelector("pre.shiki")).toBeTruthy();
    });

    // Hold the next highlight pass pending so we observe the immediate render state.
    let resolveNext: (v: string) => void = () => {};
    shikiMocks.ensureThemeLoaded.mockImplementationOnce(
      () =>
        new Promise<string>((r) => {
          resolveNext = r;
        }),
    );

    // Same filePath, EXACT same string length (19 chars), different content.
    rerender(<FullFileViewer content="export const b = 2;" filePath="src/a.ts" />);
    expect(container.querySelector("pre.shiki")).toBeNull();
    expect(container.querySelector("pre")?.textContent).toBe("export const b = 2;");

    await waitFor(() => {
      expect(shikiMocks.ensureThemeLoaded).toHaveBeenCalledTimes(2);
    });
    resolveNext("github-dark");
    await waitFor(() => {
      expect(container.querySelector("pre.shiki")?.textContent).toBe("export const b = 2;");
    });
  });
});
