// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { TypographySettings } from "../TypographySettings";

vi.mock("../../../lib/fontDetect", () => ({
  UI_FONT_CANDIDATES: ["Inter", "SF Pro Text"],
  detectInstalledFonts: () => ["Inter"],
}));

const KEY = "aoe-web-settings";

function readStored(): Record<string, unknown> {
  const raw = window.localStorage.getItem(KEY);
  return raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
}

beforeEach(() => {
  window.localStorage.clear();
});

afterEach(cleanup);

describe("TypographySettings", () => {
  it("writes uiFontFamily when clicking a preset chip and updates live preview", () => {
    const { getByTestId } = render(<TypographySettings />);
    fireEvent.click(getByTestId("ui-font-preset-inter"));

    expect(readStored().uiFontFamily).toBe("Inter");
    expect((getByTestId("ui-font-preview") as HTMLElement).style.fontFamily).toContain("Inter");
    expect((screen.getByLabelText("UI font family") as HTMLInputElement).value).toBe("Inter");
  });

  it("supports custom UI font entry and resetting back to default", () => {
    const { getByTestId } = render(<TypographySettings />);
    const input = screen.getByLabelText("UI font family") as HTMLInputElement;

    fireEvent.change(input, { target: { value: "IBM Plex Sans" } });
    expect(readStored().uiFontFamily).toBe("IBM Plex Sans");

    fireEvent.click(getByTestId("ui-font-reset"));
    expect(readStored().uiFontFamily).toBe("");
    expect(input.value).toBe("");
  });

  it("renders a quick jump button to Terminal settings when callback is supplied", () => {
    const onOpenTerminal = vi.fn();
    render(<TypographySettings onOpenTerminalSettings={onOpenTerminal} />);

    fireEvent.click(screen.getByRole("button", { name: /Terminal font & size/i }));
    expect(onOpenTerminal).toHaveBeenCalledTimes(1);
  });
});
