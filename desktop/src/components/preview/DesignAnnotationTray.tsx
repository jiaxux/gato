/**
 * Design Mode (Pointer-to-Code) Annotation Tray for LocalhostPreviewPane.
 * Displays captured DOM elements with selector, dimensions, HTML/computed styles
 * preview, user notes, and 1-click "Send to Agent" via `gato:inject-chat-prompt`.
 */

import React, { memo, useState } from "react";
import { ChevronDown, ChevronRight, Crosshair, Send, Trash2, X } from "lucide-react";
import type { DesignAnnotation } from "./previewScripts";

export interface DesignAnnotationTrayProps {
  designMode: boolean;
  annotations: DesignAnnotation[];
  crossOriginWarning: boolean;
  onUpdateNote: (id: string, note: string) => void;
  onRemoveAnnotation: (id: string) => void;
  onClearAnnotations: () => void;
  onSendToAgent: () => void;
  onCloseDesignMode: () => void;
}

export const DesignAnnotationTray: React.FC<DesignAnnotationTrayProps> = memo(
  ({
    designMode,
    annotations,
    crossOriginWarning,
    onUpdateNote,
    onRemoveAnnotation,
    onClearAnnotations,
    onSendToAgent,
    onCloseDesignMode,
  }) => {
    const [expandedIds, setExpandedIds] = useState<Set<string>>(() => new Set());

    if (!designMode && annotations.length === 0) return null;

    const toggleExpand = (id: string) => {
      setExpandedIds((prev) => {
        const next = new Set(prev);
        if (next.has(id)) next.delete(id);
        else next.add(id);
        return next;
      });
    };

    return (
      <div
        data-testid="design-annotation-tray"
        className="shrink-0 border-t flex flex-col max-h-64 text-xs"
        style={{
          backgroundColor: "var(--gato-surface)",
          borderColor: "var(--gato-border-subtle)",
        }}
      >
        {/* Tray Header */}
        <div
          className="px-3 py-1.5 border-b flex items-center justify-between gap-2"
          style={{
            backgroundColor: "var(--gato-elevated)",
            borderColor: "var(--gato-border-subtle)",
          }}
        >
          <div className="flex items-center gap-1.5 font-medium" style={{ color: "var(--gato-text)" }}>
            <Crosshair
              className="w-3.5 h-3.5"
              style={{ color: designMode ? "var(--gato-accent)" : "var(--gato-dimmed)" }}
            />
            <span>Design Annotations ({annotations.length})</span>
            {designMode && (
              <span
                className="px-1.5 py-0.5 rounded text-[10px] font-mono"
                style={{
                  backgroundColor: "var(--gato-active-bg)",
                  color: "var(--gato-accent)",
                }}
              >
                Inspecting
              </span>
            )}
          </div>
          <div className="flex items-center gap-1.5">
            {annotations.length > 0 && (
              <>
                <button
                  type="button"
                  onClick={onClearAnnotations}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded text-[11px] cursor-pointer hover:bg-[var(--glass-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <Trash2 className="w-3 h-3" />
                  <span>Clear</span>
                </button>
                <button
                  type="button"
                  onClick={onSendToAgent}
                  className="inline-flex items-center gap-1 rounded-lg px-2.5 py-0.5 text-[11px] font-semibold cursor-pointer hover:opacity-90"
                  style={{
                    backgroundColor: "var(--gato-accent)",
                    color: "var(--gato-bg)",
                  }}
                >
                  <Send className="w-3 h-3" />
                  <span>Send to Agent</span>
                </button>
              </>
            )}
            {designMode && (
              <button
                type="button"
                onClick={onCloseDesignMode}
                className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
                style={{ color: "var(--gato-dimmed)" }}
                aria-label="Exit Design Mode"
                title="Exit Design Mode"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            )}
          </div>
        </div>

        {/* Tray Body */}
        <div className="flex-1 overflow-y-auto p-2 flex flex-col gap-2">
          {crossOriginWarning && (
            <div
              className="px-2.5 py-1.5 rounded-lg border text-[11px]"
              style={{
                backgroundColor: "var(--gato-elevated)",
                borderColor: "var(--gato-waiting)",
                color: "var(--gato-waiting)",
              }}
            >
              Cross-origin iframe blocks direct DOM inspection. Switch to{" "}
              <span className="font-semibold">Webview</span> mode for native Tauri
              injection.
            </div>
          )}

          {annotations.length === 0 ? (
            <div
              className="py-3 text-center text-[11px]"
              style={{ color: "var(--gato-dimmed)" }}
            >
              Hover and click any element in the preview to capture its selector,
              HTML, and computed styles.
            </div>
          ) : (
            annotations.map((ann) => {
              const isExpanded = expandedIds.has(ann.id);
              const styleCount = Object.keys(ann.computedStyles).length;
              return (
                <div
                  key={ann.id}
                  data-testid="design-annotation-item"
                  className="rounded-lg border p-2 flex flex-col gap-1.5"
                  style={{
                    backgroundColor: "var(--gato-bg)",
                    borderColor: "var(--gato-border-subtle)",
                  }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <button
                      type="button"
                      onClick={() => toggleExpand(ann.id)}
                      className="flex items-center gap-1.5 min-w-0 text-left cursor-pointer"
                    >
                      {isExpanded ? (
                        <ChevronDown
                          className="w-3 h-3 shrink-0"
                          style={{ color: "var(--gato-dimmed)" }}
                        />
                      ) : (
                        <ChevronRight
                          className="w-3 h-3 shrink-0"
                          style={{ color: "var(--gato-dimmed)" }}
                        />
                      )}
                      <span
                        className="px-1.5 py-0.5 rounded font-mono text-[10px] shrink-0"
                        style={{
                          backgroundColor: "var(--gato-pill-bg)",
                          color: "var(--gato-accent)",
                        }}
                      >
                        &lt;{ann.tagName}&gt;
                      </span>
                      <span
                        className="font-mono text-[11px] truncate"
                        style={{ color: "var(--gato-text)" }}
                        title={ann.selector}
                      >
                        {ann.selector}
                      </span>
                      <span
                        className="font-mono text-[10px] shrink-0"
                        style={{ color: "var(--gato-dimmed)" }}
                      >
                        {ann.rect.width}×{ann.rect.height}
                      </span>
                    </button>
                    <button
                      type="button"
                      onClick={() => onRemoveAnnotation(ann.id)}
                      className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
                      style={{ color: "var(--gato-dimmed)" }}
                      aria-label={`Remove annotation ${ann.selector}`}
                    >
                      <X className="w-3 h-3" />
                    </button>
                  </div>

                  <input
                    type="text"
                    value={ann.note}
                    onChange={(e) => onUpdateNote(ann.id, e.target.value)}
                    placeholder="Add design note for the agent…"
                    className="w-full rounded-md px-2 py-1 text-xs border outline-none"
                    style={{
                      backgroundColor: "var(--gato-input-bg)",
                      borderColor: "var(--gato-border-subtle)",
                      color: "var(--gato-text)",
                    }}
                  />

                  {isExpanded && (
                    <div
                      className="rounded-md p-2 border font-mono text-[10.5px] flex flex-col gap-1 overflow-x-auto"
                      style={{
                        backgroundColor: "var(--gato-sidebar-bg)",
                        borderColor: "var(--gato-border-subtle)",
                        color: "var(--gato-dimmed)",
                      }}
                    >
                      {styleCount > 0 && (
                        <div className="break-all">
                          <span style={{ color: "var(--gato-accent)" }}>styles:</span>{" "}
                          {Object.entries(ann.computedStyles)
                            .map(([k, v]) => `${k}: ${v}`)
                            .join("; ")}
                        </div>
                      )}
                      <div className="break-all whitespace-pre-wrap">
                        {ann.outerHTML}
                      </div>
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>
    );
  },
);
