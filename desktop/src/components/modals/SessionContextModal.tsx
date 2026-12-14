import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  FolderOpen,
  GitBranch,
  Info,
  RefreshCw,
  Search,
  Server,
  Terminal,
  X,
} from "lucide-react";
import { gatoIpc, type SessionOutputResponse } from "../../lib/ipc";
import { getToolIconPath, type SessionContextModalProps } from "../../lib/uiTypes";

const LINE_COUNTS = [100, 200, 500] as const;

const META_DATE_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

function formatMetaTime(iso: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return META_DATE_FMT.format(d);
}

export function SessionContextModal({
  open,
  session,
  onClose,
  onOpenExternal,
  onNotify,
}: SessionContextModalProps) {
  if (!open || !session) return null;
  return (
    <SessionContextModalInner
      session={session}
      onClose={onClose}
      onOpenExternal={onOpenExternal}
      onNotify={onNotify}
    />
  );
}

function SessionContextModalInner({
  session,
  onClose,
  onOpenExternal,
  onNotify,
}: Omit<SessionContextModalProps, "open" | "session"> & {
  session: NonNullable<SessionContextModalProps["session"]>;
}) {
  const [lineCount, setLineCount] = useState<(typeof LINE_COUNTS)[number]>(200);
  const [output, setOutput] = useState<SessionOutputResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const outputEndRef = useRef<HTMLPreElement>(null);
  const mountedRef = useRef(true);
  const outputReqSeqRef = useRef(0);
  const copiedTimerRef = useRef<number | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      outputReqSeqRef.current += 1;
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = null;
      }
    };
  }, []);

  const loadOutput = useCallback(async () => {
    const reqSeq = ++outputReqSeqRef.current;
    setLoading(true);
    setError(null);
    try {
      const res = await gatoIpc.getSessionOutput(session.id, lineCount, "text");
      if (!mountedRef.current || reqSeq !== outputReqSeqRef.current) return;
      setOutput(res);
      window.requestAnimationFrame(() => {
        if (!mountedRef.current || reqSeq !== outputReqSeqRef.current) return;
        const pre = outputEndRef.current;
        if (pre) pre.scrollTop = pre.scrollHeight;
      });
    } catch (err) {
      if (!mountedRef.current || reqSeq !== outputReqSeqRef.current) return;
      setError(
        err instanceof Error ? err.message : "Failed to fetch session output",
      );
    } finally {
      if (mountedRef.current && reqSeq === outputReqSeqRef.current) {
        setLoading(false);
      }
    }
  }, [session.id, lineCount]);

  useEffect(() => {
    dialogRef.current?.focus();
  }, []);

  useEffect(() => {
    void loadOutput();
  }, [loadOutput]);

  const copyText = async (key: string, value: string, label: string) => {
    try {
      await navigator.clipboard.writeText(value);
      if (!mountedRef.current) return;
      setCopiedKey(key);
      onNotify(`Copied ${label}`, "success");
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
      }
      copiedTimerRef.current = window.setTimeout(() => {
        copiedTimerRef.current = null;
        if (mountedRef.current) {
          setCopiedKey((cur) => (cur === key ? null : cur));
        }
      }, 1500);
    } catch {
      onNotify(`Could not copy ${label}`, "error");
    }
  };

  const filteredLines = useMemo(() => {
    const raw = output?.content ?? "";
    if (!raw) return [];
    const lines = raw.split("\n");
    const q = filter.trim().toLowerCase();
    if (!q) return lines;
    return lines.filter((line) => line.toLowerCase().includes(q));
  }, [output?.content, filter]);

  const iconPath = getToolIconPath(session.tool);
  const copyablePath = session.ssh_host
    ? `${session.ssh_host}:${session.project_path || "~"}`
    : session.project_path;
  const isNotRunningError = Boolean(
    error &&
      /session_not_running|session is not running|not running|409\b|no active tmux|can't find session/i.test(
        error,
      ),
  );

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={onClose}
      data-testid="session-context-backdrop"
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="session-context-title"
        tabIndex={-1}
        onKeyDown={onKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[86vh] w-[780px] max-w-[95vw] flex-col overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] px-4 py-3">
          <div className="flex min-w-0 items-center gap-2.5">
            {iconPath ? (
              <img
                src={iconPath}
                alt=""
                className="h-6 w-6 shrink-0 rounded-lg object-contain"
              />
            ) : (
              <div className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-[rgb(var(--gato-accent-rgb)/0.2)] font-mono text-xs font-semibold text-[var(--gato-accent)]">
                {session.tool.slice(0, 1).toUpperCase()}
              </div>
            )}
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <h2
                  id="session-context-title"
                  className="truncate text-sm font-semibold text-[var(--gato-text)]"
                >
                  Session Info &amp; Output
                </h2>
                <span className="truncate font-mono text-xs font-medium text-[var(--gato-dimmed)]">
                  · {session.title}
                </span>
                <span className="liquid-glass-pill rounded-full px-2 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
                  {session.status}
                </span>
                {session.yolo_mode && (
                  <span className="rounded-full bg-[rgb(var(--gato-waiting-rgb)/0.18)] px-2 py-0.5 font-mono text-[10px] font-medium text-[var(--gato-waiting)]">
                    YOLO
                  </span>
                )}
                {session.scratch && (
                  <span className="rounded-full bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                    scratch
                  </span>
                )}
                {session.is_sandboxed && (
                  <span className="rounded-full bg-[rgb(var(--gato-running-rgb)/0.16)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-sandbox)]">
                    sandbox
                  </span>
                )}
              </div>
              <p className="truncate font-mono text-[11px] text-[var(--gato-hint)]">
                Session Details &amp; Terminal Output · ID: {session.id} ·{" "}
                {session.tool} · {session.view}
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => void copyText("id", session.id, "session ID")}
              className="liquid-glass-pill inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 font-mono text-[11px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              {copiedKey === "id" ? (
                <Check className="h-3 w-3 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3 w-3" />
              )}
              <span>ID</span>
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              className="liquid-glass-pill flex h-8 w-8 items-center justify-center rounded-xl text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </header>

        {/* Metadata panel */}
        <section className="shrink-0 space-y-2.5 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-4 py-3 text-xs">
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {/* Path or SSH host */}
            <div className="flex items-center gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 py-2">
              {session.ssh_host ? (
                <Server className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
              ) : (
                <FolderOpen className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
              )}
              <div className="min-w-0 flex-1">
                <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                  {session.ssh_host ? "Remote SSH" : "Workspace path"}
                </div>
                <div
                  className="truncate font-mono text-xs text-[var(--gato-text)]"
                  title={
                    session.ssh_host
                      ? `${session.ssh_host}:${session.project_path}`
                      : session.project_path
                  }
                >
                  {session.ssh_host
                    ? `ssh:${session.ssh_host} (${session.project_path || "~"})${session.ssh_remote_tmux ? " · tmux" : ""}`
                    : session.project_path}
                </div>
              </div>
              <button
                type="button"
                onClick={() =>
                  void copyText(
                    "path",
                    copyablePath,
                    session.ssh_host ? "remote workspace path" : "workspace path",
                  )
                }
                title="Copy path"
                className="rounded-lg p-1 text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                {copiedKey === "path" ? (
                  <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
                ) : (
                  <Copy className="h-3.5 w-3.5" />
                )}
              </button>
            </div>

            {/* Git / Profile / Group */}
            <div className="flex items-center gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 py-2">
              <GitBranch className="h-3.5 w-3.5 shrink-0 text-[var(--gato-branch)]" />
              <div className="min-w-0 flex-1">
                <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                  Branch · Profile · Group
                </div>
                <div className="truncate font-mono text-xs text-[var(--gato-text)]">
                  <span className="text-[var(--gato-branch)]">
                    {session.branch || "—"}
                  </span>
                  {session.base_branch && (
                    <span className="text-[var(--gato-hint)]">
                      {" "}
                      (base {session.base_branch})
                    </span>
                  )}
                  <span className="mx-1.5 text-[var(--gato-hint)]">·</span>
                  <span>{session.profile || "default"}</span>
                  {session.group_path && (
                    <>
                      <span className="mx-1.5 text-[var(--gato-hint)]">·</span>
                      <span className="text-[var(--gato-group)]">
                        {session.group_path}
                      </span>
                    </>
                  )}
                </div>
              </div>
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-3 font-mono text-[11px] text-[var(--gato-dimmed)]">
              <span className="inline-flex items-center gap-1">
                <Info className="h-3 w-3 text-[var(--gato-hint)]" />
                Created {formatMetaTime(session.created_at)}
              </span>
              <span>Accessed {formatMetaTime(session.last_accessed_at)}</span>
              {session.has_managed_worktree && (
                <span className="text-[var(--gato-branch)]">Managed worktree</span>
              )}
            </div>

            {!session.ssh_host &&
              !session.remote_machine_host &&
              session.project_path && (
                <div className="flex flex-wrap items-center gap-1">
                  {(
                    [
                      ["cursor", "Cursor"],
                      ["vscode", "VS Code"],
                      ["zed", "Zed"],
                      ["finder", "Finder"],
                      ["terminal", "Terminal"],
                    ] as const
                  ).map(([target, label]) => (
                    <button
                      key={target}
                      type="button"
                      onClick={() => onOpenExternal(session.project_path, target)}
                      className="liquid-glass-pill rounded-lg px-2 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      {label}
                    </button>
                  ))}
                </div>
              )}
          </div>

          {session.last_error && (
            <div className="flex items-start gap-2 rounded-xl border border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-3 py-2 text-xs text-[var(--gato-error)]">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="break-words">{session.last_error}</span>
            </div>
          )}

          {session.warnings.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {session.warnings.map((w, i) => (
                <span
                  key={i}
                  className="rounded-lg border border-[rgb(var(--gato-waiting-rgb)/0.35)] bg-[rgb(var(--gato-waiting-rgb)/0.12)] px-2 py-0.5 font-mono text-[11px] text-[var(--gato-waiting)]"
                >
                  {w}
                </span>
              ))}
            </div>
          )}
        </section>

        {/* Output toolbar */}
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--glass-edge)] px-4 py-2">
          <div className="flex items-center gap-2">
            <Terminal className="h-3.5 w-3.5 text-[var(--gato-terminal-active)]" />
            <span className="font-mono text-xs font-medium text-[var(--gato-text)]">
              Recent output
            </span>
            <div className="inline-flex rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-bg)] p-0.5 font-mono text-[10px]">
              {LINE_COUNTS.map((n) => (
                <button
                  key={n}
                  type="button"
                  onClick={() => setLineCount(n)}
                  className={`rounded-md px-2 py-0.5 transition-colors cursor-pointer ${
                    lineCount === n
                      ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-accent)]"
                      : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  {n}L
                </button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-2">
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-[var(--gato-hint)]" />
              <input
                type="text"
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                placeholder="Filter lines…"
                aria-label="Filter session output"
                className="w-40 rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-bg)] py-1 pl-7 pr-2 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
              />
            </div>
            <button
              type="button"
              onClick={() => void loadOutput()}
              disabled={loading}
              title="Refresh output"
              className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2.5 py-1 font-mono text-[11px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            >
              <RefreshCw className={`h-3 w-3 ${loading ? "animate-spin" : ""}`} />
              <span>Refresh</span>
            </button>
            <button
              type="button"
              onClick={() =>
                void copyText(
                  "output",
                  filteredLines.join("\n"),
                  "session output",
                )
              }
              disabled={!output?.content}
              className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2.5 py-1 font-mono text-[11px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-40"
            >
              {copiedKey === "output" ? (
                <Check className="h-3 w-3 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3 w-3" />
              )}
              <span>Copy</span>
            </button>
          </div>
        </div>

        {/* Captured terminal scrollback */}
        <div className="min-h-0 flex-1 overflow-hidden bg-[var(--gato-bg)]">
          {loading && !output ? (
            <div className="flex h-52 items-center justify-center font-mono text-xs text-[var(--gato-dimmed)]">
              Capturing terminal output…
            </div>
          ) : isNotRunningError ? (
            <div
              data-testid="session-output-stopped-empty"
              className="flex h-48 flex-col items-center justify-center gap-1.5 px-6 text-center font-mono text-xs text-[var(--gato-dimmed)]"
            >
              <Terminal className="h-4 w-4 text-[var(--gato-hint)] opacity-70" />
              <span>
                Session is stopped — start it to capture live terminal output.
              </span>
            </div>
          ) : error ? (
            <div className="p-4 text-xs text-[var(--gato-error)]">{error}</div>
          ) : filteredLines.length === 0 ? (
            <div className="flex h-48 items-center justify-center font-mono text-xs text-[var(--gato-hint)]">
              {filter.trim()
                ? "No output lines match that filter."
                : "No captured output yet."}
            </div>
          ) : (
            <pre
              ref={outputEndRef}
              className="h-full max-h-[44vh] overflow-auto px-4 py-3 font-mono text-[11.5px] leading-relaxed text-[var(--gato-text)] whitespace-pre-wrap break-words"
            >
              {filteredLines.join("\n")}
            </pre>
          )}
        </div>
      </div>
    </div>
  );
}

export default SessionContextModal;
