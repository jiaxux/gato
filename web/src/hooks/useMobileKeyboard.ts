import { useSyncExternalStore } from "react";
import { isIOS, isStandalone } from "../lib/platform";

// Tracks soft-keyboard state on touch devices via visualViewport.
//
// keyboardOpen flips as soon as the visual viewport is occluded enough to
// be a keyboard (not a URL bar nudge). The structured-view and chat composers
// use it for layout posture. (Terminal surfaces derive their open/closed
// state from input focus instead, which is exact.)
//
// keyboardHeight is the bottom inset needed to keep content above the
// keyboard on iOS regular Safari, the one platform where the layout
// viewport does not shrink with the keyboard; it stays 0 on iOS PWA /
// iOS 26 Safari / Android Chrome, where `100dvh` / `innerHeight` shrinks
// natively and the visualViewport-locked root shell already accounts for it.
//
// iosPwaAccessoryOverlap is true specifically when running as an installed iOS
// Standalone Home Screen PWA whose layout viewport shrank for the keyboard keys
// (innerHeight ≈ visualViewport.height) without subtracting the floating iOS
// keyboard input accessory bar (< > ✓, ~44px).
//
// Shared as a ref-counted module-level singleton so every mounted consumer
// (StructuredViewRoot, StructuredView, Composer, ChatFeedView, ChatComposer,
// MobileChatComposer, TerminalView, etc.) reuses one matchMedia + visualViewport
// listener set and one rAF poll loop.

/** Standard height (px) of the floating iOS keyboard accessory bar (< > ✓ / AutoFill). */
export const IOS_PWA_ACCESSORY_BAR_PX = 44;

export interface MobileKeyboardSnapshot {
  isMobile: boolean;
  keyboardOpen: boolean;
  keyboardHeight: number;
  viewportHeight: number;
  viewportOffsetTop: number;
  iosPwaAccessoryOverlap: boolean;
}

const SERVER_SNAPSHOT: MobileKeyboardSnapshot = {
  isMobile: false,
  keyboardOpen: false,
  keyboardHeight: 0,
  viewportHeight: 0,
  viewportOffsetTop: 0,
  iosPwaAccessoryOverlap: false,
};

function readIsMobile(): boolean {
  return typeof window !== "undefined" && Boolean(window.matchMedia?.("(pointer: coarse)").matches);
}

let snapshot: MobileKeyboardSnapshot = {
  isMobile: false,
  keyboardOpen: false,
  keyboardHeight: 0,
  viewportHeight: 0,
  viewportOffsetTop: 0,
  iosPwaAccessoryOverlap: false,
};

const subscribers = new Set<() => void>();
let teardownMatchMedia: (() => void) | null = null;
let teardownViewport: (() => void) | null = null;

function notifySubscribers(): void {
  for (const listener of subscribers) listener();
}

function updateSnapshot(partial: Partial<MobileKeyboardSnapshot>, notify = true): void {
  const nextIsMobile = partial.isMobile ?? snapshot.isMobile;
  const nextKeyboardOpen = partial.keyboardOpen ?? snapshot.keyboardOpen;
  const nextKeyboardHeight = partial.keyboardHeight ?? snapshot.keyboardHeight;
  const nextViewportHeight = partial.viewportHeight ?? snapshot.viewportHeight;
  const nextViewportOffsetTop = partial.viewportOffsetTop ?? snapshot.viewportOffsetTop;
  const nextIosPwaAccessoryOverlap = partial.iosPwaAccessoryOverlap ?? snapshot.iosPwaAccessoryOverlap;
  if (
    nextIsMobile === snapshot.isMobile &&
    nextKeyboardOpen === snapshot.keyboardOpen &&
    nextKeyboardHeight === snapshot.keyboardHeight &&
    nextViewportHeight === snapshot.viewportHeight &&
    nextViewportOffsetTop === snapshot.viewportOffsetTop &&
    nextIosPwaAccessoryOverlap === snapshot.iosPwaAccessoryOverlap
  ) {
    return;
  }
  snapshot = {
    isMobile: nextIsMobile,
    keyboardOpen: nextKeyboardOpen,
    keyboardHeight: nextKeyboardHeight,
    viewportHeight: nextViewportHeight,
    viewportOffsetTop: nextViewportOffsetTop,
    iosPwaAccessoryOverlap: nextIosPwaAccessoryOverlap,
  };
  if (notify) notifySubscribers();
}

