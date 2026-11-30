// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { useWelcomePhase } from "../useWelcomePhase";

beforeEach(() => {
  window.localStorage.clear();
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

describe("useWelcomePhase", () => {
  it("stays pending until autoLaunchReady and tourSeenKnown, then shows and dismisses cleanly", () => {
    const { result, rerender } = renderHook(
      (props: { ready: boolean; known: boolean; tourSeen: boolean }) =>
        useWelcomePhase({
          scope: "dashboard",
          readOnly: false,
          autoLaunchReady: props.ready,
          tourSeen: props.tourSeen,
          tourSeenKnown: props.known,
        }),
      { initialProps: { ready: false, known: false, tourSeen: false } },
    );

    expect(result.current.showWelcome).toBe(false);
    expect(result.current.resolved).toBe(false);

    rerender({ ready: true, known: true, tourSeen: false });
    expect(result.current.showWelcome).toBe(true);
    expect(result.current.resolved).toBe(false);

    act(() => {
      result.current.dismissWelcome();
    });
    expect(result.current.showWelcome).toBe(false);
    expect(result.current.resolved).toBe(true);
    expect(window.localStorage.getItem("aoe-welcome-seen")).toBe("1");
  });

  it("skips straight to resolved when tourSeen is already true", () => {
    const { result } = renderHook(() =>
      useWelcomePhase({
        scope: "dashboard",
        readOnly: false,
        autoLaunchReady: true,
        tourSeen: true,
        tourSeenKnown: true,
      }),
    );
    expect(result.current.showWelcome).toBe(false);
    expect(result.current.resolved).toBe(true);
  });
});
