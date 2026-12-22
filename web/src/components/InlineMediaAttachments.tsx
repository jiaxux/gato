import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronLeft, Download, ExternalLink, FileText, Film, Maximize2 } from "lucide-react";
import {
  buildMediaAuthHeaders,
  buildSessionMediaUrl,
  detectMediaKind,
  extractMediaPathsFromText,
  formatBytes,
  hasStoredDeviceBinding,
  mediaBasename,
  parseContentRangeTotal,
  type MediaKind,
} from "../lib/media";
import { getToken } from "../lib/token";
import { useMediaViewer } from "./MediaViewerContext";

interface BlobFetchResult {
  url: string;
  blobUrl: string | null;
  error: string | null;
}

/** Fetch a media URL with credentials + auth headers into a managed blob object URL.
 *  Keyed by URL so stale responses drop cleanly without synchronous setState in effects. */
function useAuthenticatedMediaBlob(
  url: string,
  enabled: boolean,
): {
  blobUrl: string | null;
  loading: boolean;
  error: string | null;
} {
  const [result, setResult] = useState<BlobFetchResult>({ url: "", blobUrl: null, error: null });

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    let createdUrl: string | null = null;

    fetch(url, {
      credentials: "same-origin",
      headers: buildMediaAuthHeaders(),
      signal: controller.signal,
    })
      .then(async (res) => {
        if (!res.ok) {
          const msg = (await res.text().catch(() => "")).trim();
          throw new Error(msg || `HTTP ${res.status}`);
        }
        return res.blob();
      })
      .then((blob) => {
        if (controller.signal.aborted) return;
        if (typeof URL.createObjectURL !== "function") {
          throw new Error("Blob URLs unavailable");
        }
        createdUrl = URL.createObjectURL(blob);
        if (controller.signal.aborted) {
          if (typeof URL.revokeObjectURL === "function") URL.revokeObjectURL(createdUrl);
          createdUrl = null;
          return;
        }
        setResult({ url, blobUrl: createdUrl, error: null });
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted) return;
        setResult({
          url,
          blobUrl: null,
          error: err instanceof Error ? err.message : "Failed to load media",
        });
      });

    return () => {
      controller.abort();
      if (createdUrl) {
        if (typeof URL.revokeObjectURL === "function") URL.revokeObjectURL(createdUrl);
        createdUrl = null;
      }
    };
  }, [url, enabled]);

  if (!enabled) return { blobUrl: null, loading: false, error: null };
  const matched = result.url === url ? result : null;
  return {
    blobUrl: matched?.blobUrl ?? null,
    loading: matched === null,
    error: matched?.error ?? null,
  };
}

export interface InlineImageCardProps {
  sessionId: string;
  mediaPath: string;
  alt?: string;
  onOpen?: (mediaPath: string) => void;
  /** Optional fallback rendered on 404/403/decode error (defaults to `null` so
   *  plain-text false positives disappear cleanly without broken icons). */
  fallback?: ReactNode;
  className?: string;
}

/**
 * Rounded lazy inline image card.
 * - Uses direct `/media` URL in cookie auth mode (native `loading="lazy"`).
 * - Uses authenticated `fetch` -> blob URL in bearer-token mode (or as a 1-shot
 *   fallback when passphrase device-binding auth rejects a bare `<img>` tag).
 * - Silently collapses to `fallback` (default `null`) on 404/403/decode error.
 */
