// Embedded inline diff renderer for an `(old_string, new_string)`
// pair. Used inside the structured view Edit/Write card; reuses the same
// `DiffLine` row and `useHighlightedLines` token grid as the branch
// diff viewer so the two surfaces look the same. See #1073.

import { memo, useMemo, useState } from "react";
import { useHighlightedLines } from "../../hooks/useHighlightedLines";
import { diffPair } from "../../lib/diffPair";
import type { RichDiffHunk } from "../../lib/types";
import { DiffLine } from "./DiffLine";

const STRING_DIFF_PAGE_SIZE = 200;

interface Props {
  oldText?: string;
  newText?: string;
  /** Pre-computed hunk (e.g. from EditToolCard) so StringDiff avoids running
   *  `diffPair` a second time on the same strings. */
  hunk?: RichDiffHunk;
  /** File path used for Shiki language detection. Pass even when the
   *  file is virtual (`(unknown file)`); the hook safely no-ops when
   *  no grammar matches. */
  filePath: string;
}

export const StringDiff = memo(function StringDiff({ oldText = "", newText = "", hunk: providedHunk, filePath }: Props) {
  const resolvedHunk: RichDiffHunk = useMemo(
    () => providedHunk ?? diffPair(oldText, newText).hunk,
    [providedHunk, oldText, newText],
  );
  const [pagination, setPagination] = useState<{ hunk: RichDiffHunk; limit: number }>(() => ({
    hunk: resolvedHunk,
    limit: STRING_DIFF_PAGE_SIZE,
  }));
  const visibleLimit = pagination.hunk === resolvedHunk ? pagination.limit : STRING_DIFF_PAGE_SIZE;

  const visibleHunk: RichDiffHunk = useMemo(
    () =>
      resolvedHunk.lines.length <= visibleLimit
        ? resolvedHunk
        : { ...resolvedHunk, lines: resolvedHunk.lines.slice(0, visibleLimit) },
    [resolvedHunk, visibleLimit],
  );
  const hunks = useMemo(() => [visibleHunk], [visibleHunk]);
  const { tokens } = useHighlightedLines(hunks, filePath);

  if (resolvedHunk.lines.length === 0) return null;

  const lineTokens = tokens?.[0];
  const remaining = Math.max(0, resolvedHunk.lines.length - visibleHunk.lines.length);
  const nextBatch = Math.min(STRING_DIFF_PAGE_SIZE, remaining);

  return (
    // `overflow-x-auto` gives long diff lines a horizontal scroll context.
    // The embedding `CardChrome` clips with `overflow-hidden` and `DiffLine`
    // content is `whitespace-pre`, so without this the right side of any line
    // wider than the card is unreachable on a narrow viewport. Mirrors the
    // full-size `DiffFileViewer` scroll wrapper. See #1568.
    <div data-testid="string-diff" className="leading-[1.6] overflow-x-auto">
      {visibleHunk.lines.map((line, i) => (
        <DiffLine
          key={`${line.old_line_num ?? "_"}-${line.new_line_num ?? "_"}-${i}`}
          line={line}
          tokens={lineTokens?.[i]}
          hideLineNumbers
        />
      ))}
      {remaining > 0 && (
        <button
          type="button"
          onClick={() =>
            setPagination({
              hunk: resolvedHunk,
              limit: visibleLimit + STRING_DIFF_PAGE_SIZE,
            })
          }
          className="px-3 py-1.5 text-[11px] font-mono text-fg-muted hover:text-fg-secondary border-t border-border-subtle w-full text-left cursor-pointer"
        >
          Show next {nextBatch} lines ({remaining} remaining)
        </button>
      )}
    </div>
  );
});
