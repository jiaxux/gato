// @vitest-environment jsdom
//
// Unit tests for DiffPane: comments banner gating, plugin detail badge gating
// on sessionId, and prop wiring into DiffFileList.

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RepoBase, RichDiffFile, SessionResponse } from "../../lib/types";

const captured = vi.hoisted(() => ({
  fileListProps: null as Record<string, unknown> | null,
}));

vi.mock("../diff/DiffFileList", () => ({
  DiffFileList: (props: Record<string, unknown>) => {
    captured.fileListProps = props;
    return <div data-testid="diff-file-list" />;
  },
}));

vi.mock("../diff/comments/CommentsBanner", () => ({
  CommentsBanner: ({
    count,
    sendEnabled,
    onSend,
    onDiscardAll,
  }: {
    count: number;
    sendEnabled: boolean;
    onSend: () => void;
    onDiscardAll: () => void;
  }) => (
    <div data-testid="comments-banner" data-count={count} data-send-enabled={String(sendEnabled)}>
      <button onClick={onSend}>send</button>
      <button onClick={onDiscardAll}>discard</button>
    </div>
  ),
}));

vi.mock("../plugin/PluginSlots", () => ({
  PluginDetailBadges: ({ sessionId }: { sessionId: string }) => (
    <div data-testid="plugin-detail-badges" data-session-id={sessionId} />
  ),
}));

import { DiffPane } from "../DiffPane";

afterEach(() => {
  cleanup();
  captured.fileListProps = null;
});

function makeSession(overrides: Partial<SessionResponse> = {}): SessionResponse {
  return {
    id: "s1",
    title: "Session 1",
    project_path: "/proj",
    main_repo_path: "/main-repo",
    base_branch_override: "develop",
    ...overrides,
  } as SessionResponse;
}

const sampleFiles: RichDiffFile[] = [
  { path: "src/app.ts", old_path: null, status: "modified", additions: 2, deletions: 1 },
];
const sampleBases: RepoBase[] = [{ base_branch: "main", repo_path: "/main-repo" }];

function renderPane(overrides: Partial<React.ComponentProps<typeof DiffPane>> = {}) {
  const onSelectFile = vi.fn();
  const onDiffRefresh = vi.fn();
  const onOpenSendDialog = vi.fn();
  const onDiscardAllComments = vi.fn();
  render(
    <DiffPane
      session={makeSession()}
      sessionId="s1"
      files={sampleFiles}
      perRepoBases={sampleBases}
      warning={null}
      filesLoading={false}
      selectedFilePath={null}
      selectedRepoName={undefined}
      onSelectFile={onSelectFile}
      onDiffRefresh={onDiffRefresh}
      commentsEnabled={false}
      commentsCount={0}
      commentsSendEnabled={true}
      commentsSendDisabledReason=""
      onOpenSendDialog={onOpenSendDialog}
      onDiscardAllComments={onDiscardAllComments}
      {...overrides}
    />,
  );
  return { onSelectFile, onDiffRefresh, onOpenSendDialog, onDiscardAllComments };
}

describe("DiffPane", () => {
  it("hides CommentsBanner when commentsEnabled is false or commentsCount is 0", () => {
    renderPane({ commentsEnabled: false, commentsCount: 3 });
    expect(screen.queryByTestId("comments-banner")).toBeNull();
    cleanup();

    renderPane({ commentsEnabled: true, commentsCount: 0 });
    expect(screen.queryByTestId("comments-banner")).toBeNull();
  });

  it("shows CommentsBanner and forwards send/discard callbacks when enabled with comments", () => {
    const { onOpenSendDialog, onDiscardAllComments } = renderPane({
      commentsEnabled: true,
      commentsCount: 2,
      commentsSendEnabled: true,
    });
    const banner = screen.getByTestId("comments-banner");
    expect(banner.getAttribute("data-count")).toBe("2");
    expect(banner.getAttribute("data-send-enabled")).toBe("true");

    fireEvent.click(screen.getByText("send"));
    fireEvent.click(screen.getByText("discard"));
    expect(onOpenSendDialog).toHaveBeenCalledTimes(1);
    expect(onDiscardAllComments).toHaveBeenCalledTimes(1);
  });

  it("gates PluginDetailBadges on sessionId", () => {
    renderPane({ sessionId: "s1" });
    expect(screen.getByTestId("plugin-detail-badges").getAttribute("data-session-id")).toBe("s1");
    cleanup();

    renderPane({ session: null, sessionId: null });
    expect(screen.queryByTestId("plugin-detail-badges")).toBeNull();
  });

  it("forwards main_repo_path (falling back to project_path) and baseBranchOverride to DiffFileList", () => {
    const { onDiffRefresh } = renderPane({
      session: makeSession({ main_repo_path: "/main", project_path: "/proj", base_branch_override: "release" }),
    });
    expect(captured.fileListProps?.repoPath).toBe("/main");
    expect(captured.fileListProps?.baseBranchOverride).toBe("release");
    expect(captured.fileListProps?.onBaseBranchChanged).toBe(onDiffRefresh);
    cleanup();

    renderPane({
      session: makeSession({ main_repo_path: null, project_path: "/proj", base_branch_override: null }),
    });
    expect(captured.fileListProps?.repoPath).toBe("/proj");
    expect(captured.fileListProps?.baseBranchOverride).toBeNull();
  });
});
