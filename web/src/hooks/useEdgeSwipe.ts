import { useEffect, useRef } from "react";
import { useIosEdgeSwipeGuard } from "./useIosEdgeSwipeGuard";

interface EdgeSwipeOptions {
  edge: "left" | "right";
  enabled: boolean;
  onSwipe: () => void;
  /** Before invoking onSwipe, blur the currently focused element. */
  blurOnSwipe?: boolean;
  /** Allow the gesture to start anywhere on screen, not just within the edge
   *  zone. Used so a full-width swipe-right opens the sidebar. A larger
   *  horizontal threshold keeps it from firing on incidental drags. */
  anywhere?: boolean;
}

const EDGE_PX = 24;
// iOS reserves a strip on the left for browser / system back navigation. A
// from-anywhere sidebar gesture must leave it alone or both handlers fire.
const SYSTEM_BACK_GUARD_PX = 32;
const THRESHOLD_PX = 60;
// A from-anywhere swipe needs to travel further (and stay clearly horizontal)
// so it doesn't trigger on a stray drag mid-screen.
const ANYWHERE_THRESHOLD_PX = 90;
const VERTICAL_CANCEL_PX = 16;
const MOBILE_BREAKPOINT = 768;

/** Return true when a touch starting at `target` should belong to a nested
 *  horizontal scroll container (wide code block, markdown table) or a range
 *  slider rather than opening a full-width swipe drawer. Only blocks when the
 *  container can still scroll in the swipe direction, matching native iOS
 *  scroll-view + drawer gesture handoff. */
function isInsideHorizontalScroller(target: EventTarget | null, edge: "left" | "right"): boolean {
  let el: HTMLElement | null = target instanceof HTMLElement ? target : null;
  while (el && el !== document.body && el !== document.documentElement) {
    if (el.tagName === "INPUT" && (el as HTMLInputElement).type === "range") {
      return true;
    }
    if (el.scrollWidth > el.clientWidth + 1) {
      const overflowX = window.getComputedStyle(el).overflowX;
      if (overflowX === "auto" || overflowX === "scroll") {
        // Swiping right (edge === "left") scrolls content left; yield if not
        // already at scrollLeft === 0. Swiping left (edge === "right") yields
        // if there is still content to the right.
        if (edge === "left" ? el.scrollLeft > 0 : el.scrollLeft + el.clientWidth < el.scrollWidth - 1) {
          return true;
        }
      }
    }
    el = el.parentElement;
  }
  return false;
}

/**
 * Detect a one-finger swipe that moves horizontally past a threshold. By
 * default the gesture must start in the left/right edge zone (used to open the
 * diff/right panel); with `anywhere`, it may start anywhere on screen (used so
 * a full-width swipe-right opens the sidebar). Mobile-only (below 768px).
 */
export function useEdgeSwipe({ edge, enabled, onSwipe, blurOnSwipe = false, anywhere = false }: EdgeSwipeOptions) {
  useIosEdgeSwipeGuard(enabled && !anywhere);
  const onSwipeRef = useRef(onSwipe);
  useEffect(() => {
    onSwipeRef.current = onSwipe;
  }, [onSwipe]);

  useEffect(() => {
    if (!enabled) return;

    let startX = 0;
    let startY = 0;
    let tracking = false;
    const threshold = anywhere ? ANYWHERE_THRESHOLD_PX : THRESHOLD_PX;

    const onTouchStart = (e: TouchEvent) => {
      if (window.innerWidth >= MOBILE_BREAKPOINT || e.touches.length !== 1) return;
      const t = e.touches[0];
      if (!t) return;
      const inEdge = edge === "left" ? t.clientX <= EDGE_PX : t.clientX >= window.innerWidth - EDGE_PX;
      if (!anywhere && !inEdge) return;
      if (anywhere && edge === "left" && t.clientX <= SYSTEM_BACK_GUARD_PX) return;
      if (anywhere && isInsideHorizontalScroller(e.target, edge)) return;
      tracking = true;
      startX = t.clientX;
      startY = t.clientY;
    };

    const onTouchMove = (e: TouchEvent) => {
      if (!tracking) return;
      if (e.touches.length !== 1) {
        tracking = false;
        return;
      }
      const t = e.touches[0];
      if (!t) return;
      const dx = edge === "left" ? t.clientX - startX : startX - t.clientX;
      const dy = t.clientY - startY;
      if (dx > threshold && Math.abs(dx) > Math.abs(dy)) {
        tracking = false;
        if (blurOnSwipe && document.activeElement instanceof HTMLElement) {
          document.activeElement.blur();
        }
        onSwipeRef.current();
      } else if (Math.abs(dy) > Math.abs(dx) && Math.abs(dy) > VERTICAL_CANCEL_PX) {
        tracking = false;
      }
    };

    const onTouchEnd = () => {
      tracking = false;
    };

    window.addEventListener("touchstart", onTouchStart, { passive: true });
    window.addEventListener("touchmove", onTouchMove, { passive: true });
    window.addEventListener("touchend", onTouchEnd, { passive: true });
    window.addEventListener("touchcancel", onTouchEnd, { passive: true });
    return () => {
      window.removeEventListener("touchstart", onTouchStart);
      window.removeEventListener("touchmove", onTouchMove);
      window.removeEventListener("touchend", onTouchEnd);
      window.removeEventListener("touchcancel", onTouchEnd);
    };
  }, [edge, enabled, blurOnSwipe, anywhere]);
}
