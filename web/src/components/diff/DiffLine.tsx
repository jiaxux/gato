import { memo } from "react";
import type { SyntaxToken } from "../../hooks/useHighlightedLines";
import type { RichDiffLine } from "../../lib/types";

interface Props {
  line: RichDiffLine;
  tokens?: SyntaxToken[];
  /** Hide the per-side line-number gutters. Used inside compact embedded
   *  diffs (e.g. the structured view Edit card) where snippet line numbers add
   *  more clutter than signal. */
  hideLineNumbers?: boolean;
}

function DiffLineImpl({ line, tokens, hideLineNumbers }: Props) {
  let bgClass = "";
  let textClass = "text-text-secondary";
  let prefix = " ";

  if (line.type === "add") {
    bgClass = "bg-status-running/5";
    textClass = "text-status-running";
    prefix = "+";
  } else if (line.type === "delete") {
    bgClass = "bg-status-error/5";
    textClass = "text-status-error";
    prefix = "-";
  }

  const content = line.content.replace(/\r?\n$/, "");

  const renderContent = () => {
    if (tokens && tokens.length > 0) {
      const opacity = line.type === "equal" ? 1 : 0.7;
      return tokens.map((tok, i) => (
        <span key={i} style={tok.color ? { color: tok.color, opacity } : { opacity }}>
          {tok.content}
        </span>
      ));
    }
    return content || " ";
  };

  return (
    <div className={`group flex ${bgClass} hover:brightness-110 transition-[filter] duration-75`}>
      {!hideLineNumbers && (
        <>
          <span className="shrink-0 w-[50px] text-right pr-2 font-mono text-[11px] text-text-dim select-none border-r border-surface-700/30">
            {line.old_line_num ?? ""}
          </span>
          <span className="shrink-0 w-[50px] text-right pr-2 font-mono text-[11px] text-text-dim select-none border-r border-surface-700/30">
            {line.new_line_num ?? ""}
          </span>
        </>
      )}
      <span className={`shrink-0 w-4 text-center font-mono text-[12px] ${textClass} select-none`}>{prefix}</span>
      <span className={`flex-1 font-mono text-[12px] whitespace-pre${tokens ? "" : ` ${textClass}`}`}>
        {renderContent()}
      </span>
    </div>
  );
}

/** Memoized so unrelated parent re-renders skip untouched diff rows. */
export const DiffLine = memo(DiffLineImpl);
