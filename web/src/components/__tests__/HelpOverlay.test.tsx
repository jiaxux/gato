// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HelpOverlay } from "../HelpOverlay";

afterEach(cleanup);

describe("HelpOverlay", () => {
  it("renders Dashboard, Terminal, and Mobile gestures shortcut sections and closes on backdrop or close button", () => {
    const onClose = vi.fn();
    const { container } = render(<HelpOverlay onClose={onClose} />);

    expect(screen.getByText("Help")).toBeTruthy();
    expect(screen.getByText("Dashboard")).toBeTruthy();
    expect(screen.getByText("Terminal")).toBeTruthy();
    expect(screen.getByText("Mobile gestures")).toBeTruthy();

    // Clicking inside the dialog does not close.
    fireEvent.click(screen.getByText("Dashboard"));
    expect(onClose).not.toHaveBeenCalled();

    // Clicking the close button closes.
    fireEvent.click(screen.getByRole("button"));
    expect(onClose).toHaveBeenCalledTimes(1);

    // Clicking the backdrop closes.
    fireEvent.click(container.firstElementChild!);
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});