export function InlineImageCard({
  sessionId,
  mediaPath,
  alt,
  onOpen,
  fallback = null,
  className,
}: InlineImageCardProps) {
  const ctx = useMediaViewer();
  const handleOpen = onOpen ?? (ctx.onOpenMedia ? (p: string) => ctx.onOpenMedia?.(p, sessionId) : undefined);
  const directUrl = buildSessionMediaUrl(sessionId, mediaPath);
  const name = alt || mediaBasename(mediaPath);
  const tokenMode = Boolean(getToken());

  // Per-URL failure/fallback state keyed by `directUrl`.
  const [imgState, setImgState] = useState<{ url: string; failed: boolean; useFallbackFetch: boolean }>({
    url: directUrl,
    failed: false,
    useFallbackFetch: false,
  });
  const current = imgState.url === directUrl ? imgState : { url: directUrl, failed: false, useFallbackFetch: false };

  const shouldAuthFetch = tokenMode || current.useFallbackFetch;
  const { blobUrl, loading, error } = useAuthenticatedMediaBlob(directUrl, shouldAuthFetch);

  const handleImgError = () => {
    // If direct <img> failed under passphrase + device-binding auth, retry once via
    // authenticated fetch (which attaches X-Aoe-Device-Binding + cookie).
    if (!shouldAuthFetch && hasStoredDeviceBinding()) {
      setImgState({ url: directUrl, failed: false, useFallbackFetch: true });
      return;
    }
    setImgState({ url: directUrl, failed: true, useFallbackFetch: current.useFallbackFetch });
  };

  if (current.failed || error) {
    return <>{fallback}</>;
  }

  const resolvedSrc = shouldAuthFetch ? blobUrl : directUrl;
  if (shouldAuthFetch && (loading || !resolvedSrc)) {
    return null;
  }

  return (
    <button
      type="button"
      data-testid="inline-image-card"
      data-media-path={mediaPath}
      onClick={(e) => {
        e.stopPropagation();
        handleOpen?.(mediaPath);
      }}
      aria-label={`Preview image ${name}`}
      className={`group relative block overflow-hidden rounded-xl border border-surface-700/70 bg-surface-950/60 text-left transition-transform active:scale-[0.98] cursor-pointer touch-manipulation ${
        className ?? "max-w-[300px]"
      }`}
    >
      <img
        src={resolvedSrc ?? directUrl}
        alt={name}
        loading="lazy"
        decoding="async"
        onError={handleImgError}
        className="block max-h-[260px] w-full object-cover"
      />
      <span className="pointer-events-none absolute right-1.5 bottom-1.5 rounded-md bg-black/65 px-1.5 py-0.5 font-mono text-[10px] font-medium text-white/90 backdrop-blur-xs opacity-90">
        {mediaBasename(mediaPath)}
      </span>
    </button>
  );
}

export interface InlineVideoCardProps {
  sessionId: string;
  mediaPath: string;
  onOpen?: (mediaPath: string) => void;
  className?: string;
}

/**
 * Rounded inline `<video controls playsInline preload="metadata">` card with
 * compact `VID` footer and 1-tap fullscreen trigger. Collapses cleanly to `null`
 * on 404/403/playback error.
 */
export function InlineVideoCard({ sessionId, mediaPath, onOpen, className }: InlineVideoCardProps) {
  const ctx = useMediaViewer();
  const handleOpen = onOpen ?? (ctx.onOpenMedia ? (p: string) => ctx.onOpenMedia?.(p, sessionId) : undefined);
  const directUrl = buildSessionMediaUrl(sessionId, mediaPath);
  const name = mediaBasename(mediaPath);

  const [videoState, setVideoState] = useState<{
    url: string;
    failed: boolean;
    useFallbackFetch: boolean;
  }>({ url: directUrl, failed: false, useFallbackFetch: false });
  const current =
    videoState.url === directUrl ? videoState : { url: directUrl, failed: false, useFallbackFetch: false };

  const { blobUrl, loading, error } = useAuthenticatedMediaBlob(directUrl, current.useFallbackFetch);

  const handleVideoError = () => {
    if (!current.useFallbackFetch && (Boolean(getToken()) || hasStoredDeviceBinding())) {
      setVideoState({ url: directUrl, failed: false, useFallbackFetch: true });
      return;
    }
    setVideoState({ url: directUrl, failed: true, useFallbackFetch: current.useFallbackFetch });
  };

  if (current.failed || error) {
    return null;
  }

  const videoSrc = current.useFallbackFetch ? blobUrl : directUrl;

  return (
    <div
      data-testid="inline-video-card"
      data-media-path={mediaPath}
      onClick={(e) => e.stopPropagation()}
      className={`overflow-hidden rounded-xl border border-surface-700/70 bg-surface-950 ${
        className ?? "max-w-[340px]"
      }`}
    >
      {current.useFallbackFetch && (loading || !videoSrc) ? (
        <div className="flex h-36 items-center justify-center bg-black text-xs text-text-dim animate-pulse">
          Loading {name}…
        </div>
      ) : (
        <video
          src={videoSrc ?? directUrl}
          controls
          playsInline
          preload="metadata"
          onError={handleVideoError}
          className="block max-h-[260px] w-full bg-black object-contain"
        />
      )}
      <div className="flex items-center gap-2 border-t border-surface-700/60 bg-surface-850/95 px-2.5 py-1.5">
        <span className="shrink-0 rounded border border-sky-500/30 bg-sky-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-sky-300">
          VID
        </span>
        <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-text-secondary" title={mediaPath}>
          {name}
        </span>
        {handleOpen && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              handleOpen(mediaPath);
            }}
            aria-label={`Open video ${name} fullscreen`}
            title="Open fullscreen"
            className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg border border-surface-700/70 bg-surface-800 text-text-secondary hover:text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
          >
            <Maximize2 className="h-3.5 w-3.5" />
          </button>
        )}
      </div>
    </div>
  );
}