function detachViewportListeners(): void {
  if (!teardownViewport) return;
  const cleanup = teardownViewport;
  teardownViewport = null;
  cleanup();
}

function attachViewportListeners(notifyInitialMeasure: boolean): void {
  if (teardownViewport || typeof window === "undefined") return;
  const vv = window.visualViewport;
  if (!vv) return;

  let rafId = 0;
  let stableCount = 0;
  let lastOcclusion = 0;
  let lastWidth = window.innerWidth;
  let fullHeight = Math.max(window.innerHeight, vv.height);
  let lastOpen = snapshot.keyboardOpen;
  let lastPadding = snapshot.keyboardHeight;
  let lastVvHeight = snapshot.viewportHeight;
  let lastVvOffsetTop = snapshot.viewportOffsetTop;
  let lastAccessoryOverlap = snapshot.iosPwaAccessoryOverlap;

  const readSafeBottom = () =>
    parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--safe-area-bottom")) || 0;
  let safeBottom = readSafeBottom();

  const measure = (notify = true) => {
    const currentWidth = window.innerWidth;
    if (Math.abs(currentWidth - lastWidth) > 20) {
      lastWidth = currentWidth;
      fullHeight = Math.max(window.innerHeight, vv.height);
    }

    const currentVvH = vv.height;
    const currentVvTop = Math.max(0, Math.round(typeof vv.offsetTop === "number" ? vv.offsetTop : 0));
    const roundedVvH = Math.round(currentVvH);

    if (currentVvH > fullHeight - 50) {
      fullHeight = Math.max(fullHeight, currentVvH);
    }

    const totalOcclusion = fullHeight - currentVvH;
    const open = totalOcclusion > 100;

    // Round to whole CSS pixels so 3x Retina fractional viewport heights
    // never trigger redundant layout/state jitter mid-animation.
    const layoutGap = Math.max(0, window.innerHeight - currentVvH);
    const padding = open ? Math.round(Math.max(0, layoutGap - safeBottom)) : 0;
    const accessoryOverlap = open && isIOS() && isStandalone() && layoutGap < 20;

    if (
      open !== lastOpen ||
      padding !== lastPadding ||
      roundedVvH !== lastVvHeight ||
      currentVvTop !== lastVvOffsetTop ||
      accessoryOverlap !== lastAccessoryOverlap
    ) {
      lastOpen = open;
      lastPadding = padding;
      lastVvHeight = roundedVvH;
      lastVvOffsetTop = currentVvTop;
      lastAccessoryOverlap = accessoryOverlap;
      stableCount = 0;
      updateSnapshot(
        {
          keyboardOpen: open,
          keyboardHeight: padding,
          viewportHeight: roundedVvH,
          viewportOffsetTop: currentVvTop,
          iosPwaAccessoryOverlap: accessoryOverlap,
        },
        notify,
      );
    }

    return totalOcclusion;
  };

  // Budget polling for both 60Hz and 120Hz ProMotion: 45 frames covers the
  // full ~300ms iOS keyboard slide at 120Hz (375ms), while MAX_POLL_MS keeps
  // 60Hz displays from polling beyond 450ms.
  const MAX_POLL_FRAMES = 45;
  const MAX_POLL_MS = 450;
  const STABLE_THRESHOLD = 4;
  const startPolling = () => {
    cancelAnimationFrame(rafId);
    stableCount = 0;
    let frameCount = 0;
    const startedAt = performance.now();
    const poll = () => {
      frameCount++;
      const occlusion = measure(true);
      if (Math.abs(occlusion - lastOcclusion) < 1) {
        stableCount++;
      } else {
        stableCount = 0;
      }
      lastOcclusion = occlusion;
      if (
        stableCount < STABLE_THRESHOLD &&
        frameCount < MAX_POLL_FRAMES &&
        performance.now() - startedAt < MAX_POLL_MS
      ) {
        rafId = requestAnimationFrame(poll);
      }
    };
    rafId = requestAnimationFrame(poll);
  };

  const handleViewportChange = () => {
    measure(true);
    startPolling();
  };

  const handleFocusChange = (e: FocusEvent) => {
    const tag = (e.target as HTMLElement)?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      startPolling();
    }
  };

  let orientTimer: ReturnType<typeof setTimeout> | null = null;
  const handleOrientationChange = () => {
    fullHeight = 0;
    if (orientTimer) clearTimeout(orientTimer);
    orientTimer = setTimeout(() => {
      safeBottom = readSafeBottom();
      lastWidth = window.innerWidth;
      fullHeight = Math.max(window.innerHeight, vv.height);
      measure(true);
    }, 500);
  };

  measure(notifyInitialMeasure);
  vv.addEventListener("resize", handleViewportChange);
  vv.addEventListener("scroll", handleViewportChange, { passive: true });
  document.addEventListener("focusin", handleFocusChange);
  document.addEventListener("focusout", handleFocusChange);
  window.addEventListener("orientationchange", handleOrientationChange);
  window.addEventListener("scroll", handleViewportChange, { passive: true });

  teardownViewport = () => {
    cancelAnimationFrame(rafId);
    if (orientTimer) clearTimeout(orientTimer);
    vv.removeEventListener("resize", handleViewportChange);
    vv.removeEventListener("scroll", handleViewportChange);
    document.removeEventListener("focusin", handleFocusChange);
    document.removeEventListener("focusout", handleFocusChange);
    window.removeEventListener("orientationchange", handleOrientationChange);
    window.removeEventListener("scroll", handleViewportChange);
  };
}

