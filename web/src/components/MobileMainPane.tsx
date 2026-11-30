import { lazy, memo, Suspense, useMemo } from "react";

import { TerminalSessionStack } from "./TerminalSessionStack";
import { PairedShellPane } from "./PairedTerminal";
import { DiffFileList } from "./diff/DiffFileList";
import { CommentsBanner } from "./diff/comments/CommentsBanner";
import { PluginPaneBody } from "./plugin/PluginSlots";
import type { RightPanelView } from "../lib/rightPanelView";
import { isPluginPaneId, type PluginPane } from "../lib/pluginPanes";
import type { RepoBase, RichDiffFile, SessionResponse } from "../lib/types";
import type { useDiffComments } from "../hooks/useDiffComments";
import type { FileRef } from "../lib/fileRef";

const StructuredView = lazy(() => import("./acp/StructuredView").then((m) => ({ default: m.StructuredView })));
const DiffFileViewer = lazy(() => import("./diff/DiffFileViewer").then((m) => ({ default: m.DiffFileViewer })));
const SendCommentsDialog = lazy(() =>
  import("./diff/comments/SendCommentsDialog").then((m) => ({ default: m.SendCommentsDialog })),
);

interface Props {
  view: RightPanelView;
  pluginPanes: PluginPane[];
  onBackToAgent: () => void;
  pairedMounted: boolean;
  activeSession: SessionResponse | null;
  activeSessionId: string | null;
  sessions: SessionResponse[];
  webSettings: { persistentTerminals: boolean; maxPersistentTerminals: number };
  selectedFilePath: string | null;
  selectedRepoName: string | undefined;
  selectedFileLine: number | undefined;
  revision: number;
  diffFiles: RichDiffFile[];
  perRepoBases: RepoBase[];
  warning: string | null;
  diffFilesLoading: boolean;
  onSelectFile: (path: string, repoName?: string) => void;
  onOpenFileRef: (ref: FileRef) => void;
  onCloseFile: () => void;
  onDiffRefresh: () => void;
  commentsEnabled: boolean;
  commentSendEnabled: boolean;
  commentSendDisabledReason: string;
  diffComments: ReturnType<typeof useDiffComments>;
  commentsIsMultiRepo: boolean;
  sendDialogOpen: boolean;
  onOpenSendDialog: () => void;
  onCloseSendDialog: () => void;
  onClearSelectedFile: () => void;
}

function layerClass(active: boolean): string {
  const base =
    "absolute inset-0 flex flex-col min-h-0 overflow-hidden transition-opacity duration-150 ease-out motion-reduce:transition-none";
  return active ? `${base} opacity-100` : `${base} opacity-0 invisible pointer-events-none`;
}

/** The single full-viewport pane shown below the `md` breakpoint (#1452).
 *  The picker promotes one of agent / diff / paired into it. The agent
 *  terminal and the paired shell (once first opened) stay mounted but
 *  hidden via `visibility` so their PTY, scrollback, and focus survive
 *  view switches; `display:none` would collapse xterm geometry to zero. */
