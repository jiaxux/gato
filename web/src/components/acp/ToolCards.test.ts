import { describe, expect, it } from "vitest";
import { formatDurationMs } from "./ToolCards";
import { formatDurationSeconds, formatElapsedMs, formatElapsedSeconds } from "./formatDuration";

describe("formatDurationMs", () => {
  it("renders sub-second durations as ms", () => {
    expect(formatDurationMs(0)).toBe("0 ms");
    expect(formatDurationMs(45)).toBe("45 ms");
    expect(formatDurationMs(999)).toBe("999 ms");
  });

  it("renders seconds with one decimal", () => {
    expect(formatDurationMs(1000)).toBe("1.0s");
    expect(formatDurationMs(4231)).toBe("4.2s");
    expect(formatDurationMs(59_999)).toBe("60.0s");
  });

  it("renders ≥ 1 minute as m s", () => {
    expect(formatDurationMs(60_000)).toBe("1m 0s");
    expect(formatDurationMs(72_400)).toBe("1m 12s");
    expect(formatDurationMs(3_600_000)).toBe("60m 0s");
  });
});

describe("formatDurationSeconds", () => {
  it("formats seconds, minutes, hours, and days without trailing zero units", () => {
    expect(formatDurationSeconds(-5)).toBe("0s");
    expect(formatDurationSeconds(45)).toBe("45s");
    expect(formatDurationSeconds(120)).toBe("2m");
    expect(formatDurationSeconds(194)).toBe("3m 14s");
    expect(formatDurationSeconds(3600)).toBe("1h");
    expect(formatDurationSeconds(4020)).toBe("1h 7m");
    expect(formatDurationSeconds(86_400)).toBe("1d");
    expect(formatDurationSeconds(2 * 86_400 + 4 * 3600)).toBe("2d 4h");
  });
});

describe("formatElapsedMs", () => {
  it("matches BackgroundAgentsPanel formatting across s / m s / h m", () => {
    expect(formatElapsedMs(0)).toBe("0s");
    expect(formatElapsedMs(5_400)).toBe("5s");
    expect(formatElapsedMs(60_000)).toBe("1m 0s");
    expect(formatElapsedMs(125_000)).toBe("2m 5s");
    expect(formatElapsedMs(3_900_000)).toBe("1h 5m");
  });
});

describe("formatElapsedSeconds", () => {
  it("zero-pads seconds under the minute branch for stable badge width", () => {
    expect(formatElapsedSeconds(9)).toBe("9s");
    expect(formatElapsedSeconds(69)).toBe("1m 09s");
    expect(formatElapsedSeconds(70)).toBe("1m 10s");
  });
});
