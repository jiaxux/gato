/**
 * Upgraded In-Stage Localhost Dev Server Preview pane:
 * - Native Tauri Child Webview mode (`preview_webview_open/bounds/navigate/eval/close`
 *   synced via `ResizeObserver`) with seamless toggle & fallback to `<iframe>`
 * - Back / Forward / Reload history stack + editable URL bar
 * - Design Mode (Pointer-to-Code) inspector overlay + Annotation Tray ("Send to Agent")
 * - Console & Network Error Drawer ("Send errors to Agent")
 * - Remote SSH Port Auto-Forwarding (`forward_remote_port`) for synced remote sessions
 */

import React, { memo, useCallback, useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  AppWindow,
  ArrowLeft,
  ArrowRight,
  Crosshair,
  ExternalLink,
  Globe,
  Layers,
  Monitor,
  PlugZap,
  RefreshCw,
  Smartphone,
} from "lucide-react";
import { gatoIpc, type GatoSession } from "../lib/ipc";
import {
  diffPreviewIpc,
  dispatchInjectChatPrompt,
  isTauriWebviewRuntime,
  type ForwardRemotePortResponse,
} from "../lib/ipcDiffPreview";
import type { NotifyFn } from "../lib/uiTypes";
import { getSessionViewState, updateSessionViewState } from "../lib/workspaceState";
import {
  attachIframeDesignInspector,
  attachIframeErrorBridge,
  buildDesignInspectorScript,
  buildErrorBridgeScript,
  formatAnnotationsForAgent,
  formatPreviewErrorsForAgent,
  PREVIEW_ELEMENT_PICKED_MSG,
  PREVIEW_ERROR_MSG,
  type CapturedElementInfo,
  type DesignAnnotation,
  type PreviewCapturedError,
} from "./preview/previewScripts";
import { DesignAnnotationTray } from "./preview/DesignAnnotationTray";
import { PreviewErrorDrawer } from "./preview/PreviewErrorDrawer";

export interface LocalhostPreviewPaneProps {
  session: GatoSession;
  detectedPorts: number[];
  /** Previously saved localhost URL for this session (restored across restarts). */
  savedUrl?: string | null;
  /** Notify parent when the user navigates or auto-selects a preview URL. */
  onUrlChange?: (url: string | null) => void;
  /** Disable iframe pointer capture while dragging the split handle. */
  isDraggingSplit?: boolean;
  onNotify: NotifyFn;
  /** Optional initial render mode override (defaults to native in Tauri, iframe in browser/tests). */
  defaultRenderMode?: "native" | "iframe";
}

const COMMON_PORTS = [5173, 3000, 8000, 8080, 4321];
const MAX_CAPTURED_ERRORS = 100;

function normalizeUrlInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (/^\d{2,5}$/.test(trimmed)) {
    return `http://localhost:${trimmed}`;
  }
  if (/^https?:\/\//i.test(trimmed)) {
    return trimmed;
  }
  return `http://${trimmed}`;
}

function makePreviewWebviewLabel(sessionId: string): string {
  return `gato-preview-${sessionId.replace(/[^a-zA-Z0-9_-]/g, "_")}`;
}

function extractLocalhostPort(url: string): number | null {
  const match = /^https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})(?:\/|$)/i.exec(
    url.trim(),
  );
  if (!match) return null;
  const port = Number.parseInt(match[1], 10);
  return Number.isFinite(port) && port > 0 && port <= 65535 ? port : null;
}

