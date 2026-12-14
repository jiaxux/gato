/**
 * Pure state, formatting, selection, shortcut, and bounded per-session memory
 * helpers for Antigravity-style "Quote" (`⌘L` / `Ctrl+L`) and "Side Question"
 * (`⌘E` / `Ctrl+E` / `/btw`) in Gato Desktop Chat.
 */

import type { ChatTimelineItem, SideQuestionHistoryTurn } from "./ipc";

// ============================================================================
// Quote Types & Formatting
// ============================================================================

export type QuoteSourceRole = "user" | "assistant" | "side";

export interface ChatQuoteRef {
  id: string;
  /** Full normalized quoted text included in the prompt or side question. */
  text: string;
  /** Compact single-line snippet displayed on quote chips. */
  preview: string;
  sourceRole: QuoteSourceRole;
  turnId?: string | null;
}

export const MAX_QUOTED_TEXT_CHARS = 4_000;
export const MAX_COMPOSER_QUOTES = 5;
const QUOTE_PREVIEW_MAX_CHARS = 132;

/** Normalize raw selected or message text for clean quoting. */
export function normalizeQuotedText(
  raw: string,
  maxChars: number = MAX_QUOTED_TEXT_CHARS,
): string {
  const normalized = raw
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  if (!normalized) return "";
  if (normalized.length <= maxChars) return normalized;
  return `${normalized.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

/** Build a compact single-line preview for UI chips & popovers. */
export function summarizeQuotePreview(
  text: string,
  maxChars: number = QUOTE_PREVIEW_MAX_CHARS,
): string {
  const oneLine = text.replace(/\s+/g, " ").trim();
  if (oneLine.length <= maxChars) return oneLine;
  return `${oneLine.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

let quoteSeq = 0;

export function createChatQuoteRef(
  rawText: string,
  sourceRole: QuoteSourceRole = "assistant",
  turnId?: string | null,
): ChatQuoteRef | null {
  const text = normalizeQuotedText(rawText);
  if (!text) return null;
  quoteSeq += 1;
  return {
    id: `quote-${Date.now()}-${quoteSeq}`,
    text,
    preview: summarizeQuotePreview(text),
    sourceRole,
    turnId: turnId ?? null,
  };
}

/** Append a quote into composer state while deduplicating identical text and enforcing cap. */
export function addOrDedupeQuote(
  existing: readonly ChatQuoteRef[],
  incoming: ChatQuoteRef,
  maxQuotes: number = MAX_COMPOSER_QUOTES,
): ChatQuoteRef[] {
  const withoutDup = existing.filter((q) => q.text !== incoming.text);
  const next = [...withoutDup, incoming];
  if (next.length > maxQuotes) {
    return next.slice(next.length - maxQuotes);
  }
  return next;
}

/** Format a single quoted excerpt as a clean Markdown blockquote. */
export function formatMarkdownBlockquote(text: string): string {
  const normalized = normalizeQuotedText(text);
  if (!normalized) return "";
  return normalized
    .split("\n")
    .map((line) => (line.length > 0 ? `> ${line}` : ">"))
    .join("\n");
}

/**
 * Combine one or more composer quotes with the user's message text into a
 * clean Markdown prompt sent to the main agent.
 */
export function formatQuotedPrompt(
  quotes: readonly ChatQuoteRef[],
  userMessage: string,
): string {
  const blocks = quotes
    .map((q) => formatMarkdownBlockquote(q.text))
    .filter((b) => b.length > 0);
  const body = userMessage.trim();
  if (blocks.length === 0) return body;
  const quotedSection = blocks.join("\n\n");
  if (!body) return quotedSection;
  return `${quotedSection}\n\n${body}`;
}

/** Human-readable badge label for a quote's origin. */
export function formatQuoteSourceLabel(role: QuoteSourceRole): string {
  if (role === "user") return "Quoted question";
  if (role === "side") return "From side question";
  return "Quoted reply";
}

// ============================================================================
// Side Question Thread State & Bounded Per-Session Memory
// ============================================================================

export interface SideQuestionMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
  quotedText?: string | null;
  agent?: string | null;
  timestamp: number;
  streaming?: boolean;
  error?: string | null;
  cancelled?: boolean;
}

export interface SideQuestionSessionState {
  messages: SideQuestionMessage[];
  pendingQuote: ChatQuoteRef | null;
  draft: string;
}

const MAX_SIDE_SESSION_MEMORY = 32;
const MAX_SIDE_MESSAGES_PER_SESSION = 60;

const sideSessionMemory = new Map<string, SideQuestionSessionState>();

export function emptySideSessionState(): SideQuestionSessionState {
  return {
    messages: [],
    pendingQuote: null,
    draft: "",
  };
}

export function loadSideSessionState(
  sessionId: string,
): SideQuestionSessionState {
  if (!sessionId) return emptySideSessionState();
  const existing = sideSessionMemory.get(sessionId);
  if (!existing) return emptySideSessionState();
  // Touch LRU order
  sideSessionMemory.delete(sessionId);
  sideSessionMemory.set(sessionId, existing);
  return {
    messages: existing.messages.slice(),
    pendingQuote: existing.pendingQuote,
    draft: existing.draft,
  };
}

/** Pure read-only snapshot lookup (no LRU mutation) for flicker-free render sync. */
export function peekSideSessionState(
  sessionId: string,
): SideQuestionSessionState {
  if (!sessionId) return emptySideSessionState();
  const existing = sideSessionMemory.get(sessionId);
  if (!existing) return emptySideSessionState();
  return {
    messages: existing.messages.slice(),
    pendingQuote: existing.pendingQuote,
    draft: existing.draft,
  };
}

export function saveSideSessionState(
  sessionId: string,
  state: SideQuestionSessionState,
): void {
  if (!sessionId) return;
  const boundedMessages =
    state.messages.length > MAX_SIDE_MESSAGES_PER_SESSION
      ? state.messages.slice(state.messages.length - MAX_SIDE_MESSAGES_PER_SESSION)
      : state.messages.slice();

  sideSessionMemory.delete(sessionId);
  sideSessionMemory.set(sessionId, {
    messages: boundedMessages,
    pendingQuote: state.pendingQuote,
    draft: state.draft,
  });

  if (sideSessionMemory.size > MAX_SIDE_SESSION_MEMORY) {
    const oldest = sideSessionMemory.keys().next().value;
    if (oldest !== undefined) {
      sideSessionMemory.delete(oldest);
    }
  }
}

export function clearSideSessionState(sessionId: string): void {
  if (!sessionId) return;
  sideSessionMemory.delete(sessionId);
}

export function resetSideSessionMemoryForTests(): void {
  sideSessionMemory.clear();
}

/**
 * Build a concise, bounded transcript excerpt from the main chat timeline so
 * out-of-band side questions understand the ongoing conversation without
 * bloating prompt size.
 */
export function buildSideQuestionContext(
  items: readonly ChatTimelineItem[],
  maxChars: number = 10_000,
): string {
  if (!items || items.length === 0 || maxChars <= 0) return "";
  const selected: string[] = [];
  let used = 0;

  for (let i = items.length - 1; i >= 0; i -= 1) {
    const item = items[i];
    if (!item) continue;
    if (item.role !== "user" && item.role !== "assistant") continue;
    const body = normalizeQuotedText(item.markdown ?? "", 2_200);
    if (!body) continue;
    const roleLabel = item.role === "user" ? "User" : "Assistant";
    const entry = `${roleLabel}:\n${body}`;
    const cost = entry.length + 2;
    if (selected.length > 0 && used + cost > maxChars) {
      break;
    }
    used += cost;
    selected.push(entry);
  }

  selected.reverse();
  return selected.join("\n\n");
}

/** Convert completed side-thread messages into wire history for follow-up turns. */
export function toSideHistoryTurns(
  messages: readonly SideQuestionMessage[],
): SideQuestionHistoryTurn[] {
  const out: SideQuestionHistoryTurn[] = [];
  for (const m of messages) {
    if (m.streaming || m.error || m.cancelled) continue;
    const text = m.text.trim();
    if (!text) continue;
    out.push({
      role: m.role,
      content: m.quotedText
        ? `${formatMarkdownBlockquote(m.quotedText)}\n\n${text}`
        : text,
    });
  }
  return out;
}

// ============================================================================
// DOM Text Selection & Floating Popover Positioning
// ============================================================================

export interface RectLike {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface SelectionAnchorOptions {
  /** Estimated popover width in px for horizontal clamping. Defaults to 184. */
  popoverWidth?: number;
  /** Estimated popover height in px for above/below flip & clamping. Defaults to 32. */
  popoverHeight?: number;
  /** Gap between selection edge and popover in px. Defaults to 8. */
  gap?: number;
  /** Minimum inset from container/viewport edges in px. Defaults to 10. */
  edgeMargin?: number;
  /** Minimum viewport Y floor below top header chrome in px. Defaults to 48. */
  minViewportTop?: number;
}

export interface SelectionPopoverPosition {
  x: number;
  y: number;
  placement: "above" | "below";
  /** Horizontal clamping bounds inside the visible chat container (px). */
  boundsLeft: number;
  boundsRight: number;
}

export interface ChatSelectionAnchor {
  text: string;
  sourceRole: QuoteSourceRole;
  turnId: string | null;
  /** Viewport X coordinate (px) for horizontal center of the popover. */
  x: number;
  /** Viewport Y coordinate (px) for top/bottom anchor edge. */
  y: number;
  placement: "above" | "below";
  /** Horizontal bounds [boundsLeft, boundsRight] for exact measured-width clamping. */
  boundsLeft?: number;
  boundsRight?: number;
}

const DEFAULT_POPOVER_WIDTH = 184;
const DEFAULT_POPOVER_HEIGHT = 32;
const DEFAULT_POPOVER_GAP = 8;
const DEFAULT_EDGE_MARGIN = 10;
const DEFAULT_MIN_VIEWPORT_TOP = 48;
const SAME_LINE_TOLERANCE_PX = 6;

/**
 * Compute container- and viewport-clamped anchor coordinates for the floating
 * text-selection popover.
 *
 * - Anchors directly to the first (when above) or last (when below) visible
 *   highlighted line rather than a full multi-line paragraph bounding box.
 * - Automatically flips below the selection when near the top edge / header.
 * - Clamps horizontally inside the visible chat pane bounds (never bleeds into
 *   the sidebar or split pane) and vertically inside safe top/bottom bounds.
 * - Returns `null` when the selection is scrolled completely out of view.
 */
export function computeSelectionPopoverPosition(
  clientRects: readonly RectLike[],
  containerRect: RectLike | null,
  viewport: { width: number; height: number },
  opts?: SelectionAnchorOptions,
): SelectionPopoverPosition | null {
  const popoverWidth = opts?.popoverWidth ?? DEFAULT_POPOVER_WIDTH;
  const popoverHeight = opts?.popoverHeight ?? DEFAULT_POPOVER_HEIGHT;
  const gap = opts?.gap ?? DEFAULT_POPOVER_GAP;
  const edgeMargin = opts?.edgeMargin ?? DEFAULT_EDGE_MARGIN;
  const minViewportTop = opts?.minViewportTop ?? DEFAULT_MIN_VIEWPORT_TOP;

  const vw = viewport.width > 0 ? viewport.width : 1280;
  const vh = viewport.height > 0 ? viewport.height : 800;

  const containerValid = Boolean(
    containerRect && containerRect.width > 0 && containerRect.height > 0,
  );

  let boundsLeft = containerValid
    ? Math.max(edgeMargin, containerRect!.left + edgeMargin)
    : edgeMargin;
  let boundsRight = containerValid
    ? Math.min(vw - edgeMargin, containerRect!.right - edgeMargin)
    : vw - edgeMargin;
  if (boundsRight < boundsLeft) {
    const mid = containerValid
      ? (containerRect!.left + containerRect!.right) / 2
      : vw / 2;
    boundsLeft = mid;
    boundsRight = mid;
  }

  const boundsTop = containerValid
    ? Math.max(minViewportTop, containerRect!.top + 8)
    : Math.max(minViewportTop, edgeMargin);
  const boundsBottom = containerValid
    ? Math.min(vh - edgeMargin, containerRect!.bottom - 8)
    : vh - edgeMargin;

  const validRects = clientRects.filter((r) => r.width > 0 || r.height > 0);
  if (validRects.length === 0) {
    // Fallback when jsdom returns empty/zero rects
    const fallbackX = Math.round((boundsLeft + boundsRight) / 2);
    const fallbackY = Math.round(
      Math.min(
        Math.max(boundsTop + popoverHeight, boundsBottom),
        Math.max(boundsTop + popoverHeight, 120),
      ),
    );
    return {
      x: fallbackX,
      y: fallbackY,
      placement: "above",
      boundsLeft: Math.round(boundsLeft),
      boundsRight: Math.round(boundsRight),
    };
  }

  const visibleRects = containerValid
    ? validRects.filter(
        (r) =>
          r.bottom > containerRect!.top &&
          r.top < containerRect!.bottom &&
          r.right > containerRect!.left &&
          r.left < containerRect!.right,
      )
    : validRects;

  if (visibleRects.length === 0) {
    // Highlighted text is completely scrolled out of the visible container
    return null;
  }

  // First visible line (for "above" anchor) and last visible line (for "below" anchor)
  let minTop = Infinity;
  let maxBottom = -Infinity;
  for (const r of visibleRects) {
    if (r.top < minTop) minTop = r.top;
    if (r.bottom > maxBottom) maxBottom = r.bottom;
  }

  let firstLeft = Infinity;
  let firstRight = -Infinity;
  let lastLeft = Infinity;
  let lastRight = -Infinity;
  for (const r of visibleRects) {
    if (r.top <= minTop + SAME_LINE_TOLERANCE_PX) {
      if (r.left < firstLeft) firstLeft = r.left;
      if (r.right > firstRight) firstRight = r.right;
    }
    if (r.bottom >= maxBottom - SAME_LINE_TOLERANCE_PX) {
      if (r.left < lastLeft) lastLeft = r.left;
      if (r.right > lastRight) lastRight = r.right;
    }
  }

  const visibleTop = containerValid
    ? Math.max(minTop, containerRect!.top)
    : minTop;
  const visibleBottom = containerValid
    ? Math.min(maxBottom, containerRect!.bottom)
    : maxBottom;

  const needed = popoverHeight + gap;
  const spaceAbove = visibleTop - boundsTop;
  const spaceBelow = boundsBottom - visibleBottom;

  const placement: "above" | "below" =
    spaceAbove >= needed
      ? "above"
      : spaceBelow >= needed
        ? "below"
        : spaceBelow > spaceAbove
          ? "below"
          : "above";

  const lineLeft = placement === "above" ? firstLeft : lastLeft;
  const lineRight = placement === "above" ? firstRight : lastRight;
  let rawCenterX = (lineLeft + lineRight) / 2;
  if (containerValid) {
    const visLeft = Math.max(lineLeft, containerRect!.left);
    const visRight = Math.min(lineRight, containerRect!.right);
    if (visRight > visLeft) {
      rawCenterX = (visLeft + visRight) / 2;
    }
  }

  const halfW = popoverWidth / 2;
  const minX = boundsLeft + halfW;
  const maxX = boundsRight - halfW;
  const x =
    minX <= maxX
      ? Math.round(Math.max(minX, Math.min(maxX, rawCenterX)))
      : Math.round((boundsLeft + boundsRight) / 2);

  let y: number;
  if (placement === "above") {
    // Popover spans [y - popoverHeight, y]
    const minY = Math.min(boundsBottom, boundsTop + popoverHeight);
    const maxY = boundsBottom;
    y = Math.round(Math.max(minY, Math.min(maxY, visibleTop - gap)));
  } else {
    // Popover spans [y, y + popoverHeight]
    const minY = boundsTop;
    const maxY = Math.max(boundsTop, boundsBottom - popoverHeight);
    y = Math.round(Math.max(minY, Math.min(maxY, visibleBottom + gap)));
  }

  return {
    x,
    y,
    placement,
    boundsLeft: Math.round(boundsLeft),
    boundsRight: Math.round(boundsRight),
  };
}

function nodeToElement(node: Node | null): Element | null {
  if (!node) return null;
  return node.nodeType === 1 ? (node as Element) : node.parentElement;
}

function isInsideIgnoredSelectionTarget(el: Element | null): boolean {
  if (!el) return false;
  return Boolean(
    el.closest(
      'input, textarea, select, [contenteditable="true"], [data-no-quote-popover="true"]',
    ),
  );
}

/**
 * Inspect the current `window.getSelection()` and return a normalized selection
 * anchor if the user has highlighted non-empty text inside `container`.
 */
export function extractDomSelectionInContainer(
  container: HTMLElement | null,
  opts?: SelectionAnchorOptions,
): ChatSelectionAnchor | null {
  if (!container || typeof window === "undefined") return null;
  const sel = window.getSelection?.();
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return null;

  const rawText = sel.toString();
  const text = normalizeQuotedText(rawText);
  if (!text) return null;

  const range = sel.getRangeAt(0);
  const startEl = nodeToElement(range.startContainer);
  const endEl = nodeToElement(range.endContainer);
  if (!startEl || !endEl) return null;

  if (!container.contains(startEl) || !container.contains(endEl)) {
    return null;
  }
  if (
    isInsideIgnoredSelectionTarget(startEl) ||
    isInsideIgnoredSelectionTarget(endEl)
  ) {
    return null;
  }

  const turnEl =
    startEl.closest("[data-chat-turn-role]") ??
    endEl.closest("[data-chat-turn-role]");
  const roleAttr = turnEl?.getAttribute("data-chat-turn-role");
  const sourceRole: QuoteSourceRole =
    roleAttr === "user" ? "user" : roleAttr === "side" ? "side" : "assistant";
  const turnId = turnEl?.getAttribute("data-chat-turn-id") ?? null;

  const clientRects: RectLike[] = [];
  if (typeof range.getClientRects === "function") {
    const rawList = range.getClientRects();
    for (let i = 0; i < rawList.length; i += 1) {
      const r = rawList[i];
      if (r && (r.width > 0 || r.height > 0)) {
        clientRects.push(r);
      }
    }
  }
  if (
    clientRects.length === 0 &&
    typeof range.getBoundingClientRect === "function"
  ) {
    const bounding = range.getBoundingClientRect();
    if (bounding && (bounding.width > 0 || bounding.height > 0)) {
      clientRects.push(bounding);
    }
  }

  const containerRect =
    typeof container.getBoundingClientRect === "function"
      ? container.getBoundingClientRect()
      : null;

  const pos = computeSelectionPopoverPosition(
    clientRects,
    containerRect,
    {
      width: window.innerWidth || 1280,
      height: window.innerHeight || 800,
    },
    opts,
  );
  if (!pos) return null;

  return {
    text,
    sourceRole,
    turnId,
    x: pos.x,
    y: pos.y,
    placement: pos.placement,
    boundsLeft: pos.boundsLeft,
    boundsRight: pos.boundsRight,
  };
}

// ============================================================================
// Keyboard Shortcut Classifier (`⌘L` Quote, `⌘E` Side Question)
// ============================================================================

export type ChatQuoteShortcutAction = "quote" | "side_question";

export interface QuoteShortcutKeyLike {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
}

/**
 * Classify Antigravity-compatible Quote (`⌘L` / `Ctrl+L` / `Ctrl+Shift+L`) and
 * Side Question (`⌘E` / `Ctrl+E`) shortcuts without breaking Vim `Ctrl+L` pane
 * navigation on Linux/Windows when no chat text is selected.
 */
export function classifyChatQuoteShortcut(
  ev: QuoteShortcutKeyLike,
  isMac: boolean,
  hasChatSelection: boolean,
): ChatQuoteShortcutAction | null {
  if (ev.isComposing || ev.altKey) return null;
  const key = ev.key.toLowerCase();

  if (isMac) {
    if (!ev.metaKey || ev.ctrlKey || ev.shiftKey) return null;
    if (key === "l") return "quote";
    if (key === "e") return "side_question";
    return null;
  }

  // Non-macOS (Linux / Windows)
  if (!ev.ctrlKey || ev.metaKey) return null;
  if (key === "e" && !ev.shiftKey) return "side_question";
  if (key === "l" && ev.shiftKey) return "quote";
  if (key === "l" && !ev.shiftKey && hasChatSelection) return "quote";
  return null;
}
