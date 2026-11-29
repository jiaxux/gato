import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { AtSign, FileCode2, RefreshCw, Search } from "lucide-react";
import { gatoIpc } from "../../lib/ipc";
import type { QuickFileOpenModalProps } from "../../lib/uiTypes";

interface ScoredFile {
  path: string;
  fileName: string;
  dirName: string;
  score: number;
}

function scoreFilePath(query: string, filePath: string): ScoredFile | null {
  const slashIdx = filePath.lastIndexOf("/");
  const fileName = slashIdx >= 0 ? filePath.slice(slashIdx + 1) : filePath;
  const dirName = slashIdx >= 0 ? filePath.slice(0, slashIdx) : "";
  const q = query.trim().toLowerCase();
  if (!q) {
    return { path: filePath, fileName, dirName, score: 1 };
  }

  const lowerName = fileName.toLowerCase();
  const lowerPath = filePath.toLowerCase();

  if (lowerName === q) {
    return { path: filePath, fileName, dirName, score: 1200 };
  }
  if (lowerName.startsWith(q)) {
    return {
      path: filePath,
      fileName,
      dirName,
      score: 900 - (lowerName.length - q.length),
    };
  }
  const nameContains = lowerName.indexOf(q);
  if (nameContains >= 0) {
    return { path: filePath, fileName, dirName, score: 650 - nameContains * 2 };
  }
  const pathContains = lowerPath.indexOf(q);
  if (pathContains >= 0) {
    return { path: filePath, fileName, dirName, score: 420 - pathContains };
  }

  // Subsequence fuzzy match across full path with bonus for filename hits.
  let qi = 0;
  let score = 0;
  let consecutive = 0;
  for (let i = 0; i < lowerPath.length && qi < q.length; i += 1) {
    if (lowerPath[i] === q[qi]) {
      consecutive += 1;
      const inName = i > slashIdx;
      const boundary = i === 0 || /[/._-]/.test(lowerPath[i - 1] ?? "");
      score += 10 + consecutive * 5 + (inName ? 14 : 0) + (boundary ? 12 : 0);
      qi += 1;
    } else {
      consecutive = 0;
    }
  }

  if (qi !== q.length) return null;
  return { path: filePath, fileName, dirName, score: score - filePath.length * 0.1 };
}

function highlightMatch(text: string, query: string): ReactNode {
  const q = query.trim().toLowerCase();
  if (!q) return text;
  const lower = text.toLowerCase();
  const idx = lower.indexOf(q);
  if (idx >= 0) {
    return (
      <>
        {text.slice(0, idx)}
        <span className="font-semibold text-[var(--gato-accent)]">
          {text.slice(idx, idx + q.length)}
        </span>
        {text.slice(idx + q.length)}
      </>
    );
  }
  return text;
}

export function QuickFileOpenModal(props: QuickFileOpenModalProps) {
  if (!props.open) return null;
  return <QuickFileOpenModalInner {...props} />;
}