export interface InlinePdfCardProps {
  sessionId: string;
  mediaPath: string;
  onOpen?: (mediaPath: string) => void;
  className?: string;
}

interface PdfProbeResult {
  url: string;
  available: boolean;
  totalBytes: number | null;
}

/**
 * Lightweight PDF attachment card backed by a 1-byte `Range: bytes=0-0` probe.
 * Silently hides (`null`) on 404/403/error; renders filename + formatted size
 * parsed from `Content-Range` when available.
 */
export function InlinePdfCard({ sessionId, mediaPath, onOpen, className }: InlinePdfCardProps) {
  const ctx = useMediaViewer();
  const handleOpen = onOpen ?? (ctx.onOpenMedia ? (p: string) => ctx.onOpenMedia?.(p, sessionId) : undefined);
  const directUrl = buildSessionMediaUrl(sessionId, mediaPath);
  const name = mediaBasename(mediaPath);

  const [probe, setProbe] = useState<PdfProbeResult>({ url: "", available: false, totalBytes: null });

  useEffect(() => {
    const controller = new AbortController();

    fetch(directUrl, {
      credentials: "same-origin",
      headers: buildMediaAuthHeaders({ Range: "bytes=0-0" }),
      signal: controller.signal,
    })
      .then((res) => {
        void res.body?.cancel?.().catch(() => {});
        if (controller.signal.aborted) return;
        if (!res.ok) {
          setProbe({ url: directUrl, available: false, totalBytes: null });
          return;
        }
        const fromRange = parseContentRangeTotal(res.headers.get("Content-Range"));
        const rawLen = res.headers.get("Content-Length");
        const fromLength = rawLen && /^\d+$/.test(rawLen.trim()) ? Number(rawLen.trim()) : null;
        setProbe({
          url: directUrl,
          available: true,
          totalBytes: fromRange ?? (res.status === 200 ? fromLength : null),
        });
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        setProbe({ url: directUrl, available: false, totalBytes: null });
      });

    return () => {
      controller.abort();
    };
  }, [directUrl]);

  if (probe.url !== directUrl || !probe.available) {
    return null;
  }

  const sizeLabel = formatBytes(probe.totalBytes);

  return (
    <button
      type="button"
      data-testid="inline-pdf-card"
      data-media-path={mediaPath}
      onClick={(e) => {
        e.stopPropagation();
        handleOpen?.(mediaPath);
      }}
      aria-label={`Open PDF ${name}`}
      className={`flex w-full items-center gap-2.5 rounded-xl border border-surface-700/70 bg-surface-850/95 px-3 py-2.5 text-left transition-colors hover:bg-surface-800 active:scale-[0.99] cursor-pointer touch-manipulation ${
        className ?? "max-w-[340px]"
      }`}
    >
      <span className="flex h-10 w-10 shrink-0 flex-col items-center justify-center rounded-lg border border-amber-500/30 bg-amber-500/15 text-amber-300">
        <FileText className="h-4 w-4" aria-hidden="true" />
        <span className="mt-0.5 font-mono text-[8px] font-bold leading-none tracking-wider">PDF</span>
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-xs font-semibold text-text-primary" title={mediaPath}>
          {name}
        </span>
        <span className="mt-0.5 block truncate font-mono text-[11px] text-text-dim">
          {sizeLabel ? `PDF · ${sizeLabel}` : "PDF document"}
        </span>
      </span>
      <Maximize2 className="h-3.5 w-3.5 shrink-0 text-text-dim" aria-hidden="true" />
    </button>
  );
}

export interface InlineMediaGalleryProps {
  sessionId: string;
  /** Raw message text to extract media paths from (ignored when `paths` is provided). */
  text?: string;
  /** Explicit media paths (bypasses text extraction). */
  paths?: string[];
  /** Exclude paths already rendered as Markdown `![alt](path)` images (defaults to true). */
  excludeMarkdownImages?: boolean;
  onOpenMedia?: (mediaPath: string) => void;
  className?: string;
}

/**
 * Renders natural inline image, PDF, and video cards extracted from a message.
 * Stamped with `data-no-swipe-drawer="true"` so interacting with attachments
 * never triggers the mobile swipe drawer, and `empty:hidden` so false-positive
 * paths that collapse to `null` leave zero empty vertical whitespace.
 */