export const LocalhostPreviewPane: React.FC<LocalhostPreviewPaneProps> = memo(({
  session,
  detectedPorts,
  savedUrl = null,
  onUrlChange,
  isDraggingSplit = false,
  onNotify,
  defaultRenderMode,
}) => {
  const resolveInitialState = (sid: string) => {
    const view = getSessionViewState(sid);
    const cleanPropUrl =
      savedUrl && /^https?:\/\//i.test(savedUrl.trim()) ? savedUrl.trim() : "";
    const cleanStoredUrl =
      view.localhostUrl && /^https?:\/\//i.test(view.localhostUrl.trim())
        ? view.localhostUrl.trim()
        : "";
    const active =
      cleanPropUrl ||
      cleanStoredUrl ||
      (detectedPorts.length > 0 && !session.remote_machine_host
        ? `http://localhost:${detectedPorts[0]}`
        : "");
    return {
      activeUrl: active,
      urlDraft: view.previewUrlDraft ?? active,
      viewportMode: view.previewViewportMode,
    };
  };

  const initialRef = useRef<ReturnType<typeof resolveInitialState> | null>(null);
  if (initialRef.current === null) {
    initialRef.current = resolveInitialState(session.id);
  }

  const [activeUrl, setActiveUrl] = useState<string>(
    () => initialRef.current!.activeUrl,
  );
  const [urlDraft, setUrlDraft] = useState<string>(
    () => initialRef.current!.urlDraft,
  );
  const [history, setHistory] = useState<{ entries: string[]; index: number }>(
    () =>
      initialRef.current!.activeUrl
        ? { entries: [initialRef.current!.activeUrl], index: 0 }
        : { entries: [], index: -1 },
  );
  const [reloadNonce, setReloadNonce] = useState(0);
  const [viewportMode, setViewportMode] = useState<"desktop" | "mobile">(
    () => initialRef.current!.viewportMode,
  );

  // Native Child Webview vs Iframe toggle
  const [renderMode, setRenderMode] = useState<"native" | "iframe">(
    () => defaultRenderMode ?? (isTauriWebviewRuntime() ? "native" : "iframe"),
  );
  const [nativeFallbackNotice, setNativeFallbackNotice] = useState<string | null>(
    null,
  );

  // Design Mode (Pointer-to-Code) & Annotation Tray
  const [designMode, setDesignMode] = useState(false);
  const [annotations, setAnnotations] = useState<DesignAnnotation[]>([]);
  const [crossOriginDesignWarning, setCrossOriginDesignWarning] = useState(false);

  // Console & Network Error Drawer
  const [errors, setErrors] = useState<PreviewCapturedError[]>([]);
  const [errorDrawerOpen, setErrorDrawerOpen] = useState(false);

  // Remote SSH Port Forwarding state (`remotePort -> { local_port, url }`)
  const [forwardedPorts, setForwardedPorts] = useState<
    Record<number, ForwardRemotePortResponse>
  >({});
  const [forwardingPort, setForwardingPort] = useState<number | null>(null);

  const prevSessionIdRef = useRef<string>(session.id);
  const webviewContainerRef = useRef<HTMLDivElement | null>(null);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  const nativeOpenedLabelRef = useRef<string | null>(null);
  const nativeLastUrlRef = useRef<string>("");
  const iframeDesignCleanupRef = useRef<(() => void) | null>(null);
  const iframeErrorCleanupRef = useRef<(() => void) | null>(null);
  const designModeRef = useRef(designMode);
  designModeRef.current = designMode;
  const activeUrlRef = useRef(activeUrl);
  activeUrlRef.current = activeUrl;

  const webviewLabel = makePreviewWebviewLabel(session.id);
  const isRemoteSession = Boolean(session.remote_machine_host);

  // Auto-select first newly detected port for local sessions when nothing is loaded yet
  useEffect(() => {
    if (!activeUrl && !isRemoteSession && detectedPorts.length > 0) {
      const next = `http://localhost:${detectedPorts[0]}`;
      setActiveUrl(next);
      setUrlDraft((prev) => (prev.trim().length > 0 ? prev : next));
      setHistory({ entries: [next], index: 0 });
      onUrlChange?.(next);
    }
  }, [activeUrl, isRemoteSession, detectedPorts, onUrlChange]);

  // Restore saved URL, URL draft, and viewport mode on session switch
  useEffect(() => {
    if (prevSessionIdRef.current === session.id) return;
    const prevLabel = makePreviewWebviewLabel(prevSessionIdRef.current);
    if (nativeOpenedLabelRef.current === prevLabel) {
      nativeOpenedLabelRef.current = null;
      nativeLastUrlRef.current = "";
      void diffPreviewIpc.previewWebviewClose(prevLabel).catch(() => {});
    }
    prevSessionIdRef.current = session.id;
    const restored = resolveInitialState(session.id);
    setActiveUrl(restored.activeUrl);
    setUrlDraft(restored.urlDraft);
    setViewportMode(restored.viewportMode);
    setHistory(
      restored.activeUrl
        ? { entries: [restored.activeUrl], index: 0 }
        : { entries: [], index: -1 },
    );
    setDesignMode(false);
    setAnnotations([]);
    setCrossOriginDesignWarning(false);
    setErrors([]);
    setErrorDrawerOpen(false);
    setForwardedPorts({});
    setForwardingPort(null);
    setNativeFallbackNotice(null);
    setReloadNonce((n) => n + 1);
  }, [session.id]);

  // Helper to append captured element annotation
  const appendAnnotation = useCallback((info: CapturedElementInfo) => {
    setAnnotations((prev) => [
      ...prev,
      {
        ...info,
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        note: "",
        createdAt: Date.now(),
      },
    ]);
  }, []);

  // Helper to append captured console/network error
  const appendCapturedError = useCallback(
    (err: Omit<PreviewCapturedError, "id">) => {
      setErrors((prev) => {
        const next: PreviewCapturedError = {
          ...err,
          id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        };
        const combined = [...prev, next];
        return combined.length > MAX_CAPTURED_ERRORS
          ? combined.slice(combined.length - MAX_CAPTURED_ERRORS)
          : combined;
      });
    },
    [],
  );

  // Listen for bridge messages from iframe `postMessage` or native webview CustomEvents
  useEffect(() => {
    const onMessage = (ev: MessageEvent) => {
      const data = ev.data as
        | { type?: string; payload?: unknown }
        | null
        | undefined;
      if (!data || typeof data !== "object") return;
      if (data.type === PREVIEW_ELEMENT_PICKED_MSG && data.payload) {
        appendAnnotation(data.payload as CapturedElementInfo);
      } else if (data.type === PREVIEW_ERROR_MSG && data.payload) {
        appendCapturedError(
          data.payload as Omit<PreviewCapturedError, "id">,
        );
      }
    };

    const onCustomPick = (ev: Event) => {
      const detail = (ev as CustomEvent<CapturedElementInfo>).detail;
      if (detail && detail.selector) {
        appendAnnotation(detail);
      }
    };

    const onCustomError = (ev: Event) => {
      const detail = (ev as CustomEvent<Omit<PreviewCapturedError, "id">>)
        .detail;
      if (detail && detail.message) {
        appendCapturedError(detail);
      }
    };

    window.addEventListener("message", onMessage);
    window.addEventListener(PREVIEW_ELEMENT_PICKED_MSG, onCustomPick);
    window.addEventListener(PREVIEW_ERROR_MSG, onCustomError);
    return () => {
      window.removeEventListener("message", onMessage);
      window.removeEventListener(PREVIEW_ELEMENT_PICKED_MSG, onCustomPick);
      window.removeEventListener(PREVIEW_ERROR_MSG, onCustomError);
    };
  }, [appendAnnotation, appendCapturedError]);

  const applyNavigationState = useCallback(
    (normalized: string, pushHistory: boolean) => {
      setActiveUrl(normalized);
      setUrlDraft(normalized);
      updateSessionViewState(session.id, {
        localhostUrl: normalized,
        previewUrlDraft: normalized,
      });
      onUrlChange?.(normalized);

      if (pushHistory) {
        setHistory((prev) => {
          const sliced = prev.entries.slice(0, prev.index + 1);
          if (sliced[sliced.length - 1] === normalized) {
            return { entries: sliced, index: sliced.length - 1 };
          }
          const next = [...sliced, normalized];
          return { entries: next, index: next.length - 1 };
        });
      }
      setReloadNonce((n) => n + 1);
    },
    [onUrlChange, session.id],
  );

  const navigateTo = useCallback(
    (url: string) => {
      const normalized = normalizeUrlInput(url);
      if (!normalized) return;
      applyNavigationState(normalized, true);
    },
    [applyNavigationState],
  );

  const canGoBack = history.index > 0;
  const canGoForward =
    history.index >= 0 && history.index < history.entries.length - 1;

  const handleGoBack = useCallback(() => {
    if (!canGoBack) return;
    const nextIdx = history.index - 1;
    const targetUrl = history.entries[nextIdx];
    if (!targetUrl) return;
    setHistory((prev) => ({ ...prev, index: nextIdx }));
    applyNavigationState(targetUrl, false);
  }, [canGoBack, history.index, history.entries, applyNavigationState]);

  const handleGoForward = useCallback(() => {
    if (!canGoForward) return;
    const nextIdx = history.index + 1;
    const targetUrl = history.entries[nextIdx];
    if (!targetUrl) return;
    setHistory((prev) => ({ ...prev, index: nextIdx }));
    applyNavigationState(targetUrl, false);
  }, [canGoForward, history.index, history.entries, applyNavigationState]);

  const handleReload = useCallback(() => {
    if (!activeUrl) return;
    if (renderMode === "native" && nativeOpenedLabelRef.current === webviewLabel) {
      void diffPreviewIpc
        .previewWebviewEval({
          label: webviewLabel,
          script: "window.location.reload()",
        })
        .catch(() =>
          diffPreviewIpc
            .previewWebviewNavigate({ label: webviewLabel, url: activeUrl })
            .catch(() => {}),
        );
      return;
    }
    setReloadNonce((n) => n + 1);
  }, [activeUrl, renderMode, webviewLabel]);

  // Native Child Webview lifecycle & ResizeObserver bounds sync
  useEffect(() => {
    if (renderMode !== "native" || !activeUrl) {
      if (nativeOpenedLabelRef.current) {
        const labelToClose = nativeOpenedLabelRef.current;
        nativeOpenedLabelRef.current = null;
        nativeLastUrlRef.current = "";
        void diffPreviewIpc.previewWebviewClose(labelToClose).catch(() => {});
      }
      return;
    }

    const container = webviewContainerRef.current;
    if (!container) return;

    let cancelled = false;

    const getBounds = () => {
      const rect = container.getBoundingClientRect();
      return {
        x: Math.max(0, Math.round(rect.left)),
        y: Math.max(0, Math.round(rect.top)),
        width: Math.max(100, Math.round(rect.width)),
        height: Math.max(100, Math.round(rect.height)),
      };
    };

    const syncBounds = () => {
      if (cancelled || nativeOpenedLabelRef.current !== webviewLabel) return;
      const b = getBounds();
      void diffPreviewIpc
        .previewWebviewBounds({ label: webviewLabel, ...b })
        .catch(() => {});
    };

    const ensureOpenOrNavigate = async () => {
      try {
        if (nativeOpenedLabelRef.current !== webviewLabel) {
          const b = getBounds();
          const res = await diffPreviewIpc.previewWebviewOpen({
            label: webviewLabel,
            url: activeUrl,
            ...b,
          });
          if (cancelled) {
            void diffPreviewIpc.previewWebviewClose(webviewLabel).catch(() => {});
            return;
          }
          if (!res || !res.ok) {
            throw new Error("Native child webview unavailable");
          }
          nativeOpenedLabelRef.current = webviewLabel;
          nativeLastUrlRef.current = activeUrl;
          setNativeFallbackNotice(null);
        } else if (nativeLastUrlRef.current !== activeUrl) {
          await diffPreviewIpc.previewWebviewNavigate({
            label: webviewLabel,
            url: activeUrl,
          });
          nativeLastUrlRef.current = activeUrl;
        }

        // Inject error bridge & optional Design Mode overlay
        void diffPreviewIpc
          .previewWebviewEval({
            label: webviewLabel,
            script: buildErrorBridgeScript(),
          })
          .catch(() => {});

        if (designModeRef.current) {
          void diffPreviewIpc
            .previewWebviewEval({
              label: webviewLabel,
              script: buildDesignInspectorScript(true),
            })
            .catch(() => {});
        }
      } catch {
        if (cancelled) return;
        nativeOpenedLabelRef.current = null;
        nativeLastUrlRef.current = "";
        setNativeFallbackNotice(
          "Native child webview unavailable — switched to iframe preview.",
        );
        setRenderMode("iframe");
      }
    };

    void ensureOpenOrNavigate();

    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      ro = new ResizeObserver(() => syncBounds());
      ro.observe(container);
    }
    window.addEventListener("resize", syncBounds);

    return () => {
      cancelled = true;
      ro?.disconnect();
      window.removeEventListener("resize", syncBounds);
    };
  }, [renderMode, activeUrl, webviewLabel, viewportMode]);

  // Ensure native child webview closes cleanly on unmount
  useEffect(() => {
    return () => {
      if (nativeOpenedLabelRef.current) {
        const label = nativeOpenedLabelRef.current;
        nativeOpenedLabelRef.current = null;
        void diffPreviewIpc.previewWebviewClose(label).catch(() => {});
      }
      iframeDesignCleanupRef.current?.();
      iframeErrorCleanupRef.current?.();
    };
  }, []);

  // Inject or remove Design Mode inspector script when toggled
  useEffect(() => {
    setCrossOriginDesignWarning(false);

    if (renderMode === "native") {
      if (nativeOpenedLabelRef.current === webviewLabel) {
        void diffPreviewIpc
          .previewWebviewEval({
            label: webviewLabel,
            script: buildDesignInspectorScript(designMode),
          })
          .catch(() => {});
      }
      return;
    }

    // Iframe mode
    iframeDesignCleanupRef.current?.();
    iframeDesignCleanupRef.current = null;

    if (!designMode || !iframeRef.current) return;
    const cleanup = attachIframeDesignInspector(
      iframeRef.current,
      appendAnnotation,
    );
    if (cleanup) {
      iframeDesignCleanupRef.current = cleanup;
    } else {
      setCrossOriginDesignWarning(true);
    }
    return () => {
      iframeDesignCleanupRef.current?.();
      iframeDesignCleanupRef.current = null;
    };
  }, [designMode, renderMode, webviewLabel, activeUrl, reloadNonce, appendAnnotation]);

  const handleIframeLoad = useCallback(() => {
    const iframe = iframeRef.current;
    if (!iframe) return;

    iframeErrorCleanupRef.current?.();
    iframeErrorCleanupRef.current = attachIframeErrorBridge(
      iframe,
      appendCapturedError,
    );

    if (designModeRef.current) {
      iframeDesignCleanupRef.current?.();
      const cleanup = attachIframeDesignInspector(iframe, appendAnnotation);
      if (cleanup) {
        iframeDesignCleanupRef.current = cleanup;
        setCrossOriginDesignWarning(false);
      } else {
        setCrossOriginDesignWarning(true);
      }
    }
  }, [appendAnnotation, appendCapturedError]);

  // Remote SSH Port Auto-Forwarding
  const handleForwardRemotePort = useCallback(
    async (remotePort: number) => {
      const host = session.remote_machine_host;
      if (!host || forwardingPort !== null) return;

      const existing = forwardedPorts[remotePort];
      if (existing) {
        navigateTo(existing.url);
        return;
      }

      setForwardingPort(remotePort);
      try {
        const res = await diffPreviewIpc.forwardRemotePort(host, remotePort);
        setForwardedPorts((prev) => ({ ...prev, [remotePort]: res }));
        navigateTo(res.url);
        onNotify(
          `Forwarded ${host}:${remotePort} → ${res.url}`,
          "success",
          session.tool,
        );
      } catch (err) {
        onNotify(
          `Port forward failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setForwardingPort(null);
      }
    },
    [
      session.remote_machine_host,
      session.tool,
      forwardingPort,
      forwardedPorts,
      navigateTo,
      onNotify,
    ],
  );

  const handleSendAnnotationsToAgent = useCallback(() => {
    if (annotations.length === 0) return;
    const prompt = formatAnnotationsForAgent(annotations, activeUrlRef.current);
    dispatchInjectChatPrompt({
      sessionId: session.id,
      prompt,
      autoSend: true,
    });
    const count = annotations.length;
    setAnnotations([]);
    setDesignMode(false);
    onNotify(
      `Sent ${count} design ${count === 1 ? "annotation" : "annotations"} to ${session.title}`,
      "success",
      session.tool,
    );
  }, [annotations, session.id, session.title, session.tool, onNotify]);

  const handleSendErrorsToAgent = useCallback(() => {
    if (errors.length === 0) return;
    const prompt = formatPreviewErrorsForAgent(errors, activeUrlRef.current);
    dispatchInjectChatPrompt({
      sessionId: session.id,
      prompt,
      autoSend: true,
    });
    const count = errors.length;
    onNotify(
      `Sent ${count} preview ${count === 1 ? "error" : "errors"} to ${session.title}`,
      "info",
      session.tool,
    );
  }, [errors, session.id, session.title, session.tool, onNotify]);

  const handleOpenExternal = useCallback(async () => {
    const target = normalizeUrlInput(urlDraft || activeUrl);
    if (!target) return;
    try {
      await gatoIpc.openExternal(target, "browser");
    } catch (err) {
      onNotify(
        `Could not open browser: ${err instanceof Error ? err.message : String(err)}`,
        "error",
      );
    }
  }, [urlDraft, activeUrl, onNotify]);

  const draftPortForRemote = isRemoteSession
    ? extractLocalhostPort(normalizeUrlInput(urlDraft || activeUrl))
    : null;

  return (
    <div
      className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Top Preview Toolbar */}
      <div
        className="shrink-0 min-h-10 px-2.5 py-1 flex flex-wrap items-center gap-1.5 border-b text-xs"
        style={{
          borderColor: "var(--gato-border-subtle)",
          backgroundColor: "var(--gato-surface)",
        }}
      >
        {/* Back / Forward / Reload */}
        <div className="flex items-center gap-0.5 shrink-0">
          <button
            type="button"
            disabled={!canGoBack}
            onClick={handleGoBack}
            className="p-1.5 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-35"
            title="Back"
            aria-label="Back"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <ArrowLeft className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            disabled={!canGoForward}
            onClick={handleGoForward}
            className="p-1.5 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-35"
            title="Forward"
            aria-label="Forward"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <ArrowRight className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            disabled={!activeUrl}
            onClick={handleReload}
            className="p-1.5 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-35"
            title="Reload preview"
            aria-label="Reload preview"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw className="w-3.5 h-3.5" />
          </button>
        </div>

        {/* Detected Port Pills */}
        {detectedPorts.length > 0 && (
          <div className="flex items-center gap-1 shrink-0">
            {detectedPorts.map((port) => {
              const forwarded = forwardedPorts[port];
              const portUrl = forwarded
                ? forwarded.url
                : `http://localhost:${port}`;
              const isSelected = activeUrl.startsWith(portUrl);
              return (
                <button
                  key={port}
                  type="button"
                  onClick={() => {
                    if (isRemoteSession && !forwarded) {
                      void handleForwardRemotePort(port);
                    } else {
                      navigateTo(portUrl);
                    }
                  }}
                  className="liquid-glass-pill inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-mono cursor-pointer transition-colors"
                  style={{
                    backgroundColor: isSelected
                      ? "var(--gato-active-bg)"
                      : "var(--gato-pill-bg)",
                    borderColor: isSelected
                      ? "var(--gato-accent)"
                      : "var(--gato-border-subtle)",
                    color: isSelected ? "var(--gato-text)" : "var(--gato-dimmed)",
                  }}
                  title={
                    isRemoteSession
                      ? forwarded
                        ? `Forwarded remote :${port} → :${forwarded.local_port}`
                        : `Forward remote port :${port} over SSH`
                      : `Preview localhost:${port}`
                  }
                >
                  {isRemoteSession && (
                    <PlugZap
                      className="w-3 h-3"
                      style={{
                        color: forwarded
                          ? "var(--gato-running)"
                          : "var(--gato-accent)",
                      }}
                    />
                  )}
                  <span>
                    :{port}
                    {forwarded ? `→:${forwarded.local_port}` : ""}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {/* Editable URL Bar */}
        <form
          className="flex-1 min-w-[140px] flex items-center gap-1.5 px-2.5 py-1 rounded-lg border"
          style={{
            backgroundColor: "var(--gato-input-bg)",
            borderColor: "var(--gato-border-subtle)",
          }}
          onSubmit={(e) => {
            e.preventDefault();
            navigateTo(urlDraft);
          }}
        >
          <Globe
            className="w-3 h-3 shrink-0"
            style={{ color: "var(--gato-dimmed)" }}
          />
          <input
            type="text"
            value={urlDraft}
            onChange={(e) => {
              const next = e.target.value;
              setUrlDraft(next);
              updateSessionViewState(session.id, {
                previewUrlDraft: next.trim().length > 0 ? next : null,
              });
            }}
            placeholder="http://localhost:5173 (or type port)"
            className="w-full bg-transparent text-xs font-mono outline-none"
            style={{ color: "var(--gato-text)" }}
          />
        </form>

        {/* Native Webview / Iframe Mode Toggle + Design Mode + Errors + Viewport + Browser */}
        <div className="flex items-center gap-1 shrink-0">
          <div
            role="group"
            aria-label="Preview render mode"
            className="inline-flex items-center rounded-lg p-0.5 border"
            style={{
              backgroundColor: "var(--gato-bg)",
              borderColor: "var(--gato-border-subtle)",
            }}
          >
            <button
              type="button"
              onClick={() => {
                setNativeFallbackNotice(null);
                setRenderMode("native");
              }}
              aria-pressed={renderMode === "native"}
              title="Native Child Webview (supports X-Frame-Options: DENY)"
              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] cursor-pointer"
              style={{
                backgroundColor:
                  renderMode === "native"
                    ? "var(--gato-active-bg)"
                    : "transparent",
                color:
                  renderMode === "native"
                    ? "var(--gato-text)"
                    : "var(--gato-dimmed)",
              }}
            >
              <AppWindow className="w-3 h-3" />
              <span className="hidden md:inline">Webview</span>
            </button>
            <button
              type="button"
              onClick={() => setRenderMode("iframe")}
              aria-pressed={renderMode === "iframe"}
              title="Embedded iframe mode"
              className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] cursor-pointer"
              style={{
                backgroundColor:
                  renderMode === "iframe"
                    ? "var(--gato-active-bg)"
                    : "transparent",
                color:
                  renderMode === "iframe"
                    ? "var(--gato-text)"
                    : "var(--gato-dimmed)",
              }}
            >
              <Layers className="w-3 h-3" />
              <span className="hidden md:inline">Iframe</span>
            </button>
          </div>

          {/* Design Mode (Pointer-to-Code) Toggle */}
          <button
            type="button"
            disabled={!activeUrl}
            onClick={() => setDesignMode((v) => !v)}
            aria-pressed={designMode}
            className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] cursor-pointer disabled:opacity-35"
            title="Toggle Design Mode (Pointer-to-Code element inspector)"
            style={{
              backgroundColor: designMode
                ? "var(--gato-active-bg)"
                : "var(--gato-pill-bg)",
              borderColor: designMode
                ? "var(--gato-accent)"
                : "var(--gato-border-subtle)",
              color: designMode ? "var(--gato-accent)" : "var(--gato-text)",
            }}
          >
            <Crosshair className="w-3 h-3" />
            <span className="hidden sm:inline">Design</span>
            {annotations.length > 0 && (
              <span
                className="px-1 rounded-full font-mono text-[10px]"
                style={{
                  backgroundColor: "var(--gato-accent)",
                  color: "var(--gato-bg)",
                }}
              >
                {annotations.length}
              </span>
            )}
          </button>

          {/* Console & Network Error Drawer Toggle */}
          <button
            type="button"
            onClick={() => setErrorDrawerOpen((v) => !v)}
            aria-pressed={errorDrawerOpen}
            className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] cursor-pointer"
            title="Toggle Console & Network Error Drawer"
            style={{
              borderColor:
                errors.length > 0
                  ? "var(--gato-error)"
                  : "var(--gato-border-subtle)",
              color:
                errors.length > 0 ? "var(--gato-error)" : "var(--gato-dimmed)",
            }}
          >
            <AlertCircle className="w-3 h-3" />
            <span className="font-mono text-[10.5px]">{errors.length}</span>
          </button>

          <button
            type="button"
            onClick={() => {
              const next = viewportMode === "desktop" ? "mobile" : "desktop";
              setViewportMode(next);
              updateSessionViewState(session.id, {
                previewViewportMode: next,
              });
            }}
            className="p-1.5 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
            title={
              viewportMode === "desktop"
                ? "Switch to Mobile viewport (390px)"
                : "Switch to Desktop viewport"
            }
            style={{
              color:
                viewportMode === "mobile"
                  ? "var(--gato-accent)"
                  : "var(--gato-dimmed)",
            }}
          >
            {viewportMode === "desktop" ? (
              <Monitor className="w-3.5 h-3.5" />
            ) : (
              <Smartphone className="w-3.5 h-3.5" />
            )}
          </button>

          <button
            type="button"
            disabled={!activeUrl && !urlDraft.trim()}
            onClick={() => void handleOpenExternal()}
            className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] cursor-pointer hover:opacity-90 disabled:opacity-35"
            title="Open in default browser"
            style={{ color: "var(--gato-text)" }}
          >
            <ExternalLink className="w-3 h-3" />
            <span className="hidden sm:inline">Browser</span>
          </button>
        </div>
      </div>

      {/* Remote SSH Auto-Forward Banner for Synced Remote Sessions */}
      {isRemoteSession &&
        (detectedPorts.length > 0 || draftPortForRemote !== null) && (
          <div
            data-testid="remote-port-forward-bar"
            className="shrink-0 px-3 py-1.5 border-b flex flex-wrap items-center justify-between gap-2 text-xs"
            style={{
              backgroundColor: "var(--gato-elevated)",
              borderColor: "var(--gato-border-subtle)",
            }}
          >
            <div className="flex items-center gap-1.5 min-w-0">
              <PlugZap
                className="w-3.5 h-3.5 shrink-0"
                style={{ color: "var(--gato-accent)" }}
              />
              <span style={{ color: "var(--gato-text)" }}>
                Remote host{" "}
                <span className="font-mono" style={{ color: "var(--gato-accent)" }}>
                  {session.remote_machine_host}
                </span>
              </span>
            </div>
            <div className="flex items-center gap-1.5 flex-wrap">
              {(detectedPorts.length > 0
                ? detectedPorts
                : draftPortForRemote
                  ? [draftPortForRemote]
                  : []
              ).map((port) => {
                const fwd = forwardedPorts[port];
                const isForwarding = forwardingPort === port;
                return (
                  <button
                    key={port}
                    type="button"
                    disabled={isForwarding}
                    onClick={() => void handleForwardRemotePort(port)}
                    className="inline-flex items-center gap-1 rounded-lg px-2.5 py-0.5 text-[11px] font-medium cursor-pointer disabled:opacity-40"
                    style={{
                      backgroundColor: fwd
                        ? "var(--gato-surface)"
                        : "var(--gato-accent)",
                      color: fwd ? "var(--gato-running)" : "var(--gato-bg)",
                    }}
                  >
                    <PlugZap className="w-3 h-3" />
                    <span>
                      {isForwarding
                        ? `Forwarding :${port}…`
                        : fwd
                          ? `Forwarded :${port} → :${fwd.local_port}`
                          : `Auto-forward :${port}`}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        )}

      {/* Native Fallback Notice */}
      {nativeFallbackNotice && (
        <div
          className="shrink-0 px-3 py-1 border-b text-[11px] flex items-center justify-between gap-2"
          style={{
            backgroundColor: "var(--gato-surface)",
            borderColor: "var(--gato-border-subtle)",
            color: "var(--gato-dimmed)",
          }}
        >
          <span>{nativeFallbackNotice}</span>
          <button
            type="button"
            onClick={() => setNativeFallbackNotice(null)}
            className="text-[10px] underline cursor-pointer"
            style={{ color: "var(--gato-accent)" }}
          >
            Dismiss
          </button>
        </div>
      )}

      {/* Preview Surface */}
      <div
        className="flex-1 min-h-0 flex items-center justify-center overflow-auto"
        style={{ backgroundColor: "var(--gato-sidebar-bg)" }}
      >
        {!activeUrl ? (
          <div className="max-w-sm p-8 text-center flex flex-col items-center gap-3">
            <div
              className="w-11 h-11 rounded-2xl flex items-center justify-center border"
              style={{
                backgroundColor: "var(--gato-surface)",
                borderColor: "var(--gato-border-subtle)",
              }}
            >
              <Globe className="w-5 h-5" style={{ color: "var(--gato-accent)" }} />
            </div>
            <div>
              <h3
                className="text-sm font-semibold"
                style={{ color: "var(--gato-text)" }}
              >
                Localhost Preview
              </h3>
              <p
                className="mt-1 text-xs leading-relaxed"
                style={{ color: "var(--gato-dimmed)" }}
              >
                {isRemoteSession
                  ? `Start a dev server on ${session.remote_machine_host} and click Auto-forward to tunnel it into Gato, or enter a local URL above:`
                  : `Start a dev server in ${session.title} and Gato will automatically detect its localhost port, or jump straight to a common port below:`}
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-1.5 mt-1">
              {COMMON_PORTS.map((port) => (
                <button
                  key={port}
                  type="button"
                  onClick={() => {
                    if (isRemoteSession) {
                      void handleForwardRemotePort(port);
                    } else {
                      navigateTo(`http://localhost:${port}`);
                    }
                  }}
                  className="liquid-glass-pill rounded-full px-2.5 py-1 text-xs font-mono cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                  style={{ color: "var(--gato-text)" }}
                >
                  {isRemoteSession ? `Forward :${port}` : `localhost:${port}`}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div
            ref={webviewContainerRef}
            data-testid="preview-viewport-container"
            className={
              viewportMode === "mobile"
                ? "my-4 w-[390px] h-[min(844px,calc(100%-2rem))] rounded-2xl overflow-hidden border shadow-2xl bg-white"
                : "w-full h-full bg-white"
            }
            style={
              viewportMode === "mobile"
                ? { borderColor: "var(--gato-border-subtle)" }
                : undefined
            }
          >
            {renderMode === "native" ? (
              <div
                data-testid="preview-native-webview-host"
                className="w-full h-full flex flex-col items-center justify-center gap-2 p-6 text-center"
                style={{
                  backgroundColor: "var(--gato-bg)",
                  color: "var(--gato-dimmed)",
                }}
              >
                <AppWindow
                  className="w-6 h-6"
                  style={{ color: "var(--gato-accent)" }}
                />
                <div
                  className="text-xs font-medium"
                  style={{ color: "var(--gato-text)" }}
                >
                  Native Child Webview Active
                </div>
                <div className="text-[11px] font-mono break-all max-w-md">
                  {activeUrl}
                </div>
                <button
                  type="button"
                  onClick={() => setRenderMode("iframe")}
                  className="liquid-glass-pill mt-1 px-2.5 py-1 text-[11px] cursor-pointer"
                  style={{ color: "var(--gato-text)" }}
                >
                  Switch to iframe fallback
                </button>
              </div>
            ) : (
              <iframe
                ref={iframeRef}
                key={`${activeUrl}::${reloadNonce}`}
                src={activeUrl}
                title={`Preview ${activeUrl}`}
                onLoad={handleIframeLoad}
                className={`w-full h-full border-0 ${
                  isDraggingSplit ? "pointer-events-none" : ""
                }`}
                sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals"
              />
            )}
          </div>
        )}
      </div>

      {/* Design Mode Annotation Tray */}
      <DesignAnnotationTray
        designMode={designMode}
        annotations={annotations}
        crossOriginWarning={crossOriginDesignWarning}
        onUpdateNote={(id, note) =>
          setAnnotations((prev) =>
            prev.map((a) => (a.id === id ? { ...a, note } : a)),
          )
        }
        onRemoveAnnotation={(id) =>
          setAnnotations((prev) => prev.filter((a) => a.id !== id))
        }
        onClearAnnotations={() => setAnnotations([])}
        onSendToAgent={handleSendAnnotationsToAgent}
        onCloseDesignMode={() => setDesignMode(false)}
      />

      {/* Console & Network Error Drawer */}
      <PreviewErrorDrawer
        open={errorDrawerOpen}
        errors={errors}
        onClear={() => setErrors([])}
        onSendErrorsToAgent={handleSendErrorsToAgent}
        onClose={() => setErrorDrawerOpen(false)}
      />
    </div>
  );
});

export default LocalhostPreviewPane;
