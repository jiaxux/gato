/**
 * Typed Tauri v2 IPC wrapper for Git Write, PR/CI Checks, Remote Port Forwarding,
 * Native Child Webview Preview, and cross-pane chat prompt injection.
 *
 * Matches the canonical shared contract (#13 Section B & Section C).
 */

import { invoke } from "@tauri-apps/api/core";

// ============================================================================
// Wire Types (#13 Section B)
// ============================================================================

export interface GitStageArgs {
  sessionId: string;
  path?: string;
  hunkPatch?: string;
  all?: boolean;
}

export interface GitUnstageArgs {
  sessionId: string;
  path?: string;
  hunkPatch?: string;
  all?: boolean;
}

export interface GitDiscardArgs {
  sessionId: string;
  path: string;
  hunkPatch?: string;
}

export interface GitCommitArgs {
  sessionId: string;
  message: string;
  amend?: boolean;
}

export interface GitCommitResponse {
  sha: string;
  summary: string;
}

export interface GitPushArgs {
  sessionId: string;
  forceWithLease?: boolean;
  setUpstream?: boolean;
}

export interface GitPushResponse {
  ok: boolean;
  output: string;
}

export interface GitConflictsResponse {
  files: string[];
}

export interface PrCheckItem {
  name: string;
  status: string;
  conclusion?: string;
  run_id?: number;
  url?: string;
}

export interface GitPrChecksResponse {
  pr_number?: number;
  pr_url?: string;
  pr_title?: string;
  state?: string;
  checks: PrCheckItem[];
}

export interface GitFailedCheckLogsResponse {
  logs: string;
  summary: string;
}

export interface GitCreatePrArgs {
  sessionId: string;
  title: string;
  body?: string;
  base?: string;
  draft?: boolean;
}

export interface GitCreatePrResponse {
  url: string;
  number?: number;
}

export type PrMergeMethod = "squash" | "merge" | "rebase";

export interface GitMergePrArgs {
  sessionId: string;
  method?: PrMergeMethod | string;
  deleteBranch?: boolean;
}

export interface GitMergePrResponse {
  ok: boolean;
  output: string;
}

export interface ForwardRemotePortResponse {
  local_port: number;
  url: string;
}

export interface PreviewWebviewOpenArgs {
  label: string;
  url: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PreviewWebviewBoundsArgs {
  label: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PreviewWebviewNavigateArgs {
  label: string;
  url: string;
}

export interface PreviewWebviewEvalArgs {
  label: string;
  script: string;
}

export interface PreviewOkResponse {
  ok: boolean;
}

// ============================================================================
// Cross-Pane Window Event Contract (#13 Section C)
// ============================================================================

export const INJECT_CHAT_PROMPT_EVENT = "gato:inject-chat-prompt" as const;

export interface InjectChatPromptDetail {
  sessionId: string;
  prompt: string;
  autoSend?: boolean;
}

/**
 * Dispatch `gato:inject-chat-prompt` so `SessionChatPane` receives the prompt
 * cleanly without cross-component prop coupling.
 */
export function dispatchInjectChatPrompt(detail: InjectChatPromptDetail): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<InjectChatPromptDetail>(INJECT_CHAT_PROMPT_EVENT, {
      detail,
    }),
  );
}

/**
 * Helper to distinguish unmanaged raw SSH sessions from remote-machine synced
 * sessions (which transparently tunnel Diff, Files, and Git IPC over the SSH daemon).
 */
export function isUnmanagedRemoteSshSession(session: {
  ssh_host?: string | null;
  remote_machine_host?: string | null;
}): boolean {
  return Boolean(session.ssh_host && !session.remote_machine_host);
}

export function isTauriWebviewRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

// ============================================================================
// Typed IPC Client (#13 Section B)
// ============================================================================

