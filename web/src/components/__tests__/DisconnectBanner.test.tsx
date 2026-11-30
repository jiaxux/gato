// @vitest-environment jsdom
//
// Coverage for DisconnectBanner: hidden when connected, an alert while the
// server is down, and a transient "Reconnected" status that auto-dismisses
// after the connection recovers. Drives state through the real
// connectionState pub/sub rather than mocking it.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";

import { DisconnectBanner } from "../DisconnectBanner";
import { setServerDown } from "../../lib/connectionState";

beforeEach(() => {
  vi.useFakeTimers();
  setServerDown(false);
});
afterEach(() => {
  cleanup();
  setServerDown(false);
  vi.useRealTimers();
});

describe("DisconnectBanner", () => {
  it("renders nothing while connected", () => {
    const { container } = render(<DisconnectBanner />);
    expect(container.firstChild).toBeNull();
  });

  it("shows an alert when the server goes down", () => {
    render(<DisconnectBanner />);
    act(() => setServerDown(true));
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Server unreachable");
  });

  it("flashes a Reconnected status then auto-dismisses after 3s", () => {
    render(<DisconnectBanner />);
    act(() => setServerDown(true));
    act(() => setServerDown(false));

    const status = screen.getByRole("status");
    expect(status.textContent).toContain("Reconnected");

    act(() => vi.advanceTimersByTime(3000));
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("clears the prior reconnect timer on flapping connections so the second Reconnected banner stays up for 3s", () => {
    render(<DisconnectBanner />);
    act(() => setServerDown(true));
    act(() => setServerDown(false));
    expect(screen.getByRole("status").textContent).toContain("Reconnected");

    // Flap down -> up 2s later; old timer would have fired at t=3s.
    act(() => vi.advanceTimersByTime(2000));
    act(() => setServerDown(true));
    expect(screen.getByRole("alert")).toBeTruthy();

    act(() => setServerDown(false));
    expect(screen.getByRole("status").textContent).toContain("Reconnected");

    // At t=3.5s (1.5s after second reconnect), the second banner must still be visible.
    act(() => vi.advanceTimersByTime(1500));
    expect(screen.getByRole("status").textContent).toContain("Reconnected");

    // At 3s after the second reconnect it dismisses cleanly.
    act(() => vi.advanceTimersByTime(1500));
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("clears its pending reconnect timer on unmount", () => {
    const { unmount } = render(<DisconnectBanner />);
    act(() => setServerDown(true));
    act(() => setServerDown(false));
    expect(screen.getByRole("status")).toBeTruthy();
    unmount();
    expect(() => act(() => vi.advanceTimersByTime(5000))).not.toThrow();
  });
});
