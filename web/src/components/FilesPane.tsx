import { lazy, Suspense, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { detectMediaKind, isMediaPath, type MediaKind } from "../lib/media";
import { useFilesIndex } from "./acp/useFilesIndex";
import { InlineMediaFileViewer } from "./InlineMediaAttachments";

const FileContentViewer = lazy(() =>
  import("./diff/FileContentViewer").then((m) => ({ default: m.FileContentViewer })),
);
const WebMediaPreviewModal = lazy(() =>
  import("./WebMediaPreviewModal").then((m) => ({ default: m.WebMediaPreviewModal })),
);

function rowMediaBadge(kind: MediaKind): { label: string; className: string } {
  switch (kind) {
    case "image":
      return { label: "IMG", className: "bg-emerald-500/15 text-emerald-300 border-emerald-500/30" };
    case "pdf":
      return { label: "PDF", className: "bg-amber-500/15 text-amber-300 border-amber-500/30" };
    case "video":
      return { label: "VID", className: "bg-sky-500/15 text-sky-300 border-sky-500/30" };
  }
}

interface Props {
  sessionId: string | null;
}

/**
 * Browse the files under a session's project_path and view them (#3088).
 * Backed by `GET /api/sessions/:id/acp/files` (git-agnostic, so non-git scratch
 * sessions list their files too); selecting a media file opens it inline in
 * {@link InlineMediaFileViewer} (with 1-tap fullscreen lightbox), while other
 * files open in {@link FileContentViewer}.
 */
export function FilesPane({ sessionId }: Props) {
  const { files, loading, error, reload } = useFilesIndex(sessionId ?? "");
  const [filter, setFilter] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [fullscreenMediaPath, setFullscreenMediaPath] = useState<string | null>(null);
  // Row nodes by path, so closing the viewer can return focus to the row the
  // user opened instead of dumping them at the top of the pane.
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());

  const shown = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const list = q ? files.filter((f) => f.toLowerCase().includes(q)) : files;
    return list.slice(0, 500);
  }, [files, filter]);

  // The list is unmounted while the viewer is open, so flush the state change
  // first: the row has to exist again before it can take focus.
  const handleBack = (path: string) => {
    setFullscreenMediaPath(null);
    flushSync(() => setSelected(null));
    rowRefs.current.get(path)?.focus();
  };

  if (!sessionId) {
    return (
      <div className="flex-1 flex items-center justify-center bg-surface-900 text-text-dim">
        <span className="text-sm">No active session</span>
      </div>
    );
  }

  if (selected) {
    if (isMediaPath(selected)) {
      return (
        <>
          <InlineMediaFileViewer
            sessionId={sessionId}
            filePath={selected}
            onBack={() => handleBack(selected)}
            onOpenFullscreen={() => setFullscreenMediaPath(selected)}
          />
          {fullscreenMediaPath && (
            <Suspense fallback={null}>
              <WebMediaPreviewModal
                sessionId={sessionId}
                mediaPath={fullscreenMediaPath}
                onClose={() => setFullscreenMediaPath(null)}
              />
            </Suspense>
          )}
        </>
      );
    }
    return (
      <Suspense fallback={null}>
        <FileContentViewer sessionId={sessionId} filePath={selected} onBack={() => handleBack(selected)} />
      </Suspense>
    );
  }

  return (
    <div className="flex-1 flex flex-col bg-surface-900 overflow-hidden">
      <div className="px-3 py-2 border-b border-surface-700/20 shrink-0">
        <input
          type="text"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Filter files..."
          aria-label="Filter files"
          className="w-full bg-surface-950 border border-surface-700/40 rounded px-2 py-1 text-[12px] font-mono text-text-primary placeholder:text-text-dim focus:outline-none focus:border-brand-600"
        />
      </div>
      <div className="flex-1 min-h-0 overflow-auto">
        {loading ? (
          <div className="p-3 text-sm text-text-dim">Loading files...</div>
        ) : error ? (
          // A failed fetch must not read as "this session has no files".
          <div className="p-3 flex flex-col items-start gap-2">
            <span className="text-sm text-status-error">Could not load the file list</span>
            <button
              type="button"
              onClick={reload}
              className="px-2 py-0.5 text-[11px] font-mono rounded border border-surface-700/40 text-text-dim hover:text-text-secondary cursor-pointer transition-colors"
            >
              Retry
            </button>
          </div>
        ) : shown.length === 0 ? (
          <div className="p-3 text-sm text-text-dim">
            {files.length === 0 ? "No files in this session" : "No matching files"}
          </div>
        ) : (
          shown.map((f) => {
            const mediaKind = detectMediaKind(f);
            const badge = mediaKind ? rowMediaBadge(mediaKind) : null;
            return (
              <button
                key={f}
                type="button"
                ref={(el) => {
                  if (el) rowRefs.current.set(f, el);
                  else rowRefs.current.delete(f);
                }}
                onClick={() => setSelected(f)}
                className="w-full text-left px-3 py-1 font-mono text-[12px] text-text-secondary hover:bg-surface-800 hover:text-text-primary flex items-center gap-2 cursor-pointer"
                title={f}
              >
                <span className="truncate flex-1 min-w-0">{f}</span>
                {badge && (
                  <span
                    aria-hidden="true"
                    data-testid="files-pane-media-badge"
                    className={`shrink-0 rounded border px-1 py-0 text-[9px] font-semibold leading-4 tracking-wide ${badge.className}`}
                  >
                    {badge.label}
                  </span>
                )}
              </button>
            );
          })
        )}
      </div>
    </div>
  );
}
