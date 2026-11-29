/**
 * Vim-style keyboard navigation for Gato Desktop (`Ctrl+H/J/K/L` globally +
 * `h/j/k/l/g/G/Enter` inside the workspace sidebar).
 *
 * Regions are ordered left-to-right:
 *   `sidebar`  <->  `primary`  <->  `split` (when split view is open)
 *
 * - `Ctrl+H` focuses left (`split` -> `primary` -> `sidebar`, auto-expanding a
 *   collapsed sidebar).
 * - `Ctrl+L` focuses right (`sidebar` -> `primary` -> `split` when open).
 * - `Ctrl+J` moves to the next visible session in sidebar order.
 * - `Ctrl+K` moves to the previous visible session in sidebar order (on macOS,
 *   where Command Palette is `Cmd+K`; on non-macOS `Alt+H/J/K/L` also works so
 *   `Ctrl+K` keeps opening the Command Palette).
 */

export type FocusPaneRegion = "sidebar" | "primary" | "split";

export type VimNavAction =
  | "focus-left"
  | "focus-right"
  | "next-session"
  | "prev-session";

export interface ShortcutKeyLike {
  type?: string;
  key: string;
  code?: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
}

const CODE_TO_VIM_KEY: Record<string, "h" | "j" | "k" | "l"> = {
  KeyH: "h",
  KeyJ: "j",
  KeyK: "k",
  KeyL: "l",
};

function resolveVimLetter(ev: ShortcutKeyLike): "h" | "j" | "k" | "l" | null {
  const lower = ev.key.toLowerCase();
  if (lower === "h" || lower === "j" || lower === "k" || lower === "l") {
    return lower;
  }
  if (ev.code && ev.code in CODE_TO_VIM_KEY) {
    return CODE_TO_VIM_KEY[ev.code]!;
  }
  return null;
}

/**
 * Classify a keydown event as a global Vim navigation shortcut.
 *
 * - On macOS (`isMac = true`): `Ctrl+H/J/K/L` (no Meta/Alt/Shift). `Cmd+K`
 *   remains Command Palette so all four `Ctrl+H/J/K/L` keys are conflict-free.
 * - On non-macOS (`isMac = false`): `Ctrl+H/J/L` work directly and `Alt+H/J/K/L`
 *   provides the full 4-key set without clobbering `Ctrl+K` (Command Palette).
 */
export function classifyVimNavShortcut(
  ev: ShortcutKeyLike,
  isMac: boolean
): VimNavAction | null {
  if (ev.type && ev.type !== "keydown") return null;
  if (ev.isComposing) return null;
  if (ev.metaKey || ev.shiftKey) return null;

  const letter = resolveVimLetter(ev);
  if (!letter) return null;

  const isPureCtrl = ev.ctrlKey && !ev.altKey;
  const isPureAlt = ev.altKey && !ev.ctrlKey;

  if (isPureCtrl) {
    if (letter === "h") return "focus-left";
    if (letter === "l") return "focus-right";
    if (letter === "j") return "next-session";
    if (letter === "k" && isMac) return "prev-session";
    return null;
  }

  if (!isMac && isPureAlt) {
    if (letter === "h") return "focus-left";
    if (letter === "l") return "focus-right";
    if (letter === "j") return "next-session";
    if (letter === "k") return "prev-session";
  }

  return null;
}

/**
 * Compute the next horizontal pane region when moving left or right.
 */
export function resolveHorizontalTarget(
  current: FocusPaneRegion,
  direction: "left" | "right",
  splitOpen: boolean
): FocusPaneRegion {
  if (direction === "left") {
    if (current === "split") return "primary";
    return "sidebar";
  }
  if (current === "sidebar") return "primary";
  if (current === "primary" && splitOpen) return "split";
  return current;
}

/**
 * Determine which workspace pane currently owns DOM focus.
 */
export function getActiveFocusPane(
  activeElement: Element | null,
  hasSelectedSession: boolean
): FocusPaneRegion {
  const paneEl = activeElement?.closest?.("[data-gato-pane]");
  const attr = paneEl?.getAttribute("data-gato-pane");
  if (attr === "sidebar" || attr === "primary" || attr === "split") {
    return attr;
  }
  return hasSelectedSession ? "primary" : "sidebar";
}

/**
 * True when an element is an editable text control where single-letter Vim
 * shortcuts (`h`/`j`/`k`/`l`/`/`/`g`/`G`) must not intercept typing.
 */
export function isEditableElement(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  return (el as HTMLElement).isContentEditable === true;
}

/**
 * Read visible session IDs in exact rendered sidebar DOM order so `Ctrl+J` /
 * `Ctrl+K` (and sidebar `j` / `k`) always match what the user sees on screen
 * regardless of group mode, sort mode, search filter, or collapsed shelves.
 *
 * When the sidebar is collapsed (no DOM cards mounted), falls back to active
 * non-archived/non-trashed sessions first, then any remaining sessions.
 */
