// @vitest-environment jsdom
//
// StructuredView forwards the active session's repo roots into
// AcpFileRefContext so the tool cards can render file paths
// repo-relative (#2143). The full component mounts the live ACP runtime
// (WebSocket worker), so we mock AcpRuntime down to a probe that reads
// the context and renders what it received. This pins the one-line
// provider plumbing that no other unit test exercises.

import { memo } from "react";
import { describe, expect, it, vi } from "vitest";
import { render } from "@testing-library/react";

import { useAcpFileRef } from "./AcpFileRefContext";
import { useClearAliases } from "../../lib/agentProfileContext";
import type { FileRefSession } from "../../lib/fileRef";

let fileRefProbeRenders = 0;
let aliasProbeRenders = 0;

const FileRefProbe = memo(function FileRefProbe() {
  fileRefProbeRenders += 1;
  const { fileRefSession } = useAcpFileRef();
  return <div data-testid="probe">{fileRefSession?.project_path ?? "none"}</div>;
});

const AliasProbe = memo(function AliasProbe() {
  aliasProbeRenders += 1;
  const aliases = useClearAliases();
  return <div data-testid="aliases">{aliases?.join(",") ?? "none"}</div>;
});

vi.mock("./AcpRuntime", () => ({
  SUBAGENT_TASK_NAME: "Task",
  TODO_GROUP_NAME: "Todos",
  TOOL_GROUP_NAME: "Tools",
  AcpRuntime: () => (
    <>
      <FileRefProbe />
      <AliasProbe />
    </>
  ),
}));

import { StructuredView } from "./StructuredView";

describe("StructuredView fileRef plumbing (#2143)", () => {
  it("provides the session repo roots through AcpFileRefContext", () => {
    const fileRefSession: FileRefSession = {
      id: "s1",
      project_path: "/Users/me/wt",
      main_repo_path: null,
      workspace_repos: [],
    };
    const { getByTestId } = render(
      <StructuredView
        sessionId="s1"
        acpWorkerState="running"
        tool="claude"
        archivedAt={null}
        snoozedUntil={null}
        fileRefSession={fileRefSession}
      />,
    );
    expect(getByTestId("probe").textContent).toBe("/Users/me/wt");
  });

  it("provides no session when none is passed", () => {
    const { getByTestId } = render(
      <StructuredView sessionId="s1" acpWorkerState="absent" tool="claude" archivedAt={null} snoozedUntil={null} />,
    );
    expect(getByTestId("probe").textContent).toBe("none");
  });

  it("value-memoizes fileRefSession and clearAliases across new-object session polls", () => {
    fileRefProbeRenders = 0;
    aliasProbeRenders = 0;
    const onOpenFileRef = vi.fn();
    const { rerender, getByTestId } = render(
      <StructuredView
        sessionId="s1"
        acpWorkerState="running"
        tool="claude"
        clearAliases={["/clear", "/new"]}
        archivedAt={null}
        snoozedUntil={null}
        onOpenFileRef={onOpenFileRef}
        fileRefSession={{
          id: "s1",
          project_path: "/Users/me/wt",
          main_repo_path: "/Users/me/repo",
          workspace_repos: [{ name: "web", source_path: "/Users/me/repo/web" }],
          artifact_dir: "/tmp/art",
        }}
      />,
    );
    expect(fileRefProbeRenders).toBe(1);
    expect(aliasProbeRenders).toBe(1);

    // Simulate a 3s /api/sessions poll delivering brand-new object & array
    // references with identical field values.
    rerender(
      <StructuredView
        sessionId="s1"
        acpWorkerState="running"
        tool="claude"
        clearAliases={["/clear", "/new"]}
        archivedAt={null}
        snoozedUntil={null}
        onOpenFileRef={onOpenFileRef}
        fileRefSession={{
          id: "s1",
          project_path: "/Users/me/wt",
          main_repo_path: "/Users/me/repo",
          workspace_repos: [{ name: "web", source_path: "/Users/me/repo/web" }],
          artifact_dir: "/tmp/art",
        }}
      />,
    );
    expect(fileRefProbeRenders).toBe(1);
    expect(aliasProbeRenders).toBe(1);
    expect(getByTestId("aliases").textContent).toBe("/clear,/new");
  });
});
