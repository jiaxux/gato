/// <reference types="vite/client" />
/**
 * Publication-grade Retina cross-platform PDF viewer powered by `pdfjs-dist`
 * for Gato Desktop (macOS WKWebView & Linux WebKitGTK).
 *
 * - Strictly lazy-loaded (`import("pdfjs-dist/legacy/build/pdf.mjs")` +
 *   `pdf.worker.min.mjs?url`): 0 kB on cold start and full ES polyfill
 *   compatibility across macOS 13+ WKWebView and Linux WebKitGTK.
 * - Exact Retina HiDPI `<canvas>` rendering (`Math.min(devicePixelRatio, 3)`)
 *   so 6pt/8pt IEEE/RSS vector plots & equations are razor sharp.
 * - Cancels in-flight `RenderTask` cleanly on zoom/page/reload/unmount with
 *   zero `RenderingCancelledException` leaks.
 * - Two calm Apple Liquid Glass modes:
 *   - `mode="compact"`: inline chat preview (`420px` / expandable `720px`) with
 *     page badge (`1 / 12` or `1 pg`), compact prev/next arrows, and hover-expand.
 *   - `mode="full"`: Lightbox & FilePreviewPane viewer with page stepper +
 *     editable jump, Fit-to-width (`ResizeObserver`) + manual zoom (`50%..300%`),
 *     keyboard navigation (`←`/`→`/`+`/`-`/`0`), Paper Tint (`Original` / `Dim` /
 *     `Dark`), and visibility-gated ~2.5s live auto-reload on `latexmk` recompile
 *     that preserves current page & zoom while showing a 2s `"Updated"` pill.
 * - Automatic fallback to native `<iframe>` (+ Blob URL fallback & external-open
 *   CTA) ONLY if pdf.js cannot initialize or canvas 2D is unavailable.
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from "react";
import {
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  ExternalLink,
  FileText,
  FolderOpen,
  Maximize2,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { gatoIpc } from "../lib/ipc";
import { splitMediaFragment, type LocalMediaInfo } from "../lib/mediaUrl";

export type PdfPaperTint = "original" | "dim" | "dark";

export type PdfMediaProbeInfo = Omit<LocalMediaInfo, "kind"> & {
  kind: LocalMediaInfo["kind"] | string | null;
  mtimeMs?: number | null;
};

export interface PdfViewportLike {
  width: number;
  height: number;
}

export interface PdfRenderTaskLike {
  promise: Promise<unknown>;
  cancel: () => void;
}

export interface PdfPageLike {
  getViewport: (params: { scale: number }) => PdfViewportLike;
  render: (params: {
    canvas?: HTMLCanvasElement | null;
    canvasContext?: CanvasRenderingContext2D | null;
    viewport: PdfViewportLike;
    transform?: number[];
  }) => PdfRenderTaskLike;
  cleanup?: () => boolean | void;
}

export interface PdfDocumentLike {
  numPages: number;
  getPage: (pageNumber: number) => Promise<PdfPageLike>;
  destroy?: () => Promise<void> | void;
}

export interface PdfLoadingTaskLike {
  promise: Promise<PdfDocumentLike>;
  destroy?: () => Promise<void> | void;
}

export interface PdfJsModuleLike {
  getDocument: (params: {
    url: string;
    useSystemFonts?: boolean;
    useWasm?: boolean;
    disableWorkerRendering?: boolean;
    withCredentials?: boolean;
  }) => PdfLoadingTaskLike;
  GlobalWorkerOptions?: {
    workerSrc: string;
  };
}

export interface PdfViewerProps {
  /** Resolved HTTP / `gato-media://` / `blob:` URL (may include `#page=N`). */
  url: string;
  /** Display filename for accessibility and fallback CTA. */
  filename: string;
  /** `"compact"` for inline chat cards, `"full"` for Lightbox & FilePreviewPane. */
  mode: "compact" | "full";
  /** Optional explicit starting page (otherwise parsed from `#page=N` fragment). */
  initialPage?: number;
  /** Local path for visibility-gated live auto-reload polling (`latexmk`). */
  localPath?: string;
  sessionRoot?: string;
  artifactDir?: string;
  /** Initial modification timestamp (ms) & size for auto-reload change detection. */
  initialMtimeMs?: number | null;
  initialSizeBytes?: number;
  /** Poll `resolveLocalMedia` every ~2.5s while visible to hot-reload recompiled PDFs. */
  autoReload?: boolean;
  /** Override poll interval in ms (defaults to 2500; useful for deterministic tests). */
  pollIntervalMs?: number;
  /** Optional custom resolver override (defaults to uncached `gatoIpc.resolveLocalMedia` in Tauri). */
  resolveMedia?: (
    path: string,
    root?: string,
    artifactDir?: string,
  ) => Promise<PdfMediaProbeInfo>;
  /** Compact mode max height in pixels (420px default, 720px when Tall toggled). */
  compactHeightPx?: number;
  /** Compact mode callback to open the full Lightbox modal. */
  onExpandFullscreen?: () => void;
  /** Fallback CTA callbacks. */
  onOpenExternal?: () => void;
  onRevealInFinder?: () => void;
  onCopyPath?: () => void;
  /** Whether the PDF is served from a remote HTTP(S) origin (disables local polling). */
  isRemote?: boolean;
  /** Bind keyboard shortcuts (`←`/`→`/`+`/`-`/`0`) on `window` in full mode (default false; container keydown always active). */
  enableWindowKeyboard?: boolean;
  /** Optional test override for loading `pdfjs-dist`. */
  pdfjsLoader?: () => Promise<PdfJsModuleLike>;
  className?: string;
}

const MIN_ZOOM = 0.5;
const MAX_ZOOM = 3.0;
const ZOOM_STEP = 0.25;
const DEFAULT_POLL_INTERVAL_MS = 2500;
const UPDATED_BADGE_MS = 2000;
const MAX_RETINA_DPR = 3;

let sharedPdfJsPromise: Promise<PdfJsModuleLike> | null = null;