export function InlineMediaGallery({
  sessionId,
  text,
  paths,
  excludeMarkdownImages = true,
  onOpenMedia,
  className,
}: InlineMediaGalleryProps) {
  const ctx = useMediaViewer();
  const handleOpen = useCallback(
    (mediaPath: string) => {
      if (onOpenMedia) onOpenMedia(mediaPath);
      else ctx.onOpenMedia?.(mediaPath, sessionId);
    },
    [ctx, onOpenMedia, sessionId],
  );

  const resolvedPaths = useMemo(() => {
    if (paths) return paths;
    if (!text) return [];
    return extractMediaPathsFromText(text, { excludeMarkdownImages });
  }, [paths, text, excludeMarkdownImages]);

  const { images, other } = useMemo(() => {
    const imgs: string[] = [];
    const rest: { path: string; kind: "pdf" | "video" }[] = [];
    for (const p of resolvedPaths) {
      const kind = detectMediaKind(p);
      if (kind === "image") imgs.push(p);
      else if (kind === "pdf" || kind === "video") rest.push({ path: p, kind });
    }
    return { images: imgs, other: rest };
  }, [resolvedPaths]);

  if (images.length === 0 && other.length === 0) {
    return null;
  }

  return (
    <div
      data-no-swipe-drawer="true"
      data-testid="inline-media-gallery"
      onClick={(e) => e.stopPropagation()}
      className={`mt-2 space-y-2 max-w-full empty:hidden ${className ?? ""}`}
    >
      {images.length > 0 && (
        <div
          className={
            images.length === 1
              ? "flex flex-col gap-2 empty:hidden"
              : "grid max-w-[360px] grid-cols-[repeat(auto-fit,minmax(132px,1fr))] gap-2 empty:hidden"
          }
        >
          {images.map((p) => (
            <InlineImageCard
              key={p}
              sessionId={sessionId}
              mediaPath={p}
              onOpen={handleOpen}
              className={images.length === 1 ? "max-w-[300px]" : "w-full"}
            />
          ))}
        </div>
      )}
      {other.map(({ path, kind }) =>
        kind === "pdf" ? (
          <InlinePdfCard key={path} sessionId={sessionId} mediaPath={path} onOpen={handleOpen} />
        ) : (
          <InlineVideoCard key={path} sessionId={sessionId} mediaPath={path} onOpen={handleOpen} />
        ),
      )}
    </div>
  );
}

export interface InlineMediaFileViewerProps {
  sessionId: string;
  filePath: string;
  onBack?: () => void;
  onOpenFullscreen?: () => void;
}

function mediaBadgeMeta(kind: MediaKind): { label: string; className: string } {
  switch (kind) {
    case "image":
      return { label: "IMG", className: "bg-emerald-500/20 text-emerald-300 border-emerald-500/30" };
    case "pdf":
      return { label: "PDF", className: "bg-amber-500/20 text-amber-300 border-amber-500/30" };
    case "video":
      return { label: "VID", className: "bg-sky-500/20 text-sky-300 border-sky-500/30" };
  }
}

/**
 * Inline media file previewer for `FilesPane`. Renders images, PDFs, and videos
 * directly inside the Files pane with a 1-tap fullscreen lightbox button and
 * matches `FileContentViewer`'s header & focus restoration contract.
 */