function QuickFileOpenModalInner({
  session,
  onClose,
  onSelectFile,
  onMentionInAgent,
}: QuickFileOpenModalProps) {
  const [files, setFiles] = useState<string[]>([]);
  const [truncated, setTruncated] = useState(false);
  const [loading, setLoading] = useState(Boolean(session));
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);

  const inputRef = useRef<HTMLInputElement>(null);
  const rowRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const mountedRef = useRef(true);
  const filesReqSeqRef = useRef(0);

  const sessionId = session?.id ?? null;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      filesReqSeqRef.current += 1;
    };
  }, []);

  const loadFiles = useCallback(async () => {
    const reqSeq = ++filesReqSeqRef.current;
    if (!sessionId) {
      setLoading(false);
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const resp = await gatoIpc.listSessionFiles(sessionId);
      if (!mountedRef.current || reqSeq !== filesReqSeqRef.current) return;
      setFiles(resp.files);
      setTruncated(resp.truncated);
    } catch (err) {
      if (!mountedRef.current || reqSeq !== filesReqSeqRef.current) return;
      setError(
        err instanceof Error ? err.message : "Failed to list workspace files",
      );
    } finally {
      if (mountedRef.current && reqSeq === filesReqSeqRef.current) {
        setLoading(false);
      }
    }
  }, [sessionId]);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    void loadFiles();
  }, [loadFiles]);

  const results = useMemo(() => {
    const q = query.trim();
    if (!q) {
      const slice = files.slice(0, 120);
      return slice.map((filePath) => {
        const slashIdx = filePath.lastIndexOf("/");
        return {
          path: filePath,
          fileName: slashIdx >= 0 ? filePath.slice(slashIdx + 1) : filePath,
          dirName: slashIdx >= 0 ? filePath.slice(0, slashIdx) : "",
          score: 1,
        };
      });
    }
    const scored: ScoredFile[] = [];
    for (const filePath of files) {
      const hit = scoreFilePath(q, filePath);
      if (hit) scored.push(hit);
    }
    scored.sort((a, b) => b.score - a.score);
    return scored.slice(0, 120);
  }, [files, query]);

  const clampedIndex =
    results.length > 0 ? Math.min(activeIndex, results.length - 1) : 0;

  useEffect(() => {
    const active = results[clampedIndex];
    if (!active) return;
    const el = rowRefs.current.get(active.path);
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ block: "nearest" });
    }
  }, [clampedIndex, results]);

  const openSelected = (filePath: string) => {
    onSelectFile(filePath);
    onClose();
  };

  const mentionSelected = (filePath: string) => {
    onMentionInAgent(filePath);
    onClose();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    const ctrlOnly =
      event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
    const lowerKey = event.key.toLowerCase();
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (
      event.key === "ArrowDown" ||
      (ctrlOnly && (lowerKey === "j" || lowerKey === "n"))
    ) {
      event.preventDefault();
      if (results.length > 0) setActiveIndex((i) => (i + 1) % results.length);
      return;
    }
    if (
      event.key === "ArrowUp" ||
      (ctrlOnly && (lowerKey === "k" || lowerKey === "p"))
    ) {
      event.preventDefault();
      if (results.length > 0) {
        setActiveIndex((i) => (i - 1 + results.length) % results.length);
      }
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const target = results[clampedIndex];
      if (!target) return;
      if (event.altKey) {
        mentionSelected(target.path);
      } else {
        openSelected(target.path);
      }
    }
  };

  return (
    <div
      className="fixed inset-0 z-[100] flex items-start justify-center bg-[var(--glass-backdrop)] px-4 pt-[12vh]"
      onMouseDown={onClose}
      data-testid="quick-file-open-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Quick open file"
        onKeyDown={onKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[66vh] w-[600px] max-w-[94vw] flex-col overflow-hidden rounded-2xl"
      >
        {/* Search header */}
        <div className="flex shrink-0 items-center gap-2.5 border-b border-[var(--glass-edge)] px-4 py-3">
          <Search className="h-4 w-4 shrink-0 text-[var(--gato-fresh-idle)]" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            disabled={!session}
            placeholder={
              session
                ? `Quick open in ${session.title}…`
                : "Select a session first…"
            }
            aria-label="Search workspace files"
            className="min-w-0 flex-1 bg-transparent font-mono text-sm text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
          />
          {session && (
            <button
              type="button"
              onClick={() => void loadFiles()}
              disabled={loading}
              title="Refresh file list"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
            </button>
          )}
        </div>

        {/* File list */}
        <div className="min-h-0 flex-1 overflow-y-auto p-1.5">
          {!session ? (
            <div className="py-12 text-center text-xs text-[var(--gato-dimmed)]">
              Select an active session to browse its workspace files.
            </div>
          ) : loading && files.length === 0 ? (
            <div className="py-12 text-center font-mono text-xs text-[var(--gato-dimmed)]">
              Indexing workspace files…
            </div>
          ) : error ? (
            <div
              role="alert"
              className="m-2 flex items-center justify-between gap-2 rounded-xl border border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-3 py-2.5 text-xs text-[var(--gato-error)]"
            >
              <span className="min-w-0 truncate">{error}</span>
              <button
                type="button"
                onClick={() => void loadFiles()}
                className="shrink-0 rounded-lg px-2 py-1 font-mono text-[11px] hover:bg-[rgb(var(--gato-error-rgb)/0.18)] cursor-pointer"
              >
                Retry
              </button>
            </div>
          ) : results.length === 0 ? (
            <div className="py-12 text-center text-xs text-[var(--gato-hint)]">
              {files.length === 0
                ? "No files found in this workspace."
                : "No files match your filter."}
            </div>
          ) : (
            <div role="listbox" aria-label="Workspace files" className="space-y-0.5">
              {results.map((item, idx) => {
                const selected = idx === clampedIndex;
                return (
                  <div
                    key={item.path}
                    ref={(node) => {
                      if (node) rowRefs.current.set(item.path, node);
                      else rowRefs.current.delete(item.path);
                    }}
                    role="option"
                    aria-selected={selected}
                    onMouseEnter={() => setActiveIndex(idx)}
                    onClick={() => openSelected(item.path)}
                    className={`group flex w-full items-center gap-2.5 rounded-[10px] px-3 py-1.5 text-left transition-colors cursor-pointer ${
                      selected
                        ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                        : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)]"
                    }`}
                  >
                    <FileCode2 className="h-3.5 w-3.5 shrink-0 text-[var(--gato-fresh-idle)]" />
                    <div className="flex min-w-0 flex-1 items-baseline gap-2">
                      <span className="shrink-0 font-mono text-xs font-medium text-[var(--gato-text)]">
                        {highlightMatch(item.fileName, query)}
                      </span>
                      {item.dirName && (
                        <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-[var(--gato-hint)]">
                          {item.dirName}
                        </span>
                      )}
                    </div>
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        mentionSelected(item.path);
                      }}
                      title={`Insert @${item.path} into active agent (⌥↵)`}
                      aria-label={`Insert @${item.path} into agent`}
                      className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.65)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] opacity-80 transition-opacity hover:border-[var(--gato-accent)] hover:text-[var(--gato-accent)] group-hover:opacity-100 cursor-pointer"
                    >
                      <AtSign className="h-2.5 w-2.5" />
                      <span>mention</span>
                    </button>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {/* Footer */}
        <footer className="flex shrink-0 items-center justify-between border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-4 py-2 font-mono text-[10px] text-[var(--gato-hint)]">
          <span className="inline-flex items-center gap-1.5">
            <kbd className="gato-kbd">↵</kbd>
            <span>preview in split</span>
            <span className="opacity-50">·</span>
            <kbd className="gato-kbd">⌥↵</kbd>
            <span>insert @path</span>
            <span className="opacity-50">·</span>
            <kbd className="gato-kbd">Esc</kbd>
          </span>
          <span>
            {results.length}
            {truncated ? "+" : ""} / {files.length} files
          </span>
        </footer>
      </div>
    </div>
  );
}

export default QuickFileOpenModal;
