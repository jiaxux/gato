// @vitest-environment jsdom
//
// Unit coverage for SettingsView's `resolveSelectedProfile` helper. This is
// the post-mount-fetch decision that closes the race where a user-set
// selection would otherwise be silently reverted by the unconditional
// `setSelectedProfile(active.name)` the helper replaced.
//
// The full end-to-end behavior is asserted by the mocked Playwright spec
// `web/tests/profile-lifecycle.spec.ts`. This test focuses on the
// branch logic.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("../../lib/api", () => ({
  fetchProfiles: vi.fn(),
  fetchPlugins: vi.fn(),
  fetchSettings: vi.fn(),
  getSettingsSchema: vi.fn(),
  updateProfileSettings: vi.fn(),
  updateTheme: vi.fn(),
  fetchThemes: vi.fn(),
  setDefaultProfile: vi.fn(),
  createProfile: vi.fn(),
  renameProfile: vi.fn(),
  deleteProfile: vi.fn(),
}));

import * as api from "../../lib/api";
import { SettingsView, buildSidebar, pluginPageTabId, resolveSelectedProfile } from "../SettingsView";

// Story #1: the web sidebar divider/tab order mirrors the TUI grouping
// (categories_for_scope() in src/tui/settings/mod.rs) so muscle memory carries
// across surfaces. Asserting the pure config is more robust than querying the
// DOM, which renders the same list twice (mobile strip + desktop nav).
describe("buildSidebar", () => {
  it("matches the TUI grouping order, with Profiles pinned first", () => {
    // Strip the Profiles tab's icon (a ReactNode) so the order assertion stays
    // a plain structural compare; the icon presence is asserted separately.
    const order = buildSidebar().map((item) =>
      item.kind === "tab" ? { kind: item.kind, id: item.id, label: item.label } : item,
    );
    expect(order).toEqual([
      { kind: "tab", id: "profiles", label: "Profiles" },
      { kind: "divider", label: "Appearance" },
      { kind: "tab", id: "theme", label: "Theme" },
      { kind: "tab", id: "diff", label: "Diff" },
      { kind: "divider", label: "Sessions" },
      { kind: "tab", id: "session", label: "Session" },
      { kind: "tab", id: "structured-view", label: "Structured view" },
      { kind: "tab", id: "mcp", label: "MCP servers" },
      { kind: "tab", id: "skills", label: "Skills" },
      { kind: "divider", label: "Environment" },
      { kind: "tab", id: "sandbox", label: "Sandbox" },
      { kind: "tab", id: "worktree", label: "Worktree" },
      { kind: "tab", id: "tmux", label: "Tmux" },
      { kind: "divider", label: "Notifications" },
      { kind: "tab", id: "sound", label: "Sound" },
      { kind: "tab", id: "notifications", label: "Notifications" },
      { kind: "divider", label: "Web Dashboard" },
      { kind: "tab", id: "panels", label: "Panels" },
      { kind: "tab", id: "terminal", label: "Terminal" },
      { kind: "tab", id: "security", label: "Security" },
      { kind: "tab", id: "devices", label: "Devices" },
      { kind: "divider", label: "System" },
      { kind: "tab", id: "updates", label: "Updates" },
      { kind: "tab", id: "telemetry", label: "Telemetry" },
      { kind: "tab", id: "logging", label: "Logging" },
      { kind: "tab", id: "plugins", label: "Plugins" },
      { kind: "tab", id: "cityhall", label: "CityHall" },
    ]);
  });

  it("gives the Profiles tab an icon", () => {
    const profiles = buildSidebar().find((item) => item.kind === "tab" && item.id === "profiles");
    expect(profiles && "icon" in profiles && profiles.icon).toBeTruthy();
  });
});

describe("resolveSelectedProfile", () => {
  it("preserves the current selection when it still exists in the profile list", () => {
    const profiles = [
      { name: "default", is_default: true },
      { name: "work", is_default: false },
    ];
    expect(resolveSelectedProfile("work", profiles)).toBe("work");
  });

  it("preserves the current selection even when it is the default-flagged profile", () => {
    const profiles = [
      { name: "default", is_default: true },
      { name: "work", is_default: false },
    ];
    expect(resolveSelectedProfile("default", profiles)).toBe("default");
  });

  it("falls back to the default-flagged profile when the current selection was deleted", () => {
    const profiles = [
      { name: "default", is_default: false },
      { name: "work", is_default: true },
    ];
    expect(resolveSelectedProfile("scratch", profiles)).toBe("work");
  });

  it("falls back to the literal 'default' string when neither current nor default-flagged exists", () => {
    const profiles = [{ name: "scratch", is_default: false }];
    expect(resolveSelectedProfile("missing", profiles)).toBe("default");
  });

  it("falls back to 'default' on an empty profile list (boundary)", () => {
    expect(resolveSelectedProfile("anything", [])).toBe("default");
  });
});

