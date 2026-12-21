import { useEffect } from "react";

const MOBILE_BREAKPOINT = 768;

/**
 * Width (in CSS px) of iOS WebKit's native screen-edge back/forward navigation
 * gesture strip on the left and right edges of the viewport.
 */
export const IOS_EDGE_GUARD_PX = 24;

const INTERACTIVE_SELECTOR = [
  "button",
  "a",
  "input",
  "textarea",
  "select",
  "label",
  "summary",
  '[role="button"]',
  '[role="link"]',
  '[role="tab"]',
  '[role="menuitem"]',
  '[role="switch"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[contenteditable="true"]',
  '[contenteditable=""]',
].join(", ");

function resolveElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
}

/**
 * Return true when a single-finger touch starts inside iOS WebKit's native
 * edge-swipe Back/Forward strip (`<= 24px` from left edge or `<= 24px` from
 * right edge) on a non-interactive surface.
 *
 * Interactive controls (`<button>`, `<a>`, `<input>`, `<textarea>`, `<select>`,
 * ARIA buttons/tabs, etc.) are intentionally excluded so taps near the edges
 * (such as the top-left `<` back button or bottom-nav tabs) still fire `click`
 * and receive focus normally.
 */
export function shouldSuppressIosEdgeSwipe(e: TouchEvent): boolean {
  if (typeof window === "undefined" || window.innerWidth >= MOBILE_BREAKPOINT) return false;
  if (e.touches.length !== 1) return false;
  const touch = e.touches[0];
  if (!touch) return false;

  const x = touch.clientX;
  const inLeftEdge = x <= IOS_EDGE_GUARD_PX;
  const inRightEdge = x >= window.innerWidth - IOS_EDGE_GUARD_PX;
  if (!inLeftEdge && !inRightEdge) return false;

  const el = resolveElement(e.target);
  if (el?.closest(INTERACTIVE_SELECTOR)) return false;

  return true;
}

let activeGuardCount = 0;

function onWindowTouchStart(e: TouchEvent): void {
  if (!e.cancelable) return;
  if (shouldSuppressIosEdgeSwipe(e)) {
    e.preventDefault();
  }
}

/**
 * Suppress iOS Safari / iOS Standalone PWA's native edge-swipe Back/Forward
 * browser navigation so in-app swipe gestures (left channel drawer, swipe-back
 * in Diff/Files/Hub/Settings) never simultaneously trigger "go back to previous
 * website".
 *
 * Reference-counted so mounting the guard at App root plus inside standalone
 * mobile swipe surfaces attaches at most one non-passive capture `touchstart`
 * listener on `window`.
 */
export function useIosEdgeSwipeGuard(enabled = true): void {
  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    if (activeGuardCount === 0) {
      window.addEventListener("touchstart", onWindowTouchStart, { passive: false, capture: true });
    }
    activeGuardCount += 1;
    return () => {
      activeGuardCount = Math.max(0, activeGuardCount - 1);
      if (activeGuardCount === 0) {
        window.removeEventListener("touchstart", onWindowTouchStart, { capture: true });
      }
    };
  }, [enabled]);
}