/** Lazy-load `pdfjs-dist` (legacy build with full WebKit polyfills) + worker URL once. */
export async function loadPdfJs(): Promise<PdfJsModuleLike> {
  if (!sharedPdfJsPromise) {
    sharedPdfJsPromise = (async () => {
      const pdfjs = (await import(
        "pdfjs-dist/legacy/build/pdf.mjs"
      )) as unknown as PdfJsModuleLike;
      if (pdfjs.GlobalWorkerOptions && !pdfjs.GlobalWorkerOptions.workerSrc) {
        try {
          const workerMod = await import(
            "pdfjs-dist/legacy/build/pdf.worker.min.mjs?url"
          );
          if (typeof workerMod?.default === "string" && workerMod.default.length > 0) {
            pdfjs.GlobalWorkerOptions.workerSrc = workerMod.default;
          }
        } catch {
          // Worker URL unavailable (e.g. restricted bundler or test env); pdf.js
          // will attempt main-thread fallback or trigger our clean iframe fallback.
        }
      }
      return pdfjs;
    })().catch((err) => {
      sharedPdfJsPromise = null;
      throw err;
    });
  }
  return sharedPdfJsPromise;
}

/** Reset the cached lazy `pdfjs-dist` module promise (primarily for unit tests). */
export function resetPdfJsLoaderForTests(): void {
  sharedPdfJsPromise = null;
}

/**
 * Feature-detect whether the current runtime can render a 2D `<canvas>` for
 * pdf.js. Real browsers (macOS WKWebView, Linux WebKitGTK, Chromium, Firefox)
 * always return `true`; unmocked jsdom returns `false` synchronously without
 * triggering jsdom's noisy `"Not implemented"` console error.
 */
export function supportsPdfJsCanvas(): boolean {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return false;
  }
  const isJsdom =
    typeof navigator !== "undefined" && /\bjsdom\b/i.test(navigator.userAgent);
  if (isJsdom) {
    const proto =
      typeof HTMLCanvasElement !== "undefined"
        ? HTMLCanvasElement.prototype
        : undefined;
    const getCtx = proto?.getContext as
      | (((...args: unknown[]) => unknown) & {
          mock?: unknown;
          _isMockFunction?: boolean;
        })
      | undefined;
    if (!getCtx) return false;
    return Boolean(getCtx.mock || getCtx._isMockFunction);
  }
  return true;
}

/** Parse `#page=N` from a URL or file path fragment (returns 1-based page or null). */
export function parsePdfPageFragment(urlOrPath: string): number | null {
  if (!urlOrPath) return null;
  const { fragment } = splitMediaFragment(urlOrPath);
  if (!fragment) return null;
  const clean = fragment.startsWith("#") ? fragment.slice(1) : fragment;
  const match = /(?:^|&)page=(\d+)/i.exec(clean);
  if (!match) return null;
  const parsed = Number.parseInt(match[1], 10);
  return Number.isFinite(parsed) && parsed >= 1 ? parsed : null;
}

/** Strip any `#fragment` from a URL before passing it to `pdfjs.getDocument`. */
export function stripUrlFragment(url: string): string {
  const hashIdx = url.indexOf("#");
  return hashIdx === -1 ? url : url.slice(0, hashIdx);
}

/**
 * Append or replace the `?v=<version>` / `&v=<version>` cache-buster on a URL
 * while preserving any `#fragment` when `preserveFragment` is true.
 */
export function withPdfCacheBuster(
  url: string,
  version: number,
  preserveFragment = false,
): string {
  if (!url) return "";
  const { path: baseUrl, fragment } = splitMediaFragment(url);
  if (!baseUrl || /^blob:|^data:/i.test(baseUrl)) {
    return preserveFragment && fragment ? `${baseUrl}${fragment}` : baseUrl;
  }
  const v = Math.max(1, Math.floor(version));
  const qIdx = baseUrl.indexOf("?");
  let updated: string;
  if (qIdx === -1) {
    updated = `${baseUrl}?v=${v}`;
  } else {
    const originPath = baseUrl.slice(0, qIdx);
    const query = baseUrl.slice(qIdx + 1);
    const parts = query.split("&").filter((pair) => pair.length > 0 && !pair.startsWith("v="));
    parts.push(`v=${v}`);
    updated = `${originPath}?${parts.join("&")}`;
  }
  return preserveFragment && fragment ? `${updated}${fragment}` : updated;
}

function isCancelledRenderError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const name = (err as { name?: unknown }).name;
  return name === "RenderingCancelledException" || name === "AbortException";
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function isEditableEventTarget(target: EventTarget | null): boolean {
  if (!target || !(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  return target.isContentEditable;
}

function paperTintFilter(tint: PdfPaperTint): string | undefined {
  switch (tint) {
    case "dim":
      return "brightness(0.92) sepia(0.08) contrast(0.96)";
    case "dark":
      return "invert(0.88) hue-rotate(180deg)";
    case "original":
    default:
      return undefined;
  }
}

function clampZoom(scale: number): number {
  return Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, Math.round(scale * 100) / 100));
}