function attachSingleton(): void {
  if (typeof window === "undefined") return;
  const initialIsMobile = readIsMobile();
  updateSnapshot(
    {
      isMobile: initialIsMobile,
      keyboardOpen: false,
      keyboardHeight: 0,
      viewportHeight: 0,
      viewportOffsetTop: 0,
      iosPwaAccessoryOverlap: false,
    },
    false,
  );
  if (window.matchMedia) {
    const mql = window.matchMedia("(pointer: coarse)");
    const onChange = () => {
      if (mql.matches) {
        updateSnapshot({ isMobile: true }, true);
        attachViewportListeners(true);
      } else {
        // Leaving mobile mode: tear down viewport listeners and clear any
        // keyboard metrics so stale padding from a prior keyboard session
        // can't survive on a now-desktop layout.
        detachViewportListeners();
        updateSnapshot(
          {
            isMobile: false,
            keyboardOpen: false,
            keyboardHeight: 0,
            viewportHeight: 0,
            viewportOffsetTop: 0,
            iosPwaAccessoryOverlap: false,
          },
          true,
        );
      }
    };
    mql.addEventListener?.("change", onChange);
    teardownMatchMedia = () => {
      mql.removeEventListener?.("change", onChange);
    };
  }
  if (initialIsMobile) {
    attachViewportListeners(false);
  }
}

function detachSingleton(): void {
  detachViewportListeners();
  if (teardownMatchMedia) {
    const cleanup = teardownMatchMedia;
    teardownMatchMedia = null;
    cleanup();
  }
  updateSnapshot(
    {
      keyboardOpen: false,
      keyboardHeight: 0,
      viewportHeight: 0,
      viewportOffsetTop: 0,
      iosPwaAccessoryOverlap: false,
    },
    false,
  );
}

function subscribe(listener: () => void): () => void {
  const wasEmpty = subscribers.size === 0;
  subscribers.add(listener);
  if (wasEmpty) {
    attachSingleton();
  }
  return () => {
    subscribers.delete(listener);
    if (subscribers.size === 0) {
      detachSingleton();
    }
  };
}

function getSnapshot(): MobileKeyboardSnapshot {
  // While idle (no active subscribers), sync `isMobile` lazily so the first
  // render matches the current media query without requiring a post-mount flip.
  if (subscribers.size === 0) {
    const isMobile = readIsMobile();
    if (
      snapshot.isMobile !== isMobile ||
      snapshot.keyboardOpen ||
      snapshot.keyboardHeight !== 0 ||
      snapshot.viewportHeight !== 0 ||
      snapshot.viewportOffsetTop !== 0 ||
      snapshot.iosPwaAccessoryOverlap
    ) {
      snapshot = {
        isMobile,
        keyboardOpen: false,
        keyboardHeight: 0,
        viewportHeight: 0,
        viewportOffsetTop: 0,
        iosPwaAccessoryOverlap: false,
      };
    }
  }
  return snapshot;
}

function getServerSnapshot(): MobileKeyboardSnapshot {
  return SERVER_SNAPSHOT;
}

export function useMobileKeyboard(): MobileKeyboardSnapshot {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