export const diffPreviewIpc = {
  gitStage: (args: GitStageArgs) =>
    invoke<unknown>("git_stage", {
      sessionId: args.sessionId,
      ...(args.path !== undefined ? { path: args.path } : {}),
      ...(args.hunkPatch !== undefined ? { hunkPatch: args.hunkPatch } : {}),
      ...(args.all !== undefined ? { all: args.all } : {}),
    }),

  gitUnstage: (args: GitUnstageArgs) =>
    invoke<unknown>("git_unstage", {
      sessionId: args.sessionId,
      ...(args.path !== undefined ? { path: args.path } : {}),
      ...(args.hunkPatch !== undefined ? { hunkPatch: args.hunkPatch } : {}),
      ...(args.all !== undefined ? { all: args.all } : {}),
    }),

  gitDiscard: (args: GitDiscardArgs) =>
    invoke<unknown>("git_discard", {
      sessionId: args.sessionId,
      path: args.path,
      ...(args.hunkPatch !== undefined ? { hunkPatch: args.hunkPatch } : {}),
    }),

  gitCommit: (args: GitCommitArgs) =>
    invoke<GitCommitResponse>("git_commit", {
      sessionId: args.sessionId,
      message: args.message,
      ...(args.amend !== undefined ? { amend: args.amend } : {}),
    }),

  gitPush: (args: GitPushArgs) =>
    invoke<GitPushResponse>("git_push", {
      sessionId: args.sessionId,
      ...(args.forceWithLease !== undefined
        ? { forceWithLease: args.forceWithLease }
        : {}),
      ...(args.setUpstream !== undefined ? { setUpstream: args.setUpstream } : {}),
    }),

  gitGetConflicts: (sessionId: string) =>
    invoke<GitConflictsResponse>("git_get_conflicts", { sessionId }),

  gitGetPrChecks: (sessionId: string) =>
    invoke<GitPrChecksResponse>("git_get_pr_checks", { sessionId }),

  gitGetFailedCheckLogs: (sessionId: string, runId?: number) =>
    invoke<GitFailedCheckLogsResponse>("git_get_failed_check_logs", {
      sessionId,
      ...(runId !== undefined ? { runId } : {}),
    }),

  gitCreatePr: (args: GitCreatePrArgs) =>
    invoke<GitCreatePrResponse>("git_create_pr", {
      sessionId: args.sessionId,
      title: args.title,
      ...(args.body !== undefined ? { body: args.body } : {}),
      ...(args.base !== undefined ? { base: args.base } : {}),
      ...(args.draft !== undefined ? { draft: args.draft } : {}),
    }),

  gitMergePr: (args: GitMergePrArgs) =>
    invoke<GitMergePrResponse>("git_merge_pr", {
      sessionId: args.sessionId,
      ...(args.method !== undefined ? { method: args.method } : {}),
      ...(args.deleteBranch !== undefined
        ? { deleteBranch: args.deleteBranch }
        : {}),
    }),

  forwardRemotePort: (host: string, remotePort: number) =>
    invoke<ForwardRemotePortResponse>("forward_remote_port", {
      host,
      remotePort,
    }),

  previewWebviewOpen: (args: PreviewWebviewOpenArgs) =>
    invoke<PreviewOkResponse>("preview_webview_open", {
      label: args.label,
      url: args.url,
      x: args.x,
      y: args.y,
      width: args.width,
      height: args.height,
    }),

  previewWebviewBounds: (args: PreviewWebviewBoundsArgs) =>
    invoke<PreviewOkResponse>("preview_webview_bounds", {
      label: args.label,
      x: args.x,
      y: args.y,
      width: args.width,
      height: args.height,
    }),

  previewWebviewNavigate: (args: PreviewWebviewNavigateArgs) =>
    invoke<PreviewOkResponse>("preview_webview_navigate", {
      label: args.label,
      url: args.url,
    }),

  previewWebviewEval: (args: PreviewWebviewEvalArgs) =>
    invoke<PreviewOkResponse>("preview_webview_eval", {
      label: args.label,
      script: args.script,
    }),

  previewWebviewClose: (label: string) =>
    invoke<PreviewOkResponse>("preview_webview_close", { label }),
};
