// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { getWebSettingsSnapshot, notifyWebSettingsExternalChange, useWebSettings } from "./useWebSettings";

beforeEach(() => {
  window.localStorage.clear();
  notifyWebSettingsExternalChange();
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  notifyWebSettingsExternalChange();
});

describe("useWebSettings", () => {
  it("persists updates and returns a stable reference when storage is unchanged", () => {
    const { result, rerender } = renderHook(() => useWebSettings());
    const initial = result.current.settings;
    rerender();
    expect(result.current.settings).toBe(initial);

    act(() => {
      result.current.update({ desktopFontSize: 18, sidebarCompact: true });
    });
    expect(result.current.settings.desktopFontSize).toBe(18);
    expect(result.current.settings.sidebarCompact).toBe(true);
    expect(getWebSettingsSnapshot().desktopFontSize).toBe(18);
  });

  it("resets subscribers back to defaults when aoe-web-settings is removed and notifyWebSettingsExternalChange runs", () => {
    const { result } = renderHook(() => useWebSettings());
    act(() => {
      result.current.update({ desktopFontSize: 20, sidebarCompact: true });
    });
    expect(result.current.settings.desktopFontSize).toBe(20);
    expect(result.current.settings.sidebarCompact).toBe(true);

    // Out-of-band removal (e.g. server sync / storage clear).
    window.localStorage.removeItem("aoe-web-settings");
    act(() => {
      notifyWebSettingsExternalChange();
    });

    expect(result.current.settings.desktopFontSize).toBe(14);
    expect(result.current.settings.sidebarCompact).toBe(false);
  });
});