export function InlineMediaFileViewer({ sessionId, filePath, onBack, onOpenFullscreen }: InlineMediaFileViewerProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const kind: MediaKind = detectMediaKind(filePath) ?? "image";
  const badge = mediaBadgeMeta(kind);
  const name = mediaBasename(filePath);
  const directUrl = buildSessionMediaUrl(sessionId, filePath);

  const [videoFallback, setVideoFallback] = useState<{ url: string; enabled: boolean; failed: boolean }>({
    url: directUrl,
    enabled: false,
    failed: false,
  });
  const currentVideo =
    videoFallback.url === directUrl ? videoFallback : { url: directUrl, enabled: false, failed: false };

  const shouldFetchBlob = kind === "image" || kind === "pdf" || currentVideo.enabled;
  const { blobUrl, loading, error } = useAuthenticatedMediaBlob(directUrl, shouldFetchBlob);

  useEffect(() => {
    containerRef.current?.focus();
  }, [filePath]);

  const handleVideoError = () => {
    if (!currentVideo.enabled) {
      setVideoFallback({ url: directUrl, enabled: true, failed: false });
      return;
    }
    setVideoFallback({ url: directUrl, enabled: true, failed: true });
  };

  const downloadHref = blobUrl ?? directUrl;

  return (
    <div
      ref={containerRef}
      tabIndex={-1}
      data-no-swipe-drawer="true"
      data-testid="inline-media-file-viewer"
      className="flex-1 flex flex-col bg-surface-900 overflow-hidden focus:outline-none"
    >
      <div className="px-3 py-2 border-b border-surface-700/20 flex items-center gap-2 shrink-0">
        {onBack && (
          <button
            type="button"
            onClick={onBack}
            className="text-text-dim hover:text-text-secondary cursor-pointer transition-colors flex items-center gap-1 text-[11px] touch-manipulation"
            title="Back to files"
            aria-label="Back to files"
          >
            <ChevronLeft className="h-3.5 w-3.5" aria-hidden="true" />
            <span className="hidden sm:inline">Files</span>
          </button>
        )}
        <span
          className={`shrink-0 rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${badge.className}`}
        >
          {badge.label}
        </span>
        <span className="font-mono text-[12px] text-text-primary truncate flex-1 min-w-0" title={filePath}>
          {filePath}
        </span>
        {onOpenFullscreen && (
          <button
            type="button"
            onClick={onOpenFullscreen}
            aria-label="Open fullscreen preview"
            title="Fullscreen preview"
            className="inline-flex items-center gap-1 rounded-md border border-surface-700/60 bg-surface-800 px-2 py-1 text-[11px] font-medium text-text-secondary hover:text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
          >
            <Maximize2 className="h-3.5 w-3.5" aria-hidden="true" />
            <span className="hidden sm:inline">Fullscreen</span>
          </button>
        )}
        <a
          href={downloadHref}
          download={name}
          aria-label={`Download ${name}`}
          title="Download"
          className="inline-flex items-center justify-center rounded-md border border-surface-700/60 bg-surface-800 p-1.5 text-text-secondary hover:text-text-primary active:bg-surface-700 touch-manipulation"
        >
          <Download className="h-3.5 w-3.5" aria-hidden="true" />
        </a>
      </div>

      <div className="flex-1 min-h-0 flex flex-col items-center justify-center overflow-auto p-3">
        {loading && !error && <div className="text-xs text-text-dim animate-pulse">Loading {name}…</div>}
        {(error || currentVideo.failed) && (
          <div className="max-w-sm rounded-xl border border-surface-700/70 bg-surface-850 p-4 text-center">
            <p className="text-xs font-medium text-status-error">Could not preview media file</p>
            <p className="mt-1 text-[11px] text-text-dim break-all">{error ?? "Playback failed"}</p>
          </div>
        )}
        {!loading && !error && kind === "image" && blobUrl && (
          <button
            type="button"
            onClick={onOpenFullscreen}
            aria-label={`Open ${name} fullscreen`}
            className="max-h-full max-w-full cursor-pointer touch-manipulation"
          >
            <img src={blobUrl} alt={name} className="max-h-[75vh] max-w-full rounded-lg object-contain shadow-lg" />
          </button>
        )}
        {!error && !currentVideo.failed && kind === "video" && (
          <div className="flex w-full max-w-2xl flex-col items-center gap-2">
            {currentVideo.enabled && (loading || !blobUrl) ? (
              <div className="flex h-48 w-full items-center justify-center rounded-lg bg-black text-xs text-text-dim animate-pulse">
                <Film className="mr-1.5 h-4 w-4" aria-hidden="true" />
                Loading {name}…
              </div>
            ) : (
              <video
                src={currentVideo.enabled ? (blobUrl ?? directUrl) : directUrl}
                controls
                playsInline
                preload="metadata"
                onError={handleVideoError}
                className="max-h-[72vh] w-full rounded-lg bg-black object-contain shadow-lg"
              />
            )}
          </div>
        )}
        {!loading && !error && kind === "pdf" && blobUrl && (
          <div className="flex h-full w-full flex-col gap-2">
            <iframe
              src={blobUrl}
              title={name}
              className="min-h-[320px] w-full flex-1 rounded-lg border border-surface-700/60 bg-white"
            />
            <div className="flex shrink-0 flex-wrap items-center justify-center gap-2 pt-1">
              <a
                href={blobUrl}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex items-center gap-1.5 rounded-full bg-brand-600 px-4 py-2 text-xs font-medium text-white shadow active:bg-brand-700 touch-manipulation"
              >
                <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                Open Full PDF
              </a>
              {onOpenFullscreen && (
                <button
                  type="button"
                  onClick={onOpenFullscreen}
                  className="inline-flex items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3.5 py-2 text-xs font-medium text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
                >
                  <Maximize2 className="h-3.5 w-3.5" aria-hidden="true" />
                  Fullscreen
                </button>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