describe("SettingsView P0/P1 regressions", () => {
  const PROFILES = [
    { name: "default", is_default: true },
    { name: "work", is_default: false },
  ];
  const SCHEMA = [
    {
      section: "sound",
      field: "enabled",
      category: "Sound",
      label: "Sound Enabled",
      description: "",
      widget: { kind: "toggle" as const },
      web_write: { policy: "allow" as const },
      profile_overridable: true,
      validation: { rule: "none" as const },
      advanced: false,
    },
    {
      section: "theme",
      field: "name",
      category: "Theme",
      label: "Theme Name",
      description: "",
      widget: { kind: "custom" as const, id: "theme-name" },
      web_write: { policy: "allow" as const },
      profile_overridable: false,
      validation: { rule: "none" as const },
      advanced: false,
    },
  ];

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.fetchProfiles).mockResolvedValue(PROFILES);
    vi.mocked(api.fetchPlugins).mockResolvedValue({
      plugins: [
        {
          id: "acme.demo",
          name: "Acme Demo",
          version: "1.0.0",
          description: "",
          enabled: true,
          builtin: false,
          source: null,
          validation: "featured",
          capabilities: [],
          granted: true,
          needs_reapproval: false,
          ui_contributions: [{ slot: "settings-page", id: "main" }],
          icon: null,
          icon_asset_url: null,
        },
      ],
      load_errors: [],
    } as never);
    vi.mocked(api.getSettingsSchema).mockResolvedValue(SCHEMA as never);
    vi.mocked(api.fetchSettings).mockImplementation(async (profile) =>
      profile === "work" ? ({ sound: { enabled: true }, theme: { name: "dark" } } as never) : ({ sound: { enabled: false }, theme: { name: "light" } } as never),
    );
    vi.mocked(api.updateProfileSettings).mockResolvedValue(true);
    vi.mocked(api.updateTheme).mockResolvedValue(true);
    vi.mocked(api.fetchThemes).mockResolvedValue(["dark", "light"]);
  });

  afterEach(cleanup);

  it("resolves ?profile=missing to default without snapping back to 'missing' on re-render", async () => {
    const { container, rerender } = render(
      <SettingsView
        onClose={vi.fn()}
        tab="sound"
        onSelectTab={vi.fn()}
        onServerAboutRefresh={vi.fn()}
        profile="missing"
      />,
    );

    await screen.findByText("Sound Enabled");
    const select = container.querySelector('[data-testid="settings-header"] select') as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe("default"));

    // Re-rendering with the unchanged prop `profile="missing"` must keep `"default"`.
    rerender(
      <SettingsView
        onClose={vi.fn()}
        tab="sound"
        onSelectTab={vi.fn()}
        onServerAboutRefresh={vi.fn()}
        profile="missing"
      />,
    );
    expect(select.value).toBe("default");
    expect(vi.mocked(api.fetchSettings)).toHaveBeenLastCalledWith("default");
  });

  it("does not let a failed save on profile A overwrite profile B's settings after switching", async () => {
    let resolveSaveA!: (ok: boolean) => void;
    vi.mocked(api.updateProfileSettings).mockImplementationOnce(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSaveA = resolve;
        }),
    );

    const { container } = render(
      <SettingsView onClose={vi.fn()} tab="sound" onSelectTab={vi.fn()} onServerAboutRefresh={vi.fn()} />,
    );

    await screen.findByText("Sound Enabled");
    await waitFor(() => {
      const sw = container.querySelector('button[role="switch"]');
      expect(sw?.getAttribute("aria-checked")).toBe("false");
    });

    // Trigger save on "default" (profile A), which stays pending.
    fireEvent.click(container.querySelector('button[role="switch"]')!);
    await waitFor(() => expect(vi.mocked(api.updateProfileSettings)).toHaveBeenCalledWith("default", { sound: { enabled: true } }));

    // Switch to "work" (profile B), whose sound.enabled is true.
    const profileSelect = container.querySelector('[data-testid="settings-header"] select') as HTMLSelectElement;
    fireEvent.change(profileSelect, { target: { value: "work" } });
    await waitFor(() => expect(vi.mocked(api.fetchSettings)).toHaveBeenCalledWith("work"));
    await waitFor(() => {
      expect(container.querySelector('button[role="switch"]')?.getAttribute("aria-checked")).toBe("true");
    });

    const fetchCallsBeforeFailure = vi.mocked(api.fetchSettings).mock.calls.length;

    // Now profile A's save fails: must NOT rollback-fetch profile A or overwrite profile B.
    await act(async () => {
      resolveSaveA(false);
    });
    await Promise.resolve();

    expect(vi.mocked(api.fetchSettings).mock.calls.length).toBe(fetchCallsBeforeFailure);
    expect(container.querySelector('button[role="switch"]')?.getAttribute("aria-checked")).toBe("true");
    expect(screen.queryByTestId("settings-header-save-error")).toBeNull();
  });

  it("blocks plugin-page: routes and excludes terminal hits from SettingsSearch in CityHall mode", async () => {
    render(
      <SettingsView
        onClose={vi.fn()}
        tab={pluginPageTabId("acme.demo", "main")}
        onSelectTab={vi.fn()}
        onServerAboutRefresh={vi.fn()}
        cityhall
      />,
    );

    // Clamps to Theme instead of loading/rendering the plugin settings page.
    await screen.findByText("Theme Name");
    expect(vi.mocked(api.fetchPlugins)).not.toHaveBeenCalled();

    // SettingsSearch must exclude terminal hits in CityHall mode while keeping UI font.
    const searchInput = screen.getByPlaceholderText("Search settings...");
    fireEvent.change(searchInput, { target: { value: "font" } });
    expect(screen.getByTestId("settings-search-hit-theme-ui_font_family")).toBeTruthy();
    expect(screen.queryByTestId("settings-search-hit-terminal-terminal_font_family")).toBeNull();
    expect(screen.queryByTestId("settings-search-hit-terminal-terminal_font_size")).toBeNull();
    expect(screen.queryByTestId("settings-search-hit-terminal-terminal_line_height")).toBeNull();
  });
});
