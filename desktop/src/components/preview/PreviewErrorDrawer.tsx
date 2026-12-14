/**
 * Console & Network Error Drawer for LocalhostPreviewPane.
 * Displays captured console errors, unhandled rejections, runtime exceptions,
 * and failed network fetches with 1-click "Send errors to Agent".
 */

import React, { memo, useMemo, useState } from "react";
import { AlertCircle, Send, Trash2, WifiOff, X } from "lucide-react";
import type { PreviewCapturedError } from "./previewScripts";

export interface PreviewErrorDrawerProps {
  open: boolean;
  errors: PreviewCapturedError[];
  onClear: () => void;
  onSendErrorsToAgent: () => void;
  onClose: () => void;
}

export const PreviewErrorDrawer: React.FC<PreviewErrorDrawerProps> = memo(
  ({ open, errors, onClear, onSendErrorsToAgent, onClose }) => {
    const [filter, setFilter] = useState<"all" | "console" | "network">("all");

    const filtered = useMemo(() => {
      if (filter === "all") return errors;
      if (filter === "network") {
        return errors.filter((e) => e.kind === "network");
      }
      return errors.filter((e) => e.kind !== "network");
    }, [errors, filter]);

    if (!open) return null;

    return (
      <div
        data-testid="preview-error-drawer"
        className="shrink-0 border-t flex flex-col max-h-56 text-xs"
        style={{
          backgroundColor: "var(--gato-surface)",
          borderColor: "var(--gato-border-subtle)",
        }}
      >
        <div
          className="px-3 py-1.5 border-b flex items-center justify-between gap-2"
          style={{
            backgroundColor: "var(--gato-elevated)",
            borderColor: "var(--gato-border-subtle)",
          }}
        >
          <div className="flex items-center gap-2">
            <span className="font-medium flex items-center gap-1" style={{ color: "var(--gato-text)" }}>
              <AlertCircle
                className="w-3.5 h-3.5"
                style={{
                  color: errors.length > 0 ? "var(--gato-error)" : "var(--gato-dimmed)",
                }}
              />
              Console &amp; Network ({errors.length})
            </span>

            <div className="inline-flex items-center gap-1 text-[10.5px]">
              {(["all", "console", "network"] as const).map((f) => (
                <button
                  key={f}
                  type="button"
                  onClick={() => setFilter(f)}
                  className="px-1.5 py-0.5 rounded capitalize cursor-pointer"
                  style={{
                    backgroundColor:
                      filter === f ? "var(--gato-active-bg)" : "transparent",
                    color:
                      filter === f ? "var(--gato-text)" : "var(--gato-dimmed)",
                  }}
                >
                  {f}
                </button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-1.5">
            {errors.length > 0 && (
              <>
                <button
                  type="button"
                  onClick={onClear}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded text-[11px] cursor-pointer hover:bg-[var(--glass-hover)]"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <Trash2 className="w-3 h-3" />
                  <span>Clear</span>
                </button>
                <button
                  type="button"
                  onClick={onSendErrorsToAgent}
                  className="inline-flex items-center gap-1 rounded-lg px-2.5 py-0.5 text-[11px] font-semibold cursor-pointer hover:opacity-90"
                  style={{
                    backgroundColor: "var(--gato-error)",
                    color: "var(--gato-bg)",
                  }}
                >
                  <Send className="w-3 h-3" />
                  <span>Send errors to Agent</span>
                </button>
              </>
            )}
            <button
              type="button"
              onClick={onClose}
              className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
              aria-label="Close error drawer"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        <div className="flex-1 overflow-y-auto p-2 flex flex-col gap-1.5 font-mono text-[11px]">
          {filtered.length === 0 ? (
            <div
              className="py-3 text-center font-sans"
              style={{ color: "var(--gato-dimmed)" }}
            >
              No console or network errors captured yet.
            </div>
          ) : (
            filtered.map((err) => (
              <div
                key={err.id}
                data-testid="preview-error-item"
                className="rounded-lg border px-2.5 py-1.5 flex items-start gap-2"
                style={{
                  backgroundColor: "var(--gato-bg)",
                  borderColor: "var(--gato-border-subtle)",
                }}
              >
                {err.kind === "network" ? (
                  <WifiOff
                    className="w-3.5 h-3.5 mt-0.5 shrink-0"
                    style={{ color: "var(--gato-error)" }}
                  />
                ) : (
                  <AlertCircle
                    className="w-3.5 h-3.5 mt-0.5 shrink-0"
                    style={{ color: "var(--gato-error)" }}
                  />
                )}
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5 flex-wrap">
                    <span
                      className="px-1 py-0.5 rounded text-[9.5px] font-semibold uppercase"
                      style={{
                        backgroundColor: "var(--gato-surface)",
                        color: "var(--gato-error)",
                      }}
                    >
                      {err.kind === "network" && err.status
                        ? `HTTP ${err.status}`
                        : err.kind}
                    </span>
                    <span
                      className="break-all"
                      style={{ color: "var(--gato-text)" }}
                    >
                      {err.message}
                    </span>
                  </div>
                  {(err.url || err.source) && (
                    <div
                      className="text-[10px] truncate mt-0.5"
                      style={{ color: "var(--gato-dimmed)" }}
                    >
                      {err.url || err.source}
                    </div>
                  )}
                </div>
              </div>
            ))
          )}
        </div>
      </div>
    );
  },
);
