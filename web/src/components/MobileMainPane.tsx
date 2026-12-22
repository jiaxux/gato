import { lazy, memo, Suspense, useCallback, useMemo } from "react";
import { ArrowLeft } from "lucide-react";

import { MobileAgentPane, type MobileAgentView } from "./chat/MobileAgentPane";
import type { NextAttentionTarget } from "./chat/ChatComposer";
import { PairedShellPane } from "./PairedTerminal";
import { DiffFileList } from "./diff/DiffFileList";
import { CommentsBanner } from "./diff/comments/CommentsBanner";
import { PluginPaneBody } from "./plugin/PluginSlots";
import type { RightPanelView } from "../lib/rightPanelView";
import { isPluginPaneId, type PluginPane } from "../lib/pluginPanes";
import type { RepoBase, RichDiffFile, SessionResponse } from "../lib/types";
import type { useDiffComments } from "../hooks/useDiffComments";
import { useEdgeSwipe } from "../hooks/useEdgeSwipe";
import { useMobileKeyboard } from "../hooks/useMobileKeyboard";
import type { FileRef } from "../lib/fileRef";

const StructuredView = lazy(() => import("./acp/StructuredView").then((m) => ({ default: m.StructuredView })));
const DiffFileViewer = lazy(() => import("./diff/DiffFileViewer").then((m) => ({ default: m.DiffFileViewer })));
const FilesPane = lazy(() => import("./FilesPane").then((m) => ({ default: m.FilesPane })));
const SendCommentsDialog = lazy(() =>
  import("./diff/comments/SendCommentsDialog").then((m) => ({ default: m.SendCommentsDialog })),
);

export type { MobileAgentView };

export interface MobileMainPaneProps {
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
  /** Suppress duplicate internal top bars when App.tsx renders MobileChannelHeader. */
  hideMobileHeader?: boolean;
  /** Optional controlled Chat vs Terminal view mode for MobileAgentPane. */
  mobileAgentView?: MobileAgentView;
  /** Notified when MobileAgentPane flips between chat and terminal. */
  onMobileAgentViewChange?: (mode: MobileAgentView) => void;
  /** Called when a stopped/error session is started from ChatComposer. */
  onSessionStarted?: (session: SessionResponse) => void;
  /** Switch directly to diff / files / paired panels from thumb controls & edge swipes. */
  onSelectPanel?: (view: RightPanelView) => void;
  canUseDiff?: boolean;
  canUseTerminal?: boolean;
  diffCount?: number;
  onOpenSessionActions?: () => void;
  onOpenDrawer?: () => void;
  chatUnreadCount?: number;
  onOpenAgentChat?: () => void;
  nextAttentionSession?: NextAttentionTarget | null;
  onJumpToAttention?: () => void;
}

function layerClass(active: boolean): string {
  const base =
    "absolute inset-0 flex flex-col min-h-0 overflow-hidden transition-opacity duration-150 ease-out motion-reduce:transition-none";
  return active ? `${base} opacity-100` : `${base} opacity-0 invisible pointer-events-none`;
}

