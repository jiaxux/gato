// @vitest-environment jsdom
//
// Contract test for the per-setting command-palette entries (#2108). Asserts
// schema -> entry generation (local_only, plugin:*, and non-web sections
// omitted), that writable profile_overridable toggles flip inline through the
// default profile, global-only toggles route through updateSettings, and that
// non-toggle widgets, elevation toggles, and read-only mode produce jumps.

import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderHook, waitFor } from "@testing-library/react";
import { useSettingsCommands } from "../useSettingsCommands";
import type { SettingsFieldDescriptor, SettingsWidget, SettingsWebWritePolicy } from "../../lib/types";

vi.mock("../../lib/api", () => ({
  getSettingsSchema: vi.fn(),
  fetchProfiles: vi.fn(),
  fetchSettings: vi.fn(),
  updateProfileSettings: vi.fn(),
  updateSettings: vi.fn(),
}));
vi.mock("../../lib/toastBus", () => ({
  reportInfo: vi.fn(),
  reportError: vi.fn(),
}));

import {
  fetchProfiles,
  fetchSettings,
  getSettingsSchema,
  updateProfileSettings,
  updateSettings,
} from "../../lib/api";

function field(
  section: string,
  name: string,
  widget: SettingsWidget,
  web_write: SettingsWebWritePolicy,
  profile_overridable = true,
): SettingsFieldDescriptor {
  return {
    section,
    field: name,
    category: section,
    label: `${section}.${name}`,
    description: "",
    widget,
    web_write,
    profile_overridable,
    validation: { rule: "none" },
    advanced: false,
  };
}

const SCHEMA: SettingsFieldDescriptor[] = [
  field("session", "live_send", { kind: "toggle" }, { policy: "allow" }, true),
  field("worktree", "auto_cleanup", { kind: "toggle" }, { policy: "allow" }, false),
  field("sandbox", "privileged", { kind: "toggle" }, { policy: "requires_elevation", reason: "x" }),
  field("acp", "replay", { kind: "select", options: [] }, { policy: "allow" }),
  field("session", "secret", { kind: "toggle" }, { policy: "local_only", reason: "x" }),
  field("plugin:acme", "enabled_feature", { kind: "toggle" }, { policy: "allow" }, false),
  field("hooks", "on_create", { kind: "text" }, { policy: "allow" }, true),
];

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(getSettingsSchema).mockResolvedValue(SCHEMA);
  vi.mocked(fetchProfiles).mockResolvedValue([{ name: "main", is_default: true }]);
  vi.mocked(fetchSettings).mockResolvedValue({
    session: { live_send: false },
    worktree: { auto_cleanup: true },
  } as never);
  vi.mocked(updateProfileSettings).mockResolvedValue(true);
  vi.mocked(updateSettings).mockResolvedValue(true);
});

function render(overrides: Partial<Parameters<typeof useSettingsCommands>[0]> = {}) {
  const onOpenSettingsTab = vi.fn();
  const hook = renderHook((args: Parameters<typeof useSettingsCommands>[0]) => useSettingsCommands(args), {
    initialProps: { open: true, readOnly: false, onOpenSettingsTab, ...overrides },
  });
  return { ...hook, onOpenSettingsTab };
}

describe("useSettingsCommands", () => {
  it("generates one Settings entry per web-backed writable field, omitting local_only, plugin:*, and non-web sections", async () => {
    const { result } = render();
    await waitFor(() => expect(result.current.length).toBe(4));
    const ids = result.current.map((a) => a.id);
    expect(ids).toContain("setting:session.live_send");
    expect(ids).toContain("setting:worktree.auto_cleanup");
    expect(ids).toContain("setting:sandbox.privileged");
    expect(ids).toContain("setting:acp.replay");
    expect(ids).not.toContain("setting:session.secret");
    expect(ids).not.toContain("setting:plugin:acme.enabled_feature");
    expect(ids).not.toContain("setting:hooks.on_create");
    expect(result.current.every((a) => a.group === "Settings")).toBe(true);
  });

  it("flips a profile-overridable toggle inline through updateProfileSettings", async () => {
    const { result } = render();
    await waitFor(() => expect(result.current.length).toBe(4));
    const toggle = result.current.find((a) => a.id === "setting:session.live_send");
    expect(toggle?.subtitle).toBe("Off · main");
    toggle?.perform();
    await waitFor(() => expect(updateProfileSettings).toHaveBeenCalledWith("main", { session: { live_send: true } }));
    expect(updateSettings).not.toHaveBeenCalled();
    await waitFor(() => {
      expect(result.current.find((a) => a.id === "setting:session.live_send")?.subtitle).toBe("On · main");
    });
  });

  it("labels a global-only toggle as Global and writes through global updateSettings", async () => {
    const { result } = render();
    await waitFor(() => expect(result.current.length).toBe(4));
    const toggle = result.current.find((a) => a.id === "setting:worktree.auto_cleanup");
    expect(toggle?.subtitle).toBe("On · Global");
    toggle?.perform();
    await waitFor(() => expect(updateSettings).toHaveBeenCalledWith({ worktree: { auto_cleanup: false } }));
    expect(updateProfileSettings).not.toHaveBeenCalled();
  });

  it("jumps for non-toggle widgets and elevation toggles, never writing", async () => {
    const { result, onOpenSettingsTab } = render();
    await waitFor(() => expect(result.current.length).toBe(4));
    result.current.find((a) => a.id === "setting:acp.replay")?.perform();
    expect(onOpenSettingsTab).toHaveBeenCalledWith("structured-view");
    result.current.find((a) => a.id === "setting:sandbox.privileged")?.perform();
    expect(onOpenSettingsTab).toHaveBeenCalledWith("sandbox");
    expect(updateProfileSettings).not.toHaveBeenCalled();
    expect(updateSettings).not.toHaveBeenCalled();
  });

  it("turns every toggle into a jump in read-only mode", async () => {
    const { result, onOpenSettingsTab } = render({ readOnly: true });
    await waitFor(() => expect(result.current.length).toBe(4));
    result.current.find((a) => a.id === "setting:session.live_send")?.perform();
    expect(onOpenSettingsTab).toHaveBeenCalledWith("session");
    expect(updateProfileSettings).not.toHaveBeenCalled();
    expect(updateSettings).not.toHaveBeenCalled();
  });
});