export const PdfViewer = memo(function PdfViewer({
  url,
  filename,
  mode,
  initialPage,
  localPath,
  sessionRoot,
  artifactDir,
  initialMtimeMs = null,
  initialSizeBytes = 0,
  autoReload = false,
  pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
  resolveMedia,
  compactHeightPx = 420,
  onExpandFullscreen,
  onOpenExternal,
  onRevealInFinder,
  onCopyPath,
  isRemote = false,
  enableWindowKeyboard = false,
  pdfjsLoader,
  className,
}: PdfViewerProps) {
  const fragmentPage = useMemo(() => {
    if (typeof initialPage === "number" && initialPage >= 1) {
      return Math.floor(initialPage);
    }
    return parsePdfPageFragment(url) ?? parsePdfPageFragment(localPath ?? "") ?? 1;
  }, [initialPage, url, localPath]);

  const canUsePdfJs = useMemo(
    () => Boolean(pdfjsLoader) || supportsPdfJsCanvas(),
    [pdfjsLoader],
  );

  const [engine, setEngine] = useState<"pdfjs" | "iframe">(() =>
    canUsePdfJs ? "pdfjs" : "iframe",
  );
  const [reloadVersion, setReloadVersion] = useState<number | null>(null);
  const [docState, setDocState] = useState<{
    status: "loading" | "ready" | "error";
    numPages: number;
    revision: number;
  }>({
    status: "loading",
    numPages: 0,
    revision: 0,
  });
  const [currentPage, setCurrentPage] = useState<number>(fragmentPage);
  const [pageInput, setPageInput] = useState<string>(String(fragmentPage));
  const [zoomMode, setZoomMode] = useState<"fit" | "manual">("fit");
  const [manualZoom, setManualZoom] = useState<number>(1);
  const [effectiveScale, setEffectiveScale] = useState<number>(1);
  const [paperTint, setPaperTint] = useState<PdfPaperTint>("original");
  const [stageWidth, setStageWidth] = useState<number>(0);
  const [renderedDpr, setRenderedDpr] = useState<number>(1);
  const [showUpdatedPill, setShowUpdatedPill] = useState(false);

  // Native iframe fallback state (used ONLY when pdf.js is unavailable or fails)
  const [iframeLoaded, setIframeLoaded] = useState(false);
  const [iframeMode, setIframeMode] = useState<
    "direct" | "loading-blob" | "blob" | "failed"
  >("direct");
  const [iframeBlobUrl, setIframeBlobUrl] = useState<string | null>(null);
  const [iframeEl, setIframeEl] = useState<HTMLIFrameElement | null>(null);

  const mountedRef = useRef(true);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const docRef = useRef<PdfDocumentLike | null>(null);
  const loadingTaskRef = useRef<PdfLoadingTaskLike | null>(null);
  const renderTaskRef = useRef<PdfRenderTaskLike | null>(null);
  const renderSeqRef = useRef(0);
  const currentPageRef = useRef(currentPage);
  currentPageRef.current = currentPage;
  const effectiveScaleRef = useRef(effectiveScale);
  effectiveScaleRef.current = effectiveScale;
  const blobUrlRef = useRef<string | null>(null);
  const updatedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const prevBaseUrlRef = useRef<string>(stripUrlFragment(url));
  const fileSigRef = useRef<{
    initialized: boolean;
    mtimeMs: number | null;
    sizeBytes: number;
  }>({
    initialized: initialMtimeMs !== null || initialSizeBytes > 0,
    mtimeMs: initialMtimeMs,
    sizeBytes: initialSizeBytes,
  });

  const revokeBlobUrl = useCallback(() => {
    if (blobUrlRef.current) {
      try {
        URL.revokeObjectURL(blobUrlRef.current);
      } catch {
        // Ignore environments without revokeObjectURL
      }
      blobUrlRef.current = null;
    }
  }, []);

  // Unmount cleanup
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (updatedTimerRef.current) {
        clearTimeout(updatedTimerRef.current);
        updatedTimerRef.current = null;
      }
      if (renderTaskRef.current) {
        try {
          renderTaskRef.current.cancel();
        } catch {
          // Ignore cancellation errors
        }
        renderTaskRef.current = null;
      }
      if (loadingTaskRef.current) {
        try {
          void loadingTaskRef.current.destroy?.();
        } catch {
          // Ignore destroy errors
        }
        loadingTaskRef.current = null;
      }
      if (docRef.current) {
        try {
          void docRef.current.destroy?.();
        } catch {
          // Ignore destroy errors
        }
        docRef.current = null;
      }
      revokeBlobUrl();
    };
  }, [revokeBlobUrl]);

  // Reset state when switching to a different source URL (ignore pure reloadVersion updates)
  const cleanUrlWithoutFragment = useMemo(() => stripUrlFragment(url), [url]);
  useEffect(() => {
    const isNewSource = prevBaseUrlRef.current !== cleanUrlWithoutFragment;
    prevBaseUrlRef.current = cleanUrlWithoutFragment;

    setIframeLoaded(false);
    setIframeMode("direct");
    setIframeBlobUrl(null);
    revokeBlobUrl();

    if (isNewSource) {
      setEngine(canUsePdfJs ? "pdfjs" : "iframe");
      setReloadVersion(null);
      setCurrentPage(fragmentPage);
      setPageInput(String(fragmentPage));
      setZoomMode("fit");
      setManualZoom(1);
      setShowUpdatedPill(false);
      fileSigRef.current = {
        initialized: initialMtimeMs !== null || initialSizeBytes > 0,
        mtimeMs: initialMtimeMs,
        sizeBytes: initialSizeBytes,
      };
    }
  }, [
    cleanUrlWithoutFragment,
    canUsePdfJs,
    fragmentPage,
    initialMtimeMs,
    initialSizeBytes,
    revokeBlobUrl,
  ]);

  // Sync baseline signature if parent resolves initial mtime/size slightly later
  useEffect(() => {
    if (
      !fileSigRef.current.initialized &&
      (initialMtimeMs !== null || initialSizeBytes > 0)
    ) {
      fileSigRef.current = {
        initialized: true,
        mtimeMs: initialMtimeMs,
        sizeBytes: initialSizeBytes,
      };
    }
  }, [initialMtimeMs, initialSizeBytes]);

  // Sync page input string whenever currentPage updates programmatically
  useEffect(() => {
    setPageInput(String(currentPage));
  }, [currentPage]);

  // Effective fetch URL (with live-reload cache-buster if refreshed)
  const effectivePdfFetchUrl = useMemo(() => {
    if (!url) return "";
    if (reloadVersion !== null) {
      return withPdfCacheBuster(url, reloadVersion, false);
    }
    return stripUrlFragment(url);
  }, [url, reloadVersion]);

  const effectiveIframeUrl = useMemo(() => {
    if (!url) return "";
    if (reloadVersion !== null) {
      return withPdfCacheBuster(url, reloadVersion, true);
    }
    return url;
  }, [url, reloadVersion]);

  // Measure viewport stage width via ResizeObserver for responsive Fit-to-width
  useEffect(() => {
    const el = stageRef.current;
    if (!el || engine !== "pdfjs") return;

    const updateWidth = () => {
      const next = Math.round(el.clientWidth);
      if (next > 0) {
        setStageWidth((prev) => (Math.abs(prev - next) >= 2 ? next : prev));
      }
    };
    updateWidth();

    if (typeof ResizeObserver !== "undefined") {
      const observer = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const w = Math.round(entry.contentRect.width);
          if (w > 0) {
            setStageWidth((prev) => (Math.abs(prev - w) >= 2 ? w : prev));
          }
        }
      });
      observer.observe(el);
      return () => observer.disconnect();
    }

    const onResize = () => updateWidth();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [engine]);

  // Load (or smoothly reload) the PDF document via lazy-loaded pdf.js
  useEffect(() => {
    if (engine !== "pdfjs" || !effectivePdfFetchUrl) return;

    let cancelled = false;
    const isReload = reloadVersion !== null && docRef.current !== null;
    if (!isReload) {
      setDocState((prev) => ({
        status: "loading",
        numPages: prev.numPages,
        revision: prev.revision,
      }));
    }

    let localLoadingTask: PdfLoadingTaskLike | null = null;

    const loadDoc = async () => {
      try {
        const pdfjs = await (pdfjsLoader ? pdfjsLoader() : loadPdfJs());
        if (cancelled || !mountedRef.current) return;

        localLoadingTask = pdfjs.getDocument({
          url: effectivePdfFetchUrl,
          useSystemFonts: true,
          useWasm: false,
          disableWorkerRendering: true,
          withCredentials: false,
        });
        loadingTaskRef.current = localLoadingTask;

        const nextDoc = await localLoadingTask.promise;
        if (cancelled || !mountedRef.current) {
          try {
            void nextDoc.destroy?.();
          } catch {
            // ignore
          }
          return;
        }

        const prevDoc = docRef.current;
        docRef.current = nextDoc;
        if (loadingTaskRef.current === localLoadingTask) {
          loadingTaskRef.current = null;
        }

        const total = Math.max(1, nextDoc.numPages || 1);
        setCurrentPage((prev) => {
          const target = isReload ? prev : fragmentPage;
          return Math.max(1, Math.min(target, total));
        });
        setDocState((prev) => ({
          status: "ready",
          numPages: total,
          revision: prev.revision + 1,
        }));

        if (isReload) {
          setShowUpdatedPill(true);
          if (updatedTimerRef.current) {
            clearTimeout(updatedTimerRef.current);
          }
          updatedTimerRef.current = setTimeout(() => {
            updatedTimerRef.current = null;
            if (mountedRef.current) setShowUpdatedPill(false);
          }, UPDATED_BADGE_MS);
        }

        if (prevDoc && prevDoc !== nextDoc) {
          // Cancel any render tied to the old document before destroying it
          if (renderTaskRef.current) {
            try {
              renderTaskRef.current.cancel();
            } catch {
              // ignore
            }
            renderTaskRef.current = null;
          }
          try {
            void prevDoc.destroy?.();
          } catch {
            // ignore
          }
        }
      } catch (err) {
        if (cancelled || !mountedRef.current) return;
        if (isCancelledRenderError(err)) return;

        // If a live-reload poll caught `latexmk` mid-write, keep the current
        // rendered document intact rather than flashing an error!
        if (isReload && docRef.current !== null) {
          return;
        }

        // Initial pdf.js failure -> fall back cleanly to native iframe viewer
        setDocState({ status: "error", numPages: 0, revision: 0 });
        setEngine("iframe");
      }
    };

    void loadDoc();

    return () => {
      cancelled = true;
      if (localLoadingTask && loadingTaskRef.current === localLoadingTask) {
        loadingTaskRef.current = null;
        try {
          void localLoadingTask.destroy?.();
        } catch {
          // ignore
        }
      }
    };
  }, [engine, effectivePdfFetchUrl, reloadVersion, fragmentPage, pdfjsLoader]);

  // Render active page to crisp Retina HiDPI <canvas>, cancelling any in-flight task
  useEffect(() => {
    if (engine !== "pdfjs" || docState.status !== "ready" || !docRef.current) {
      return;
    }
    const doc = docRef.current;
    const canvas = canvasRef.current;
    if (!canvas) return;

    const seq = ++renderSeqRef.current;
    let activeTask: PdfRenderTaskLike | null = null;

    if (renderTaskRef.current) {
      try {
        renderTaskRef.current.cancel();
      } catch {
        // ignore
      }
      renderTaskRef.current = null;
    }

    const renderPage = async () => {
      try {
        const clampedPage = Math.max(1, Math.min(currentPage, doc.numPages || 1));
        const page = await doc.getPage(clampedPage);
        if (seq !== renderSeqRef.current || !mountedRef.current) return;

        const baseViewport = page.getViewport({ scale: 1 });
        const horizontalPadding = mode === "compact" ? 20 : 32;
        const measuredWidth =
          stageWidth > 0 ? stageWidth : stageRef.current?.clientWidth || 680;
        const availableWidth = Math.max(220, measuredWidth - horizontalPadding);

        let cssScale: number;
        if (zoomMode === "fit") {
          const fitWidthScale =
            baseViewport.width > 0 ? availableWidth / baseViewport.width : 1;
          cssScale = Math.max(0.35, Math.min(2.5, fitWidthScale));
        } else {
          cssScale = clampZoom(manualZoom);
        }

        const viewport = page.getViewport({ scale: cssScale });
        const dpr = Math.min(
          typeof window !== "undefined" && Number.isFinite(window.devicePixelRatio)
            ? window.devicePixelRatio || 1
            : 1,
          MAX_RETINA_DPR,
        );

        const ctx = canvas.getContext("2d", { alpha: false }) ?? canvas.getContext("2d");
        if (!ctx) {
          if (seq === renderSeqRef.current && mountedRef.current) {
            setEngine("iframe");
          }
          return;
        }

        canvas.width = Math.max(1, Math.floor(viewport.width * dpr));
        canvas.height = Math.max(1, Math.floor(viewport.height * dpr));
        canvas.style.width = `${Math.max(1, Math.floor(viewport.width))}px`;
        canvas.style.height = `${Math.max(1, Math.floor(viewport.height))}px`;

        const transform = dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : undefined;
        activeTask = page.render({
          canvas,
          canvasContext: ctx,
          viewport,
          transform,
        });
        renderTaskRef.current = activeTask;

        await activeTask.promise;
        if (seq !== renderSeqRef.current || !mountedRef.current) return;

        if (renderTaskRef.current === activeTask) {
          renderTaskRef.current = null;
        }
        setEffectiveScale(cssScale);
        setRenderedDpr(dpr);
      } catch (err) {
        if (isCancelledRenderError(err)) {
          return;
        }
        if (seq === renderSeqRef.current && mountedRef.current) {
          setEngine("iframe");
        }
      }
    };

    void renderPage();

    return () => {
      renderSeqRef.current += 1;
      if (activeTask) {
        try {
          activeTask.cancel();
        } catch {
          // ignore
        }
        if (renderTaskRef.current === activeTask) {
          renderTaskRef.current = null;
        }
      }
    };
  }, [
    engine,
    docState.status,
    docState.revision,
    currentPage,
    zoomMode,
    manualZoom,
    stageWidth,
    mode,
  ]);

  // Live Auto-Reload polling (`latexmk` recompile detection) — visibility-gated!
  const cleanLocalPath = useMemo(
    () => (localPath ? splitMediaFragment(localPath).path.trim() : ""),
    [localPath],
  );

  useEffect(() => {
    if (!autoReload || isRemote || !cleanLocalPath) return;
    // Outside Tauri, only poll if an explicit `resolveMedia` resolver was injected
    if (!resolveMedia && !isTauriRuntime()) return;

    let inFlight = false;
    let disposed = false;

    const checkForUpdates = async () => {
      if (disposed || inFlight || !mountedRef.current) return;
      if (
        typeof document !== "undefined" &&
        (document.hidden || document.visibilityState === "hidden")
      ) {
        return;
      }
      inFlight = true;
      try {
        const info: PdfMediaProbeInfo = resolveMedia
          ? await resolveMedia(cleanLocalPath, sessionRoot, artifactDir)
          : await gatoIpc.resolveLocalMedia(cleanLocalPath, sessionRoot, artifactDir);
        if (disposed || !mountedRef.current || !info || !info.exists) return;

        const nextMtime =
          typeof info.mtimeMs === "number" && Number.isFinite(info.mtimeMs)
            ? info.mtimeMs
            : typeof info.modifiedMs === "number" && Number.isFinite(info.modifiedMs)
              ? info.modifiedMs
              : null;
        const nextSize =
          typeof info.sizeBytes === "number" && Number.isFinite(info.sizeBytes)
            ? info.sizeBytes
            : 0;

        const prev = fileSigRef.current;
        if (!prev.initialized) {
          fileSigRef.current = {
            initialized: true,
            mtimeMs: nextMtime,
            sizeBytes: nextSize,
          };
          return;
        }

        const mtimeChanged =
          nextMtime !== null && prev.mtimeMs !== null && nextMtime !== prev.mtimeMs;
        const mtimeAppeared = nextMtime !== null && prev.mtimeMs === null;
        const sizeChanged = nextSize > 0 && nextSize !== prev.sizeBytes;

        if (mtimeChanged || sizeChanged || (mtimeAppeared && sizeChanged)) {
          fileSigRef.current = {
            initialized: true,
            mtimeMs: nextMtime,
            sizeBytes: nextSize,
          };
          setReloadVersion(nextMtime ?? Date.now());
        } else if (mtimeAppeared) {
          fileSigRef.current.mtimeMs = nextMtime;
        }
      } catch {
        // Ignore transient stat/IPC errors during file writes
      } finally {
        inFlight = false;
      }
    };

    const intervalMs = Math.max(250, pollIntervalMs);
    const timer = setInterval(() => {
      void checkForUpdates();
    }, intervalMs);

    const handleVisibilityOrFocus = () => {
      if (
        typeof document === "undefined" ||
        (!document.hidden && document.visibilityState !== "hidden")
      ) {
        void checkForUpdates();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityOrFocus);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("focus", handleVisibilityOrFocus);
    }

    return () => {
      disposed = true;
      clearInterval(timer);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityOrFocus);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("focus", handleVisibilityOrFocus);
      }
    };
  }, [
    autoReload,
    isRemote,
    cleanLocalPath,
    sessionRoot,
    artifactDir,
    pollIntervalMs,
    resolveMedia,
  ]);

  // Page & Zoom Navigation Callbacks
  const numPages = docState.numPages;

  const goToPage = useCallback(
    (target: number) => {
      const maxPage = Math.max(1, docRef.current?.numPages ?? numPages ?? 1);
      const clamped = Math.max(1, Math.min(Math.floor(target), maxPage));
      setCurrentPage(clamped);
      setPageInput(String(clamped));
    },
    [numPages],
  );

  const goPrevPage = useCallback(() => {
    goToPage(currentPageRef.current - 1);
  }, [goToPage]);

  const goNextPage = useCallback(() => {
    goToPage(currentPageRef.current + 1);
  }, [goToPage]);

  const stepZoom = useCallback(
    (delta: number) => {
      setZoomMode("manual");
      setManualZoom((prev) => {
        const base =
          zoomMode === "fit"
            ? Math.round(effectiveScaleRef.current / ZOOM_STEP) * ZOOM_STEP || 1
            : prev;
        return clampZoom(base + delta);
      });
    },
    [zoomMode],
  );

  const resetFitZoom = useCallback(() => {
    setZoomMode("fit");
  }, []);

  const commitPageInput = useCallback(() => {
    const parsed = Number.parseInt(pageInput.trim(), 10);
    if (Number.isFinite(parsed) && parsed >= 1) {
      goToPage(parsed);
    } else {
      setPageInput(String(currentPageRef.current));
    }
  }, [pageInput, goToPage]);

  const handleNavigationKey = useCallback(
    (event: {
      key: string;
      metaKey: boolean;
      ctrlKey: boolean;
      altKey: boolean;
      target: EventTarget | null;
      preventDefault: () => void;
    }) => {
      if (mode !== "full" || engine !== "pdfjs") return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      if (isEditableEventTarget(event.target)) return;

      if (event.key === "ArrowLeft" || event.key === "PageUp") {
        event.preventDefault();
        goPrevPage();
      } else if (event.key === "ArrowRight" || event.key === "PageDown") {
        event.preventDefault();
        goNextPage();
      } else if (event.key === "+" || event.key === "=") {
        event.preventDefault();
        stepZoom(ZOOM_STEP);
      } else if (event.key === "-" || event.key === "_") {
        event.preventDefault();
        stepZoom(-ZOOM_STEP);
      } else if (event.key === "0") {
        event.preventDefault();
        resetFitZoom();
      }
    },
    [mode, engine, goPrevPage, goNextPage, stepZoom, resetFitZoom],
  );

  const handleContainerKeyDown = useCallback(
    (event: ReactKeyboardEvent<HTMLDivElement>) => {
      handleNavigationKey(event);
    },
    [handleNavigationKey],
  );

  useEffect(() => {
    if (!enableWindowKeyboard || mode !== "full" || engine !== "pdfjs") return;
    const onKeyDown = (event: KeyboardEvent) => {
      handleNavigationKey(event);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [enableWindowKeyboard, mode, engine, handleNavigationKey]);

  // Native iframe Blob URL fallback when `engine === "iframe"`
  const handleIframeError = useCallback(() => {
    if (iframeMode === "blob") {
      setIframeMode("failed");
      return;
    }
    if (iframeMode !== "direct" || !effectiveIframeUrl) return;
    setIframeMode("loading-blob");

    void fetch(effectiveIframeUrl)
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
        setIframeBlobUrl(objUrl);
        setIframeMode("blob");
      })
      .catch(() => {
        if (mountedRef.current) {
          setIframeMode("failed");
        }
      });
  }, [iframeMode, effectiveIframeUrl, revokeBlobUrl]);

  useEffect(() => {
    if (!iframeEl) return;
    const onNativeError = () => {
      handleIframeError();
    };
    iframeEl.addEventListener("error", onNativeError);
    return () => {
      iframeEl.removeEventListener("error", onNativeError);
    };
  }, [iframeEl, handleIframeError]);

  // --------------------------------------------------------------------------
  // FALLBACK NATIVE IFRAME VIEWER (only when pdf.js unavailable or fails)
  // --------------------------------------------------------------------------
  if (engine === "iframe") {
    const activeIframeSrc =
      iframeMode === "blob" && iframeBlobUrl ? iframeBlobUrl : effectiveIframeUrl;

    if (iframeMode === "failed") {
      return (
        <div
          data-pdf-viewer="fallback-error"
          className={`flex flex-col items-center justify-center gap-2.5 bg-[rgb(var(--gato-bg-rgb)/0.65)] px-4 py-8 text-center ${className ?? ""}`}
        >
          <FileText className="h-7 w-7 text-[var(--gato-error)] opacity-85" />
          <div className="space-y-0.5">
            <p className="text-xs font-medium text-[var(--gato-text)]">
              Inline PDF preview unavailable
            </p>
            <p className="font-mono text-[11px] text-[var(--gato-dimmed)]">{filename}</p>
          </div>
          <div className="flex flex-wrap items-center justify-center gap-2">
            {onOpenExternal && (
              <button
                type="button"
                onClick={onOpenExternal}
                className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] px-3 py-1.5 text-xs font-medium text-[var(--gato-accent)] transition-colors hover:bg-[rgb(var(--gato-accent-rgb)/0.26)] cursor-pointer"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>Open in Default App</span>
              </button>
            )}
            {onRevealInFinder && !isRemote && (
              <button
                type="button"
                onClick={onRevealInFinder}
                className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-3 py-1.5 text-xs font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
              >
                <FolderOpen className="h-3.5 w-3.5" />
                <span>Reveal in Finder</span>
              </button>
            )}
            {onCopyPath && (
              <button
                type="button"
                onClick={onCopyPath}
                className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-border-rgb)/0.38)] bg-[rgb(var(--gato-surface-rgb)/0.6)] px-3 py-1.5 text-xs font-medium text-[var(--gato-text)] transition-colors hover:bg-[rgb(var(--gato-surface-rgb)/0.9)] cursor-pointer"
              >
                <Copy className="h-3.5 w-3.5" />
                <span>Copy Path</span>
              </button>
            )}
          </div>
        </div>
      );
    }

    if (iframeMode === "loading-blob") {
      return (
        <div
          style={mode === "compact" ? { height: compactHeightPx } : undefined}
          className={`flex items-center justify-center gap-2 bg-[rgb(var(--gato-bg-rgb)/0.75)] font-mono text-xs text-[var(--gato-dimmed)] ${
            mode === "full" ? "h-full min-h-[420px] w-full" : ""
          } ${className ?? ""}`}
        >
          <span className="h-2 w-2 animate-pulse rounded-full bg-[var(--gato-accent)]" />
          <span>Loading PDF preview…</span>
        </div>
      );
    }

    return (
      <div
        data-pdf-viewer="iframe-fallback"
        className={`relative ${mode === "full" ? "flex h-full min-h-0 w-full flex-1 flex-col" : ""} ${className ?? ""}`}
      >
        {!iframeLoaded && (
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
          ref={setIframeEl}
          src={activeIframeSrc}
          title={filename}
          onLoad={() => setIframeLoaded(true)}
          style={mode === "compact" ? { height: `${compactHeightPx}px` } : undefined}
          className={
            mode === "compact"
              ? "block w-full border-0 bg-[rgb(var(--gato-bg-rgb)/0.85)] transition-[height] duration-200"
              : "block h-full min-h-[520px] w-full flex-1 rounded-lg border-0 bg-[var(--gato-bg)]"
          }
        />
      </div>
    );
  }

  // --------------------------------------------------------------------------
  // RETINA CROSS-PLATFORM PDF.JS CANVAS VIEWER
  // --------------------------------------------------------------------------
  const tintFilter = paperTintFilter(paperTint);
  const displayZoomPercent = Math.round(
    (zoomMode === "fit" ? effectiveScale : manualZoom) * 100,
  );
  const compactBadgeText =
    numPages > 1 ? `${currentPage} / ${numPages}` : numPages === 1 ? "1 pg" : "";

  const pillBtnBase =
    "inline-flex h-6 items-center justify-center rounded-md px-1.5 text-[11px] font-medium transition-colors cursor-pointer disabled:opacity-35 disabled:cursor-default";

  // COMPACT MODE (Inline Chat Card)
  if (mode === "compact") {
    return (
      <div
        data-pdf-viewer="pdfjs"
        data-pdf-mode="compact"
        data-pdf-page={currentPage}
        data-pdf-pages={numPages}
        className={`group/pdf relative bg-[rgb(var(--gato-bg-rgb)/0.72)] ${className ?? ""}`}
      >
        <div
          ref={stageRef}
          style={{ maxHeight: `${compactHeightPx}px` }}
          className="relative flex justify-center overflow-auto px-2.5 py-3 transition-[max-height] duration-200"
        >
          {docState.status === "loading" && (
            <div className="flex min-h-[220px] w-full items-center justify-center">
              <div className="flex items-center gap-2 rounded-full border border-[rgb(var(--gato-border-rgb)/0.25)] bg-[rgb(var(--gato-surface-rgb)/0.75)] px-3 py-1 font-mono text-[11px] text-[var(--gato-dimmed)]">
                <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--gato-accent)]" />
                <span>Rendering PDF…</span>
              </div>
            </div>
          )}

          <div
            className={`relative shrink-0 overflow-hidden rounded-md bg-white shadow-[0_6px_22px_-8px_rgba(0,0,0,0.45)] ${
              docState.status === "ready" ? "block" : "hidden"
            }`}
          >
            <canvas
              ref={canvasRef}
              aria-label={`${filename} page ${currentPage}`}
              data-pdf-canvas="true"
              data-pdf-dpr={renderedDpr}
              className="block"
            />
          </div>
        </div>

        {/* Calm Floating Controls: Page Badge / Stepper / Updated Pill / Hover Expand */}
        <div className="pointer-events-none absolute inset-x-2.5 bottom-2.5 flex items-center justify-between gap-2">
          <div className="pointer-events-auto flex items-center gap-1.5">
            {showUpdatedPill && (
              <span
                data-pdf-updated="true"
                className="inline-flex items-center gap-1 rounded-full border border-[rgb(var(--gato-running-rgb)/0.45)] bg-[rgb(var(--gato-bg-rgb)/0.86)] px-2 py-0.5 text-[10.5px] font-medium text-[var(--gato-running)] shadow-sm backdrop-blur-md"
              >
                <Check className="h-2.5 w-2.5" />
                <span>Updated</span>
              </span>
            )}
          </div>

          <div className="pointer-events-auto flex items-center gap-1">
            {compactBadgeText && (
              <div className="inline-flex items-center gap-0.5 rounded-full border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.82)] px-1.5 py-0.5 text-[10.5px] font-mono tabular-nums text-[var(--gato-text)] shadow-sm backdrop-blur-md">
                {numPages > 1 && (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      goPrevPage();
                    }}
                    disabled={currentPage <= 1}
                    aria-label="Previous page"
                    title="Previous page"
                    className="inline-flex h-5 w-5 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] disabled:opacity-35 cursor-pointer"
                  >
                    <ChevronLeft className="h-3 w-3" />
                  </button>
                )}
                <span data-pdf-page-badge="true" className="px-1">
                  {compactBadgeText}
                </span>
                {numPages > 1 && (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      goNextPage();
                    }}
                    disabled={currentPage >= numPages}
                    aria-label="Next page"
                    title="Next page"
                    className="inline-flex h-5 w-5 items-center justify-center rounded-full text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] disabled:opacity-35 cursor-pointer"
                  >
                    <ChevronRight className="h-3 w-3" />
                  </button>
                )}
              </div>
            )}

            {onExpandFullscreen && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onExpandFullscreen();
                }}
                aria-label="Expand PDF fullscreen"
                title="Open fullscreen PDF viewer"
                className="inline-flex h-6 w-6 items-center justify-center rounded-full border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.82)] text-[var(--gato-text)] opacity-0 shadow-sm backdrop-blur-md transition-opacity hover:border-[rgb(var(--gato-accent-rgb)/0.5)] hover:text-[var(--gato-accent)] group-hover/pdf:opacity-100 focus-visible:opacity-100 cursor-pointer"
              >
                <Maximize2 className="h-3 w-3" />
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  // FULL MODE (Lightbox & FilePreviewPane)
  return (
    <div
      tabIndex={0}
      onKeyDown={handleContainerKeyDown}
      data-pdf-viewer="pdfjs"
      data-pdf-mode="full"
      data-pdf-page={currentPage}
      data-pdf-pages={numPages}
      data-pdf-tint={paperTint}
      className={`flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden outline-none ${className ?? ""}`}
    >
      {/* Calm Apple Liquid Glass Control Bar */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.56)] px-3 py-1.5 backdrop-blur-md">
        {/* Left: Page Stepper + Editable Jump */}
        <div className="flex items-center gap-1">
          <div className="inline-flex items-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-bg-rgb)/0.5)] p-0.5">
            <button
              type="button"
              onClick={goPrevPage}
              disabled={currentPage <= 1 || numPages <= 1}
              aria-label="Previous page"
              title="Previous page (←)"
              className={`${pillBtnBase} w-6 px-0 text-[var(--gato-text)] hover:bg-[var(--glass-hover)]`}
            >
              <ChevronLeft className="h-3.5 w-3.5" />
            </button>
            <div className="flex items-center gap-1 px-1 font-mono text-[11px] tabular-nums text-[var(--gato-text)]">
              <input
                type="text"
                inputMode="numeric"
                aria-label="Page number"
                value={pageInput}
                onChange={(e) => setPageInput(e.target.value.replace(/[^\d]/g, ""))}
                onBlur={commitPageInput}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitPageInput();
                    e.currentTarget.blur();
                  } else if (e.key === "Escape") {
                    setPageInput(String(currentPage));
                    e.currentTarget.blur();
                  }
                }}
                className="w-8 rounded border border-transparent bg-transparent py-0.5 text-center font-mono text-[11px] tabular-nums text-[var(--gato-text)] outline-none transition-colors focus:border-[rgb(var(--gato-accent-rgb)/0.5)] focus:bg-[rgb(var(--gato-surface-rgb)/0.75)]"
              />
              <span className="text-[var(--gato-dimmed)]">/</span>
              <span data-pdf-page-total={numPages} className="text-[var(--gato-dimmed)]">
                {numPages > 0 ? numPages : "–"}
              </span>
            </div>
            <button
              type="button"
              onClick={goNextPage}
              disabled={numPages <= 1 || currentPage >= numPages}
              aria-label="Next page"
              title="Next page (→)"
              className={`${pillBtnBase} w-6 px-0 text-[var(--gato-text)] hover:bg-[var(--glass-hover)]`}
            >
              <ChevronRight className="h-3.5 w-3.5" />
            </button>
          </div>

          {showUpdatedPill && (
            <span
              data-pdf-updated="true"
              className="inline-flex items-center gap-1 rounded-full border border-[rgb(var(--gato-running-rgb)/0.45)] bg-[rgb(var(--gato-running-rgb)/0.14)] px-2 py-0.5 text-[10.5px] font-medium text-[var(--gato-running)]"
            >
              <Check className="h-2.5 w-2.5" />
              <span>Updated</span>
            </span>
          )}
        </div>

        {/* Center: Zoom Controls (Fit + - 100% +) */}
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={resetFitZoom}
            aria-label="Fit PDF to width"
            aria-pressed={zoomMode === "fit"}
            title="Fit to width (0)"
            className={`${pillBtnBase} rounded-lg border px-2 ${
              zoomMode === "fit"
                ? "border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]"
                : "border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-bg-rgb)/0.45)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
            }`}
          >
            Fit
          </button>

          <div className="inline-flex items-center rounded-lg border border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-bg-rgb)/0.5)] p-0.5">
            <button
              type="button"
              onClick={() => stepZoom(-ZOOM_STEP)}
              disabled={zoomMode === "manual" && manualZoom <= MIN_ZOOM}
              aria-label="Zoom out PDF"
              title="Zoom out (-)"
              className={`${pillBtnBase} w-6 px-0 text-[var(--gato-text)] hover:bg-[var(--glass-hover)]`}
            >
              <ZoomOut className="h-3.5 w-3.5" />
            </button>
            <span
              data-pdf-zoom={zoomMode === "fit" ? "fit" : `${Math.round(manualZoom * 100)}%`}
              className="min-w-[42px] px-1 text-center font-mono text-[11px] tabular-nums text-[var(--gato-text)]"
            >
              {displayZoomPercent}%
            </span>
            <button
              type="button"
              onClick={() => stepZoom(ZOOM_STEP)}
              disabled={zoomMode === "manual" && manualZoom >= MAX_ZOOM}
              aria-label="Zoom in PDF"
              title="Zoom in (+)"
              className={`${pillBtnBase} w-6 px-0 text-[var(--gato-text)] hover:bg-[var(--glass-hover)]`}
            >
              <ZoomIn className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* Right: Paper Tint Segmented Control (Original / Dim / Dark) */}
        <div
          role="group"
          aria-label="Paper tint"
          className="inline-flex items-center rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-bg-rgb)/0.5)] p-0.5"
        >
          {(
            [
              { id: "original", label: "Original", title: "Original paper colors" },
              { id: "dim", label: "Dim", title: "Warm reduced-glare paper tint" },
              { id: "dark", label: "Dark", title: "Dark reading mode (inverted paper)" },
            ] as const
          ).map((opt) => {
            const active = paperTint === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => setPaperTint(opt.id)}
                aria-pressed={active}
                title={opt.title}
                className={`inline-flex h-5 items-center justify-center rounded-full px-2 text-[10.5px] font-medium transition-colors cursor-pointer ${
                  active
                    ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]"
                    : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                }`}
              >
                {opt.label}
              </button>
            );
          })}
        </div>
      </div>

      {/* Scrollable Retina Canvas Stage */}
      <div
        ref={stageRef}
        className="relative flex flex-1 min-h-0 justify-center overflow-auto bg-[rgb(var(--gato-bg-rgb)/0.84)] p-4"
      >
        {docState.status === "loading" && (
          <div className="flex flex-1 items-center justify-center">
            <div className="flex items-center gap-2 rounded-full border border-[rgb(var(--gato-border-rgb)/0.25)] bg-[rgb(var(--gato-surface-rgb)/0.75)] px-3.5 py-1.5 font-mono text-xs text-[var(--gato-dimmed)]">
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--gato-accent)]" />
              <span>Rendering PDF…</span>
            </div>
          </div>
        )}

        <div
          data-pdf-paper-surface="true"
          style={tintFilter ? { filter: tintFilter } : undefined}
          className={`my-auto shrink-0 self-start overflow-hidden rounded-md bg-white shadow-[0_12px_36px_-14px_rgba(0,0,0,0.55)] transition-[filter] duration-150 ${
            docState.status === "ready" ? "block" : "hidden"
          }`}
        >
          <canvas
            ref={canvasRef}
            aria-label={`${filename} page ${currentPage}`}
            data-pdf-canvas="true"
            data-pdf-dpr={renderedDpr}
            className="block"
          />
        </div>
      </div>
    </div>
  );
});

export default PdfViewer;