/** The single full-viewport pane shown below the `md` breakpoint (#1452).
 *  The picker promotes one of agent / diff / files / paired into it. The agent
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
  hideMobileHeader = false,
  mobileAgentView,
  onMobileAgentViewChange,
  onSessionStarted,
  onSelectPanel,
  canUseDiff = false,
  canUseTerminal = false,
  diffCount,
  onOpenSessionActions,
  onOpenDrawer,
  chatUnreadCount,
  onOpenAgentChat,
  nextAttentionSession,
  onJumpToAttention,
}: MobileMainPaneProps) {
  const activePluginPane = isPluginPaneId(view) ? (pluginPanes.find((p) => p.id === view) ?? null) : null;
  const viewLabel =
    view === "diff"
      ? "Diff"
      : view === "files"
        ? "Files"
        : view === "paired"
          ? "Paired terminal"
          : (activePluginPane?.title ?? "Plugin");
  const terminalSessions = useMemo(() => sessions.filter((session) => session.view !== "structured"), [sessions]);
  const { keyboardOpen } = useMobileKeyboard();
  const safeBottomStyle = keyboardOpen
    ? undefined
    : { paddingBottom: "max(0px, calc(env(safe-area-inset-bottom, 0px) - 16px))" };

  const handleOpenDiff = useMemo(() => (onSelectPanel ? () => onSelectPanel("diff") : undefined), [onSelectPanel]);
  const handleOpenFiles = useMemo(() => (onSelectPanel ? () => onSelectPanel("files") : undefined), [onSelectPanel]);
  const handleOpenPaired = useMemo(() => (onSelectPanel ? () => onSelectPanel("paired") : undefined), [onSelectPanel]);

  const handleThumbBack = useCallback(() => {
    if (view === "diff" && selectedFilePath) {
      onCloseFile();
    } else {
      onBackToAgent();
    }
  }, [onBackToAgent, onCloseFile, selectedFilePath, view]);

  // Left-edge swipe-right returns from Diff file -> Diff list -> Chat (or Files/Paired/Plugin -> Chat).
  useEdgeSwipe({
    edge: "left",
    enabled: view !== "agent",
    onSwipe: handleThumbBack,
    blurOnSwipe: true,
  });

  // Right-edge swipe-left in Chat jumps straight to Diff when supported.
  const canSwipeToDiff =
    view === "agent" &&
    activeSession?.view !== "structured" &&
    mobileAgentView !== "terminal" &&
    Boolean(canUseDiff && onSelectPanel);
  const swipeToDiff = useCallback(() => {
    onSelectPanel?.("diff");
  }, [onSelectPanel]);
  useEdgeSwipe({
    edge: "right",
    enabled: canSwipeToDiff,
    onSwipe: swipeToDiff,
    blurOnSwipe: true,
  });

  const showThumbBackPill = hideMobileHeader && view !== "agent" && !keyboardOpen;
  const backPillToDiffList = view === "diff" && Boolean(selectedFilePath);

  return (
    <div className="flex-1 flex flex-col min-h-0 min-w-0">
      {!hideMobileHeader && view !== "agent" && (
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
            <MobileAgentPane
              session={activeSession!}
              sessions={terminalSessions}
              persistent={webSettings.persistentTerminals}
              maxPersistentTerminals={webSettings.maxPersistentTerminals}
              active={view === "agent"}
              hideMobileHeader={hideMobileHeader}
              mobileAgentView={mobileAgentView}
              onMobileAgentViewChange={onMobileAgentViewChange}
              onSessionStarted={onSessionStarted}
              canUseDiff={canUseDiff}
              diffCount={diffCount ?? diffFiles.length}
              canUseTerminal={canUseTerminal}
              onOpenDiff={handleOpenDiff}
              onOpenFiles={handleOpenFiles}
              onOpenPairedTerminal={handleOpenPaired}
              onOpenSessionActions={onOpenSessionActions}
              onOpenChannels={onOpenDrawer}
              chatUnreadCount={chatUnreadCount ?? activeSession?.chat_unread ?? 0}
              onOpenAgentChat={onOpenAgentChat}
              nextAttentionSession={nextAttentionSession}
              onJumpToAttention={onJumpToAttention}
            />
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
            data-no-swipe-drawer="true"
            style={safeBottomStyle}
          >
            <PairedShellPane session={activeSession} sessionId={activeSessionId} active={view === "paired"} />
          </div>
        )}

        {view === "diff" && (
          // Reserve the bottom home-indicator inset here (the App root no longer
          // does; see index.css .safe-area-inset) so the last diff row clears it.
          <div
            className="absolute inset-0 z-10 flex flex-col min-h-0 overflow-hidden bg-surface-900 animate-fade-in overscroll-y-contain"
            style={safeBottomStyle}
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

        {view === "files" && (
          <div
            className="absolute inset-0 z-10 flex flex-col min-h-0 overflow-hidden bg-surface-900 animate-fade-in overscroll-y-contain"
            data-testid="mobile-files-layer"
            style={safeBottomStyle}
          >
            <Suspense fallback={null}>
              <FilesPane key={activeSessionId ?? "none"} sessionId={activeSessionId} />
            </Suspense>
          </div>
        )}

        {activePluginPane && (
          // Reserve the bottom home-indicator inset here too (see the diff and
          // paired wrappers); the App root no longer does. Collapses to 0 with
          // the keyboard open and on desktop.
          <div
            className="absolute inset-0 z-10 flex flex-col min-h-0 overflow-hidden bg-surface-900 animate-fade-in overscroll-y-contain"
            data-testid="mobile-plugin-layer"
            style={safeBottomStyle}
          >
            <PluginPaneBody entry={activePluginPane.entry} />
          </div>
        )}

        {/* Bottom thumb-zone return pill for sub-views (Diff, Files, Paired, Plugin) */}
        {showThumbBackPill && (
          <button
            type="button"
            onClick={handleThumbBack}
            aria-label={backPillToDiffList ? "Back to diff list" : "Back to chat"}
            data-testid="mobile-thumb-back-to-chat"
            className={`mobile-tap mobile-thumb-glass absolute z-20 inline-flex min-h-[44px] items-center gap-1.5 rounded-full border border-surface-600/80 px-3.5 text-xs font-semibold text-text-primary shadow-lg active:scale-95 transition-transform cursor-pointer ${
              view === "paired"
                ? "bottom-[4.25rem] left-3"
                : "bottom-[max(0.75rem,calc(env(safe-area-inset-bottom,0px)-8px))] right-3"
            }`}
          >
            <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
            <span>{backPillToDiffList ? "Diff" : "Chat"}</span>
          </button>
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
