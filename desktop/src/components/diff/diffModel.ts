/**
 * Diff data model helpers: unified patch parsing with hunk patch extraction,
 * side-by-side split row pairing, in-diff search indexing, viewed-file
 * persistence, view-mode persistence, and multi-line comment range tracking.
 */

export interface ParsedDiffLine {
  key: string;
  kind: "hunk" | "add" | "delete" | "context" | "meta";
  text: string;
  oldLine: number | null;
  newLine: number | null;
  /** Preferred anchor line number used when commenting on this line. */
  anchorLine: number | null;
  /** Zero-based hunk index for lines inside a parsed unified hunk. */
  hunkIndex: number | null;
}

export interface DiffHunkPatch {
  index: number;
  header: string;
  /** Standalone unified git patch (`--- a/...`, `+++ b/...`, `@@ ... @@`, body). */
  patch: string;
}

export type SplitDiffRow =
  | {
      kind: "hunk";
      key: string;
      line: ParsedDiffLine;
      hunkIndex: number;
    }
  | {
      kind: "meta";
      key: string;
      line: ParsedDiffLine;
    }
  | {
      kind: "pair";
      key: string;
      left: ParsedDiffLine | null;
      right: ParsedDiffLine | null;
    };

export interface CommentLineRange {
  startLine: number;
  endLine: number;
}

export type DiffViewMode = "unified" | "split";

export const DIFF_VIEWED_STORAGE_KEY = "gato.desktop.diff-viewed-files.v1";
export const DIFF_VIEW_MODE_STORAGE_KEY = "gato.desktop.diff-view-mode.v1";
export const DIFF_COMMENT_RANGES_STORAGE_KEY =
  "gato.desktop.diff-comment-ranges.v1";

export function parseUnifiedPatchWithHunks(
  patch: string,
  fallbackNewContent?: string,
  fileMeta?: { path: string; oldPath?: string | null; status?: string },
): { lines: ParsedDiffLine[]; hunks: Map<number, DiffHunkPatch> } {
  const lines: ParsedDiffLine[] = [];
  const hunks = new Map<number, DiffHunkPatch>();
  const trimmed = patch.trim();

  if (!trimmed) {
    if (fallbackNewContent && fallbackNewContent.length > 0) {
      const rawLines = fallbackNewContent.split("\n");
      for (let i = 0; i < rawLines.length; i += 1) {
        lines.push({
          key: `new-${i + 1}`,
          kind: "add",
          text: rawLines[i],
          oldLine: null,
          newLine: i + 1,
          anchorLine: i + 1,
          hunkIndex: null,
        });
      }
    }
    return { lines, hunks };
  }

  const rawLines = patch.split("\n");
  let oldLine = 0;
  let newLine = 0;
  let inHunk = false;
  let currentHunkIdx = -1;
  let currentHunkRaw: string[] = [];
  let headerMinus = fileMeta
    ? `--- a/${fileMeta.oldPath || fileMeta.path}`
    : "--- a/file";
  let headerPlus = fileMeta ? `+++ b/${fileMeta.path}` : "+++ b/file";

  if (fileMeta?.status) {
    const st = fileMeta.status.toLowerCase();
    if (st.startsWith("a") || st.includes("new") || st.includes("untrack")) {
      headerMinus = "--- /dev/null";
    } else if (st.startsWith("d") || st.includes("del")) {
      headerPlus = "+++ /dev/null";
    }
  }

  const flushCurrentHunk = () => {
    if (currentHunkIdx < 0 || currentHunkRaw.length === 0) return;
    const hunkHeader = currentHunkRaw[0];
    const patchText = `${headerMinus}\n${headerPlus}\n${currentHunkRaw.join("\n")}\n`;
    hunks.set(currentHunkIdx, {
      index: currentHunkIdx,
      header: hunkHeader,
      patch: patchText,
    });
  };

  for (let i = 0; i < rawLines.length; i += 1) {
    const raw = rawLines[i];
    if (!inHunk) {
      if (raw.startsWith("--- ")) {
        headerMinus = raw;
        continue;
      }
      if (raw.startsWith("+++ ")) {
        headerPlus = raw;
        continue;
      }
    }

    if (raw.startsWith("@@")) {
      flushCurrentHunk();
      currentHunkIdx += 1;
      currentHunkRaw = [raw];
      const match = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
      if (match) {
        oldLine = Number.parseInt(match[1], 10);
        newLine = Number.parseInt(match[2], 10);
      }
      inHunk = true;
      lines.push({
        key: `hunk-${i}`,
        kind: "hunk",
        text: raw,
        oldLine: null,
        newLine: null,
        anchorLine: null,
        hunkIndex: currentHunkIdx,
      });
      continue;
    }

    if (!inHunk) {
      continue;
    }

    // Ignore trailing empty line created by splitting a trailing newline
    if (i === rawLines.length - 1 && raw === "") {
      continue;
    }

    currentHunkRaw.push(raw);

    if (raw.startsWith("+")) {
      const lineNum = newLine;
      newLine += 1;
      lines.push({
        key: `add-${i}-${lineNum}`,
        kind: "add",
        text: raw.slice(1),
        oldLine: null,
        newLine: lineNum,
        anchorLine: lineNum,
        hunkIndex: currentHunkIdx,
      });
    } else if (raw.startsWith("-")) {
      const lineNum = oldLine;
      oldLine += 1;
      lines.push({
        key: `del-${i}-${lineNum}`,
        kind: "delete",
        text: raw.slice(1),
        oldLine: lineNum,
        newLine: null,
        anchorLine: lineNum,
        hunkIndex: currentHunkIdx,
      });
    } else if (raw.startsWith("\\")) {
      lines.push({
        key: `meta-${i}`,
        kind: "meta",
        text: raw,
        oldLine: null,
        newLine: null,
        anchorLine: null,
        hunkIndex: currentHunkIdx,
      });
    } else {
      const oLine = oldLine;
      const nLine = newLine;
      oldLine += 1;
      newLine += 1;
      lines.push({
        key: `ctx-${i}-${nLine}`,
        kind: "context",
        text: raw.startsWith(" ") ? raw.slice(1) : raw,
        oldLine: oLine,
        newLine: nLine,
        anchorLine: nLine,
        hunkIndex: currentHunkIdx,
      });
    }
  }

  flushCurrentHunk();
  return { lines, hunks };
}

