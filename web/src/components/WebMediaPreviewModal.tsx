import { useCallback, useEffect, useRef, useState } from "react";
import { Download, ExternalLink, Share2, X, ZoomIn, ZoomOut } from "lucide-react";
import { buildMediaAuthHeaders, buildSessionMediaUrl, detectMediaKind, mediaBasename } from "../lib/media";

interface Props {
  sessionId: string;
  mediaPath: string;
  onClose: () => void;
}

const SWIPE_DISMISS_PX = 110;
const SWIPE_DISMISS_VELOCITY = 0.55;
const DOUBLE_TAP_MS = 320;
const DOUBLE_TAP_DISTANCE_PX = 32;

export function WebMediaPreviewModal({ sessionId, mediaPath, onClose }: Props) {
  const kind = detectMediaKind(mediaPath) ?? "image";
  const name = mediaBasename(mediaPath);
  const directUrl = buildSessionMediaUrl(sessionId, mediaPath);

  const [prevDirectUrl, setPrevDirectUrl] = useState(directUrl);
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(kind !== "video");
  const [error, setError] = useState<string | null>(null);
  const [videoFallbackBlob, setVideoFallbackBlob] = useState<string | null>(null);
  const [zoom, setZoom] = useState<1 | 2>(1);
  const [zoomOrigin, setZoomOrigin] = useState("50% 50%");
  const [dragY, setDragY] = useState(0);
  const [dragging, setDragging] = useState(false);

  const dialogRef = useRef<HTMLDivElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const mediaBlobRef = useRef<Blob | null>(null);
  const videoFallbackControllerRef = useRef<AbortController | null>(null);
  const videoFallbackInFlightRef = useRef(false);
  const swipeRef = useRef<{
    tracking: boolean;
    locked: boolean;
    startX: number;
    startY: number;
    startTime: number;
    lastDy: number;
  }>({ tracking: false, locked: false, startX: 0, startY: 0, startTime: 0, lastDy: 0 });
  const lastTapRef = useRef<{ time: number; x: number; y: number } | null>(null);
  const lastTouchZoomAtRef = useRef(0);

  // Reset per-media state when `sessionId`/`mediaPath` changes while mounted.
  // Adjusting state during render avoids synchronous setState inside effects.
  if (directUrl !== prevDirectUrl) {
    setPrevDirectUrl(directUrl);
    setBlobUrl(null);
    setVideoFallbackBlob(null);
    setError(null);
    setLoading(kind !== "video");
    setZoom(1);
    setZoomOrigin("50% 50%");
    setDragY(0);
    setDragging(false);
  }

  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    dialogRef.current?.focus();
    return () => {
      prev?.focus?.();
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    mediaBlobRef.current = null;
    if (kind === "video") return;
    const controller = new AbortController();
    let createdUrl: string | null = null;

    fetch(directUrl, {
      credentials: "same-origin",
      headers: buildMediaAuthHeaders(),
      signal: controller.signal,
    })
      .then(async (res) => {
        if (!res.ok) {
          const msg = (await res.text().catch(() => "")).trim();
          throw new Error(msg || `Could not load media (HTTP ${res.status})`);
        }
        return res.blob();
      })
      .then((blob) => {
        if (controller.signal.aborted) return;
        createdUrl = URL.createObjectURL(blob);
        if (controller.signal.aborted) {
          URL.revokeObjectURL(createdUrl);
          createdUrl = null;
          return;
        }
        mediaBlobRef.current = blob;
        setBlobUrl(createdUrl);
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted) return;
        setError(err instanceof Error ? err.message : "Failed to load media file");
        setLoading(false);
      });

    return () => {
      controller.abort();
      mediaBlobRef.current = null;
      if (createdUrl) {
        URL.revokeObjectURL(createdUrl);
        createdUrl = null;
      }
    };
  }, [directUrl, kind]);

  useEffect(() => {
    return () => {
      videoFallbackControllerRef.current?.abort();
      videoFallbackControllerRef.current = null;
      videoFallbackInFlightRef.current = false;
    };
  }, [directUrl]);

  useEffect(() => {
    return () => {
      if (videoFallbackBlob) URL.revokeObjectURL(videoFallbackBlob);
    };
  }, [videoFallbackBlob]);

  const handleVideoError = () => {
    // Guard against concurrent double onError firing while a fallback fetch is in flight.
    if (videoFallbackInFlightRef.current) return;
    // If cookie auth wasn't attached on a token-header-only or device-bound session,
    // retry via authenticated fetch -> blob URL so playback still works smoothly.
    if (videoFallbackBlob) {
      setError("Could not play this video format in browser.");
      return;
    }
    const controller = new AbortController();
    videoFallbackControllerRef.current = controller;
    videoFallbackInFlightRef.current = true;
    setLoading(true);
    fetch(directUrl, {
      credentials: "same-origin",
      headers: buildMediaAuthHeaders(),
      signal: controller.signal,
    })
      .then(async (res) => {
        if (!res.ok) throw new Error(`Video unavailable (HTTP ${res.status})`);
        return res.blob();
      })
      .then((blob) => {
        videoFallbackInFlightRef.current = false;
        if (controller.signal.aborted) return;
        const created = URL.createObjectURL(blob);
        if (controller.signal.aborted) {
          URL.revokeObjectURL(created);
          return;
        }
        mediaBlobRef.current = blob;
        setVideoFallbackBlob(created);
        setLoading(false);
      })
      .catch((err: unknown) => {
        videoFallbackInFlightRef.current = false;
        if (controller.signal.aborted) return;
        setError(err instanceof Error ? err.message : "Failed to load video");
        setLoading(false);
      });
  };

  const toggleImageZoom = useCallback((clientX?: number, clientY?: number, target?: HTMLElement | null) => {
    setZoom((prev) => {
      if (prev === 2) {
        setZoomOrigin("50% 50%");
        return 1;
      }
      if (clientX !== undefined && clientY !== undefined && target) {
        const rect = target.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0) {
          const pctX = Math.max(0, Math.min(100, ((clientX - rect.left) / rect.width) * 100));
          const pctY = Math.max(0, Math.min(100, ((clientY - rect.top) / rect.height) * 100));
          setZoomOrigin(`${pctX.toFixed(1)}% ${pctY.toFixed(1)}%`);
        }
      } else {
        setZoomOrigin("50% 50%");
      }
      return 2;
    });
  }, []);

  const handleImageDoubleClick = useCallback(
    (e: React.MouseEvent<HTMLImageElement>) => {
      e.stopPropagation();
      // Ignore synthetic dblclick immediately following a touch double-tap toggle.
      if (performance.now() - lastTouchZoomAtRef.current < 400) return;
      toggleImageZoom(e.clientX, e.clientY, e.currentTarget);
    },
    [toggleImageZoom],
  );

  const handleImageTouchEnd = useCallback(
    (e: React.TouchEvent<HTMLImageElement>) => {
      if (swipeRef.current.locked) return;
      const touch = e.changedTouches[0];
      if (!touch) return;
      const now = performance.now();
      const prev = lastTapRef.current;
      if (
        prev &&
        now - prev.time <= DOUBLE_TAP_MS &&
        Math.hypot(touch.clientX - prev.x, touch.clientY - prev.y) <= DOUBLE_TAP_DISTANCE_PX
      ) {
        lastTapRef.current = null;
        lastTouchZoomAtRef.current = now;
        toggleImageZoom(touch.clientX, touch.clientY, e.currentTarget);
      } else {
        lastTapRef.current = { time: now, x: touch.clientX, y: touch.clientY };
      }
    },
    [toggleImageZoom],
  );

  const handleSwipeTouchStart = useCallback(
    (e: React.TouchEvent<HTMLDivElement>) => {
      e.stopPropagation();
      if (zoom !== 1 || e.touches.length !== 1) {
        swipeRef.current.tracking = false;
        swipeRef.current.locked = false;
        return;
      }
      const viewport = viewportRef.current;
      if (viewport && viewport.scrollTop > 0) {
        swipeRef.current.tracking = false;
        swipeRef.current.locked = false;
        return;
      }
      const touch = e.touches[0];
      if (!touch) return;
      swipeRef.current = {
        tracking: true,
        locked: false,
        startX: touch.clientX,
        startY: touch.clientY,
        startTime: performance.now(),
        lastDy: 0,
      };
    },
    [zoom],
  );

  const handleSwipeTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    e.stopPropagation();
    const state = swipeRef.current;
    if (!state.tracking) return;
    if (e.touches.length !== 1) {
      state.tracking = false;
      state.locked = false;
      setDragging(false);
      setDragY(0);
      return;
    }
    const touch = e.touches[0];
    if (!touch) return;
    const dx = touch.clientX - state.startX;
    const dy = touch.clientY - state.startY;
    if (!state.locked) {
      if (Math.abs(dx) > 14 && Math.abs(dx) >= Math.abs(dy)) {
        state.tracking = false;
        return;
      }
      if (dy > 12 && dy > Math.abs(dx) * 1.2) {
        state.locked = true;
        setDragging(true);
      } else if (dy < -12) {
        state.tracking = false;
        return;
      } else {
        return;
      }
    }
    const nextDy = Math.max(0, dy);
    state.lastDy = nextDy;
    setDragY(nextDy);
  }, []);

  const handleSwipeTouchEnd = useCallback(
    (e: React.TouchEvent<HTMLDivElement>) => {
      e.stopPropagation();
      const state = swipeRef.current;
      if (!state.tracking) return;
      const wasLocked = state.locked;
      const dy = state.lastDy;
      const elapsed = Math.max(1, performance.now() - state.startTime);
      const velocity = dy / elapsed;
      state.tracking = false;
      state.locked = false;
      state.lastDy = 0;
      setDragging(false);
      if (!wasLocked) return;
      if (dy >= SWIPE_DISMISS_PX || velocity >= SWIPE_DISMISS_VELOCITY) {
        setDragY(0);
        onClose();
      } else {
        setDragY(0);
      }
    },
    [onClose],
  );

  const canNativeShare = typeof navigator !== "undefined" && typeof navigator.share === "function";

  const handleShare = useCallback(async () => {
    if (typeof navigator === "undefined" || typeof navigator.share !== "function") return;
    try {
      const blob = mediaBlobRef.current;
      if (blob && typeof File !== "undefined") {
        const file = new File([blob], name, { type: blob.type || "application/octet-stream" });
        if (typeof navigator.canShare === "function" && navigator.canShare({ files: [file] })) {
          await navigator.share({ files: [file], title: name });
          return;
        }
      }
      const shareUrl =
        typeof window !== "undefined" ? new URL(directUrl, window.location.origin).toString() : directUrl;
      await navigator.share({ title: name, url: shareUrl });
    } catch {
      // User dismissed native share sheet or platform rejected share.
    }
  }, [directUrl, name]);

  const badgeClass =
    kind === "image"
      ? "bg-emerald-500/20 text-emerald-300 border-emerald-500/30"
      : kind === "pdf"
        ? "bg-amber-500/20 text-amber-300 border-amber-500/30"
        : "bg-sky-500/20 text-sky-300 border-sky-500/30";
  const badgeText = kind === "image" ? "IMG" : kind === "pdf" ? "PDF" : "VID";
  const downloadHref = blobUrl ?? videoFallbackBlob ?? directUrl;
  const backdropAlpha = Math.max(0.15, 0.9 * (1 - Math.min(dragY, 360) / 360));

  return (
    <div
      ref={dialogRef}
      tabIndex={-1}
      data-local-keyboard-scope
      data-no-swipe-drawer="true"
      data-testid="media-preview-modal"
      role="dialog"
      aria-modal="true"
      aria-label={`Preview ${name}`}
      style={{ backgroundColor: `rgba(0, 0, 0, ${backdropAlpha.toFixed(3)})` }}
      className="fixed inset-0 z-[95] flex flex-col animate-fade-in outline-none"
      onClick={onClose}
      onTouchStart={handleSwipeTouchStart}
      onTouchMove={handleSwipeTouchMove}
      onTouchEnd={handleSwipeTouchEnd}
      onTouchCancel={handleSwipeTouchEnd}
    >
      {/* Top header bar with full iOS safe-area top/left/right clearance */}
      <div
        style={{
          paddingTop: "max(0.625rem, env(safe-area-inset-top, 0px))",
          paddingLeft: "max(0.75rem, env(safe-area-inset-left, 0px))",
          paddingRight: "max(0.75rem, env(safe-area-inset-right, 0px))",
        }}
        className="flex flex-col border-b border-surface-700/60 bg-surface-900/95 pb-2.5 backdrop-blur-md shrink-0"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mx-auto mb-1.5 h-1 w-9 rounded-full bg-surface-600/80 sm:hidden" aria-hidden="true" />
        <div className="flex items-center gap-2">
          <span className={`px-1.5 py-0.5 text-[10px] font-semibold rounded border shrink-0 ${badgeClass}`}>
            {badgeText}
          </span>
          <span className="truncate text-sm font-medium text-text-primary flex-1 min-w-0" title={mediaPath}>
            {name}
          </span>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close media preview"
            className="inline-flex h-9 w-9 items-center justify-center rounded-lg border border-surface-700 bg-surface-800 text-text-secondary hover:text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Media viewport stage with 1:1 swipe-down tracking */}
      <div
        ref={viewportRef}
        data-testid="media-preview-stage"
        style={{
          paddingLeft: "max(0.5rem, env(safe-area-inset-left, 0px))",
          paddingRight: "max(0.5rem, env(safe-area-inset-right, 0px))",
          transform: dragY > 0 ? `translate3d(0, ${dragY}px, 0)` : undefined,
          transition: dragging ? "none" : "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
        }}
        className="flex-1 min-h-0 flex items-center justify-center py-2 sm:py-4 overflow-auto"
        onClick={(e) => e.stopPropagation()}
      >
        {loading && !error && <div className="text-sm text-text-dim animate-pulse">Loading {name}…</div>}
        {error && (
          <div className="max-w-md rounded-xl border border-surface-700 bg-surface-900 p-4 text-center">
            <p className="text-sm font-medium text-red-400 mb-1">Unable to preview media</p>
            <p className="text-xs text-text-dim break-all">{error}</p>
            <p className="mt-2 text-[11px] text-text-dim font-mono break-all">{mediaPath}</p>
          </div>
        )}
        {!loading && !error && kind === "image" && blobUrl && (
          <img
            src={blobUrl}
            alt={name}
            data-zoom={String(zoom)}
            onDoubleClick={handleImageDoubleClick}
            onTouchEnd={handleImageTouchEnd}
            style={{
              transform: zoom === 2 ? "scale(2)" : undefined,
              transformOrigin: zoomOrigin,
            }}
            className={`max-h-full max-w-full rounded-md object-contain shadow-2xl transition-transform duration-200 select-none ${
              zoom === 2 ? "cursor-zoom-out" : "cursor-zoom-in"
            }`}
          />
        )}
        {!error && kind === "video" && (
          <video
            src={videoFallbackBlob ?? directUrl}
            controls
            playsInline
            autoPlay
            muted
            preload="metadata"
            onError={handleVideoError}
            className="max-h-full max-w-full rounded-md bg-black shadow-2xl"
          />
        )}
        {!loading && !error && kind === "pdf" && blobUrl && (
          <div className="flex h-full w-full flex-col items-center gap-2">
            <iframe
              src={blobUrl}
              title={name}
              className="h-full w-full flex-1 rounded-md border border-surface-700/60 bg-white"
            />
          </div>
        )}
      </div>

      {/* Bottom action bar with full iOS safe-area bottom/left/right clearance */}
      <div
        data-testid="media-preview-actions"
        style={{
          paddingBottom: "max(0.75rem, env(safe-area-inset-bottom, 0px))",
          paddingLeft: "max(0.75rem, env(safe-area-inset-left, 0px))",
          paddingRight: "max(0.75rem, env(safe-area-inset-right, 0px))",
        }}
        className="flex shrink-0 flex-wrap items-center justify-center gap-2 border-t border-surface-700/60 bg-surface-900/95 pt-2.5 backdrop-blur-md"
        onClick={(e) => e.stopPropagation()}
      >
        {kind === "pdf" ? (
          <a
            href={downloadHref}
            target="_blank"
            rel="noopener noreferrer"
            className="inline-flex min-h-10 items-center gap-1.5 rounded-full bg-brand-600 px-4 py-2 text-xs font-semibold text-white shadow active:bg-brand-700 touch-manipulation"
            title="Open full multi-page PDF"
          >
            <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
            <span>Open Full PDF</span>
          </a>
        ) : (
          <a
            href={downloadHref}
            target="_blank"
            rel="noopener noreferrer"
            className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3.5 py-2 text-xs font-medium text-text-secondary hover:text-text-primary active:bg-surface-700 touch-manipulation"
            title="Open in new tab"
          >
            <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
            <span>Open</span>
          </a>
        )}

        {kind === "image" && !loading && !error && blobUrl && (
          <button
            type="button"
            onClick={() => toggleImageZoom()}
            aria-label={zoom === 2 ? "Zoom out to 1x" : "Zoom in to 2x"}
            className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3.5 py-2 text-xs font-medium text-text-secondary hover:text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
          >
            {zoom === 2 ? (
              <ZoomOut className="h-3.5 w-3.5" aria-hidden="true" />
            ) : (
              <ZoomIn className="h-3.5 w-3.5" aria-hidden="true" />
            )}
            <span>{zoom === 2 ? "1x" : "2x"}</span>
          </button>
        )}

        {canNativeShare && (
          <button
            type="button"
            onClick={() => void handleShare()}
            aria-label={`Share ${name}`}
            className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3.5 py-2 text-xs font-medium text-text-secondary hover:text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
          >
            <Share2 className="h-3.5 w-3.5" aria-hidden="true" />
            <span>Share</span>
          </button>
        )}

        <a
          href={downloadHref}
          download={name}
          className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3.5 py-2 text-xs font-medium text-text-secondary hover:text-text-primary active:bg-surface-700 touch-manipulation"
          title="Download"
        >
          <Download className="h-3.5 w-3.5" aria-hidden="true" />
          <span>Download</span>
        </a>
      </div>
    </div>
  );
}
