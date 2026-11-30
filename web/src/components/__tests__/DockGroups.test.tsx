// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FileDiff, SquareTerminal } from "lucide-react";
import { DockGroups } from "../DockGroups";

afterEach(cleanup);

const descriptorFor = (id: string) =>
  id === "diff"
    ? { title: "Diff", icon: FileDiff }
    : { title: "Terminal", icon: SquareTerminal };

describe("DockGroups", () => {
  it("returns null when groups is empty", () => {
    const { container } = render(
      <DockGroups
        location="right"
        groups={[]}
        descriptorFor={descriptorFor}
        renderBody={(id) => <div>body:{id}</div>}
        onActivate={vi.fn()}
        onClose={vi.fn()}
        onMove={vi.fn()}
      />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("stacks right-dock groups vertically and lays bottom-dock groups out horizontally", () => {
    const groups = [
      { group: 0, tabs: ["diff"], active: "diff" },
      { group: 1, tabs: ["terminal:0"], active: "terminal:0" },
    ];
    const { container, rerender } = render(
      <DockGroups
        location="right"
        groups={groups}
        descriptorFor={descriptorFor}
        renderBody={(id) => <div>body:{id}</div>}
        onActivate={vi.fn()}
        onClose={vi.fn()}
        onMove={vi.fn()}
      />,
    );
    expect(container.firstElementChild?.className).toContain("flex-col");
    expect(screen.getByText("body:diff")).toBeTruthy();
    expect(screen.getByText("body:terminal:0")).toBeTruthy();

    rerender(
      <DockGroups
        location="bottom"
        groups={groups}
        descriptorFor={descriptorFor}
        renderBody={(id) => <div>body:{id}</div>}
        onActivate={vi.fn()}
        onClose={vi.fn()}
        onMove={vi.fn()}
      />,
    );
    expect(container.firstElementChild?.className).toContain("flex-row");
  });
});
