// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Puzzle } from "lucide-react";
import type { ReactNode } from "react";

let capturedHandlers: {
  onDragStart?: (e: unknown) => void;
  onDragOver?: (e: unknown) => void;
  onDragEnd?: (e: unknown) => void;
} = {};

vi.mock("@dnd-kit/core", () => ({
  DndContext: ({
    children,
    onDragStart,
    onDragOver,
    onDragEnd,
  }: {
    children: ReactNode;
    onDragStart?: (e: unknown) => void;
    onDragOver?: (e: unknown) => void;
    onDragEnd?: (e: unknown) => void;
  }) => {
    capturedHandlers = { onDragStart, onDragOver, onDragEnd };
    return <div>{children}</div>;
  },
  DragOverlay: ({ children }: { children: ReactNode }) => <div data-testid="drag-overlay">{children}</div>,
  MeasuringStrategy: { Always: "always" },
  MouseSensor: {},
  TouchSensor: {},
  pointerWithin: () => [],
  useDroppable: () => ({ setNodeRef: () => {}, isOver: false }),
  useSensor: () => ({}),
  useSensors: () => [],
}));

import { PaneDndController } from "../PaneDndController";
import { usePaneDnd } from "../paneDnd";

afterEach(() => {
  cleanup();
  capturedHandlers = {};
});

describe("PaneDndController", () => {
  it("preserves dropTarget state identity across redundant onDragOver ticks and renders iconAssetUrl in DragOverlay", () => {
    let consumerRenders = 0;
    function Consumer() {
      const { dropTarget } = usePaneDnd();
      consumerRenders += 1;
      return <div data-testid="target">{dropTarget ? `${dropTarget.dock}:${dropTarget.group}:${dropTarget.index}` : "none"}</div>;
    }

    render(
      <PaneDndController
        groupsByDock={{
          right: [{ group: 0, tabs: ["plugin:acme:pr", "diff"] }],
          bottom: [],
        }}
        descriptorFor={() => ({
          title: "GitHub PR",
          icon: Puzzle,
          iconAssetUrl: "/api/plugins/acme/icon.svg",
        })}
        onPlaceTab={vi.fn()}
      >
        <Consumer />
      </PaneDndController>,
    );

    act(() => {
      capturedHandlers.onDragStart?.({
        active: { id: "plugin:acme:pr", data: { current: { type: "pane-tab", dock: "right", group: 0 } } },
      });
    });

    // DragOverlay renders the plugin's iconAssetUrl image.
    const overlay = screen.getByTestId("drag-overlay");
    const img = overlay.querySelector("img");
    expect(img).toBeTruthy();
    expect(img?.getAttribute("src")).toBe("/api/plugins/acme/icon.svg");

    const dragOverEvent = {
      active: {
        id: "plugin:acme:pr",
        rect: { current: { translated: { left: 100, top: 10, width: 20, height: 20 } } },
      },
      over: {
        id: "diff",
        rect: { left: 50, top: 10, width: 40, height: 20 },
        data: { current: { type: "pane-tab", dock: "right", group: 0 } },
      },
    };

    act(() => {
      capturedHandlers.onDragOver?.(dragOverEvent);
    });
    const rendersAfterFirstOver = consumerRenders;
    expect(screen.getByTestId("target").textContent).toBe("right:0:1");

    // Firing onDragOver repeatedly with the same resolved target must not re-render consumers.
    act(() => {
      capturedHandlers.onDragOver?.(dragOverEvent);
      capturedHandlers.onDragOver?.(dragOverEvent);
    });
    expect(consumerRenders).toBe(rendersAfterFirstOver);
  });
});
