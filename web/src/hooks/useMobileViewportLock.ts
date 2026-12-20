import { useEffect } from "react";

let activeRootLockCount = 0;

/**
 * True while `useMobileViewportLock` is actively locking `#root` to
 * `window.visualViewport` on a touch device. Consumers (ChatFeedView,
 * MobileChatComposer, StructuredViewRoot, LiveTerminalView) check this so they
 * never double-shrink by ALSO applying `paddingBottom: keyboardHeight` on top
 * of an already-shrunk `#root`.
 */
export function isMobileViewportRootLocked(): boolean {
  return (
    activeRootLockCount > 0 &&
    typeof document !== "undefined" &&
    document.documentElement.dataset.mobileVvLocked === "true"
  );
}

function clearVisualViewportVars(): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  delete root.dataset.mobileVvActive;
  root.style.removeProperty("--mobile-vv-top");
  root.style.removeProperty("--mobile-vv-height");
}

function setVisualViewportLockFlag(locked: boolean): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (locked) {
    root.dataset.mobileVvLocked = "true";
  } else {
    delete root.dataset.mobileVvLocked;
  }
}

// The dashboard has no document-level scrolling surface. Keep that invariant
// at the app boundary so a Safari / iOS Standalone PWA gesture or keyboard
// focus adjustment cannot pan a header, chat feed, composer, or toolbar out of
// alignment or leave phantom space at the bottom.
export function useMobileViewportLock() {
  useEffect(() => {
    const media = window.matchMedia?.("(pointer: coarse)");
    if (!media) return;

    const vv = window.visualViewport;
    const hasVvMetrics = () =>
      Boolean(vv && typeof vv.height === "number" && Number.isFinite(vv.height) && vv.height > 0);

    let rafId = 0;
    let orientTimer: ReturnType<typeof setTimeout> | null = null;
    let lastWidth = typeof window !== "undefined" ? window.innerWidth : 0;
    let fullHeight = hasVvMetrics() ? Math.max(window.innerHeight, vv!.height) : window.innerHeight;
    let lockRegistered = false;

    const syncLockFlag = () => {
      const shouldLock = Boolean(media.matches && hasVvMetrics());
      if (shouldLock && !lockRegistered) {
        activeRootLockCount += 1;
        lockRegistered = true;
        setVisualViewportLockFlag(true);
      } else if (!shouldLock && lockRegistered) {
        activeRootLockCount = Math.max(0, activeRootLockCount - 1);
        lockRegistered = false;
        if (activeRootLockCount === 0) {
          setVisualViewportLockFlag(false);
          clearVisualViewportVars();
        }
      }
    };

    const resetDocumentScroll = () => {
      if (!media.matches) return;
      const vvOffsetTop = typeof vv?.offsetTop === "number" ? vv.offsetTop : 0;
      const vvOffsetLeft = typeof vv?.offsetLeft === "number" ? vv.offsetLeft : 0;
      if (
        window.scrollX !== 0 ||
        window.scrollY !== 0 ||
        document.documentElement.scrollTop !== 0 ||
        (document.body?.scrollTop ?? 0) !== 0 ||
        vvOffsetTop > 0 ||
        vvOffsetLeft > 0
      ) {
        window.scrollTo(0, 0);
      }
    };

    const syncVisualViewport = () => {
      syncLockFlag();
      if (!media.matches || !hasVvMetrics()) {
        clearVisualViewportVars();
        return null;
      }

      const currentWidth = window.innerWidth;
      if (Math.abs(currentWidth - lastWidth) > 20) {
        lastWidth = currentWidth;
        fullHeight = Math.max(window.innerHeight, vv!.height);
      }

      const currentVvH = vv!.height;
      if (currentVvH > fullHeight - 50) {
        fullHeight = Math.max(fullHeight, currentVvH);
      }

      const occlusion = fullHeight - currentVvH;
      const vvTop = Math.max(0, Math.round(typeof vv!.offsetTop === "number" ? vv!.offsetTop : 0));
      const vvHeight = Math.round(currentVvH);
      const isVvActive = occlusion > 100 || vvTop > 0;

      const root = document.documentElement;
      if (isVvActive && vvHeight > 0) {
        root.dataset.mobileVvActive = "true";
        root.style.setProperty("--mobile-vv-top", `${vvTop}px`);
        root.style.setProperty("--mobile-vv-height", `${vvHeight}px`);
      } else {
        clearVisualViewportVars();
      }
      return { vvTop, vvHeight };
    };

    const MAX_POLL_FRAMES = 45;
    const MAX_POLL_MS = 450;
    const STABLE_THRESHOLD = 4;

    const startSettlePoll = () => {
      if (rafId !== 0) cancelAnimationFrame(rafId);
      if (!hasVvMetrics()) {
        rafId = requestAnimationFrame(() => {
          rafId = 0;
          resetDocumentScroll();
        });
        return;
      }
      let frameCount = 0;
      let stableCount = 0;
      let prevH = -1;
      let prevTop = -1;
      const startedAt = performance.now();
      const poll = () => {
        rafId = 0;
        frameCount += 1;
        resetDocumentScroll();
        const m = syncVisualViewport();
        if (!m) return;
        if (Math.abs(m.vvHeight - prevH) < 1 && Math.abs(m.vvTop - prevTop) < 1) {
          stableCount += 1;
        } else {
          stableCount = 0;
        }
        prevH = m.vvHeight;
        prevTop = m.vvTop;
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

    // Single shared listener reference for both visualViewport `scroll` and `resize`.
    const onViewportChange = () => {
      resetDocumentScroll();
      syncVisualViewport();
      startSettlePoll();
    };

    const onFocusChange = (e: FocusEvent) => {
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
        startSettlePoll();
      }
    };

    const onOrientationChange = () => {
      fullHeight = 0;
      clearVisualViewportVars();
      if (orientTimer) clearTimeout(orientTimer);
      orientTimer = setTimeout(() => {
        orientTimer = null;
        lastWidth = window.innerWidth;
        fullHeight = hasVvMetrics() ? Math.max(window.innerHeight, vv!.height) : window.innerHeight;
        resetDocumentScroll();
        syncVisualViewport();
      }, 350);
    };

    const onMediaChange = () => {
      resetDocumentScroll();
      syncVisualViewport();
    };

    resetDocumentScroll();
    syncVisualViewport();
    window.addEventListener("scroll", onViewportChange, { passive: true });
    window.addEventListener("resize", onViewportChange, { passive: true });
    window.addEventListener("orientationchange", onOrientationChange);
    document.addEventListener("focusin", onFocusChange);
    document.addEventListener("focusout", onFocusChange);
    vv?.addEventListener("scroll", onViewportChange, { passive: true });
    vv?.addEventListener("resize", onViewportChange);
    media.addEventListener?.("change", onMediaChange);
    return () => {
      if (rafId !== 0) cancelAnimationFrame(rafId);
      if (orientTimer) clearTimeout(orientTimer);
      window.removeEventListener("scroll", onViewportChange);
      window.removeEventListener("resize", onViewportChange);
      window.removeEventListener("orientationchange", onOrientationChange);
      document.removeEventListener("focusin", onFocusChange);
      document.removeEventListener("focusout", onFocusChange);
      vv?.removeEventListener("scroll", onViewportChange);
      vv?.removeEventListener("resize", onViewportChange);
      media.removeEventListener?.("change", onMediaChange);
      if (lockRegistered) {
        activeRootLockCount = Math.max(0, activeRootLockCount - 1);
        lockRegistered = false;
      }
      if (activeRootLockCount === 0) {
        setVisualViewportLockFlag(false);
        clearVisualViewportVars();
      }
    };
  }, []);
}
