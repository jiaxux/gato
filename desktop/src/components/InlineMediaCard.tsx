/**
 * Orca-inspired inline Image, PDF, and Video visualization cards + shared
 * fullscreen `MediaLightboxModal` for Gato Desktop's Liquid Glass chat UI.
 *
 * - Probes local files via `resolveLocalMediaSafe` (or injected `resolveMedia`)
 *   and gracefully downgrades missing/disallowed paths to clickable path pills.
 * - Images: dark-glass framed preview, dimensions/size metadata, click-to-zoom
 *   lightbox with Fit <-> 100% zoom toggle, Copy path, Open externally.
 * - PDFs: embedded `<iframe>` with 380px <-> 640px expand toggle, automatic
 *   `fetch -> URL.createObjectURL(blob)` fallback (with strict revoke cleanup),
 *   fullscreen lightbox, and clear fallback CTA card on failure.
 * - Videos: native HTML5 `<video controls playsInline preload="metadata">`
 *   streamed over `gato-media://` HTTP 206 Range requests, fullscreen lightbox,
 *   and error fallback CTA.
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
} from "react";
import { createPortal } from "react-dom";
import {
  Check,
  ChevronsDownUp,
  ChevronsUpDown,
  Copy,
  ExternalLink,
  FileText,
  Film,
  Image as ImageIcon,
  Maximize2,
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
  type LocalMediaInfo,
  type MediaKind,
} from "../lib/mediaUrl";

export interface InlineMediaCardProps {
  src: string;
  alt?: string;
  kind?: MediaKind;
  sessionRoot?: string;
  artifactDir?: string;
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
  onClose: () => void;
  onOpenExternal: () => void;
}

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

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

// ============================================================================
// Shared Fullscreen Lightbox Modal (Portal to document.body)
// ============================================================================

export const MediaLightboxModal = memo(function MediaLightboxModal({
  open,
  kind,
  mediaUrl,
  filename,
  displayPath,
  sizeLabel,
  dimensionsLabel,
  onClose,
  onOpenExternal,
}: MediaLightboxModalProps) {
  const [zoomed, setZoomed] = useState(false);

  useEffect(() => {
    if (!open) {
      setZoomed(false);
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, onClose]);

  if (!open || typeof document === "undefined") {
    return null;
  }

  const badgeLabel = kind.toUpperCase();

  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`${filename} preview`}
      data-testid="media-lightbox"
      onClick={onClose}
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/82 p-4 backdrop-blur-md sm:p-6"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[92vh] w-full max-w-[min(94vw,1200px)] flex-col overflow-hidden rounded-2xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.96)] shadow-[var(--glass-shadow)]"
      >
        {/* Modal Header */}
        <div className="flex items-center justify-between gap-3 border-b border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-surface-rgb)/0.72)] px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="inline-flex shrink-0 items-center gap-1 rounded-md border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wide text-[var(--gato-accent)]">
              {badgeLabel}
            </span>
            <span
              className="truncate font-mono text-xs font-medium text-[var(--gato-text)]"
              title={displayPath}
            >
              {filename}
            </span>
            {dimensionsLabel && (
              <span className="hidden shrink-0 font-mono text-[11px] tabular-nums text-[var(--gato-dimmed)] sm:inline">
                {dimensionsLabel}
              </span>
            )}
            {sizeLabel && (
              <span className="hidden shrink-0 font-mono text-[11px] tabular-nums text-[var(--gato-hint)] sm:inline">
                {sizeLabel}
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {kind === "image" && (
              <button
                type="button"
                onClick={() => setZoomed((z) => !z)}
                aria-label={zoomed ? "Fit image to view" : "Zoom image to actual size"}
                aria-pressed={zoomed}
                className="inline-flex items-center gap-1 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-2 py-1 text-[11px] font-medium text-[var(--gato-text)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.5)] hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
              >
                {zoomed ? (
                  <>
                    <ZoomOut className="h-3.5 w-3.5" />
                    <span>Fit</span>
                  </>
                ) : (
                  <>
                    <ZoomIn className="h-3.5 w-3.5" />
                    <span>100%</span>
                  </>
                )}
              </button>
            )}
            <button
              type="button"
              onClick={onOpenExternal}
              aria-label="Open externally"
              title="Open externally"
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
        <div className="flex flex-1 items-center justify-center overflow-auto bg-[rgb(var(--gato-bg-rgb)/0.92)] p-3">
          {kind === "image" && (
            <img
              src={mediaUrl}
              alt={filename}
              onClick={() => setZoomed((z) => !z)}
              className={
                zoomed
                  ? "max-w-none cursor-zoom-out rounded-lg"
                  : "max-h-[80vh] max-w-full cursor-zoom-in rounded-lg object-contain"
              }
            />
          )}
          {kind === "pdf" && (
            <iframe
              src={mediaUrl}
              title={filename}
              className="h-[82vh] w-full rounded-lg border-0 bg-[var(--gato-bg)]"
            />
          )}
          {kind === "video" && (
            <video
              controls
              playsInline
              autoPlay
              src={mediaUrl}
              className="max-h-[82vh] max-w-full rounded-lg bg-black"
            />
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
});

// ============================================================================
// Inline Media Card (Image / PDF / Video + Missing-File Graceful Downgrade)
// ============================================================================

export const InlineMediaCard = memo(function InlineMediaCard({
  src,
  alt,
  kind: explicitKind,
  sessionRoot,
  artifactDir,
  onOpenFile,
  onNotify,
  resolveMedia,
  className,
}: InlineMediaCardProps) {
  const isRemote = useMemo(() => isRemoteMediaUrl(src), [src]);
  const isUnsafe = useMemo(() => isDangerousMediaUrl(src), [src]);

  const [probeState, setProbeState] = useState<
    | { status: "loading" }
    | { status: "missing" }
    | { status: "ready"; info: LocalMediaInfo }
  >(() => {
    if (isUnsafe || !src.trim()) {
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
  const [imgDims, setImgDims] = useState<{ w: number; h: number } | null>(null);
  const [imgError, setImgError] = useState(false);

  // PDF controls & automatic Blob URL fallback state
  const [pdfExpanded, setPdfExpanded] = useState(false);
  const [pdfMode, setPdfMode] = useState<"direct" | "loading-blob" | "blob" | "failed">(
    "direct",
  );
  const [pdfBlobUrl, setPdfBlobUrl] = useState<string | null>(null);
  const [pdfIframeEl, setPdfIframeEl] = useState<HTMLIFrameElement | null>(null);
  const blobUrlRef = useRef<string | null>(null);

  // Video error state
  const [videoError, setVideoError] = useState(false);

  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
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
      if (copyTimerRef.current) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, [revokeBlobUrl]);

  // Probe local media existence and metadata
  useEffect(() => {
    setImgDims(null);
    setImgError(false);
    setVideoError(false);
    setPdfMode("direct");
    setPdfBlobUrl(null);
    revokeBlobUrl();

    if (isUnsafe || !src.trim()) {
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
    void resolver(src, sessionRoot, artifactDir)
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
  }, [src, explicitKind, sessionRoot, artifactDir, isRemote, isUnsafe, resolveMedia, revokeBlobUrl]);

  const resolvedInfo = probeState.status === "ready" ? probeState.info : null;
  const resolvedKind: MediaKind =
    resolvedInfo?.kind ?? explicitKind ?? detectMediaKind(src) ?? "image";
  const filename =
    resolvedInfo?.filename || alt?.trim() || extractMediaFilename(src);
  const displayPath = resolvedInfo?.resolvedPath ?? src;
  const sizeLabel =
    resolvedInfo && resolvedInfo.sizeBytes > 0
      ? formatFileSize(resolvedInfo.sizeBytes)
      : "";
  const dimensionsLabel = imgDims ? `${imgDims.w}×${imgDims.h}` : "";

  const mediaUrl = useMemo(() => {
    if (probeState.status !== "ready") return "";
    const target = probeState.info.resolvedPath ?? src;
    return buildGatoMediaUrl(target, sessionRoot, artifactDir);
  }, [probeState, src, sessionRoot, artifactDir]);

  const handleOpenExternal = useCallback(
    (event?: MouseEvent) => {
      event?.stopPropagation();
      const target = displayPath;
      if (!target) return;
      if (onOpenFile) {
        onOpenFile(target);
        return;
      }
      if (isTauriRuntime()) {
        void gatoIpc
          .openExternal(target, isRemote ? "browser" : "finder")
          .catch(() => {
            onNotify?.("Could not open file externally", "error");
          });
        return;
      }
      if (isRemote && typeof window !== "undefined") {
        window.open(target, "_blank", "noopener,noreferrer");
      }
    },
    [displayPath, isRemote, onOpenFile, onNotify],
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

  // Missing / non-existent local file: graceful downgrade to clean clickable path pill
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
                <span>Open Externally</span>
              </button>
            </div>
          ) : (
            <div
              onClick={(e) => {
                e.stopPropagation();
                setLightboxOpen(true);
              }}
              className="relative flex cursor-zoom-in items-center justify-center bg-[rgb(var(--gato-bg-rgb)/0.48)] p-1.5"
            >
              <img
                src={mediaUrl}
                alt={alt || filename}
                loading="lazy"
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

          <figcaption className="flex items-center justify-between gap-2 border-t border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.42)] px-3.5 py-1.5">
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

            <div className="flex shrink-0 items-center gap-0.5 opacity-75 transition-opacity group-hover/media:opacity-100 focus-within:opacity-100">
              {!imgError && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    setLightboxOpen(true);
                  }}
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
              <button
                type="button"
                onClick={handleOpenExternal}
                aria-label="Open externally"
                title="Open externally"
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
          onOpenExternal={() => handleOpenExternal()}
        />
      </>
    );
  }

  // --------------------------------------------------------------------------
  // PDF CARD
  // --------------------------------------------------------------------------
  if (resolvedKind === "pdf") {
    const activePdfSrc = pdfMode === "blob" && pdfBlobUrl ? pdfBlobUrl : mediaUrl;
    const pdfHeightPx = pdfExpanded ? 640 : 380;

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
                title={pdfExpanded ? "Compact height (380px)" : "Expand height (640px)"}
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
                    <span>Expand</span>
                  </>
                )}
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setLightboxOpen(true);
                }}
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
              <button
                type="button"
                onClick={handleOpenExternal}
                aria-label="Open in default app"
                title="Open in Preview / Default App"
                className={actionBtnClass}
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Embedded PDF Viewer / Blob Fallback / Error CTA */}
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
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={handleOpenExternal}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.26)] cursor-pointer"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span>Open in Default App</span>
                </button>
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
            <iframe
              ref={setPdfIframeEl}
              src={activePdfSrc}
              title={filename}
              style={{ height: `${pdfHeightPx}px` }}
              className="block w-full border-0 bg-[rgb(var(--gato-bg-rgb)/0.85)] transition-[height] duration-200"
            />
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
          onOpenExternal={() => handleOpenExternal()}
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
        <div className="flex items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.44)] px-3.5 py-1.5">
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
            {sizeLabel && (
              <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--gato-hint)]">
                {sizeLabel}
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-0.5 opacity-80 transition-opacity group-hover/media:opacity-100 focus-within:opacity-100">
            {!videoError && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setLightboxOpen(true);
                }}
                aria-label="Fullscreen video"
                title="Fullscreen video"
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
            <button
              type="button"
              onClick={handleOpenExternal}
              aria-label="Open externally"
              title="Open externally"
              className={actionBtnClass}
            >
              <ExternalLink className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* Native HTML5 Video Player (HTTP 206 Range via gato-media://) */}
        {videoError ? (
          <div className="flex flex-col items-center justify-center gap-2.5 bg-[rgb(var(--gato-bg-rgb)/0.55)] px-4 py-7 text-center">
            <Film className="h-6 w-6 text-[var(--gato-dimmed)]" />
            <p className="text-xs text-[var(--gato-dimmed)]">
              Unable to play video inline ({filename})
            </p>
            <button
              type="button"
              onClick={handleOpenExternal}
              className="inline-flex items-center gap-1.5 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.38)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.24)] cursor-pointer"
            >
              <ExternalLink className="h-3.5 w-3.5" />
              <span>Open Externally</span>
            </button>
          </div>
        ) : (
          <video
            controls
            playsInline
            preload="metadata"
            src={mediaUrl}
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
        onClose={() => setLightboxOpen(false)}
        onOpenExternal={() => handleOpenExternal()}
      />
    </>
  );
});