/**
 * Pair consecutive delete/add runs into aligned side-by-side split rows.
 */
export function buildSplitRows(lines: ParsedDiffLine[]): SplitDiffRow[] {
  const rows: SplitDiffRow[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    if (line.kind === "hunk") {
      rows.push({
        kind: "hunk",
        key: `split-${line.key}`,
        line,
        hunkIndex: line.hunkIndex ?? 0,
      });
      i += 1;
      continue;
    }

    if (line.kind === "meta") {
      rows.push({
        kind: "meta",
        key: `split-${line.key}`,
        line,
      });
      i += 1;
      continue;
    }

    if (line.kind === "context") {
      rows.push({
        kind: "pair",
        key: `split-${line.key}`,
        left: line,
        right: line,
      });
      i += 1;
      continue;
    }

    // Collect contiguous delete + add block
    const dels: ParsedDiffLine[] = [];
    const adds: ParsedDiffLine[] = [];

    while (i < lines.length && lines[i].kind === "delete") {
      dels.push(lines[i]);
      i += 1;
    }
    while (i < lines.length && lines[i].kind === "add") {
      adds.push(lines[i]);
      i += 1;
    }

    const pairCount = Math.max(dels.length, adds.length);
    for (let k = 0; k < pairCount; k += 1) {
      const left = dels[k] ?? null;
      const right = adds[k] ?? null;
      rows.push({
        kind: "pair",
        key: `split-${left?.key ?? "empty"}-${right?.key ?? "empty"}-${k}`,
        left,
        right,
      });
    }
  }

  return rows;
}

/**
 * Find indices of parsed diff lines matching a case-insensitive search query.
 */
export function findDiffSearchMatches(
  lines: ParsedDiffLine[],
  query: string,
): number[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  const matches: number[] = [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.kind === "hunk") continue;
    if (line.text.toLowerCase().includes(needle)) {
      matches.push(i);
    }
  }
  return matches;
}

export function makeDiffFileKey(file: {
  path: string;
  repo_name?: string | null;
}): string {
  return `${file.repo_name ?? ""}:${file.path}`;
}

export function formatCommentLocation(
  filePath: string,
  line: number,
  range?: CommentLineRange,
): string {
  if (range && range.endLine > range.startLine) {
    return `${filePath}:${range.startLine}-${range.endLine}`;
  }
  return `${filePath}:${line}`;
}

function readStorageJson<T>(key: string, fallback: T): T {
  try {
    if (typeof window === "undefined" || !window.localStorage) return fallback;
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

function writeStorageJson(key: string, value: unknown): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Ignore storage quota or privacy-mode failures
  }
}

export function loadViewedFiles(sessionId: string): Set<string> {
  const all = readStorageJson<Record<string, string[]>>(
    DIFF_VIEWED_STORAGE_KEY,
    {},
  );
  const list = Array.isArray(all[sessionId]) ? all[sessionId] : [];
  return new Set(list.filter((x) => typeof x === "string"));
}

export function saveViewedFiles(sessionId: string, viewed: Set<string>): void {
  const all = readStorageJson<Record<string, string[]>>(
    DIFF_VIEWED_STORAGE_KEY,
    {},
  );
  if (viewed.size === 0) {
    delete all[sessionId];
  } else {
    all[sessionId] = Array.from(viewed);
  }
  writeStorageJson(DIFF_VIEWED_STORAGE_KEY, all);
}

export function loadDiffViewMode(sessionId: string): DiffViewMode {
  const all = readStorageJson<Record<string, string>>(
    DIFF_VIEW_MODE_STORAGE_KEY,
    {},
  );
  return all[sessionId] === "split" ? "split" : "unified";
}

export function saveDiffViewMode(sessionId: string, mode: DiffViewMode): void {
  const all = readStorageJson<Record<string, string>>(
    DIFF_VIEW_MODE_STORAGE_KEY,
    {},
  );
  all[sessionId] = mode;
  writeStorageJson(DIFF_VIEW_MODE_STORAGE_KEY, all);
}

export function loadCommentRanges(
  sessionId: string,
): Record<string, CommentLineRange> {
  const all = readStorageJson<
    Record<string, Record<string, CommentLineRange>>
  >(DIFF_COMMENT_RANGES_STORAGE_KEY, {});
  const map = all[sessionId];
  return map && typeof map === "object" ? map : {};
}

export function saveCommentRanges(
  sessionId: string,
  ranges: Record<string, CommentLineRange>,
): void {
  const all = readStorageJson<
    Record<string, Record<string, CommentLineRange>>
  >(DIFF_COMMENT_RANGES_STORAGE_KEY, {});
  if (Object.keys(ranges).length === 0) {
    delete all[sessionId];
  } else {
    all[sessionId] = ranges;
  }
  writeStorageJson(DIFF_COMMENT_RANGES_STORAGE_KEY, all);
}
