import { useEffect } from "react";
import { useServerDown, OFFLINE_TITLE } from "../../lib/connectionState";

interface LaunchData {
  path: string;
  tool: string;
  scratch: boolean;
  [key: string]: unknown;
}

interface Props {
  data: LaunchData;
  isSubmitting: boolean;
  error: string | null;
  onSubmit: () => void;
  /** Optional mobile thumb-zone cancel action shown beside Launch on < md. */
  onCancel?: () => void;
  /** CityHall name-only mode: the project path is derived server-side, so the
   *  launch gate does not require a client-selected path. See #7. */
  nameOnly?: boolean;
}

const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.userAgent);

/** Always-visible launch affordance for the single-screen wizard (#2210).
 *  Owns the Launch button, the submit gate, the Cmd/Ctrl+Enter shortcut,
 *  and the error / offline banners that previously lived in ReviewStep. */
export function LaunchFooter({ data, isSubmitting, error, onSubmit, onCancel, nameOnly = false }: Props) {
  const offline = useServerDown();
  // Scratch sessions intentionally carry no path until the server
  // provisions one on submit; treat that as satisfying the "need a
  // project" gate so the user can launch. CityHall name-only sessions are
  // the same: the server derives the project set, so only the tool is needed.
  const canSubmit = !isSubmitting && !offline && (nameOnly || data.scratch || !!data.path) && !!data.tool;

  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && canSubmit) {
        e.preventDefault();
        onSubmit();
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [canSubmit, onSubmit]);

  return (
    <div>
      {error && <div className="text-sm text-status-error bg-status-error/10 rounded-lg p-3 mb-4">{error}</div>}
      {offline && (
        <div className="text-sm text-status-error bg-status-error/10 rounded-lg p-3 mb-4">{OFFLINE_TITLE}</div>
      )}
      <div className="flex items-center gap-2">
        {onCancel && (
          <button
            type="button"
            onClick={onCancel}
            data-testid="session-wizard-cancel"
            className="md:hidden min-h-[48px] shrink-0 rounded-xl border border-surface-700 bg-surface-900 px-4 text-sm font-medium text-text-secondary active:bg-surface-800 active:scale-[0.98] transition-transform cursor-pointer touch-manipulation"
          >
            Cancel
          </button>
        )}
        <button
          onClick={onSubmit}
          disabled={!canSubmit}
          className={`flex-1 min-h-[48px] md:min-h-0 py-3 rounded-xl md:rounded-lg font-semibold text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand-600 touch-manipulation ${
            !canSubmit
              ? "bg-brand-600/50 text-surface-900/50 cursor-not-allowed"
              : "bg-brand-600 hover:bg-brand-700 active:bg-brand-800 text-surface-900 cursor-pointer"
          }`}
        >
          {isSubmitting ? (
            <span className="flex items-center justify-center gap-2">
              <svg className="animate-spin h-4 w-4" viewBox="0 0 24 24">
                <circle
                  className="opacity-25"
                  cx="12"
                  cy="12"
                  r="10"
                  stroke="currentColor"
                  strokeWidth="4"
                  fill="none"
                />
                <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4z" />
              </svg>
              Creating session...
            </span>
          ) : (
            <span>
              Launch session <span className="hidden md:inline opacity-60">({isMac ? "⌘" : "Ctrl"}+Enter)</span>
            </span>
          )}
        </button>
      </div>
    </div>
  );
}
