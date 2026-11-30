// @vitest-environment jsdom
//
// Unit tests for TerminalConnectionBanners: connected silence, reconnecting
// countdown banner, exhausted-retry banner with manual Retry button, and idle
// disconnected state prior to budget exhaustion.

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TerminalConnectionBanners } from "../TerminalConnectionBanners";

afterEach(cleanup);

describe("TerminalConnectionBanners", () => {
  it("renders nothing while connected", () => {
    const { container } = render(
      <TerminalConnectionBanners
        connected={true}
        reconnecting={true}
        retryCount={7}
        retryCountdown={3}
        maxRetries={7}
        onRetry={vi.fn()}
      />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("renders the reconnecting countdown strip with attempt progress", () => {
    render(
      <TerminalConnectionBanners
        connected={false}
        reconnecting={true}
        retryCount={2}
        retryCountdown={4}
        maxRetries={7}
        onRetry={vi.fn()}
      />,
    );
    expect(screen.getByText("Reconnecting in 4s... (2/7)")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("renders Connection lost with a working Retry button when retry budget is exhausted", () => {
    const onRetry = vi.fn();
    render(
      <TerminalConnectionBanners
        connected={false}
        reconnecting={false}
        retryCount={7}
        retryCountdown={0}
        maxRetries={7}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText("Connection lost")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("renders nothing when disconnected before reconnecting or exhausting retries", () => {
    const { container } = render(
      <TerminalConnectionBanners
        connected={false}
        reconnecting={false}
        retryCount={0}
        retryCountdown={0}
        maxRetries={7}
        onRetry={vi.fn()}
      />,
    );
    expect(container.firstChild).toBeNull();
  });
});
