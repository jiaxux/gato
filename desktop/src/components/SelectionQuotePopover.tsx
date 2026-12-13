/**
 * Antigravity-style floating text-selection popover for Gato Desktop Chat.
 *
 * Appears directly above/below highlighted text inside the conversation canvas
 * with 1-click actions:
 * - Quote (`⌘L` / `Ctrl+L`): attaches the highlighted snippet to the main composer
 * - Side question (`⌘E` / `Ctrl+E`): opens the non-blocking Side Question panel
 *   pre-loaded with the highlighted snippet as context
 * - Copy: copies the highlighted text
 *
 * Strictly solid opaque styling (zero `backdrop-filter` / zero transparency).
 */

import React, { memo, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, Copy, MessageSquarePlus, Quote } from "lucide-react";
import type { ChatSelectionAnchor } from "../lib/chatQuoteAndSide";

export interface SelectionQuotePopoverProps {
  anchor: ChatSelectionAnchor | null;
  isMac: boolean;
  onQuote: (anchor: ChatSelectionAnchor) => void;
  onSideQuestion: (anchor: ChatSelectionAnchor) => void;
  onCopy: (text: string) => void;
}

export const SelectionQuotePopover: React.FC<SelectionQuotePopoverProps> = memo(
  function SelectionQuotePopover({
    anchor,
    isMac,
    onQuote,
    onSideQuestion,
    onCopy,
  }) {
    const [copied, setCopied] = useState(false);
    const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
      setCopied(false);
      return () => {
        if (copiedTimerRef.current) {
          clearTimeout(copiedTimerRef.current);
          copiedTimerRef.current = null;
        }
      };
    }, [anchor?.text]);

    if (!anchor || typeof document === "undefined") return null;

    const quoteShortcut = isMac ? "⌘L" : "Ctrl+L";
    const sideShortcut = isMac ? "⌘E" : "Ctrl+E";

    return createPortal(
      <div
        role="toolbar"
        aria-label="Selection actions"
        data-testid="selection-quote-popover"
        data-no-quote-popover="true"
        onMouseDown={(e) => {
          // Keep DOM text selection alive until click finishes
          e.preventDefault();
        }}
        className="fixed z-[90] inline-flex items-center gap-0.5 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-elevated)] p-1 shadow-[var(--glass-shadow)] select-none"
        style={{
          left: `${anchor.x}px`,
          top: `${anchor.y}px`,
          transform:
            anchor.placement === "above"
              ? "translate(-50%, -100%)"
              : "translate(-50%, 0)",
        }}
      >
        <button
          type="button"
          data-testid="selection-popover-quote"
          onClick={() => onQuote(anchor)}
          title={`Quote into composer (${quoteShortcut})`}
          className="inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
        >
          <Quote className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
          <span>Quote</span>
          <kbd className="gato-kbd ml-0.5">{quoteShortcut}</kbd>
        </button>

        <span
          aria-hidden="true"
          className="mx-0.5 h-4 w-px bg-[var(--glass-edge)]"
        />

        <button
          type="button"
          data-testid="selection-popover-side-question"
          onClick={() => onSideQuestion(anchor)}
          title={`Ask a side question without interrupting the main chat (${sideShortcut})`}
          className="inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11.5px] font-medium text-[var(--gato-text)] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
        >
          <MessageSquarePlus className="h-3.5 w-3.5 text-[var(--gato-fresh-idle)]" />
          <span>Side question</span>
          <kbd className="gato-kbd ml-0.5">{sideShortcut}</kbd>
        </button>

        <span
          aria-hidden="true"
          className="mx-0.5 h-4 w-px bg-[var(--glass-edge)]"
        />

        <button
          type="button"
          data-testid="selection-popover-copy"
          onClick={() => {
            onCopy(anchor.text);
            setCopied(true);
            if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
            copiedTimerRef.current = setTimeout(() => setCopied(false), 1200);
          }}
          aria-label="Copy selected text"
          title="Copy selection"
          className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
        >
          {copied ? (
            <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
          ) : (
            <Copy className="h-3.5 w-3.5" />
          )}
        </button>
      </div>,
      document.body,
    );
  },
);

export default SelectionQuotePopover;
