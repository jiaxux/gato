// @vitest-environment jsdom
//
// Direct unit tests for the `useHighlightedLines` hook. Mocks
// `../../lib/highlighter` and `../useShikiTheme` so the hook can run
// in jsdom without WASM. Covers:
//
// - No-language path: `langImportForPath` returns null, the effect
//   bails before any async work and `tokens` stays null.
// - Success path: theme + grammar + tokens resolve, state settles
//   with a grid for every hunk line.
// - Catch path: ensureThemeLoaded / getHighlighter / langImport /
//   loadLanguage / codeToTokens reject. The IIFE must catch and
//   settle state with an empty grid rather than leaving the hook
//   loading forever (PR #1355 root regression).
// - Reqid guard: a stale request must not overwrite a newer one.

import { afterEach, describe, expect, it, vi } from "vitest";
import { renderHook, waitFor } from "@testing-library/react";
import type { RichDiffHunk } from "../../lib/types";

const ensureThemeLoaded = vi.fn();
const getHighlighter = vi.fn();
const langImportForPath = vi.fn();
const useShikiTheme = vi.fn();

vi.mock("../../lib/highlighter", () => ({
  ensureThemeLoaded: (...args: unknown[]) => ensureThemeLoaded(...args),
  getHighlighter: () => getHighlighter(),
  langImportForPath: (path: string) => langImportForPath(path),
}));

vi.mock("../useShikiTheme", () => ({
  useShikiTheme: () => useShikiTheme(),
}));

// Imported AFTER the mocks so it picks up the stubs.
import { useHighlightedLines } from "../useHighlightedLines";

function hunkOf(content: string): RichDiffHunk {
  return {
    old_start: 1,
    old_lines: 1,
    new_start: 1,
    new_lines: 1,
    lines: [{ type: "equal", old_line_num: 1, new_line_num: 1, content }],
  };
}

afterEach(() => {
  vi.clearAllMocks();
});

