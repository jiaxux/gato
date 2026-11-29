/**
 * Orca-inspired inline Image, PDF, and Video visualization cards + shared
 * fullscreen `MediaLightboxModal` (with zoom/pan & gallery carousel) for Gato
 * Desktop's Liquid Glass chat UI.
 *
 * - Reactively upgrades media URLs from `gato-media://` to the authenticated
 *   loopback HTTP/1.1 Range server (`http://127.0.0.1:<port>/media`) via
 *   `subscribeMediaServerConfig`, preserving `#page=N` PDF fragments and
 *   `modifiedMs` cache-busting.
 * - Supports `hideIfMissing` (zero broken clutter for inferred backtick/bare
 *   filenames) and Remote SSH sessions (`SSH · <host>` pill with Copy Path &
 *   Copy `scp`).
 * - Images: Dark / Light / Checkerboard background toggle (essential for
 *   transparent matplotlib/LaTeX PNGs & SVGs), Copy Image (canvas PNG ->
 *   ClipboardItem), Reveal in Finder, Open in Preview (`"default"`), and
 *   zoomable/pannable gallery lightbox.
 * - PDFs: Native macOS PDFKit over loopback HTTP with `#page=N`, subtle loading
 *   shimmer, Compact (420px) / Tall (720px) toggle, Fullscreen (86vh), and
 *   automatic `fetch -> URL.createObjectURL(blob)` fallback with strict revoke
 *   cleanup.
 * - Videos: Native HTML5 `<video controls playsInline preload="metadata">` over
 *   HTTP 206 Range streaming, playback speed (`0.5x`–`2x`), Loop toggle,
 *   resolution + duration pill, `currentTime` handoff to lightbox, and friendly
 *   codec-fallback CTA for `.mkv`/`.avi`.
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
  type WheelEvent as ReactWheelEvent,
} from "react";
import { createPortal } from "react-dom";
import {
  Check,
  ChevronLeft,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  ClipboardCopy,
  Copy,
  ExternalLink,
  FileText,
  Film,
  FolderOpen,
  Grid2x2,
  Image as ImageIcon,
  Maximize2,
  Moon,
  Repeat,
  Server,
  Sun,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { gatoIpc } from "../lib/ipc";
import {
  buildGatoMediaUrl,
  detectMediaKind,
  extractMediaFilename,
  formatFileSize,
  isDangerousMediaUrl,
  isRemoteMediaUrl,
  resolveLocalMediaSafe,
  splitMediaFragment,
  subscribeMediaServerConfig,
  type LocalMediaInfo,
  type MediaKind,
} from "../lib/mediaUrl";

export type ImageBgMode = "dark" | "light" | "checkerboard";

export interface MediaGalleryItem {
  src: string;
  kind: MediaKind;
  title?: string;
  sessionRoot?: string;
  artifactDir?: string;
  cacheBust?: number;
}

export interface InlineMediaCardProps {
  src: string;
  alt?: string;
  kind?: MediaKind;
  sessionRoot?: string;
  artifactDir?: string;
  hideIfMissing?: boolean;
  sshHost?: string;
  onInspectGallery?: (src: string) => void;
  onOpenFile?: (path: string) => void;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<LocalMediaInfo>;
  className?: string;
}

export interface MediaLightboxModalProps {
  open: boolean;
  kind: MediaKind;
  mediaUrl: string;
  filename: string;
  displayPath: string;
  sizeLabel?: string;
  dimensionsLabel?: string;
  items?: MediaGalleryItem[];
  initialIndex?: number;
  initialVideoTime?: number;
  onClose: () => void;
  onOpenExternal: (path?: string) => void;
  onRevealInFinder?: (path?: string) => void;
}

const VIDEO_PLAYBACK_RATES = [0.5, 1, 1.25, 1.5, 2] as const;
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 4;
const ZOOM_STEP = 0.25;

async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to execCommand fallback
  }
  try {
    if (typeof document !== "undefined") {
      const el = document.createElement("textarea");
      el.value = text;
      el.setAttribute("readonly", "");
      el.style.position = "fixed";
      el.style.opacity = "0";
      document.body.appendChild(el);
      el.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(el);
      return ok;
    }
  } catch {
    // Ignore clipboard error
  }
  return false;
}

async function copyImageToClipboard(
  imgEl: HTMLImageElement | null,
  mediaUrl: string,
): Promise<boolean> {
  if (
    typeof navigator === "undefined" ||
    !navigator.clipboard?.write ||
    typeof ClipboardItem === "undefined"
  ) {
    return false;
  }

  // Primary path: render loaded <img> to offscreen canvas as PNG Blob
  if (
    imgEl &&
    typeof document !== "undefined" &&
    imgEl.naturalWidth > 0 &&
    imgEl.naturalHeight > 0
  ) {
    try {
      const canvas = document.createElement("canvas");
      canvas.width = imgEl.naturalWidth;
      canvas.height = imgEl.naturalHeight;
      const ctx = canvas.getContext("2d");
      if (ctx) {
        ctx.drawImage(imgEl, 0, 0);
        const blob = await new Promise<Blob | null>((resolve) =>
          canvas.toBlob((b) => resolve(b), "image/png"),
        );
        if (blob) {
          await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
          return true;
        }
      }
    } catch {
      // Canvas tainted or unsupported; try fetch fallback below
    }
  }

  // Fallback: fetch directly if PNG
  if (mediaUrl) {
    try {
      const resp = await fetch(mediaUrl);
      if (resp.ok) {
        const blob = await resp.blob();
        if (blob && blob.size > 0 && blob.type === "image/png") {
          await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
          return true;
        }
      }
    } catch {
      // Ignore fetch/clipboard errors
    }
  }

  return false;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function formatMediaDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "";
  const total = Math.round(seconds);
  const hours = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  const padSecs = secs < 10 ? `0${secs}` : String(secs);
  if (hours > 0) {
    const padMins = mins < 10 ? `0${mins}` : String(mins);
    return `${hours}:${padMins}:${padSecs}`;
  }
  return `${mins}:${padSecs}`;
}

function parsePdfPageLabel(fragment: string): string | null {
  if (!fragment) return null;
  const clean = fragment.startsWith("#") ? fragment.slice(1) : fragment;
  const match = /(?:^|&)page=(\d+)/i.exec(clean);
  return match ? `p. ${match[1]}` : null;
}

function shellQuoteSshPath(value: string): string {
  if (/^[a-zA-Z0-9_./~:@+-]+$/.test(value)) {
    return value;
  }
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function imageBgClass(mode: ImageBgMode): string {
  switch (mode) {
    case "light":
      return "bg-[#f8fafc]";
    case "checkerboard":
      return "gato-checkerboard-bg";
    case "dark":
    default:
      return "bg-[rgb(var(--gato-bg-rgb)/0.62)]";
  }
}

function useMediaServerRevision(enabled = true): number {
  const [rev, setRev] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    return subscribeMediaServerConfig(() => {
      setRev((v) => v + 1);
    });
  }, [enabled]);
  return rev;
}

// ============================================================================
// Image Background Segmented Toggle (Dark / Light / Checkerboard)
// ============================================================================

function ImageBackgroundToggle({
  value,
  onChange,
}: {
  value: ImageBgMode;
  onChange: (next: ImageBgMode) => void;
}) {
  const btnBase =
    "inline-flex h-5 items-center justify-center rounded-full px-1.5 text-[10px] font-medium transition-colors cursor-pointer";
  const activeClass =
    "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]";
  const inactiveClass =
    "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]";

  return (
    <div
      role="group"
      aria-label="Image background"
      className="inline-flex items-center rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-bg-rgb)/0.45)] p-0.5"
      onClick={(e) => e.stopPropagation()}
    >
      <button
        type="button"
        onClick={() => onChange("dark")}
        aria-label="Dark background"
        aria-pressed={value === "dark"}
        title="Dark background"
        className={`${btnBase} ${value === "dark" ? activeClass : inactiveClass}`}
      >
        <Moon className="h-2.5 w-2.5" />
      </button>
      <button
        type="button"
        onClick={() => onChange("light")}
        aria-label="Light background"
        aria-pressed={value === "light"}
        title="Light background (transparent dark plots)"
        className={`${btnBase} ${value === "light" ? activeClass : inactiveClass}`}
      >
        <Sun className="h-2.5 w-2.5" />
      </button>
      <button
        type="button"
        onClick={() => onChange("checkerboard")}
        aria-label="Checkerboard background"
        aria-pressed={value === "checkerboard"}
        title="Checkerboard background (alpha transparency)"
        className={`${btnBase} ${value === "checkerboard" ? activeClass : inactiveClass}`}
      >
        <Grid2x2 className="h-2.5 w-2.5" />
      </button>
    </div>
  );
}

// ============================================================================
// Shared Fullscreen Lightbox Modal (Zoom/Pan + Multi-Item Gallery Carousel)
// ============================================================================

export const MediaLightboxModal = memo(function MediaLightboxModal({
  open,
  kind,
  mediaUrl,
  filename,
  displayPath,
  sizeLabel,
  dimensionsLabel,
  items,
  initialIndex = 0,
  initialVideoTime,
  onClose,
  onOpenExternal,
  onRevealInFinder,
}: MediaLightboxModalProps) {
  const mediaServerRev = useMediaServerRevision(open);
  const hasGallery = Boolean(items && items.length > 0);
  const galleryItems = items ?? [];
  const galleryCount = galleryItems.length;

  const [activeIndex, setActiveIndex] = useState(initialIndex);
  const [zoomMode, setZoomMode] = useState<"fit" | "manual">("fit");
  const [zoomScale, setZoomScale] = useState(1);
  const [pan, setPan] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
  const [isDragging, setIsDragging] = useState(false);
  const [imageBg, setImageBg] = useState<ImageBgMode>("dark");
  const [lightboxImgError, setLightboxImgError] = useState(false);

  const dragStartRef = useRef<{
    pointerX: number;
    pointerY: number;
    originX: number;
    originY: number;
    moved: boolean;
  } | null>(null);
  const suppressNextClickRef = useRef(false);
  const modalVideoRef = useRef<HTMLVideoElement | null>(null);

  const safeIndex =
    galleryCount > 0
      ? ((activeIndex % galleryCount) + galleryCount) % galleryCount
      : 0;

  // Reset active slide and zoom/pan whenever lightbox opens or initialIndex changes
  useEffect(() => {
    if (!open) {
      setZoomMode("fit");
      setZoomScale(1);
      setPan({ x: 0, y: 0 });
      setIsDragging(false);
      return;
    }
    const clamped =
      galleryCount > 0
        ? Math.max(0, Math.min(initialIndex, galleryCount - 1))
        : 0;
    setActiveIndex(clamped);
    setZoomMode("fit");
    setZoomScale(1);
    setPan({ x: 0, y: 0 });
    setIsDragging(false);
  }, [open, initialIndex, galleryCount]);

  // Reset zoom/pan when changing slide
  useEffect(() => {
    setZoomMode("fit");
    setZoomScale(1);
    setPan({ x: 0, y: 0 });
    setIsDragging(false);
  }, [safeIndex]);

  const resolvedGalleryUrls = useMemo(() => {
    if (!hasGallery) return [];
    void mediaServerRev;
    return galleryItems.map((item) => {
      const { path: cleanPath, fragment } = splitMediaFragment(item.src);
      return buildGatoMediaUrl(cleanPath, item.sessionRoot, item.artifactDir, {
        cacheBust: item.cacheBust,
        fragment: fragment || undefined,
      });
    });
  }, [hasGallery, galleryItems, mediaServerRev]);

  const activeItem = hasGallery ? galleryItems[safeIndex] : null;
  const activeKind: MediaKind = activeItem ? activeItem.kind : kind;
  const activeMediaUrl = activeItem ? resolvedGalleryUrls[safeIndex] ?? "" : mediaUrl;
  const activeDisplayPath = activeItem ? activeItem.src : displayPath;
  const activeFilename = activeItem
    ? activeItem.title || extractMediaFilename(activeItem.src)
    : filename;
  const activeSizeLabel = activeItem ? undefined : sizeLabel;
  const activeDimensionsLabel = activeItem ? undefined : dimensionsLabel;

  // Reset broken-image state whenever the modal opens or target media changes
  useEffect(() => {
    setLightboxImgError(false);
  }, [open, activeMediaUrl, safeIndex]);

  const goPrev = useCallback(() => {
    if (galleryCount <= 1) return;
    setActiveIndex((idx) => (idx - 1 + galleryCount) % galleryCount);
  }, [galleryCount]);

  const goNext = useCallback(() => {
    if (galleryCount <= 1) return;
    setActiveIndex((idx) => (idx + 1) % galleryCount);
  }, [galleryCount]);

  const adjustZoom = useCallback((delta: number) => {
    setZoomMode("manual");
    setZoomScale((prev) => {
      const next = Math.max(
        MIN_ZOOM,
        Math.min(MAX_ZOOM, Math.round((prev + delta) * 100) / 100),
      );
      if (next <= 1) {
        setPan({ x: 0, y: 0 });
      }
      return next;
    });
  }, []);

  const toggleFitActual = useCallback(() => {
    if (zoomMode === "fit") {
      setZoomMode("manual");
      setZoomScale(1);
      setPan({ x: 0, y: 0 });
    } else {
      setZoomMode("fit");
      setZoomScale(1);
      setPan({ x: 0, y: 0 });
    }
  }, [zoomMode]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
        return;
      }
      if (galleryCount > 1 && event.key === "ArrowLeft") {
        event.preventDefault();
        event.stopPropagation();
        goPrev();
        return;
      }
      if (galleryCount > 1 && event.key === "ArrowRight") {
        event.preventDefault();
        event.stopPropagation();
        goNext();
        return;
      }
      if (activeKind === "image") {
        if (event.key === "+" || event.key === "=") {
          event.preventDefault();
          adjustZoom(ZOOM_STEP);
        } else if (event.key === "-" || event.key === "_") {
          event.preventDefault();
          adjustZoom(-ZOOM_STEP);
        } else if (event.key === "0") {
          event.preventDefault();
          setZoomMode("fit");
          setZoomScale(1);
          setPan({ x: 0, y: 0 });
        }
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, onClose, galleryCount, goPrev, goNext, activeKind, adjustZoom]);

  const handleImageWheel = useCallback(
    (event: ReactWheelEvent<HTMLDivElement>) => {
      if (activeKind !== "image") return;
      event.preventDefault();
      adjustZoom(event.deltaY < 0 ? ZOOM_STEP : -ZOOM_STEP);
    },
    [activeKind, adjustZoom],
  );

  const canPan = activeKind === "image" && zoomMode === "manual" && zoomScale > 1;

  const handlePointerDown = useCallback(
    (event: ReactPointerEvent<HTMLImageElement>) => {
      if (!canPan) return;
      event.preventDefault();
      dragStartRef.current = {
        pointerX: event.clientX,
        pointerY: event.clientY,
        originX: pan.x,
        originY: pan.y,
        moved: false,
      };
      setIsDragging(true);
      event.currentTarget.setPointerCapture?.(event.pointerId);
    },
    [canPan, pan.x, pan.y],
  );

  const handlePointerMove = useCallback(
    (event: ReactPointerEvent<HTMLImageElement>) => {
      const start = dragStartRef.current;
      if (!start) return;
      const dx = event.clientX - start.pointerX;
      const dy = event.clientY - start.pointerY;
      if (Math.abs(dx) > 4 || Math.abs(dy) > 4) {
        start.moved = true;
      }
      setPan({ x: start.originX + dx, y: start.originY + dy });
    },
    [],
  );

  const handlePointerUp = useCallback(
    (event: ReactPointerEvent<HTMLImageElement>) => {
      const start = dragStartRef.current;
      if (!start) return;
      if (start.moved) {
        suppressNextClickRef.current = true;
      }
      dragStartRef.current = null;
      setIsDragging(false);
      event.currentTarget.releasePointerCapture?.(event.pointerId);
    },
    [],
  );

  if (!open || typeof document === "undefined") {
    return null;
  }

  const badgeLabel = activeKind.toUpperCase();
  const isManualZoom = zoomMode === "manual";
  const zoomPercent = Math.round(zoomScale * 100);
  const activeIsRemote = isRemoteMediaUrl(activeDisplayPath);

  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`${activeFilename} preview`}
      data-testid="media-lightbox"
      onClick={onClose}
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/82 p-4 backdrop-blur-md sm:p-6"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[94vh] w-full max-w-[min(95vw,1260px)] flex-col overflow-hidden rounded-2xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.96)] shadow-[var(--glass-shadow)]"
      >
        {/* Modal Header */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-surface-rgb)/0.72)] px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="inline-flex shrink-0 items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wide text-[var(--gato-accent)]">
              {badgeLabel}
            </span>
            <span
              className="truncate font-mono text-xs font-medium text-[var(--gato-text)]"
              title={activeDisplayPath}
            >
              {activeFilename}
            </span>
            {galleryCount > 1 && (
              <span
                data-lightbox-counter="true"
                className="shrink-0 rounded-full border border-[rgb(var(--gato-border-rgb)/0.34)] bg-[rgb(var(--gato-bg-rgb)/0.55)] px-2 py-0.5 font-mono text-[10.5px] font-medium tabular-nums text-[var(--gato-dimmed)]"
              >
                {safeIndex + 1} / {galleryCount}
              </span>
            )}
            {activeDimensionsLabel && (
              <span className="hidden shrink-0 font-mono text-[11px] tabular-nums text-[var(--gato-dimmed)] sm:inline">
                {activeDimensionsLabel}
              </span>
            )}
            {activeSizeLabel && (
              <span className="hidden shrink-0 font-mono text-[11px] tabular-nums text-[var(--gato-hint)] sm:inline">
                {activeSizeLabel}
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {activeKind === "image" && (
              <>
                <ImageBackgroundToggle value={imageBg} onChange={setImageBg} />
                <div className="inline-flex items-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] p-0.5">
                  <button
                    type="button"
                    onClick={() => adjustZoom(-ZOOM_STEP)}
                    disabled={isManualZoom && zoomScale <= MIN_ZOOM}
                    aria-label="Zoom out"
                    title="Zoom out (-)"
                    className="inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-40 cursor-pointer"
                  >
                    <ZoomOut className="h-3.5 w-3.5" />
                  </button>
                  <span
                    data-lightbox-zoom={isManualZoom ? `${zoomPercent}%` : "fit"}
                    className="min-w-[42px] px-1 text-center font-mono text-[11px] tabular-nums text-[var(--gato-text)]"
                  >
                    {isManualZoom ? `${zoomPercent}%` : "Fit"}
                  </span>
                  <button
                    type="button"
                    onClick={() => adjustZoom(ZOOM_STEP)}
                    disabled={isManualZoom && zoomScale >= MAX_ZOOM}
                    aria-label="Zoom in"
                    title="Zoom in (+)"
                    className="inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-text)] transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-40 cursor-pointer"
                  >
                    <ZoomIn className="h-3.5 w-3.5" />
                  </button>
                </div>
                <button
                  type="button"
                  onClick={toggleFitActual}
                  aria-label={isManualZoom ? "Fit image to view" : "Zoom image to actual size"}
                  aria-pressed={isManualZoom}
                  className="inline-flex items-center gap-1 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-2 py-1 text-[11px] font-medium text-[var(--gato-text)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.5)] hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
                >
                  <span>{isManualZoom ? "Fit" : "100%"}</span>
                </button>
              </>
            )}
            {onRevealInFinder && !activeIsRemote && (
              <button
                type="button"
                onClick={() => onRevealInFinder(activeDisplayPath)}
                aria-label="Reveal in Finder"
                title="Reveal in Finder"
                className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.5)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <FolderOpen className="h-3.5 w-3.5" />
              </button>
            )}
            <button
              type="button"
              onClick={() => onOpenExternal(activeDisplayPath)}
              aria-label="Open externally"
              title="Open in Preview / Default App"
              className="inline-flex items-center gap-1 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-2 py-1 text-[11px] font-medium text-[var(--gato-text)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.5)] hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
            >
              <ExternalLink className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">Open</span>
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close lightbox"
              title="Close (Esc)"
              className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.36)] bg-[rgb(var(--gato-surface-rgb)/0.6)] text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-error-rgb)/0.5)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Modal Body */}
        <div
          onWheel={handleImageWheel}
          className={`relative flex flex-1 items-center justify-center overflow-auto p-3 ${
            activeKind === "image" ? imageBgClass(imageBg) : "bg-[rgb(var(--gato-bg-rgb)/0.92)]"
          }`}
        >
          {galleryCount > 1 && (
            <>
              <button
                type="button"
                onClick={goPrev}
                aria-label="Previous media"
                title="Previous (←)"
                className="absolute left-3 top-1/2 z-10 inline-flex h-9 w-9 -translate-y-1/2 items-center justify-center rounded-full border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.78)] text-[var(--gato-text)] shadow-lg transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.55)] hover:bg-[rgb(var(--gato-surface-rgb)/0.94)] cursor-pointer"
              >
                <ChevronLeft className="h-5 w-5" />
              </button>
              <button
                type="button"
                onClick={goNext}
                aria-label="Next media"
                title="Next (→)"
                className="absolute right-3 top-1/2 z-10 inline-flex h-9 w-9 -translate-y-1/2 items-center justify-center rounded-full border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.78)] text-[var(--gato-text)] shadow-lg transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.55)] hover:bg-[rgb(var(--gato-surface-rgb)/0.94)] cursor-pointer"
              >
                <ChevronRight className="h-5 w-5" />
              </button>
            </>
          )}

          {activeKind === "image" &&
            (lightboxImgError ? (
              <div className="flex flex-col items-center justify-center gap-2.5 px-6 py-12 text-center">
                <ImageIcon className="h-7 w-7 text-[var(--gato-dimmed)]" />
                <p className="text-sm font-medium text-[var(--gato-text)]">
                  Could not load image preview
                </p>
                <p className="max-w-md truncate font-mono text-xs text-[var(--gato-dimmed)]">
                  {activeDisplayPath}
                </p>
                <button
                  type="button"
                  onClick={() => onOpenExternal(activeDisplayPath)}
                  className="inline-flex items-center gap-1.5 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.38)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-3.5 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span>Open in Preview</span>
                </button>
              </div>
            ) : (
              <img
                src={activeMediaUrl}
                alt={activeFilename}
                draggable={false}
                crossOrigin={
                  activeMediaUrl.startsWith("http://127.0.0.1:") ? "anonymous" : undefined
                }
                onError={() => setLightboxImgError(true)}
                onPointerDown={handlePointerDown}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onPointerCancel={handlePointerUp}
                onClick={() => {
                  if (suppressNextClickRef.current) {
                    suppressNextClickRef.current = false;
                    return;
                  }
                  toggleFitActual();
                }}
                style={
                  isManualZoom
                    ? {
                        transform: `translate3d(${pan.x}px, ${pan.y}px, 0) scale(${zoomScale})`,
                        transformOrigin: "center center",
                      }
                    : undefined
                }
                className={
                  isManualZoom
                    ? `max-w-none rounded-lg select-none ${
                        canPan
                          ? isDragging
                            ? "cursor-grabbing"
                            : "cursor-grab"
                          : "cursor-zoom-out"
                      }`
                    : "max-h-[78vh] max-w-full cursor-zoom-in rounded-lg object-contain select-none"
                }
              />
            ))}
          {activeKind === "pdf" && (
            <iframe
              key={activeMediaUrl}
              src={activeMediaUrl}
              title={activeFilename}
              className="h-[86vh] w-full rounded-lg border-0 bg-[var(--gato-bg)]"
            />
          )}
          {activeKind === "video" && (
            <video
              key={activeMediaUrl}
              ref={modalVideoRef}
              controls
              playsInline
              autoPlay
              src={activeMediaUrl}
              onLoadedMetadata={(e) => {
                if (
                  !hasGallery &&
                  typeof initialVideoTime === "number" &&
                  initialVideoTime > 0
                ) {
                  try {
                    e.currentTarget.currentTime = initialVideoTime;
                  } catch {
                    // Ignore seek errors on unbuffered streams
                  }
                }
              }}
              className="max-h-[82vh] max-w-full rounded-lg bg-black"
            />
          )}
        </div>

        {/* Compact Thumbnail Filmstrip for Multi-Item Galleries */}
        {galleryCount > 1 && (
          <div
            data-lightbox-filmstrip="true"
            className="flex items-center gap-2 overflow-x-auto border-t border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-surface-rgb)/0.62)] px-4 py-2"
          >
            {galleryItems.map((item, idx) => {
              const isCurrent = idx === safeIndex;
              const thumbUrl = resolvedGalleryUrls[idx] ?? "";
              const label = item.title || extractMediaFilename(item.src);
              return (
                <button
                  key={`${item.src}-${idx}`}
                  type="button"
                  onClick={() => setActiveIndex(idx)}
                  aria-label={`View ${label}`}
                  aria-current={isCurrent ? "true" : undefined}
                  title={label}
                  className={`relative flex h-10 w-14 shrink-0 items-center justify-center overflow-hidden rounded-lg border transition-all cursor-pointer ${
                    isCurrent
                      ? "border-[var(--gato-accent)] ring-2 ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                      : "border-[rgb(var(--gato-border-rgb)/0.34)] opacity-70 hover:opacity-100"
                  } bg-[rgb(var(--gato-bg-rgb)/0.78)]`}
                >
                  {item.kind === "image" && thumbUrl ? (
                    <img
                      src={thumbUrl}
                      alt={label}
                      loading="lazy"
                      className="h-full w-full object-cover"
                    />
                  ) : item.kind === "pdf" ? (
                    <FileText className="h-4 w-4 text-[var(--gato-error)]" />
                  ) : (
                    <Film className="h-4 w-4 text-[var(--gato-running)]" />
                  )}
                </button>
              );
            })}
          </div>
        )}
      </div>
    </div>,
    document.body,
  );
});

