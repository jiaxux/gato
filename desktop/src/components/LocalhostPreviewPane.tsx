/**
 * Orca-inspired In-Stage Localhost Dev Server Preview pane.
 * Displays auto-detected localhost ports emitted by the running agent/shell,
 * an editable URL bar, Desktop/Mobile viewport toggle, Reload, and 1-click
 * Open in System Browser.
 */

import React, { memo, useCallback, useEffect, useRef, useState } from "react";
import {
  ExternalLink,
  Globe,
  Monitor,
  RefreshCw,
  Smartphone,
} from "lucide-react";
import { gatoIpc, type GatoSession } from "../lib/ipc";
import type { NotifyFn } from "../lib/uiTypes";
import { getSessionViewState, updateSessionViewState } from "../lib/workspaceState";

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
}

const COMMON_PORTS = [5173, 3000, 8000, 8080, 4321];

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

export const LocalhostPreviewPane: React.FC<LocalhostPreviewPaneProps> = memo(({
  session,
  detectedPorts,
  savedUrl = null,
  onUrlChange,
  isDraggingSplit = false,
  onNotify,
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
      (detectedPorts.length > 0 ? `http://localhost:${detectedPorts[0]}` : "");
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
    () => initialRef.current!.activeUrl
  );
  const [urlDraft, setUrlDraft] = useState<string>(
    () => initialRef.current!.urlDraft
  );
  const [reloadNonce, setReloadNonce] = useState(0);
  const [viewportMode, setViewportMode] = useState<"desktop" | "mobile">(
    () => initialRef.current!.viewportMode
  );
  const prevSessionIdRef = useRef<string>(session.id);

  // Auto-select first newly detected port when nothing is loaded yet
  useEffect(() => {
    if (!activeUrl && detectedPorts.length > 0) {
      const next = `http://localhost:${detectedPorts[0]}`;
      setActiveUrl(next);
      setUrlDraft((prev) => (prev.trim().length > 0 ? prev : next));
      onUrlChange?.(next);
    }
  }, [activeUrl, detectedPorts, onUrlChange]);

  // Restore saved URL, URL draft, and viewport mode on session switch
  useEffect(() => {
    if (prevSessionIdRef.current === session.id) return;
    prevSessionIdRef.current = session.id;
    const restored = resolveInitialState(session.id);
    setActiveUrl(restored.activeUrl);
    setUrlDraft(restored.urlDraft);
    setViewportMode(restored.viewportMode);
    setReloadNonce((n) => n + 1);
  }, [session.id]);

  const navigateTo = useCallback(
    (url: string) => {
      const normalized = normalizeUrlInput(url);
      if (!normalized) return;
      setActiveUrl(normalized);
      setUrlDraft(normalized);
      updateSessionViewState(session.id, {
        localhostUrl: normalized,
        previewUrlDraft: normalized,
      });
      onUrlChange?.(normalized);
      setReloadNonce((n) => n + 1);
    },
    [onUrlChange, session.id]
  );

  const handleOpenExternal = useCallback(async () => {
    const target = normalizeUrlInput(urlDraft || activeUrl);
    if (!target) return;
    try {
      await gatoIpc.openExternal(target, "browser");
    } catch (err) {
      onNotify(
        `Could not open browser: ${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  }, [urlDraft, activeUrl, onNotify]);

  return (
    <div
      className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ backgroundColor: "var(--gato-bg)" }}
    >
      {/* Top Preview Toolbar */}
      <div
        className="shrink-0 h-10 px-2.5 flex items-center gap-2 border-b text-xs"
        style={{
          borderColor: "rgb(var(--gato-border-rgb) / 0.25)",
          backgroundColor: "rgb(var(--gato-surface-rgb) / 0.45)",
        }}
      >
        {/* Detected Port Pills */}
        {detectedPorts.length > 0 && (
          <div className="flex items-center gap-1 shrink-0">
            {detectedPorts.map((port) => {
              const portUrl = `http://localhost:${port}`;
              const isSelected = activeUrl.startsWith(portUrl);
              return (
                <button
                  key={port}
                  type="button"
                  onClick={() => navigateTo(portUrl)}
                  className="liquid-glass-pill rounded-full px-2 py-0.5 text-[11px] font-mono cursor-pointer transition-colors"
                  style={{
                    backgroundColor: isSelected
                      ? "rgb(var(--gato-accent-rgb) / 0.22)"
                      : "transparent",
                    borderColor: isSelected
                      ? "rgb(var(--gato-accent-rgb) / 0.48)"
                      : "rgb(var(--gato-border-rgb) / 0.28)",
                    color: isSelected ? "var(--gato-text)" : "var(--gato-dimmed)",
                  }}
                >
                  :{port}
                </button>
              );
            })}
          </div>
        )}

        {/* Editable URL Bar */}
        <form
          className="flex-1 min-w-0 flex items-center gap-1.5 px-2.5 py-1 rounded-lg border"
          style={{
            backgroundColor: "rgb(var(--gato-bg-rgb) / 0.7)",
            borderColor: "rgb(var(--gato-border-rgb) / 0.28)",
          }}
          onSubmit={(e) => {
            e.preventDefault();
            navigateTo(urlDraft);
          }}
        >
          <Globe className="w-3 h-3 shrink-0" style={{ color: "var(--gato-dimmed)" }} />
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

        {/* Viewport Switcher + Reload + External Browser */}
        <div className="flex items-center gap-1 shrink-0">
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
                viewportMode === "mobile" ? "var(--gato-accent)" : "var(--gato-dimmed)",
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
            disabled={!activeUrl}
            onClick={() => setReloadNonce((n) => n + 1)}
            className="p-1.5 rounded-md cursor-pointer transition-colors hover:bg-[var(--glass-hover)] disabled:opacity-35"
            title="Reload preview"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <RefreshCw className="w-3.5 h-3.5" />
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

      {/* Preview Surface */}
      <div className="flex-1 min-h-0 flex items-center justify-center overflow-auto bg-black/20">
        {!activeUrl ? (
          <div className="max-w-sm p-8 text-center flex flex-col items-center gap-3">
            <div
              className="w-11 h-11 rounded-2xl flex items-center justify-center"
              style={{ backgroundColor: "rgb(var(--gato-accent-rgb) / 0.14)" }}
            >
              <Globe className="w-5 h-5" style={{ color: "var(--gato-accent)" }} />
            </div>
            <div>
              <h3 className="text-sm font-semibold" style={{ color: "var(--gato-text)" }}>
                Localhost Preview
              </h3>
              <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--gato-dimmed)" }}>
                Start a dev server in {session.title} and Gato will automatically detect its
                localhost port, or jump straight to a common port below:
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-1.5 mt-1">
              {COMMON_PORTS.map((port) => (
                <button
                  key={port}
                  type="button"
                  onClick={() => navigateTo(`http://localhost:${port}`)}
                  className="liquid-glass-pill rounded-full px-2.5 py-1 text-xs font-mono cursor-pointer transition-colors hover:bg-[var(--glass-hover)]"
                  style={{ color: "var(--gato-text)" }}
                >
                  localhost:{port}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div
            className={
              viewportMode === "mobile"
                ? "my-4 w-[390px] h-[min(844px,calc(100%-2rem))] rounded-2xl overflow-hidden border shadow-2xl bg-white"
                : "w-full h-full bg-white"
            }
            style={
              viewportMode === "mobile"
                ? { borderColor: "rgb(var(--gato-border-rgb) / 0.4)" }
                : undefined
            }
          >
            <iframe
              key={`${activeUrl}::${reloadNonce}`}
              src={activeUrl}
              title={`Preview ${activeUrl}`}
              className={`w-full h-full border-0 ${isDraggingSplit ? "pointer-events-none" : ""}`}
              sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals"
            />
          </div>
        )}
      </div>
    </div>
  );
});

export default LocalhostPreviewPane;