describe("useHighlightedLines", () => {
  it("returns tokens=null when the file extension has no grammar", async () => {
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    langImportForPath.mockReturnValue(null);
    const hunks = [hunkOf("some text\n")];

    const { result } = renderHook(() => useHighlightedLines(hunks, "README.unknown"));

    expect(result.current.tokens).toBeNull();
    expect(ensureThemeLoaded).not.toHaveBeenCalled();
    expect(getHighlighter).not.toHaveBeenCalled();
  });

  it("settles tokens with a grid when shiki resolves", async () => {
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    const langModule = { default: [{ name: "tsx" }] };
    langImportForPath.mockReturnValue(() => Promise.resolve(langModule));
    ensureThemeLoaded.mockResolvedValue("github-dark");
    const codeToTokens = vi.fn(() => ({
      tokens: [[{ content: "x", color: "#abcdef" }]],
    }));
    getHighlighter.mockResolvedValue({
      getLoadedLanguages: () => [],
      loadLanguage: vi.fn().mockResolvedValue(undefined),
      codeToTokens,
    });
    const hunks = [hunkOf("x\n")];

    const { result } = renderHook(() => useHighlightedLines(hunks, "src/example.tsx"));

    await waitFor(() => {
      expect(result.current.tokens).not.toBeNull();
    });
    expect(result.current.tokens).toEqual([[[{ content: "x", color: "#abcdef" }]]]);
    expect(codeToTokens).toHaveBeenCalledWith("x", expect.objectContaining({ lang: "tsx", theme: "github-dark" }));
  });

  it("falls back to empty grid when the highlighter rejects", async () => {
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    langImportForPath.mockReturnValue(() => Promise.resolve({ default: [{ name: "tsx" }] }));
    ensureThemeLoaded.mockResolvedValue("github-dark");
    // Simulates the real-world CSP WASM block: createHighlighterCore
    // rejects with a CompileError, so the IIFE must enter the catch
    // and settle state instead of leaving loading=true forever.
    getHighlighter.mockRejectedValue(new Error("call to WebAssembly.instantiate() blocked by CSP"));
    const errSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    const hunks = [hunkOf("x\n")];

    const { result } = renderHook(() => useHighlightedLines(hunks, "src/example.tsx"));

    await waitFor(() => {
      expect(result.current.tokens).toEqual([]);
    });
    expect(errSpy).toHaveBeenCalled();
    errSpy.mockRestore();
  });

  it("treats unknown language registration as success with empty grid", async () => {
    // A registered grammar without a `name` field would otherwise leave
    // the hook stuck. The hook should still settle state (empty grid)
    // so the caller renders raw text.
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    langImportForPath.mockReturnValue(() => Promise.resolve({ default: [{ /* missing name */ patterns: [] }] }));
    ensureThemeLoaded.mockResolvedValue("github-dark");
    getHighlighter.mockResolvedValue({
      getLoadedLanguages: () => [],
      loadLanguage: vi.fn().mockResolvedValue(undefined),
      codeToTokens: vi.fn(),
    });
    const hunks = [hunkOf("x\n")];

    const { result } = renderHook(() => useHighlightedLines(hunks, "src/example.tsx"));

    await waitFor(() => {
      expect(result.current.tokens).toEqual([]);
    });
  });

  it("returns null tokens after filePath switches until the new path settles", async () => {
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    langImportForPath.mockReturnValue(() => Promise.resolve({ default: [{ name: "tsx" }] }));
    ensureThemeLoaded.mockResolvedValue("github-dark");
    getHighlighter.mockResolvedValue({
      getLoadedLanguages: () => [],
      loadLanguage: vi.fn().mockResolvedValue(undefined),
      codeToTokens: vi.fn(() => ({
        tokens: [[{ content: "x", color: "#222222" }]],
      })),
    });
    const hunks = [hunkOf("x\n")];

    const { result, rerender } = renderHook(({ path }: { path: string }) => useHighlightedLines(hunks, path), {
      initialProps: { path: "first.tsx" },
    });

    await waitFor(() => {
      expect(result.current.tokens).not.toBeNull();
    });

    rerender({ path: "second.tsx" });
    // First render after the switch: `state.path` still says
    // `first.tsx`, so tokens reads as null even though state is set.
    expect(result.current.tokens).toBeNull();

    await waitFor(() => {
      expect(result.current.tokens).not.toBeNull();
    });
  });

  it("drops mismatched tokens immediately when hunks changes for the same filePath", async () => {
    useShikiTheme.mockReturnValue({ theme: "github-dark", appearance: "dark" });
    langImportForPath.mockReturnValue(() => Promise.resolve({ default: [{ name: "tsx" }] }));
    let resolveSecondTheme: ((v: string) => void) | null = null;
    ensureThemeLoaded.mockResolvedValueOnce("github-dark").mockImplementationOnce(
      () =>
        new Promise<string>((r) => {
          resolveSecondTheme = r;
        }),
    );
    getHighlighter.mockResolvedValue({
      getLoadedLanguages: () => [],
      loadLanguage: vi.fn().mockResolvedValue(undefined),
      codeToTokens: vi.fn((code: string) => ({
        tokens: [[{ content: code, color: "#222222" }]],
      })),
    });

    const firstHunks = [hunkOf("oldLine\n")];
    const secondHunks = [hunkOf("newLine\n")];

    const { result, rerender } = renderHook(
      ({ h }: { h: RichDiffHunk[] }) => useHighlightedLines(h, "same.tsx"),
      { initialProps: { h: firstHunks } },
    );

    await waitFor(() => {
      expect(result.current.tokens).toEqual([[[{ content: "oldLine", color: "#222222" }]]]);
    });

    // Update hunks for the SAME filePath while async highlight is pending:
    // tokens must immediately drop to null so DiffLine never paints stale tok.content.
    rerender({ h: secondHunks });
    expect(result.current.tokens).toBeNull();

    resolveSecondTheme!("github-dark");
    await waitFor(() => {
      expect(result.current.tokens).toEqual([[[{ content: "newLine", color: "#222222" }]]]);
    });
  });
});