// ============================================================================
// Inline Media Card (Image / PDF / Video + SSH Pill + Missing-File Handling)
// ============================================================================

export const InlineMediaCard = memo(function InlineMediaCard({
  src,
  alt,
  kind: explicitKind,
  sessionRoot,
  artifactDir,
  hideIfMissing = false,
  sshHost,
  onInspectGallery,
  onOpenFile,
  onNotify,
  resolveMedia,
  className,
}: InlineMediaCardProps) {
  const isRemote = useMemo(() => isRemoteMediaUrl(src), [src]);
  const isUnsafe = useMemo(() => isDangerousMediaUrl(src), [src]);
  const isRemoteSsh = Boolean(sshHost && sshHost.trim() && !isRemote);
  const mediaServerRev = useMediaServerRevision(!isRemote && !isRemoteSsh);

  const { path: cleanSrcPath, fragment } = useMemo(
    () => splitMediaFragment(src),
    [src],
  );

  const [probeState, setProbeState] = useState<
    | { status: "loading" }
    | { status: "missing" }
    | { status: "ready"; info: LocalMediaInfo }
  >(() => {
    if (isUnsafe || !src.trim() || isRemoteSsh) {
      return { status: "missing" };
    }
    if (isRemote) {
      return {
        status: "ready",
        info: {
          exists: true,
          kind: explicitKind ?? detectMediaKind(src) ?? "image",
          mime: null,
          sizeBytes: 0,
          resolvedPath: src,
          filename: extractMediaFilename(src),
        },
      };
    }
    return { status: "loading" };
  });

  const [lightboxOpen, setLightboxOpen] = useState(false);
  const [copiedPath, setCopiedPath] = useState(false);
  const [copiedImage, setCopiedImage] = useState(false);
  const [copiedScp, setCopiedScp] = useState(false);

  // Image controls
  const [imageBg, setImageBg] = useState<ImageBgMode>("dark");
  const [imgDims, setImgDims] = useState<{ w: number; h: number } | null>(null);
  const [imgError, setImgError] = useState(false);
  const imgElRef = useRef<HTMLImageElement | null>(null);

  // PDF controls & automatic Blob URL fallback state
  const [pdfExpanded, setPdfExpanded] = useState(false);
  const [pdfLoaded, setPdfLoaded] = useState(false);
  const [pdfMode, setPdfMode] = useState<"direct" | "loading-blob" | "blob" | "failed">(
    "direct",
  );
  const [pdfBlobUrl, setPdfBlobUrl] = useState<string | null>(null);
  const [pdfIframeEl, setPdfIframeEl] = useState<HTMLIFrameElement | null>(null);
  const blobUrlRef = useRef<string | null>(null);

  // Video controls & metadata state
  const [videoError, setVideoError] = useState(false);
  const [videoRate, setVideoRate] = useState<number>(1);
  const [videoLoop, setVideoLoop] = useState(false);
  const [videoMeta, setVideoMeta] = useState<{
    w: number;
    h: number;
    duration: number;
  } | null>(null);
  const [lightboxVideoTime, setLightboxVideoTime] = useState(0);
  const videoElRef = useRef<HTMLVideoElement | null>(null);

  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copyImgTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copyScpTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  // Revoke any created Blob URL on unmount or source change
  const revokeBlobUrl = useCallback(() => {
    if (blobUrlRef.current) {
      try {
        URL.revokeObjectURL(blobUrlRef.current);
      } catch {
        // Ignore in environments without revokeObjectURL
      }
      blobUrlRef.current = null;
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      revokeBlobUrl();
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
      if (copyImgTimerRef.current) clearTimeout(copyImgTimerRef.current);
      if (copyScpTimerRef.current) clearTimeout(copyScpTimerRef.current);
    };
  }, [revokeBlobUrl]);

  // Probe local media existence and metadata (skipped for Remote SSH & HTTP URLs)
  useEffect(() => {
    setImgDims(null);
    setImgError(false);
    setVideoError(false);
    setVideoMeta(null);
    setPdfLoaded(false);
    setPdfMode("direct");
    setPdfBlobUrl(null);
    revokeBlobUrl();

    if (isUnsafe || !src.trim() || isRemoteSsh) {
      setProbeState({ status: "missing" });
      return;
    }

    if (isRemote) {
      setProbeState({
        status: "ready",
        info: {
          exists: true,
          kind: explicitKind ?? detectMediaKind(src) ?? "image",
          mime: null,
          sizeBytes: 0,
          resolvedPath: src,
          filename: extractMediaFilename(src),
        },
      });
      return;
    }

    let cancelled = false;
    setProbeState({ status: "loading" });

    const resolver = resolveMedia ?? resolveLocalMediaSafe;
    void resolver(cleanSrcPath, sessionRoot, artifactDir)
      .then((info) => {
        if (cancelled) return;
        if (!info || !info.exists) {
          setProbeState({ status: "missing" });
          return;
        }
        setProbeState({ status: "ready", info });
      })
      .catch(() => {
        if (!cancelled) {
          setProbeState({ status: "missing" });
        }
      });

    return () => {
      cancelled = true;
    };
  }, [
    src,
    cleanSrcPath,
    explicitKind,
    sessionRoot,
    artifactDir,
    isRemote,
    isRemoteSsh,
    isUnsafe,
    resolveMedia,
    revokeBlobUrl,
  ]);

  // Sync playbackRate onto <video> element
  useEffect(() => {
    if (videoElRef.current) {
      videoElRef.current.playbackRate = videoRate;
    }
  }, [videoRate]);

  const resolvedInfo = probeState.status === "ready" ? probeState.info : null;
  const resolvedKind: MediaKind =
    resolvedInfo?.kind ?? explicitKind ?? detectMediaKind(src) ?? "image";
  const filename =
    resolvedInfo?.filename || alt?.trim() || extractMediaFilename(src);
  const displayPath = resolvedInfo?.resolvedPath ?? cleanSrcPath;
  const openTargetPath = useMemo(
    () => (isRemote ? displayPath : splitMediaFragment(displayPath).path),
    [displayPath, isRemote],
  );
  const sizeLabel =
    resolvedInfo && resolvedInfo.sizeBytes > 0
      ? formatFileSize(resolvedInfo.sizeBytes)
      : "";
  const dimensionsLabel = imgDims ? `${imgDims.w}×${imgDims.h}` : "";
  const pdfPageLabel = useMemo(() => parsePdfPageLabel(fragment), [fragment]);

  const videoMetaLabel = useMemo(() => {
    if (!videoMeta) return "";
    const parts: string[] = [];
    if (videoMeta.w > 0 && videoMeta.h > 0) {
      parts.push(`${videoMeta.w}×${videoMeta.h}`);
    }
    const dur = formatMediaDuration(videoMeta.duration);
    if (dur) parts.push(dur);
    return parts.join(" · ");
  }, [videoMeta]);

  const mediaUrl = useMemo(() => {
    if (probeState.status !== "ready") return "";
    void mediaServerRev;
    const target = probeState.info.resolvedPath ?? cleanSrcPath;
    return buildGatoMediaUrl(target, sessionRoot, artifactDir, {
      cacheBust: probeState.info.modifiedMs ?? undefined,
      fragment: fragment || undefined,
    });
  }, [probeState, cleanSrcPath, fragment, sessionRoot, artifactDir, mediaServerRev]);

  // Auto-recover if the media URL upgrades reactively (e.g. gato-media:// -> loopback HTTP)
  useEffect(() => {
    setImgError(false);
    setVideoError(false);
  }, [mediaUrl]);

  const handleOpenExternal = useCallback(
    (event?: MouseEvent, overridePath?: string) => {
      event?.stopPropagation();
      const target = overridePath
        ? isRemoteMediaUrl(overridePath)
          ? overridePath
          : splitMediaFragment(overridePath).path
        : openTargetPath;
      if (!target) return;
      const targetIsRemote = isRemoteMediaUrl(target);
      if (isTauriRuntime()) {
        void gatoIpc
          .openExternal(target, targetIsRemote ? "browser" : "default")
          .catch(() => {
            onNotify?.("Could not open file externally", "error");
          });
        return;
      }
      if (onOpenFile) {
        onOpenFile(target);
        return;
      }
      if (targetIsRemote && typeof window !== "undefined") {
        window.open(target, "_blank", "noopener,noreferrer");
      }
    },
    [openTargetPath, onOpenFile, onNotify],
  );

  const handleRevealInFinder = useCallback(
    (event?: MouseEvent, overridePath?: string) => {
      event?.stopPropagation();
      const target = overridePath
        ? splitMediaFragment(overridePath).path
        : openTargetPath;
      if (!target || isRemoteMediaUrl(target)) return;
      if (isTauriRuntime()) {
        void gatoIpc.openExternal(target, "finder").catch(() => {
          onNotify?.("Could not reveal file in Finder", "error");
        });
        return;
      }
      if (onOpenFile) {
        onOpenFile(target);
      }
    },
    [openTargetPath, onOpenFile, onNotify],
  );

  const handleCopyPath = useCallback(
    (event: MouseEvent) => {
      event.stopPropagation();
      void copyText(displayPath).then((ok) => {
        if (ok) {
          setCopiedPath(true);
          onNotify?.("Copied media path", "success");
          if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
          copyTimerRef.current = setTimeout(() => setCopiedPath(false), 1600);
        } else {
          onNotify?.("Failed to copy path", "error");
        }
      });
    },
    [displayPath, onNotify],
  );

  const handleCopyImage = useCallback(
    (event: MouseEvent) => {
      event.stopPropagation();
      void copyImageToClipboard(imgElRef.current, mediaUrl).then((ok) => {
        if (ok) {
          setCopiedImage(true);
          onNotify?.("Copied image to clipboard", "success");
          if (copyImgTimerRef.current) clearTimeout(copyImgTimerRef.current);
          copyImgTimerRef.current = setTimeout(() => setCopiedImage(false), 1600);
        } else {
          onNotify?.("Could not copy image to clipboard", "error");
        }
      });
    },
    [mediaUrl, onNotify],
  );

  const handleCopyScp = useCallback(
    (event: MouseEvent) => {
      event.stopPropagation();
      if (!sshHost) return;
      const scpCmd = `scp ${sshHost.trim()}:${shellQuoteSshPath(cleanSrcPath)} .`;
      void copyText(scpCmd).then((ok) => {
        if (ok) {
          setCopiedScp(true);
          onNotify?.("Copied scp command", "success");
          if (copyScpTimerRef.current) clearTimeout(copyScpTimerRef.current);
          copyScpTimerRef.current = setTimeout(() => setCopiedScp(false), 1600);
        } else {
          onNotify?.("Failed to copy scp command", "error");
        }
      });
    },
    [sshHost, cleanSrcPath, onNotify],
  );

  const handleInspect = useCallback(
    (event?: MouseEvent) => {
      event?.stopPropagation();
      if (resolvedKind === "video" && videoElRef.current) {
        setLightboxVideoTime(videoElRef.current.currentTime || 0);
        try {
          videoElRef.current.pause();
        } catch {
          // Ignore jsdom unimplemented HTMLMediaElement.pause
        }
      }
      if (onInspectGallery) {
        onInspectGallery(src);
        return;
      }
      setLightboxOpen(true);
    },
    [onInspectGallery, resolvedKind, src],
  );

  const handleCycleVideoRate = useCallback((event: MouseEvent) => {
    event.stopPropagation();
    setVideoRate((curr) => {
      const idx = VIDEO_PLAYBACK_RATES.indexOf(
        curr as (typeof VIDEO_PLAYBACK_RATES)[number],
      );
      const next =
        VIDEO_PLAYBACK_RATES[(idx + 1) % VIDEO_PLAYBACK_RATES.length] ?? 1;
      if (videoElRef.current) {
        videoElRef.current.playbackRate = next;
      }
      return next;
    });
  }, []);

  const handlePdfIframeError = useCallback(() => {
    if (pdfMode === "blob") {
      setPdfMode("failed");
      return;
    }
    if (pdfMode !== "direct" || !mediaUrl) return;
    setPdfMode("loading-blob");

    void fetch(mediaUrl)
      .then(async (resp) => {
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const blob = await resp.blob();
        if (!blob || blob.size === 0) throw new Error("Empty PDF response");
        const objUrl = URL.createObjectURL(blob);
        if (!mountedRef.current) {
          try {
            URL.revokeObjectURL(objUrl);
          } catch {
            // ignore
          }
          return;
        }
        revokeBlobUrl();
        blobUrlRef.current = objUrl;
        setPdfBlobUrl(objUrl);
        setPdfMode("blob");
      })
      .catch(() => {
        if (mountedRef.current) {
          setPdfMode("failed");
        }
      });
  }, [pdfMode, mediaUrl, revokeBlobUrl]);

  // React DOM does not register a non-delegated `error` listener on `<iframe>`,
  // so bind a native DOM `error` listener directly for reliable Blob fallback.
  useEffect(() => {
    if (!pdfIframeEl) return;
    const onNativeError = () => {
      handlePdfIframeError();
    };
    pdfIframeEl.addEventListener("error", onNativeError);
    return () => {
      pdfIframeEl.removeEventListener("error", onNativeError);
    };
  }, [pdfIframeEl, handlePdfIframeError]);

  // Unsafe source renders nothing
  if (isUnsafe || !src.trim()) {
    return null;
  }

  // Remote SSH Media Pill: skip local probing & provide crisp copy-path + copy-scp actions
  if (isRemoteSsh && sshHost) {
    const hostLabel = sshHost.trim();
    const sshFilename = extractMediaFilename(cleanSrcPath);
    const PillIcon =
      resolvedKind === "pdf"
        ? FileText
        : resolvedKind === "video"
          ? Film
          : ImageIcon;
    return (
      <div
        data-media-ssh="true"
        data-ssh-host={hostLabel}
        className={`flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-surface-rgb)/0.44)] px-3 py-2 ${className ?? ""}`}
      >
        <div className="flex min-w-0 items-center gap-2">
          <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-2 py-0.5 font-mono text-[10px] font-semibold text-[var(--gato-accent)]">
            <Server className="h-2.5 w-2.5" />
            <span>SSH · {hostLabel}</span>
          </span>
          <span className="inline-flex shrink-0 items-center gap-1 rounded-md border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-bg-rgb)/0.5)] px-1.5 py-0.5 font-mono text-[9.5px] font-semibold uppercase tracking-wide text-[var(--gato-dimmed)]">
            <PillIcon className="h-2.5 w-2.5" />
            {resolvedKind}
          </span>
          <span
            className="truncate font-mono text-[11.5px] text-[var(--gato-text)]"
            title={cleanSrcPath}
          >
            {sshFilename}
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={handleCopyPath}
            aria-label="Copy remote path"
            title={`Copy ${cleanSrcPath}`}
            className="inline-flex h-6 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-bg-rgb)/0.45)] px-2 text-[10.5px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.45)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            {copiedPath ? (
              <Check className="h-3 w-3 text-[var(--gato-running)]" />
            ) : (
              <Copy className="h-3 w-3" />
            )}
            <span>Copy Path</span>
          </button>
          <button
            type="button"
            onClick={handleCopyScp}
            aria-label="Copy scp command"
            title={`scp ${hostLabel}:${shellQuoteSshPath(cleanSrcPath)} .`}
            className="inline-flex h-6 items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-2 text-[10.5px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.22)] cursor-pointer"
          >
            {copiedScp ? (
              <Check className="h-3 w-3 text-[var(--gato-running)]" />
            ) : (
              <ClipboardCopy className="h-3 w-3" />
            )}
            <span>Copy scp</span>
          </button>
        </div>
      </div>
    );
  }

  // Inferred paths: suppress both loading flicker and missing pills cleanly
  if (hideIfMissing && (probeState.status === "loading" || probeState.status === "missing")) {
    return null;
  }

  // Loading state: sleek compact pill (avoids layout flash)
  if (probeState.status === "loading") {
    return (
      <div
        data-media-loading="true"
        className={`inline-flex max-w-full items-center gap-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[rgb(var(--gato-surface-rgb)/0.34)] px-3 py-1.5 font-mono text-[11px] text-[var(--gato-dimmed)] ${className ?? ""}`}
      >
        <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-[var(--gato-accent)]" />
        <span className="truncate">{filename}</span>
      </div>
    );
  }

  // Missing / non-existent explicit local file: graceful downgrade to clickable path pill
  if (probeState.status === "missing" || !mediaUrl) {
    const PillIcon =
      resolvedKind === "pdf"
        ? FileText
        : resolvedKind === "video"
          ? Film
          : ImageIcon;
    const pillClasses =
      "inline-flex max-w-full items-center gap-1.5 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-2.5 py-1 font-mono text-[11.5px] text-[var(--gato-fresh-idle)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.4)] hover:bg-[rgb(var(--gato-surface-rgb)/0.65)]";

    if (onOpenFile) {
      return (
        <button
          type="button"
          data-media-downgraded="true"
          onClick={(e) => {
            e.stopPropagation();
            onOpenFile(src);
          }}
          title={src}
          className={`${pillClasses} cursor-pointer ${className ?? ""}`}
        >
          <PillIcon className="h-3.5 w-3.5 shrink-0 opacity-80" />
          <span className="truncate">{src}</span>
        </button>
      );
    }

    return (
      <span
        data-media-downgraded="true"
        title={src}
        className={`${pillClasses} ${className ?? ""}`}
      >
        <PillIcon className="h-3.5 w-3.5 shrink-0 opacity-80" />
        <span className="truncate">{src}</span>
      </span>
    );
  }

  const cardShell = `group/media overflow-hidden rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.32)] shadow-[0_6px_22px_-14px_rgba(0,0,0,0.45)] transition-colors hover:border-[rgb(var(--gato-border-rgb)/0.44)] ${className ?? ""}`;

  const actionBtnClass =
    "inline-flex h-6 items-center gap-1 rounded-full px-1.5 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer";

  // --------------------------------------------------------------------------
  // IMAGE CARD
  // --------------------------------------------------------------------------
  if (resolvedKind === "image") {
    return (
      <>
        <figure data-media-card="image" className={cardShell}>
          {imgError ? (
            <div className="flex flex-col items-center justify-center gap-2 bg-[rgb(var(--gato-bg-rgb)/0.55)] px-4 py-6 text-center">
              <ImageIcon className="h-6 w-6 text-[var(--gato-dimmed)]" />
              <p className="text-xs text-[var(--gato-dimmed)]">
                Could not load image preview
              </p>
              <button
                type="button"
                onClick={handleOpenExternal}
                className="inline-flex items-center gap-1.5 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.36)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-3 py-1 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.22)] cursor-pointer"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>Open in Preview</span>
              </button>
            </div>
          ) : (
            <div
              data-image-bg={imageBg}
              onClick={handleInspect}
              className={`relative flex cursor-zoom-in items-center justify-center p-1.5 transition-colors duration-150 ${imageBgClass(
                imageBg,
              )}`}
            >
              <img
                ref={imgElRef}
                src={mediaUrl}
                alt={alt || filename}
                loading="lazy"
                crossOrigin={
                  mediaUrl.startsWith("http://127.0.0.1:") ? "anonymous" : undefined
                }
                onLoad={(e) => {
                  const target = e.currentTarget;
                  if (target.naturalWidth > 0 && target.naturalHeight > 0) {
                    setImgDims({ w: target.naturalWidth, h: target.naturalHeight });
                  }
                }}
                onError={() => setImgError(true)}
                className="mx-auto max-h-[420px] w-full rounded-xl object-contain transition-transform duration-150"
              />
            </div>
          )}

          <figcaption className="flex flex-wrap items-center justify-between gap-2 border-t border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.42)] px-3.5 py-1.5">
            <div className="flex min-w-0 items-center gap-2">
              <ImageIcon className="h-3.5 w-3.5 shrink-0 text-[var(--gato-dimmed)]" />
              <span
                className="truncate font-mono text-[11.5px] text-[var(--gato-text)]"
                title={displayPath}
              >
                {filename}
              </span>
              {dimensionsLabel && (
                <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                  {dimensionsLabel}
                </span>
              )}
              {sizeLabel && (
                <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                  {sizeLabel}
                </span>
              )}
            </div>

            <div className="flex shrink-0 items-center gap-1 opacity-80 transition-opacity group-hover/media:opacity-100 focus-within:opacity-100">
              {!imgError && (
                <ImageBackgroundToggle value={imageBg} onChange={setImageBg} />
              )}
              {!imgError && (
                <button
                  type="button"
                  onClick={handleCopyImage}
                  aria-label="Copy image"
                  title="Copy image to clipboard"
                  className={actionBtnClass}
                >
                  {copiedImage ? (
                    <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
                  ) : (
                    <ClipboardCopy className="h-3.5 w-3.5" />
                  )}
                </button>
              )}
              {!imgError && (
                <button
                  type="button"
                  onClick={handleInspect}
                  aria-label="Zoom image"
                  title="Inspect fullscreen"
                  className={actionBtnClass}
                >
                  <Maximize2 className="h-3.5 w-3.5" />
                </button>
              )}
              <button
                type="button"
                onClick={handleCopyPath}
                aria-label="Copy path"
                title="Copy path"
                className={actionBtnClass}
              >
                {copiedPath ? (
                  <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
                ) : (
                  <Copy className="h-3.5 w-3.5" />
                )}
              </button>
              {!isRemote && (
                <button
                  type="button"
                  onClick={handleRevealInFinder}
                  aria-label="Reveal in Finder"
                  title="Reveal in Finder"
                  className={actionBtnClass}
                >
                  <FolderOpen className="h-3.5 w-3.5" />
                </button>
              )}
              <button
                type="button"
                onClick={handleOpenExternal}
                aria-label="Open in Preview"
                title="Open in Preview / Default App"
                className={actionBtnClass}
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            </div>
          </figcaption>
        </figure>

        <MediaLightboxModal
          open={lightboxOpen}
          kind="image"
          mediaUrl={mediaUrl}
          filename={filename}
          displayPath={displayPath}
          sizeLabel={sizeLabel}
          dimensionsLabel={dimensionsLabel}
          onClose={() => setLightboxOpen(false)}
          onOpenExternal={(path) => handleOpenExternal(undefined, path)}
          onRevealInFinder={(path) => handleRevealInFinder(undefined, path)}
        />
      </>
    );
  }

  // --------------------------------------------------------------------------
  // PDF CARD
  // --------------------------------------------------------------------------
  if (resolvedKind === "pdf") {
    const activePdfSrc = pdfMode === "blob" && pdfBlobUrl ? pdfBlobUrl : mediaUrl;
    const pdfHeightPx = pdfExpanded ? 720 : 420;

    return (
      <>
        <div data-media-card="pdf" className={cardShell}>
          {/* Header Bar */}
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.44)] px-3.5 py-2">
            <div className="flex min-w-0 items-center gap-2">
              <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-[rgb(var(--gato-error-rgb)/0.12)] px-2 py-0.5 font-mono text-[9.5px] font-semibold tracking-wider text-[var(--gato-error)]">
                <FileText className="h-2.5 w-2.5" />
                PDF
              </span>
              <span
                className="truncate font-mono text-[11.5px] font-medium text-[var(--gato-text)]"
                title={displayPath}
              >
                {filename}
              </span>
              {pdfPageLabel && (
                <span className="shrink-0 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.3)] bg-[rgb(var(--gato-accent-rgb)/0.12)] px-1.5 py-0.5 font-mono text-[10px] font-medium tabular-nums text-[var(--gato-accent)]">
                  {pdfPageLabel}
                </span>
              )}
              {sizeLabel && (
                <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                  {sizeLabel}
                </span>
              )}
            </div>

            <div className="flex shrink-0 items-center gap-0.5 opacity-80 transition-opacity group-hover/media:opacity-100 focus-within:opacity-100">
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setPdfExpanded((v) => !v);
                }}
                aria-label={pdfExpanded ? "Collapse PDF height" : "Expand PDF height"}
                aria-pressed={pdfExpanded}
                title={pdfExpanded ? "Compact height (420px)" : "Tall height (720px)"}
                className={actionBtnClass}
              >
                {pdfExpanded ? (
                  <>
                    <ChevronsDownUp className="h-3.5 w-3.5" />
                    <span>Compact</span>
                  </>
                ) : (
                  <>
                    <ChevronsUpDown className="h-3.5 w-3.5" />
                    <span>Tall</span>
                  </>
                )}
              </button>
              <button
                type="button"
                onClick={handleInspect}
                aria-label="Fullscreen PDF"
                title="Fullscreen PDF"
                className={actionBtnClass}
              >
                <Maximize2 className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={handleCopyPath}
                aria-label="Copy path"
                title="Copy path"
                className={actionBtnClass}
              >
                {copiedPath ? (
                  <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
                ) : (
                  <Copy className="h-3.5 w-3.5" />
                )}
              </button>
              {!isRemote && (
                <button
                  type="button"
                  onClick={handleRevealInFinder}
                  aria-label="Reveal in Finder"
                  title="Reveal in Finder"
                  className={actionBtnClass}
                >
                  <FolderOpen className="h-3.5 w-3.5" />
                </button>
              )}
              <button
                type="button"
                onClick={handleOpenExternal}
                aria-label="Open in Preview"
                title="Open in Preview / Default App"
                className={actionBtnClass}
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Embedded PDF Viewer / Shimmer / Blob Fallback / Error CTA */}
          {pdfMode === "failed" ? (
            <div className="flex flex-col items-center justify-center gap-2.5 bg-[rgb(var(--gato-bg-rgb)/0.65)] px-4 py-8 text-center">
              <FileText className="h-7 w-7 text-[var(--gato-error)] opacity-85" />
              <div className="space-y-0.5">
                <p className="text-xs font-medium text-[var(--gato-text)]">
                  Inline PDF preview unavailable
                </p>
                <p className="font-mono text-[11px] text-[var(--gato-dimmed)]">
                  {filename}
                </p>
              </div>
              <div className="flex flex-wrap items-center justify-center gap-2">
                <button
                  type="button"
                  onClick={handleOpenExternal}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.26)] cursor-pointer"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span>Open in Default App</span>
                </button>
                {!isRemote && (
                  <button
                    type="button"
                    onClick={handleRevealInFinder}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-3 py-1.5 text-xs font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
                  >
                    <FolderOpen className="h-3.5 w-3.5" />
                    <span>Reveal in Finder</span>
                  </button>
                )}
                <button
                  type="button"
                  onClick={handleCopyPath}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-3 py-1.5 text-xs font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
                >
                  <Copy className="h-3.5 w-3.5" />
                  <span>Copy Path</span>
                </button>
              </div>
            </div>
          ) : pdfMode === "loading-blob" ? (
            <div
              style={{ height: pdfHeightPx }}
              className="flex items-center justify-center gap-2 bg-[rgb(var(--gato-bg-rgb)/0.75)] font-mono text-xs text-[var(--gato-dimmed)]"
            >
              <span className="h-2 w-2 animate-pulse rounded-full bg-[var(--gato-accent)]" />
              <span>Loading PDF preview…</span>
            </div>
          ) : (
            <div className="relative">
              {!pdfLoaded && (
                <div
                  aria-hidden="true"
                  className="pointer-events-none absolute inset-0 z-[1] flex items-center justify-center bg-[rgb(var(--gato-bg-rgb)/0.6)]"
                >
                  <div className="flex items-center gap-2 rounded-full border border-[rgb(var(--gato-border-rgb)/0.25)] bg-[rgb(var(--gato-surface-rgb)/0.75)] px-3 py-1 font-mono text-[11px] text-[var(--gato-dimmed)]">
                    <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--gato-accent)]" />
                    <span>Rendering PDF…</span>
                  </div>
                </div>
              )}
              <iframe
                ref={setPdfIframeEl}
                src={activePdfSrc}
                title={filename}
                onLoad={() => setPdfLoaded(true)}
                style={{ height: `${pdfHeightPx}px` }}
                className="block w-full border-0 bg-[rgb(var(--gato-bg-rgb)/0.85)] transition-[height] duration-200"
              />
            </div>
          )}
        </div>

        <MediaLightboxModal
          open={lightboxOpen}
          kind="pdf"
          mediaUrl={activePdfSrc}
          filename={filename}
          displayPath={displayPath}
          sizeLabel={sizeLabel}
          onClose={() => setLightboxOpen(false)}
          onOpenExternal={(path) => handleOpenExternal(undefined, path)}
          onRevealInFinder={(path) => handleRevealInFinder(undefined, path)}
        />
      </>
    );
  }

  // --------------------------------------------------------------------------
  // VIDEO CARD
  // --------------------------------------------------------------------------
  return (
    <>
      <div data-media-card="video" className={cardShell}>
        {/* Header Bar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.44)] px-3.5 py-1.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-[rgb(var(--gato-running-rgb)/0.12)] px-2 py-0.5 font-mono text-[9.5px] font-semibold tracking-wider text-[var(--gato-running)]">
              <Film className="h-2.5 w-2.5" />
              VIDEO
            </span>
            <span
              className="truncate font-mono text-[11.5px] font-medium text-[var(--gato-text)]"
              title={displayPath}
            >
              {filename}
            </span>
            {videoMetaLabel && (
              <span
                data-video-meta="true"
                className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-dimmed)]"
              >
                {videoMetaLabel}
              </span>
            )}
            {sizeLabel && (
              <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                {sizeLabel}
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-0.5 opacity-80 transition-opacity group-hover/media:opacity-100 focus-within:opacity-100">
            {!videoError && (
              <>
                <button
                  type="button"
                  onClick={handleCycleVideoRate}
                  aria-label="Playback speed"
                  data-video-speed={videoRate}
                  title="Cycle playback speed (0.5x – 2x)"
                  className={`${actionBtnClass} font-mono tabular-nums ${
                    videoRate !== 1
                      ? "!bg-[rgb(var(--gato-accent-rgb)/0.16)] !text-[var(--gato-accent)]"
                      : ""
                  }`}
                >
                  <span>{videoRate}x</span>
                </button>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    setVideoLoop((l) => !l);
                  }}
                  aria-label="Toggle video loop"
                  aria-pressed={videoLoop}
                  title={videoLoop ? "Disable loop" : "Loop video"}
                  className={`${actionBtnClass} ${
                    videoLoop
                      ? "!bg-[rgb(var(--gato-accent-rgb)/0.16)] !text-[var(--gato-accent)]"
                      : ""
                  }`}
                >
                  <Repeat className="h-3.5 w-3.5" />
                </button>
                <button
                  type="button"
                  onClick={handleInspect}
                  aria-label="Fullscreen video"
                  title="Fullscreen video"
                  className={actionBtnClass}
                >
                  <Maximize2 className="h-3.5 w-3.5" />
                </button>
              </>
            )}
            <button
              type="button"
              onClick={handleCopyPath}
              aria-label="Copy path"
              title="Copy path"
              className={actionBtnClass}
            >
              {copiedPath ? (
                <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3.5 w-3.5" />
              )}
            </button>
            {!isRemote && (
              <button
                type="button"
                onClick={handleRevealInFinder}
                aria-label="Reveal in Finder"
                title="Reveal in Finder"
                className={actionBtnClass}
              >
                <FolderOpen className="h-3.5 w-3.5" />
              </button>
            )}
            <button
              type="button"
              onClick={handleOpenExternal}
              aria-label="Open in QuickTime"
              title="Open in QuickTime / Default App"
              className={actionBtnClass}
            >
              <ExternalLink className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* Native HTML5 Video Player (HTTP 206 Range streaming) */}
        {videoError ? (
          <div className="flex flex-col items-center justify-center gap-2.5 bg-[rgb(var(--gato-bg-rgb)/0.55)] px-4 py-7 text-center">
            <Film className="h-6 w-6 text-[var(--gato-dimmed)]" />
            <div className="space-y-1">
              <p className="text-xs font-medium text-[var(--gato-text)]">
                Unable to play video inline ({filename})
              </p>
              <p className="max-w-sm text-[11px] text-[var(--gato-dimmed)]">
                Containers like .mkv/.avi or unsupported codecs may not decode inline.
                Open in QuickTime or your default video player.
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                onClick={handleOpenExternal}
                className="inline-flex items-center gap-1.5 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.38)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>Open in QuickTime / Default App</span>
              </button>
              {!isRemote && (
                <button
                  type="button"
                  onClick={handleRevealInFinder}
                  className="inline-flex items-center gap-1.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-3 py-1.5 text-xs font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
                >
                  <FolderOpen className="h-3.5 w-3.5" />
                  <span>Reveal in Finder</span>
                </button>
              )}
            </div>
          </div>
        ) : (
          <video
            ref={videoElRef}
            controls
            playsInline
            preload="metadata"
            loop={videoLoop}
            src={mediaUrl}
            onLoadedMetadata={(e) => {
              const v = e.currentTarget;
              v.playbackRate = videoRate;
              setVideoMeta({
                w: v.videoWidth || 0,
                h: v.videoHeight || 0,
                duration: Number.isFinite(v.duration) ? v.duration : 0,
              });
            }}
            onError={() => setVideoError(true)}
            className="block max-h-[440px] w-full bg-black"
          />
        )}
      </div>

      <MediaLightboxModal
        open={lightboxOpen}
        kind="video"
        mediaUrl={mediaUrl}
        filename={filename}
        displayPath={displayPath}
        sizeLabel={sizeLabel}
        initialVideoTime={lightboxVideoTime}
        onClose={() => setLightboxOpen(false)}
        onOpenExternal={(path) => handleOpenExternal(undefined, path)}
        onRevealInFinder={(path) => handleRevealInFinder(undefined, path)}
      />
    </>
  );
});
