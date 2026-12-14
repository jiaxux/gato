/**
 * Native Git Write, PR & CI Checks UI controls for DiffReviewPane:
 * - Conflict banner with "Resolve with AI" (`gato:inject-chat-prompt`)
 * - PR & CI Checks bar with "Fix broken checks" (`git_get_failed_check_logs` + `gato:inject-chat-prompt`)
 * - Commit drawer with "Draft commit message with AI", Stage All/Unstage All, Amend
 * - Push / Force-push-with-lease controls
 * - PR Create / Merge popover
 */

import React, { memo, useCallback, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Clock,
  ExternalLink,
  GitCommitHorizontal,
  GitMerge,
  GitPullRequest,
  Sparkles,
  Upload,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import { gatoIpc, type DiffFileSummary, type GatoSession } from "../../lib/ipc";
import {
  diffPreviewIpc,
  dispatchInjectChatPrompt,
  type GitPrChecksResponse,
  type PrCheckItem,
  type PrMergeMethod,
} from "../../lib/ipcDiffPreview";
import type { NotifyFn } from "../../lib/uiTypes";

const FAILED_CONCLUSIONS = new Set([
  "failure",
  "failed",
  "timed_out",
  "cancelled",
  "action_required",
  "startup_failure",
  "stale",
]);

const PASSED_CONCLUSIONS = new Set(["success", "passed", "neutral", "skipped"]);

export function isPrCheckFailed(check: PrCheckItem): boolean {
  const c = (check.conclusion ?? "").toLowerCase();
  const s = (check.status ?? "").toLowerCase();
  return FAILED_CONCLUSIONS.has(c) || FAILED_CONCLUSIONS.has(s);
}

export function isPrCheckPassed(check: PrCheckItem): boolean {
  const c = (check.conclusion ?? "").toLowerCase();
  const s = (check.status ?? "").toLowerCase();
  return PASSED_CONCLUSIONS.has(c) || PASSED_CONCLUSIONS.has(s);
}

export interface GitConflictBannerProps {
  session: GatoSession;
  conflicts: string[];
  onNotify: NotifyFn;
  onSentToAgent?: () => void;
}

export const GitConflictBanner: React.FC<GitConflictBannerProps> = memo(
  ({ session, conflicts, onNotify, onSentToAgent }) => {
    if (conflicts.length === 0) return null;

    const handleResolveWithAi = () => {
      const fileList = conflicts.map((f) => `- \`${f}\``).join("\n");
      const prompt = [
        `There are merge conflicts in ${conflicts.length} ${
          conflicts.length === 1 ? "file" : "files"
        }. Please inspect the conflict markers and resolve them cleanly:`,
        fileList,
        "",
        "Preserve intended changes from both sides, remove all conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`), and verify the build/tests afterward.",
      ].join("\n");

      dispatchInjectChatPrompt({
        sessionId: session.id,
        prompt,
        autoSend: true,
      });
      onNotify(
        `Sent ${conflicts.length} conflicted ${
          conflicts.length === 1 ? "file" : "files"
        } to ${session.title} to resolve`,
        "info",
        session.tool,
      );
      onSentToAgent?.();
    };

    return (
      <div
        data-testid="git-conflict-banner"
        className="shrink-0 px-3 py-2 border-b flex flex-wrap items-center justify-between gap-2 text-xs"
        style={{
          backgroundColor: "var(--gato-surface)",
          borderColor: "var(--gato-error)",
        }}
      >
        <div className="flex items-center gap-2 min-w-0">
          <AlertTriangle
            className="w-4 h-4 shrink-0"
            style={{ color: "var(--gato-error)" }}
          />
          <div className="min-w-0">
            <span className="font-semibold" style={{ color: "var(--gato-error)" }}>
              Merge conflicts ({conflicts.length}):
            </span>{" "}
            <span
              className="font-mono text-[11px] break-all"
              style={{ color: "var(--gato-text)" }}
            >
              {conflicts.slice(0, 4).join(", ")}
              {conflicts.length > 4 ? ` +${conflicts.length - 4} more` : ""}
            </span>
          </div>
        </div>
        <button
          type="button"
          onClick={handleResolveWithAi}
          className="inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-semibold cursor-pointer transition-opacity hover:opacity-90 shrink-0"
          style={{
            backgroundColor: "var(--gato-error)",
            color: "var(--gato-bg)",
          }}
        >
          <Sparkles className="w-3 h-3" />
          <span>Resolve with AI</span>
        </button>
      </div>
    );
  },
);

export interface PrChecksBarProps {
  session: GatoSession;
  prChecks: GitPrChecksResponse | null;
  onNotify: NotifyFn;
  onSentToAgent?: () => void;
}

export const PrChecksBar: React.FC<PrChecksBarProps> = memo(
  ({ session, prChecks, onNotify, onSentToAgent }) => {
    const [expanded, setExpanded] = useState(false);
    const [fixing, setFixing] = useState(false);

    const checks = prChecks?.checks ?? [];
    const hasPrOrChecks = Boolean(prChecks?.pr_number || checks.length > 0);

    const failedChecks = checks.filter(isPrCheckFailed);
    const passedChecks = checks.filter(isPrCheckPassed);
    const pendingChecks = checks.filter(
      (c) => !isPrCheckFailed(c) && !isPrCheckPassed(c),
    );

    const handleFixBrokenChecks = useCallback(async () => {
      if (fixing || failedChecks.length === 0) return;
      setFixing(true);
      try {
        const primaryFailed = failedChecks.find((c) => c.run_id !== undefined) ?? failedChecks[0];
        const logResp = await diffPreviewIpc.gitGetFailedCheckLogs(
          session.id,
          primaryFailed?.run_id,
        );
        const failedNames = failedChecks.map((c) => `- ${c.name}`).join("\n");
        const truncatedLogs =
          logResp.logs.length > 8000
            ? `${logResp.logs.slice(0, 8000)}\n... [truncated]`
            : logResp.logs;

        const prompt = [
          `CI checks are failing${
            prChecks?.pr_number ? ` on PR #${prChecks.pr_number}` : ""
          }. Please diagnose and fix the failures:`,
          failedNames,
          logResp.summary ? `\nSummary: ${logResp.summary}` : "",
          truncatedLogs ? `\n\`\`\`\n${truncatedLogs}\n\`\`\`` : "",
        ]
          .filter(Boolean)
          .join("\n");

        dispatchInjectChatPrompt({
          sessionId: session.id,
          prompt,
          autoSend: true,
        });
        onNotify(
          `Sent failed CI check logs to ${session.title}`,
          "info",
          session.tool,
        );
        onSentToAgent?.();
      } catch (err) {
        onNotify(
          `Failed to load CI logs: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setFixing(false);
      }
    }, [
      fixing,
      failedChecks,
      prChecks?.pr_number,
      session.id,
      session.title,
      session.tool,
      onNotify,
      onSentToAgent,
    ]);

    if (!hasPrOrChecks) return null;

    return (
      <div
        data-testid="pr-checks-bar"
        className="shrink-0 border-b text-xs"
        style={{
          backgroundColor: "var(--gato-surface)",
          borderColor: "var(--gato-border-subtle)",
        }}
      >
        <div className="px-3 py-1.5 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 min-w-0">
            <GitPullRequest
              className="w-3.5 h-3.5 shrink-0"
              style={{ color: "var(--gato-branch)" }}
            />
            {prChecks?.pr_number ? (
              <button
                type="button"
                onClick={() => {
                  if (prChecks.pr_url) {
                    void gatoIpc.openExternal(prChecks.pr_url, "browser");
                  }
                }}
                className="inline-flex items-center gap-1 font-medium truncate cursor-pointer hover:underline"
                style={{ color: "var(--gato-text)" }}
                title={prChecks.pr_url || prChecks.pr_title}
              >
                <span className="font-mono" style={{ color: "var(--gato-accent)" }}>
                  #{prChecks.pr_number}
                </span>
                {prChecks.pr_title && (
                  <span className="truncate max-w-[240px]">{prChecks.pr_title}</span>
                )}
                {prChecks.pr_url && (
                  <ExternalLink
                    className="w-3 h-3 shrink-0"
                    style={{ color: "var(--gato-dimmed)" }}
                  />
                )}
              </button>
            ) : (
              <span className="font-medium" style={{ color: "var(--gato-text)" }}>
                CI Checks
              </span>
            )}

            <div className="flex items-center gap-1.5 text-[11px] font-mono">
              {passedChecks.length > 0 && (
                <span
                  className="inline-flex items-center gap-0.5"
                  style={{ color: "var(--gato-running)" }}
                >
                  <CheckCircle2 className="w-3 h-3" />
                  {passedChecks.length}
                </span>
              )}
              {failedChecks.length > 0 && (
                <span
                  className="inline-flex items-center gap-0.5 font-semibold"
                  style={{ color: "var(--gato-error)" }}
                >
                  <XCircle className="w-3 h-3" />
                  {failedChecks.length}
                </span>
              )}
              {pendingChecks.length > 0 && (
                <span
                  className="inline-flex items-center gap-0.5"
                  style={{ color: "var(--gato-waiting)" }}
                >
                  <Clock className="w-3 h-3" />
                  {pendingChecks.length}
                </span>
              )}
            </div>
          </div>

          <div className="flex items-center gap-1.5 shrink-0">
            {failedChecks.length > 0 && (
              <button
                type="button"
                disabled={fixing}
                onClick={() => void handleFixBrokenChecks()}
                className="inline-flex items-center gap-1 rounded-lg px-2.5 py-0.5 text-[11px] font-semibold cursor-pointer transition-opacity hover:opacity-90 disabled:opacity-50"
                style={{
                  backgroundColor: "var(--gato-error)",
                  color: "var(--gato-bg)",
                }}
              >
                <Wrench className="w-3 h-3" />
                <span>{fixing ? "Loading logs…" : "Fix broken checks"}</span>
              </button>
            )}
            {checks.length > 0 && (
              <button
                type="button"
                onClick={() => setExpanded((v) => !v)}
                className="p-1 rounded-md cursor-pointer hover:bg-[var(--glass-hover)]"
                style={{ color: "var(--gato-dimmed)" }}
                title={expanded ? "Hide CI checks" : "Show CI checks"}
                aria-label={expanded ? "Hide CI checks" : "Show CI checks"}
              >
                {expanded ? (
                  <ChevronUp className="w-3.5 h-3.5" />
                ) : (
                  <ChevronDown className="w-3.5 h-3.5" />
                )}
              </button>
            )}
          </div>
        </div>

        {expanded && checks.length > 0 && (
          <div
            className="px-3 pb-2 pt-1 border-t flex flex-col gap-1"
            style={{ borderColor: "var(--gato-border-subtle)" }}
          >
            {checks.map((check, idx) => {
              const failed = isPrCheckFailed(check);
              const passed = isPrCheckPassed(check);
              return (
                <div
                  key={`${check.name}-${idx}`}
                  className="flex items-center justify-between gap-2 text-[11px]"
                >
                  <div className="flex items-center gap-1.5 min-w-0">
                    {failed ? (
                      <XCircle
                        className="w-3 h-3 shrink-0"
                        style={{ color: "var(--gato-error)" }}
                      />
                    ) : passed ? (
                      <CheckCircle2
                        className="w-3 h-3 shrink-0"
                        style={{ color: "var(--gato-running)" }}
                      />
                    ) : (
                      <Clock
                        className="w-3 h-3 shrink-0"
                        style={{ color: "var(--gato-waiting)" }}
                      />
                    )}
                    <span className="truncate" style={{ color: "var(--gato-text)" }}>
                      {check.name}
                    </span>
                  </div>
                  <div className="flex items-center gap-2 shrink-0">
                    <span
                      className="font-mono text-[10px]"
                      style={{ color: "var(--gato-dimmed)" }}
                    >
                      {check.conclusion || check.status}
                    </span>
                    {check.url && (
                      <button
                        type="button"
                        onClick={() => void gatoIpc.openExternal(check.url!, "browser")}
                        className="cursor-pointer hover:underline"
                        style={{ color: "var(--gato-accent)" }}
                      >
                        Logs
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    );
  },
);

export interface GitCommitDrawerProps {
  session: GatoSession;
  files: DiffFileSummary[];
  open: boolean;
  onClose: () => void;
  onRefresh: () => Promise<void> | void;
  onNotify: NotifyFn;
  onSentToAgent?: () => void;
}

export const GitCommitDrawer: React.FC<GitCommitDrawerProps> = memo(
  ({ session, files, open, onClose, onRefresh, onNotify, onSentToAgent }) => {
    const [message, setMessage] = useState("");
    const [amend, setAmend] = useState(false);
    const [busy, setBusy] = useState(false);

    if (!open) return null;

    const handleStageAll = async () => {
      setBusy(true);
      try {
        await diffPreviewIpc.gitStage({ sessionId: session.id, all: true });
        await onRefresh();
        onNotify("Staged all changes", "success", session.tool);
      } catch (err) {
        onNotify(
          `Stage all failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setBusy(false);
      }
    };

    const handleUnstageAll = async () => {
      setBusy(true);
      try {
        await diffPreviewIpc.gitUnstage({ sessionId: session.id, all: true });
        await onRefresh();
        onNotify("Unstaged all changes", "info", session.tool);
      } catch (err) {
        onNotify(
          `Unstage all failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setBusy(false);
      }
    };

    const handleDraftWithAi = () => {
      const summaryLines = files
        .slice(0, 20)
        .map((f) => `- ${f.status} ${f.path} (+${f.additions}/-${f.deletions})`)
        .join("\n");
      const prompt = [
        "Please draft a concise conventional commit message (subject line + brief bulleted body if needed) for the current git changes:",
        summaryLines || "(inspect `git diff --cached` / `git status`)",
      ].join("\n");
      dispatchInjectChatPrompt({
        sessionId: session.id,
        prompt,
        autoSend: true,
      });
      onNotify(
        `Asked ${session.title} to draft a commit message`,
        "info",
        session.tool,
      );
      onSentToAgent?.();
    };

    const handleCommit = async () => {
      const trimmed = message.trim();
      if (!trimmed || busy) return;
      setBusy(true);
      try {
        const res = await diffPreviewIpc.gitCommit({
          sessionId: session.id,
          message: trimmed,
          amend,
        });
        setMessage("");
        setAmend(false);
        await onRefresh();
        onNotify(
          `Committed ${res.sha.slice(0, 7)}: ${res.summary}`,
          "success",
          session.tool,
        );
        onClose();
      } catch (err) {
        onNotify(
          `Commit failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setBusy(false);
      }
    };

    return (
      <div
        data-testid="git-commit-drawer"
        className="shrink-0 px-3 py-2.5 border-b flex flex-col gap-2 text-xs"
        style={{
          backgroundColor: "var(--gato-elevated)",
          borderColor: "var(--gato-border-subtle)",
        }}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 font-medium" style={{ color: "var(--gato-text)" }}>
            <GitCommitHorizontal className="w-3.5 h-3.5" style={{ color: "var(--gato-accent)" }} />
            <span>Commit Changes</span>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleStageAll()}
              className="liquid-glass-pill px-2 py-0.5 text-[11px] cursor-pointer disabled:opacity-40"
              style={{ color: "var(--gato-text)" }}
            >
              Stage all
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleUnstageAll()}
              className="liquid-glass-pill px-2 py-0.5 text-[11px] cursor-pointer disabled:opacity-40"
              style={{ color: "var(--gato-dimmed)" }}
            >
              Unstage all
            </button>
            <button
              type="button"
              onClick={handleDraftWithAi}
              className="liquid-glass-pill inline-flex items-center gap-1 px-2 py-0.5 text-[11px] cursor-pointer"
              style={{ color: "var(--gato-accent)" }}
            >
              <Sparkles className="w-3 h-3" />
              <span>Draft commit message with AI</span>
            </button>
            <button
              type="button"
              onClick={onClose}
              className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-dimmed)" }}
              aria-label="Close commit box"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        <textarea
          rows={2}
          value={message}
          onChange={(e) => setMessage(e.target.value)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
              e.preventDefault();
              void handleCommit();
            }
          }}
          placeholder="Commit message (⌘↵ to commit)…"
          className="w-full rounded-lg px-2.5 py-1.5 text-xs font-mono outline-none border resize-y"
          style={{
            backgroundColor: "var(--gato-input-bg)",
            borderColor: "var(--gato-border-subtle)",
            color: "var(--gato-text)",
          }}
        />

        <div className="flex items-center justify-between gap-2">
          <label
            className="inline-flex items-center gap-1.5 text-[11px] cursor-pointer select-none"
            style={{ color: "var(--gato-dimmed)" }}
          >
            <input
              type="checkbox"
              checked={amend}
              onChange={(e) => setAmend(e.target.checked)}
              className="accent-[var(--gato-accent)]"
            />
            <span>Amend previous commit</span>
          </label>
          <button
            type="button"
            disabled={busy || !message.trim()}
            onClick={() => void handleCommit()}
            className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-xs font-semibold cursor-pointer disabled:opacity-40"
            style={{
              backgroundColor: "var(--gato-accent)",
              color: "var(--gato-bg)",
            }}
          >
            <GitCommitHorizontal className="w-3.5 h-3.5" />
            <span>{busy ? "Committing…" : amend ? "Amend Commit" : "Commit"}</span>
          </button>
        </div>
      </div>
    );
  },
);

