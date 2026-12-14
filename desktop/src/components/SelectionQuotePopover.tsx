/**
 * Sleek native-feel floating text-selection popover for Gato Desktop Chat.
 *
 * Anchors cleanly above (or below when near the top header) highlighted text
 * inside the conversation viewport with 2 focused 1-click actions:
 * - Quote (`⌘L` / `Ctrl+L`): attaches the highlighted snippet to the composer
 * - Ask (`⌘E` / `Ctrl+E`): opens the read-only Side Question companion card
 *   pre-loaded with the highlighted snippet as context
 *
 * Strictly solid opaque styling (zero `backdrop-filter` / zero transparency).
 */

import React, { memo, useLayoutEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { MessageSquarePlus, Quote } from "lucide-react";
import type { ChatSelectionAnchor } from "../lib/chatQuoteAndSide";

export interface SelectionQuotePopoverProps {
  anchor: ChatSelectionAnchor | null;
  isMac: boolean;
  onQuote: (anchor: ChatSelectionAnchor) => void;
  onSideQuestion: (anchor: ChatSelectionAnchor) => void;
  /** Optional legacy callback retained for backward compatibility. */
  onCopy?: (text: string) => void;
}

const preventSelectionCollapse = (e: React.MouseEvent) => {
  // Keep the DOM text selection alive until button onClick fires
  e.preventDefault();
};

export const SelectionQuotePopover: React.FC<SelectionQuotePopoverProps> = memo(
  function SelectionQuotePopover({ anchor, isMac, onQuote, onSideQuestion }) {
    const outerRef = useRef<HTMLDivElement | null>(null);

    // Refine horizontal clamping using the popover's actual measured width so it
    // never overflows the chat pane or viewport regardless of font/shortcut width.
    useLayoutEffect(() => {
      const el = outerRef.current;
      if (!anchor || !el || typeof window === "undefined") return;
      const width = el.getBoundingClientRect().width;
      if (width <= 0) {
        el.style.left = `${anchor.x}px`;
        return;
      }
      const boundsLeft = anchor.boundsLeft ?? 10;
      const boundsRight = anchor.boundsRight ?? (window.innerWidth || 1280) - 10;
      const halfW = width / 2;
      const minX = boundsLeft + halfW;
      const maxX = boundsRight - halfW;
      const clampedX =
        minX <= maxX
          ? Math.round(Math.max(minX, Math.min(maxX, anchor.x)))
          : Math.round((boundsLeft + boundsRight) / 2);
      el.style.left = `${clampedX}px`;
    }, [anchor]);

    if (!anchor || typeof document === "undefined") return null;

    const quoteShortcut = isMac ? "⌘L" : "Ctrl+L";
    const sideShortcut = isMac ? "⌘E" : "Ctrl+E";

    return createPortal(
      <div
        ref={outerRef}
        role="toolbar"
        aria-label="Selection actions"
        data-testid="selection-quote-popover"
        data-placement={anchor.placement}
        data-no-quote-popover="true"
        onMouseDown={preventSelectionCollapse}
        className="fixed z-[90] select-none"
        style={{
          left: `${anchor.x}px`,
          top: `${anchor.y}px`,
          transform:
            anchor.placement === "above"
              ? "translate(-50%, -100%)"
              : "translate(-50%, 0)",
        }}
      >
        <div className="inline-flex h-[30px] items-center gap-0.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-elevated)] px-1 shadow-[0_10px_28px_-10px_rgba(0,0,0,0.48),0_2px_6px_-2px_rgba(0,0,0,0.28)] animate-[gato-glass-pop_100ms_cubic-bezier(0.2,0.9,0.25,1)] motion-reduce:animate-none">
          <button
            type="button"
            data-testid="selection-popover-quote"
            onMouseDown={preventSelectionCollapse}
            onClick={() => onQuote(anchor)}
            aria-label={`Quote (${quoteShortcut})`}
            title={`Quote into composer (${quoteShortcut})`}
            className="inline-flex h-[22px] items-center gap-1.5 rounded-full px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors duration-100 hover:bg-[var(--gato-hover)] cursor-pointer"
          >
            <Quote className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
            <span>Quote</span>
            <span className="font-mono text-[10px] font-normal text-[var(--gato-hint)]">
              {quoteShortcut}
            </span>
          </button>

          <span
            aria-hidden="true"
            className="mx-0.5 h-3.5 w-px bg-[var(--glass-edge)]"
          />

          <button
            type="button"
            data-testid="selection-popover-side-question"
            onMouseDown={preventSelectionCollapse}
            onClick={() => onSideQuestion(anchor)}
            aria-label={`Ask side question (${sideShortcut})`}
            title={`Ask a side question without interrupting the main chat (${sideShortcut})`}
            className="inline-flex h-[22px] items-center gap-1.5 rounded-full px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors duration-100 hover:bg-[var(--gato-hover)] cursor-pointer"
          >
            <MessageSquarePlus className="h-3 w-3 shrink-0 text-[var(--gato-fresh-idle)]" />
            <span>Ask</span>
            <span className="font-mono text-[10px] font-normal text-[var(--gato-hint)]">
              {sideShortcut}
            </span>
          </button>
        </div>
      </div>,
      document.body,
    );
  },
);

export default SelectionQuotePopover;