export function getOrderedSidebarSessionIds(
  fallbackSessions: readonly {
    id: string;
    trashed_at?: string | null;
    archived_at?: string | null;
    status?: string;
    dormant?: boolean;
  }[],
  root: ParentNode = document
): string[] {
  const cards = root.querySelectorAll<HTMLElement>(
    '[data-gato-pane="sidebar"] [data-session-id]'
  );
  if (cards.length > 0) {
    const ids: string[] = [];
    const seen = new Set<string>();
    cards.forEach((el) => {
      const id = el.getAttribute("data-session-id");
      if (id && !seen.has(id)) {
        seen.add(id);
        ids.push(id);
      }
    });
    if (ids.length > 0) return ids;
  }

  const activeIds: string[] = [];
  const otherIds: string[] = [];
  for (const s of fallbackSessions) {
    if (s.trashed_at || s.archived_at) continue;
    if (s.status === "Stopped" || s.dormant) {
      otherIds.push(s.id);
    } else {
      activeIds.push(s.id);
    }
  }
  if (activeIds.length > 0) return [...activeIds, ...otherIds];
  if (otherIds.length > 0) return otherIds;
  return fallbackSessions.map((s) => s.id);
}

/**
 * Step forward (+1) or backward (-1) in an ordered session ID list, clamping
 * cleanly at the ends (matching the Gato TUI list cursor).
 */
export function stepSessionId(
  orderedIds: readonly string[],
  currentId: string | null,
  delta: 1 | -1
): string | null {
  if (orderedIds.length === 0) return null;
  if (!currentId) {
    return delta > 0 ? orderedIds[0]! : orderedIds[orderedIds.length - 1]!;
  }
  const idx = orderedIds.indexOf(currentId);
  if (idx < 0) {
    return delta > 0 ? orderedIds[0]! : orderedIds[orderedIds.length - 1]!;
  }
  const nextIdx = Math.max(0, Math.min(orderedIds.length - 1, idx + delta));
  return orderedIds[nextIdx] ?? null;
}

function isHiddenInsidePane(el: HTMLElement, stopAt: Element): boolean {
  let cur: HTMLElement | null = el;
  while (cur && cur !== stopAt) {
    const inlineVis = cur.style?.visibility;
    const inlineDisp = cur.style?.display;
    if (inlineVis === "hidden" || inlineDisp === "none") {
      return true;
    }
    if (typeof window !== "undefined" && typeof window.getComputedStyle === "function") {
      const cs = window.getComputedStyle(cur);
      if (cs.visibility === "hidden" || cs.display === "none") {
        return true;
      }
    }
    cur = cur.parentElement;
  }
  return false;
}

function findSessionCardElement(
  sidebarEl: ParentNode,
  sessionId: string | null
): HTMLElement | null {
  const cards = sidebarEl.querySelectorAll<HTMLElement>("[data-session-id]");
  if (sessionId) {
    for (let i = 0; i < cards.length; i += 1) {
      if (cards[i]!.getAttribute("data-session-id") === sessionId) {
        return cards[i]!;
      }
    }
  }
  return cards[0] ?? null;
}

/**
 * Move keyboard focus into the requested pane region (`sidebar`, `primary`, or
 * `split`), targeting the best interactive control inside that pane:
 *   - `sidebar`: selected session card (scrolled into view)
 *   - `primary` / `split`: active visible xterm textarea -> visible chat
 *     composer textarea -> pane container (`tabIndex={-1}`)
 */
export function focusGatoPane(
  region: FocusPaneRegion,
  selectedSessionId: string | null,
  root: ParentNode = document
): boolean {
  const pane = root.querySelector<HTMLElement>(`[data-gato-pane="${region}"]`);
  if (!pane) return false;

  if (region === "sidebar") {
    const card = findSessionCardElement(pane, selectedSessionId);
    if (card) {
      card.focus({ preventScroll: false });
      if (typeof card.scrollIntoView === "function") {
        card.scrollIntoView({ block: "nearest" });
      }
      return true;
    }
    pane.focus();
    return true;
  }

  // 1. Prefer the active visible xterm helper textarea
  const xtermInputs = pane.querySelectorAll<HTMLTextAreaElement>(
    "textarea.xterm-helper-textarea"
  );
  for (let i = 0; i < xtermInputs.length; i += 1) {
    const input = xtermInputs[i]!;
    if (!input.disabled && !isHiddenInsidePane(input, pane)) {
      input.focus();
      return true;
    }
  }

  // 2. Otherwise prefer a visible chat composer textarea
  const composer = pane.querySelector<HTMLTextAreaElement>(
    'textarea[data-gato-chat-composer="true"]'
  );
  if (composer && !composer.disabled && !isHiddenInsidePane(composer, pane)) {
    composer.focus();
    return true;
  }

  // 3. Fallback to any other visible enabled textarea (e.g. inline comment input)
  const anyTextarea = pane.querySelectorAll<HTMLTextAreaElement>("textarea");
  for (let i = 0; i < anyTextarea.length; i += 1) {
    const ta = anyTextarea[i]!;
    if (!ta.disabled && !isHiddenInsidePane(ta, pane)) {
      ta.focus();
      return true;
    }
  }

  // 4. Fallback to the pane container itself (supports Diff/Files/Preview scrolling)
  pane.focus();
  return true;
}