export interface GitPushMenuProps {
  session: GatoSession;
  onRefresh: () => Promise<void> | void;
  onNotify: NotifyFn;
}

export const GitPushControls: React.FC<GitPushMenuProps> = memo(
  ({ session, onRefresh, onNotify }) => {
    const [menuOpen, setMenuOpen] = useState(false);
    const [confirmForce, setConfirmForce] = useState(false);
    const [pushing, setPushing] = useState(false);

    const runPush = async (opts: { forceWithLease?: boolean; setUpstream?: boolean }) => {
      if (pushing) return;
      setPushing(true);
      setMenuOpen(false);
      setConfirmForce(false);
      try {
        const res = await diffPreviewIpc.gitPush({
          sessionId: session.id,
          ...opts,
        });
        await onRefresh();
        onNotify(
          res.ok
            ? opts.forceWithLease
              ? "Force-pushed with lease"
              : "Pushed branch to remote"
            : res.output || "Push finished with warnings",
          res.ok ? "success" : "info",
          session.tool,
        );
      } catch (err) {
        onNotify(
          `Push failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setPushing(false);
      }
    };

    return (
      <div className="relative inline-flex items-center">
        <button
          type="button"
          disabled={pushing}
          onClick={() => void runPush({ setUpstream: true })}
          className="liquid-glass-pill inline-flex items-center gap-1 rounded-l-lg rounded-r-none px-2 py-0.5 text-[11px] cursor-pointer disabled:opacity-40"
          style={{ color: "var(--gato-text)" }}
          title="Push branch to remote"
        >
          <Upload className="w-3 h-3" />
          <span>{pushing ? "Pushing…" : "Push"}</span>
        </button>
        <button
          type="button"
          disabled={pushing}
          onClick={() => {
            setMenuOpen((v) => !v);
            setConfirmForce(false);
          }}
          className="liquid-glass-pill inline-flex items-center px-1 py-0.5 rounded-r-lg rounded-l-none border-l-0 text-[11px] cursor-pointer disabled:opacity-40"
          style={{ color: "var(--gato-dimmed)" }}
          aria-label="More push options"
          title="Push options"
        >
          <ChevronDown className="w-3 h-3" />
        </button>

        {menuOpen && (
          <div
            className="liquid-glass-menu absolute right-0 top-full mt-1.5 w-56 rounded-xl p-1.5 z-40 flex flex-col gap-1 text-xs"
            style={{ backgroundColor: "var(--gato-elevated)" }}
          >
            <button
              type="button"
              onClick={() => void runPush({ setUpstream: true })}
              className="w-full text-left px-2.5 py-1.5 rounded-lg cursor-pointer hover:bg-[var(--glass-hover)]"
              style={{ color: "var(--gato-text)" }}
            >
              Push &amp; set upstream (-u)
            </button>
            {!confirmForce ? (
              <button
                type="button"
                onClick={() => setConfirmForce(true)}
                className="w-full text-left px-2.5 py-1.5 rounded-lg cursor-pointer hover:bg-[var(--glass-hover)]"
                style={{ color: "var(--gato-waiting)" }}
              >
                Force push (--force-with-lease)
              </button>
            ) : (
              <div
                className="px-2.5 py-1.5 rounded-lg border flex flex-col gap-1.5"
                style={{
                  backgroundColor: "var(--gato-surface)",
                  borderColor: "var(--gato-waiting)",
                }}
              >
                <span className="text-[11px]" style={{ color: "var(--gato-waiting)" }}>
                  Confirm force-with-lease push?
                </span>
                <div className="flex items-center justify-end gap-1.5">
                  <button
                    type="button"
                    onClick={() => setConfirmForce(false)}
                    className="px-2 py-0.5 rounded text-[11px] cursor-pointer hover:bg-[var(--glass-hover)]"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    onClick={() => void runPush({ forceWithLease: true })}
                    className="px-2 py-0.5 rounded text-[11px] font-semibold cursor-pointer"
                    style={{
                      backgroundColor: "var(--gato-waiting)",
                      color: "var(--gato-bg)",
                    }}
                  >
                    Force Push
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    );
  },
);

export interface PrPopoverProps {
  session: GatoSession;
  activeBaseBranch: string;
  prChecks: GitPrChecksResponse | null;
  onRefresh: () => Promise<void> | void;
  onNotify: NotifyFn;
}

export const PrActionPopover: React.FC<PrPopoverProps> = memo(
  ({ session, activeBaseBranch, prChecks, onRefresh, onNotify }) => {
    const [open, setOpen] = useState(false);
    const hasExistingPr = Boolean(prChecks?.pr_number);
    const [tab, setTab] = useState<"create" | "merge">(
      hasExistingPr ? "merge" : "create",
    );
    const [title, setTitle] = useState(session.title || "");
    const [body, setBody] = useState("");
    const [base, setBase] = useState(activeBaseBranch);
    const [draft, setDraft] = useState(false);
    const [mergeMethod, setMergeMethod] = useState<PrMergeMethod>("squash");
    const [deleteBranch, setDeleteBranch] = useState(true);
    const [confirmMerge, setConfirmMerge] = useState(false);
    const [busy, setBusy] = useState(false);

    const toggleOpen = () => {
      const next = !open;
      setOpen(next);
      if (next) {
        setTab(prChecks?.pr_number ? "merge" : "create");
        setBase(activeBaseBranch);
        setConfirmMerge(false);
      }
    };

    const handleCreatePr = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!title.trim() || busy) return;
      setBusy(true);
      try {
        const res = await diffPreviewIpc.gitCreatePr({
          sessionId: session.id,
          title: title.trim(),
          body: body.trim() || undefined,
          base: base.trim() || undefined,
          draft,
        });
        await onRefresh();
        onNotify(
          res.number ? `Created PR #${res.number}` : `Created PR: ${res.url}`,
          "success",
          session.tool,
        );
        setOpen(false);
      } catch (err) {
        onNotify(
          `Create PR failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setBusy(false);
      }
    };

    const handleMergePr = async () => {
      if (busy) return;
      setBusy(true);
      try {
        const res = await diffPreviewIpc.gitMergePr({
          sessionId: session.id,
          method: mergeMethod,
          deleteBranch,
        });
        await onRefresh();
        onNotify(
          res.ok
            ? `Merged PR (${mergeMethod})`
            : res.output || "Merge completed",
          res.ok ? "success" : "info",
          session.tool,
        );
        setOpen(false);
        setConfirmMerge(false);
      } catch (err) {
        onNotify(
          `Merge PR failed: ${err instanceof Error ? err.message : String(err)}`,
          "error",
          session.tool,
        );
      } finally {
        setBusy(false);
      }
    };

    return (
      <div className="relative">
        <button
          type="button"
          onClick={toggleOpen}
          className="liquid-glass-pill inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px] cursor-pointer"
          style={{
            color: hasExistingPr ? "var(--gato-branch)" : "var(--gato-text)",
          }}
          title="Create or merge pull request"
        >
          <GitPullRequest className="w-3 h-3" />
          <span>{hasExistingPr ? `PR #${prChecks?.pr_number}` : "PR"}</span>
        </button>

        {open && (
          <div
            data-testid="git-pr-popover"
            className="liquid-glass-menu absolute right-0 top-full mt-1.5 w-80 rounded-xl p-3 z-40 flex flex-col gap-2.5 text-xs"
            style={{ backgroundColor: "var(--gato-elevated)" }}
          >
            <div className="flex items-center justify-between gap-2">
              <div className="inline-flex rounded-lg p-0.5 border" style={{ backgroundColor: "var(--gato-surface)", borderColor: "var(--gato-border-subtle)" }}>
                <button
                  type="button"
                  onClick={() => setTab("create")}
                  className="px-2 py-0.5 rounded-md text-[11px] cursor-pointer"
                  style={{
                    backgroundColor:
                      tab === "create" ? "var(--gato-active-bg)" : "transparent",
                    color:
                      tab === "create" ? "var(--gato-text)" : "var(--gato-dimmed)",
                  }}
                >
                  Create PR
                </button>
                <button
                  type="button"
                  onClick={() => setTab("merge")}
                  className="px-2 py-0.5 rounded-md text-[11px] cursor-pointer"
                  style={{
                    backgroundColor:
                      tab === "merge" ? "var(--gato-active-bg)" : "transparent",
                    color:
                      tab === "merge" ? "var(--gato-text)" : "var(--gato-dimmed)",
                  }}
                >
                  Merge PR
                </button>
              </div>
              <button
                type="button"
                onClick={() => setOpen(false)}
                className="p-0.5 rounded cursor-pointer hover:bg-[var(--glass-hover)]"
                style={{ color: "var(--gato-dimmed)" }}
                aria-label="Close PR popover"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            </div>

            {tab === "create" ? (
              <form onSubmit={(e) => void handleCreatePr(e)} className="flex flex-col gap-2">
                <input
                  type="text"
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder="Pull request title"
                  className="w-full rounded-lg px-2.5 py-1.5 text-xs border outline-none"
                  style={{
                    backgroundColor: "var(--gato-input-bg)",
                    borderColor: "var(--gato-border-subtle)",
                    color: "var(--gato-text)",
                  }}
                />
                <textarea
                  rows={3}
                  value={body}
                  onChange={(e) => setBody(e.target.value)}
                  placeholder="Description (optional)"
                  className="w-full rounded-lg px-2.5 py-1.5 text-xs border outline-none resize-y"
                  style={{
                    backgroundColor: "var(--gato-input-bg)",
                    borderColor: "var(--gato-border-subtle)",
                    color: "var(--gato-text)",
                  }}
                />
                <div className="flex items-center justify-between gap-2">
                  <input
                    type="text"
                    value={base}
                    onChange={(e) => setBase(e.target.value)}
                    placeholder="Base branch"
                    className="w-32 rounded-lg px-2 py-1 text-[11px] font-mono border outline-none"
                    style={{
                      backgroundColor: "var(--gato-input-bg)",
                      borderColor: "var(--gato-border-subtle)",
                      color: "var(--gato-text)",
                    }}
                  />
                  <label
                    className="inline-flex items-center gap-1.5 text-[11px] cursor-pointer"
                    style={{ color: "var(--gato-dimmed)" }}
                  >
                    <input
                      type="checkbox"
                      checked={draft}
                      onChange={(e) => setDraft(e.target.checked)}
                      className="accent-[var(--gato-accent)]"
                    />
                    <span>Draft</span>
                  </label>
                </div>
                <button
                  type="submit"
                  disabled={busy || !title.trim()}
                  className="w-full rounded-lg py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-40"
                  style={{
                    backgroundColor: "var(--gato-accent)",
                    color: "var(--gato-bg)",
                  }}
                >
                  {busy ? "Creating PR…" : draft ? "Create Draft PR" : "Create PR"}
                </button>
              </form>
            ) : (
              <div className="flex flex-col gap-2">
                {prChecks?.pr_number && (
                  <div className="text-[11px]" style={{ color: "var(--gato-dimmed)" }}>
                    Merging{" "}
                    <span className="font-mono" style={{ color: "var(--gato-text)" }}>
                      #{prChecks.pr_number}
                    </span>
                    {prChecks.pr_title ? ` — ${prChecks.pr_title}` : ""}
                  </div>
                )}
                <div className="flex items-center gap-1.5">
                  {(["squash", "merge", "rebase"] as const).map((m) => (
                    <button
                      key={m}
                      type="button"
                      onClick={() => setMergeMethod(m)}
                      className="flex-1 py-1 rounded-lg text-[11px] font-medium capitalize border cursor-pointer"
                      style={{
                        backgroundColor:
                          mergeMethod === m
                            ? "var(--gato-active-bg)"
                            : "var(--gato-surface)",
                        borderColor:
                          mergeMethod === m
                            ? "var(--gato-accent)"
                            : "var(--gato-border-subtle)",
                        color: "var(--gato-text)",
                      }}
                    >
                      {m}
                    </button>
                  ))}
                </div>
                <label
                  className="inline-flex items-center gap-1.5 text-[11px] cursor-pointer"
                  style={{ color: "var(--gato-dimmed)" }}
                >
                  <input
                    type="checkbox"
                    checked={deleteBranch}
                    onChange={(e) => setDeleteBranch(e.target.checked)}
                    className="accent-[var(--gato-accent)]"
                  />
                  <span>Delete branch after merge</span>
                </label>

                {!confirmMerge ? (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => setConfirmMerge(true)}
                    className="w-full inline-flex items-center justify-center gap-1.5 rounded-lg py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-40"
                    style={{
                      backgroundColor: "var(--gato-running)",
                      color: "var(--gato-bg)",
                    }}
                  >
                    <GitMerge className="w-3.5 h-3.5" />
                    <span>Merge Pull Request</span>
                  </button>
                ) : (
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => setConfirmMerge(false)}
                      className="flex-1 rounded-lg py-1.5 text-xs border cursor-pointer"
                      style={{
                        borderColor: "var(--gato-border-subtle)",
                        color: "var(--gato-dimmed)",
                      }}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleMergePr()}
                      className="flex-1 rounded-lg py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-40"
                      style={{
                        backgroundColor: "var(--gato-running)",
                        color: "var(--gato-bg)",
                      }}
                    >
                      {busy ? "Merging…" : `Confirm ${mergeMethod}`}
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    );
  },
);
