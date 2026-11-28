import { useEffect } from "react";

// The dashboard has no document-level scrolling surface. Keep that invariant
// at the app boundary so a Safari gesture or focus adjustment cannot move a
// terminal, composer, or toolbar as a single page-sized sheet.
export function useMobileViewportLock() {
  useEffect(() => {
    const media = window.matchMedia?.("(pointer: coarse)");
    if (!media) return;

    let rafId = 0;
    const resetDocumentScroll = () => {
      if (!media.matches) return;
      if (
        window.scrollX !== 0 ||
        window.scrollY !== 0 ||
        document.documentElement.scrollTop !== 0 ||
        (document.body?.scrollTop ?? 0) !== 0
      ) {
        window.scrollTo(0, 0);
      }
    };

    const onScroll = () => {
      resetDocumentScroll();
      if (rafId !== 0) cancelAnimationFrame(rafId);
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        resetDocumentScroll();
      });
    };

    const vv = window.visualViewport;
    resetDocumentScroll();
    window.addEventListener("scroll", onScroll, { passive: true });
    vv?.addEventListener("scroll", onScroll, { passive: true });
    media.addEventListener?.("change", resetDocumentScroll);
    return () => {
      if (rafId !== 0) cancelAnimationFrame(rafId);
      window.removeEventListener("scroll", onScroll);
      vv?.removeEventListener("scroll", onScroll);
      media.removeEventListener?.("change", resetDocumentScroll);
    };
  }, []);
}