export const MobileMainPane = memo(function MobileMainPane({
  view,
  pluginPanes,
  onBackToAgent,
  pairedMounted,
  activeSession,
  activeSessionId,
  sessions,
  webSettings,
  selectedFilePath,
  selectedRepoName,
  selectedFileLine,
  revision,
  diffFiles,
  perRepoBases,
  warning,
  diffFilesLoading,
  onSelectFile,
  onOpenFileRef,
  onCloseFile,
  onDiffRefresh,
  commentsEnabled,
  commentSendEnabled,
  commentSendDisabledReason,
  diffComments,
  commentsIsMultiRepo,
  sendDialogOpen,
  onOpenSendDialog,
  onCloseSendDialog,
  onClearSelectedFile,
}: Props) {
  const activePluginPane = isPluginPaneId(view) ? (pluginPanes.find((p) => p.id === view) ?? null) : null;
  const viewLabel =
    view === "diff" ? "Diff" : view === "paired" ? "Paired terminal" : (activePluginPane?.title ?? "Plugin");
  const terminalSessions = useMemo(() => sessions.filter((session) => session.view !== "structured"), [sessions]);

  return (
    <div className="flex-1 flex flex-col min-h-0 min-w-0">
      {view !== "agent" && (
        <div className="flex items-center gap-2 min-h-11 px-2 border-b border-surface-700/60 bg-surface-900 shrink-0">
          <button
            type="button"
            onClick={onBackToAgent}
            data-testid="mobile-back-to-agent"
            className="inline-flex items-center gap-1.5 min-h-11 min-w-11 px-3 py-2 rounded-lg text-sm font-medium text-text-secondary hover:text-text-primary hover:bg-surface-800 active:bg-surface-800/90 active:scale-[0.98] cursor-pointer touch-manipulation transition-[background-color,color,transform] duration-100"
          >
            <span aria-hidden>&larr;</span> Agent
          </button>
          <span className="text-sm font-medium text-text-dim truncate">{viewLabel}</span>
        </div>
      )}
      <div className="relative flex-1 flex flex-col min-h-0 overflow-hidden">
        <div className={layerClass(view === "agent")} inert={view !== "agent"}>
          {activeSession?.view === "structured" ? (
            <Suspense fallback={null}>
              <StructuredView
                key={activeSessionId}
                sessionId={activeSessionId!}
                acpWorkerState={activeSession.acp_worker_state ?? "absent"}
                tool={activeSession.tool}
                acpAgent={activeSession.acp_agent ?? null}
                clearAliases={activeSession.clear_aliases}
                archivedAt={activeSession.archived_at ?? null}
                snoozedUntil={activeSession.snoozed_until ?? null}
                trashedAt={activeSession.trashed_at ?? null}
                onOpenFileRef={onOpenFileRef}
                fileRefSession={activeSession}
                isSandboxed={activeSession.is_sandboxed}
              />
            </Suspense>
          ) : (
            // Reserve the bottom home-indicator inset on this wrapper (the App
            // root no longer does; see index.css .safe-area-inset) so the last
            // terminal row clears it. Kept off the pane root itself, which owns
            // the keyboard-open lift and must stay inset-free when closed (#1432).
            // Collapses to 0 with the keyboard open (iOS reports the inset as 0)
            // and on desktop.
            <div
              className="flex-1 flex flex-col min-h-0 overflow-hidden"
              style={{ paddingBottom: "env(safe-area-inset-bottom)" }}
            >
              <TerminalSessionStack
                activeSessionId={activeSessionId!}
                sessions={terminalSessions}
                persistent={webSettings.persistentTerminals}
                maxPersistentTerminals={webSettings.maxPersistentTerminals}
                active={view === "agent"}
              />
            </div>
          )}
        </div>

        {pairedMounted && (
          // Reserve the bottom home-indicator inset here too (the App root no
          // longer does; see index.css .safe-area-inset), matching the agent
          // terminal wrapper above. The paired shell is the same LiveTerminalView
          // component, so it needs identical clearance; without it the last row
          // and toolbar sat under the home indicator. Collapses to 0 with the
          // keyboard open (iOS reports the inset as 0) and on desktop.
          <div
            className={layerClass(view === "paired")}
            inert={view !== "paired"}
            data-testid="mobile-paired-layer"
            style={{ paddingBottom: "env(safe-area-inset-bottom)" }}
          >
            <PairedShellPane session={activeSession} sessionId={activeSessionId} active={view === "paired"} />
          </div>
        )}

        {view === "diff" && (
          // Reserve the bottom home-indicator inset here (the App root no longer
          // does; see index.css .safe-area-inset) so the last diff row clears it.
          <div
            className="absolute inset-0 z-10 flex flex-col min-h-0 overflow-hidden bg-surface-900 animate-fade-in overscroll-y-contain"
            style={{ paddingBottom: "env(safe-area-inset-bottom)" }}
          >
            {selectedFilePath && activeSessionId ? (
              <Suspense fallback={null}>
                <DiffFileViewer
                  sessionId={activeSessionId}
                  filePath={selectedFilePath}
                  repoName={selectedRepoName}
                  targetLine={selectedFileLine}
                  revision={revision}
                  onClose={onCloseFile}
                  commentsEnabled={commentsEnabled}
                  commentsStore={diffComments}
                />
              </Suspense>
            ) : (
              <div className="flex-1 flex flex-col min-h-0 overflow-hidden">
                {commentsEnabled && diffComments.count > 0 && (
                  <CommentsBanner
                    count={diffComments.count}
                    sendEnabled={commentSendEnabled}
                    sendDisabledReason={commentSendDisabledReason}
                    onSend={onOpenSendDialog}
                    onDiscardAll={diffComments.clearComments}
                  />
                )}
                <DiffFileList
                  files={diffFiles}
                  perRepoBases={perRepoBases}
                  warning={warning}
                  selectedPath={selectedFilePath}
                  selectedRepoName={selectedRepoName}
                  loading={diffFilesLoading}
                  onSelectFile={onSelectFile}
                  sessionId={activeSessionId}
                  repoPath={activeSession?.main_repo_path ?? activeSession?.project_path ?? null}
                  baseBranchOverride={activeSession?.base_branch_override ?? null}
                  onBaseBranchChanged={onDiffRefresh}
                />
              </div>
            )}
          </div>
        )}

        {activePluginPane && (
          // Reserve the bottom home-indicator inset here too (see the diff and
          // paired wrappers); the App root no longer does. Collapses to 0 with
          // the keyboard open and on desktop.
          <div
            className="absolute inset-0 z-10 flex flex-col min-h-0 overflow-hidden bg-surface-900 animate-fade-in overscroll-y-contain"
            data-testid="mobile-plugin-layer"
            style={{ paddingBottom: "env(safe-area-inset-bottom)" }}
          >
            <PluginPaneBody entry={activePluginPane.entry} />
          </div>
        )}
      </div>
      {sendDialogOpen && commentsEnabled && activeSessionId && (
        <Suspense fallback={null}>
          <SendCommentsDialog
            sessionId={activeSessionId}
            comments={diffComments.comments}
            isMultiRepo={commentsIsMultiRepo}
            sendEnabled={commentSendEnabled}
            sendDisabledReason={commentSendDisabledReason}
            introDraft={diffComments.introDraft}
            outroDraft={diffComments.outroDraft}
            clearAfterSend={diffComments.clearAfterSend}
            onChangeIntro={diffComments.setIntroDraft}
            onChangeOutro={diffComments.setOutroDraft}
            onChangeClearAfterSend={diffComments.setClearAfterSend}
            onClose={onCloseSendDialog}
            onSent={() => {
              if (diffComments.clearAfterSend) {
                diffComments.clearComments();
                diffComments.setIntroDraft("");
                diffComments.setOutroDraft("");
              }
              onCloseSendDialog();
              onClearSelectedFile();
            }}
          />
        </Suspense>
      )}
    </div>
  );
});
