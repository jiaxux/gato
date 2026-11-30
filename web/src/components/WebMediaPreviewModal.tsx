import { useEffect, useRef, useState } from "react";
import { Download, ExternalLink, X } from "lucide-react";
import { getToken } from "../lib/token";

type MediaKind = "image" | "pdf" | "video";

function detectMediaKind(path: string): MediaKind {
  const clean = path.split("#")[0]?.split("?")[0]?.toLowerCase() ?? "";
  if (clean.endsWith(".pdf")) return "pdf";
  if (/\.(mp4|mov|mkv|webm|avi|m4v)$/.test(clean)) return "video";
  return "image";
}

function basename(path: string): string {
  const clean = path.split("#")[0]?.split("?")[0] ?? path;
  const parts = clean.split("/");
  return parts[parts.length - 1] || clean;
}

function buildMediaUrl(sessionId: string, path: string): string {
  return `/api/sessions/${encodeURIComponent(sessionId)}/media?path=${encodeURIComponent(path)}`;
}

interface Props {
  sessionId: string;
  mediaPath: string;
  onClose: () => void;
}

export function WebMediaPreviewModal({ sessionId, mediaPath, onClose }: Props) {
  const kind = detectMediaKind(mediaPath);
  const name = basename(mediaPath);
  const directUrl = buildMediaUrl(sessionId, mediaPath);

  const [prevDirectUrl, setPrevDirectUrl] = useState(directUrl);
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(kind !== "video");
  const [error, setError] = useState<string | null>(null);
  const [videoFallbackBlob, setVideoFallbackBlob] = useState<string | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const videoFallbackControllerRef = useRef<AbortController | null>(null);
  const videoFallbackInFlightRef = useRef(false);

  // Reset per-media state when `sessionId`/`mediaPath` changes while mounted.
  // Adjusting state during render avoids synchronous setState inside effects.
  if (directUrl !== prevDirectUrl) {
    setPrevDirectUrl(directUrl);
    setBlobUrl(null);
    setVideoFallbackBlob(null);
    setError(null);
    setLoading(kind !== "video");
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
    if (kind === "video") return;
    const controller = new AbortController();
    let createdUrl: string | null = null;

    const headers: Record<string, string> = {};
    const token = getToken();
    if (token) headers.Authorization = `Bearer ${token}`;

    fetch(directUrl, { credentials: "same-origin", headers, signal: controller.signal })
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
    // If cookie auth wasn't attached on a token-header-only session, retry via
    // authenticated fetch -> blob URL so playback still works smoothly.
    if (videoFallbackBlob) {
      setError("Could not play this video format in browser.");
      return;
    }
    const controller = new AbortController();
    videoFallbackControllerRef.current = controller;
    videoFallbackInFlightRef.current = true;
    const headers: Record<string, string> = {};
    const token = getToken();
    if (token) headers.Authorization = `Bearer ${token}`;
    setLoading(true);
    fetch(directUrl, { credentials: "same-origin", headers, signal: controller.signal })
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

  const badgeClass =
    kind === "image"
      ? "bg-emerald-500/20 text-emerald-300 border-emerald-500/30"
      : kind === "pdf"
        ? "bg-amber-500/20 text-amber-300 border-amber-500/30"
        : "bg-sky-500/20 text-sky-300 border-sky-500/30";
  const badgeText = kind === "image" ? "IMG" : kind === "pdf" ? "PDF" : "VID";
  const downloadHref = blobUrl ?? videoFallbackBlob ?? directUrl;

  return (
    <div
      ref={dialogRef}
      tabIndex={-1}
      data-local-keyboard-scope
      role="dialog"
      aria-modal="true"
      aria-label={`Preview ${name}`}
      className="fixed inset-0 z-50 flex flex-col bg-black/85 safe-area-inset animate-fade-in outline-none"
      onClick={onClose}
    >
      {/* Top Kanagawa header bar */}
      <div
        className="flex items-center gap-2 border-b border-surface-700/60 bg-surface-900 px-3 py-2.5 shrink-0"
        onClick={(e) => e.stopPropagation()}
      >
        <span className={`px-1.5 py-0.5 text-[10px] font-semibold rounded border shrink-0 ${badgeClass}`}>
          {badgeText}
        </span>
        <span className="truncate text-sm font-medium text-text-primary flex-1 min-w-0" title={mediaPath}>
          {name}
        </span>
        <a
          href={downloadHref}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex items-center gap-1 rounded-md border border-surface-700 bg-surface-800 px-2.5 py-1.5 text-xs text-text-secondary hover:text-text-primary touch-manipulation"
          title="Open in new tab"
        >
          <ExternalLink className="h-3.5 w-3.5" />
          <span className="hidden sm:inline">Open</span>
        </a>
        <a
          href={downloadHref}
          download={name}
          className="inline-flex items-center gap-1 rounded-md border border-surface-700 bg-surface-800 px-2.5 py-1.5 text-xs text-text-secondary hover:text-text-primary touch-manipulation"
          title="Download"
        >
          <Download className="h-3.5 w-3.5" />
        </a>
        <button
          type="button"
          onClick={onClose}
          aria-label="Close media preview"
          className="inline-flex h-8 w-8 items-center justify-center rounded-md border border-surface-700 bg-surface-800 text-text-secondary hover:text-text-primary touch-manipulation"
        >
          <X className="h-4 w-4" />
        </button>
      </div>

      {/* Media viewport */}
      <div
        className="flex-1 min-h-0 flex items-center justify-center p-2 sm:p-4 overflow-auto"
        onClick={(e) => e.stopPropagation()}
      >
        {loading && !error && (
          <div className="text-sm text-text-dim animate-pulse">Loading {name}…</div>
        )}
        {error && (
          <div className="max-w-md rounded-lg border border-surface-700 bg-surface-900 p-4 text-center">
            <p className="text-sm font-medium text-red-400 mb-1">Unable to preview media</p>
            <p className="text-xs text-text-dim break-all">{error}</p>
            <p className="mt-2 text-[11px] text-text-dim font-mono break-all">{mediaPath}</p>
          </div>
        )}
        {!loading && !error && kind === "image" && blobUrl && (
          <img
            src={blobUrl}
            alt={name}
            className="max-h-full max-w-full rounded-md object-contain shadow-2xl"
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
            <a
              href={blobUrl}
              target="_blank"
              rel="noopener noreferrer"
              className="sm:hidden inline-flex items-center gap-1.5 rounded-full bg-brand-600 px-4 py-2 text-xs font-medium text-white shadow touch-manipulation"
            >
              <ExternalLink className="h-3.5 w-3.5" />
              Open Full PDF in Safari
            </a>
          </div>
        )}
      </div>
    </div>
  );
}
