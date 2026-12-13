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

export interface ChatSelectionAnchor {
  text: string;
  sourceRole: QuoteSourceRole;
  turnId: string | null;
  /** Viewport X coordinate (px) for horizontal center of the popover. */
  x: number;
  /** Viewport Y coordinate (px) for top/bottom anchor edge. */
  y: number;
  placement: "above" | "below";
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

  const rect =
    typeof range.getBoundingClientRect === "function"
      ? range.getBoundingClientRect()
      : null;
  const vw = window.innerWidth || 1280;
  const vh = window.innerHeight || 800;

  // Fallback when jsdom returns zero or unavailable rects
  const hasRect = Boolean(rect && (rect.width > 0 || rect.height > 0));
  const rawCenterX = hasRect && rect ? rect.left + rect.width / 2 : vw / 2;
  const x = Math.max(132, Math.min(vw - 132, Math.round(rawCenterX)));

  const spaceAbove = hasRect && rect ? rect.top : 120;
  const placement: "above" | "below" = spaceAbove >= 64 ? "above" : "below";
  const rawY =
    placement === "above"
      ? (hasRect && rect ? rect.top : 120) - 8
      : (hasRect && rect ? rect.bottom : 140) + 8;
  const y = Math.max(16, Math.min(vh - 52, Math.round(rawY)));

  return {
    text,
    sourceRole,
    turnId,
    x,
    y,
    placement,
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
