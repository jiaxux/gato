import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import { GitBranch, Pencil, X } from "lucide-react";
import type { RenameSessionModalProps } from "../../lib/uiTypes";

function sanitizeBranchPreview(title: string): string {
  return title
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9/_-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "");
}

export function RenameSessionModal({
  open,
  session,
  onClose,
  onRename,
}: RenameSessionModalProps) {
  if (!open || !session) return null;
  return (
    <RenameSessionModalInner
      session={session}
      onClose={onClose}
      onRename={onRename}
    />
  );
}

function RenameSessionModalInner({
  session,
  onClose,
  onRename,
}: Omit<RenameSessionModalProps, "open" | "session"> & {
  session: NonNullable<RenameSessionModalProps["session"]>;
}) {
  const [title, setTitle] = useState(session.title);
  const [renameBranch, setRenameBranch] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const canRenameBranch = Boolean(session.branch && !session.ssh_host);
  const branchPreview = useMemo(() => sanitizeBranchPreview(title), [title]);

  useEffect(() => {
    const el = inputRef.current;
    if (el) {
      el.focus();
      el.select();
    }
  }, []);

  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (saving) return;
    const trimmed = title.trim();
    if (!trimmed) {
      setError("Session title cannot be empty.");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await onRename(session.id, trimmed, canRenameBranch && renameBranch);
      onClose();
    } catch (err) {
      setSaving(false);
      setError(err instanceof Error ? err.message : "Failed to rename session");
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (!saving) onClose();
    }
  };

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] px-4"
      onMouseDown={() => !saving && onClose()}
      data-testid="rename-session-backdrop"
    >
      <form
        role="dialog"
        aria-modal="true"
        aria-labelledby="rename-session-title"
        onSubmit={(e) => void handleSubmit(e)}
        onKeyDown={onKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu w-[420px] max-w-[92vw] overflow-hidden rounded-2xl"
      >
        <header className="flex items-center justify-between gap-2 border-b border-[var(--glass-edge)] px-4 py-3">
          <div className="flex items-center gap-2">
            <Pencil className="h-4 w-4 text-[var(--gato-accent)]" />
            <h2
              id="rename-session-title"
              className="font-mono text-sm font-semibold text-[var(--gato-text)]"
            >
              Rename session
            </h2>
          </div>
          <button
            type="button"
            onClick={() => !saving && onClose()}
            disabled={saving}
            aria-label="Close"
            className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        <div className="space-y-3.5 px-4 py-4">
          <div>
            <label
              htmlFor="rename-session-input"
              className="mb-1.5 block font-mono text-[11px] uppercase tracking-wider text-[var(--gato-dimmed)]"
            >
              Session title
            </label>
            <input
              id="rename-session-input"
              ref={inputRef}
              type="text"
              value={title}
              onChange={(e) => {
                setTitle(e.target.value);
                if (error) setError(null);
              }}
              disabled={saving}
              placeholder="Enter new session title"
              className="w-full rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.75)] px-3 py-2 text-sm text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none transition-colors focus:border-[var(--gato-accent)] disabled:opacity-60"
            />
          </div>

          {canRenameBranch && (
            <label className="flex cursor-pointer items-start gap-2.5 rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.45)] p-3">
              <input
                type="checkbox"
                checked={renameBranch}
                onChange={(e) => setRenameBranch(e.target.checked)}
                disabled={saving}
                className="mt-0.5 h-4 w-4 rounded accent-[var(--gato-accent)] cursor-pointer"
              />
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 text-xs font-medium text-[var(--gato-text)]">
                  <GitBranch className="h-3.5 w-3.5 text-[var(--gato-branch)]" />
                  <span>Also rename git branch</span>
                </div>
                <p className="mt-1 truncate font-mono text-[11px] text-[var(--gato-dimmed)]">
                  <span>{session.branch}</span>
                  {renameBranch && branchPreview && (
                    <>
                      <span className="mx-1.5 text-[var(--gato-hint)]">→</span>
                      <span className="text-[var(--gato-branch)]">
                        {branchPreview}
                      </span>
                    </>
                  )}
                </p>
              </div>
            </label>
          )}

          {error && (
            <p
              role="alert"
              className="rounded-xl border border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-3 py-2 text-xs text-[var(--gato-error)]"
            >
              {error}
            </p>
          )}
        </div>

        <footer className="flex items-center justify-end gap-2 border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.4)] px-4 py-2.5">
          <button
            type="button"
            onClick={() => !saving && onClose()}
            disabled={saving}
            className="liquid-glass-pill rounded-xl px-3 py-1.5 text-xs text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={saving || !title.trim()}
            className="rounded-xl bg-[var(--gato-accent)] px-4 py-1.5 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-all hover:brightness-110 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
          >
            {saving ? "Renaming…" : "Save name"}
          </button>
        </footer>
      </form>
    </div>
  );
}

export default RenameSessionModal;
