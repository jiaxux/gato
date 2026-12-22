import { describe, expect, it } from "vitest";
import {
  buildSessionMediaUrl,
  detectMediaKind,
  extractMediaPathsFromText,
  extractSingleMediaPath,
  formatBytes,
  isMediaPath,
  mediaBasename,
  normalizeMediaPath,
  parseContentRangeTotal,
} from "../media";

describe("media classification helpers", () => {
  it("classifies all server-allowlisted image, pdf, and video extensions case-insensitively", () => {
    for (const ext of ["png", "PNG", "jpg", "jpeg", "JPEG", "webp", "gif", "svg", "bmp", "tif", "tiff"]) {
      expect(detectMediaKind(`assets/pic.${ext}`)).toBe("image");
      expect(isMediaPath(`assets/pic.${ext}`)).toBe(true);
    }
    expect(detectMediaKind("/docs/report.pdf")).toBe("pdf");
    expect(detectMediaKind("~/Downloads/REPORT.PDF#page=2")).toBe("pdf");
    expect(isMediaPath("spec.pdf")).toBe(true);

    for (const ext of ["mp4", "MP4", "mov", "mkv", "webm", "avi", "m4v"]) {
      expect(detectMediaKind(`/tmp/demo.${ext}`)).toBe("video");
      expect(isMediaPath(`/tmp/demo.${ext}`)).toBe(true);
    }
  });

  it("rejects non-media files, external URLs, globs, and bare extension names", () => {
    expect(detectMediaKind("src/app.ts")).toBeNull();
    expect(detectMediaKind("README.md")).toBeNull();
    expect(detectMediaKind("https://example.com/shot.png")).toBeNull();
    expect(detectMediaKind("http://localhost/spec.pdf")).toBeNull();
    expect(detectMediaKind("data:image/png;base64,abc")).toBeNull();
    expect(detectMediaKind("blob:https://host/1234.png")).toBeNull();
    expect(detectMediaKind("//cdn.example.com/img.png")).toBeNull();
    expect(detectMediaKind(".png")).toBeNull();
    expect(detectMediaKind("..png")).toBeNull();
    expect(detectMediaKind("*.png")).toBeNull();
    expect(detectMediaKind("s3://bucket/video.mp4")).toBeNull();
    expect(isMediaPath("https://example.com/a.jpg")).toBe(false);
  });

  it("normalizes file:// URIs, query/hash suffixes, and backslash-escaped paste paths", () => {
    expect(normalizeMediaPath("file:///tmp/shot.png")).toBe("/tmp/shot.png");
    expect(normalizeMediaPath("file://localhost/Users/me/spec.pdf#page=3")).toBe("/Users/me/spec.pdf");
    expect(normalizeMediaPath("/Users/me/My\\ Photos/shot\\ 1.png")).toBe("/Users/me/My Photos/shot 1.png");
    expect(normalizeMediaPath("docs/chart.svg?v=2")).toBe("docs/chart.svg");
  });

  it("extracts basenames and builds properly encoded session media URLs", () => {
    expect(mediaBasename("/Users/me/docs/spec.pdf#page=1")).toBe("spec.pdf");
    expect(mediaBasename("file:///tmp/demo.mp4?t=5")).toBe("demo.mp4");
    expect(mediaBasename("shot.png")).toBe("shot.png");

    expect(buildSessionMediaUrl("s1", "/tmp/shot.png")).toBe("/api/sessions/s1/media?path=%2Ftmp%2Fshot.png");
    expect(buildSessionMediaUrl("remote::p16::abc-1", "docs/my spec.pdf")).toBe(
      "/api/sessions/remote%3A%3Ap16%3A%3Aabc-1/media?path=docs%2Fmy%20spec.pdf",
    );
  });

  it("formats byte sizes and parses Content-Range totals", () => {
    expect(formatBytes(null)).toBe("");
    expect(formatBytes(undefined)).toBe("");
    expect(formatBytes(-5)).toBe("");
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(245_760)).toBe("240 KB");
    expect(formatBytes(3.5 * 1024 * 1024)).toBe("3.5 MB");
    expect(formatBytes(2 * 1024 * 1024 * 1024)).toBe("2 GB");

    expect(parseContentRangeTotal("bytes 0-0/245760")).toBe(245_760);
    expect(parseContentRangeTotal("bytes */0")).toBe(0);
    expect(parseContentRangeTotal("bytes 0-0/*")).toBeNull();
    expect(parseContentRangeTotal(null)).toBeNull();
  });

  it("distinguishes standalone media paths from shell commands in inline code", () => {
    expect(extractSingleMediaPath("/tmp/shot.png")).toBe("/tmp/shot.png");
    expect(extractSingleMediaPath("/Users/me/My Photos/shot 1.png")).toBe("/Users/me/My Photos/shot 1.png");
    expect(extractSingleMediaPath("docs/spec.pdf")).toBe("docs/spec.pdf");
    expect(extractSingleMediaPath("open /tmp/shot.png")).toBeNull();
    expect(extractSingleMediaPath("cp a.png b.png")).toBeNull();
    expect(extractSingleMediaPath("/tmp/a.png && /tmp/b.png")).toBeNull();
  });
});

describe("extractMediaPathsFromText", () => {
  it("extracts image, pdf, and video paths from plain text, inline code, markdown links, and escaped paste paths", () => {
    const text = [
      "Saved chart to `out/chart.png` and report at [the spec](docs/spec.pdf).",
      "Also recorded /tmp/demo.mp4, and uploaded /Users/me/My\\ Photos/shot\\ 1.jpeg!",
      'Quoted path: "/Users/me/My Docs/final report.pdf".',
    ].join("\n");

    expect(extractMediaPathsFromText(text)).toEqual([
      "out/chart.png",
      "docs/spec.pdf",
      "/tmp/demo.mp4",
      "/Users/me/My Photos/shot 1.jpeg",
      "/Users/me/My Docs/final report.pdf",
    ]);
  });

  it("skips fenced code blocks (backticks, tildes, and unclosed streaming fences)", () => {
    const text = [
      "Before: out/real.png",
      "```bash",
      "cp /tmp/fake-code.png /tmp/fake-code-2.pdf",
      "```",
      "~~~",
      "docs/in-tilde.mp4",
      "~~~",
      "After: docs/spec.pdf",
      "```python",
      "save('streaming/unclosed.png')",
    ].join("\n");

    expect(extractMediaPathsFromText(text)).toEqual(["out/real.png", "docs/spec.pdf"]);
  });

  it("skips http(s), data, and blob URLs including markdown links to external URLs", () => {
    const text = [
      "Remote https://cdn.example.com/a.png and http://example.com/doc.pdf",
      "Inline data:image/png;base64,iVBORw0KGgo= and blob:https://app.local/uuid.png",
      "External link [report.pdf](https://example.com/report.pdf)",
      "Local ~/Pictures/local.webp",
    ].join("\n");

    expect(extractMediaPathsFromText(text)).toEqual(["~/Pictures/local.webp"]);
  });

  it("excludes paths already rendered as markdown images by default, including duplicate plain-text mentions", () => {
    const text = [
      "Saved to out/chart.png.",
      "![Chart preview](./out/chart.png)",
      "Also see docs/report.pdf and out/extra.png",
    ].join("\n");

    expect(extractMediaPathsFromText(text)).toEqual(["docs/report.pdf", "out/extra.png"]);
    expect(extractMediaPathsFromText(text, { excludeMarkdownImages: false })).toEqual([
      "out/chart.png",
      "docs/report.pdf",
      "out/extra.png",
    ]);
  });

  it("deduplicates normalized paths and caps results at 6 per message", () => {
    const text = ["a.png ./a.png a.png?v=1", "b.png c.png d.png e.png f.png g.png h.png"].join(" ");

    expect(extractMediaPathsFromText(text)).toEqual(["a.png", "b.png", "c.png", "d.png", "e.png", "f.png"]);
    expect(extractMediaPathsFromText(text, { max: 3 })).toEqual(["a.png", "b.png", "c.png"]);
  });

  it("handles CJK punctuation around media paths cleanly", () => {
    const text = "已生成截图（out/screen.png），以及报告「docs/summary.pdf」。";
    expect(extractMediaPathsFromText(text)).toEqual(["out/screen.png", "docs/summary.pdf"]);
  });

  it("handles markdown links with balanced parentheses and angle brackets", () => {
    const text = "See [v2](docs/img_(1).png) and [doc](<docs/my spec.pdf>)";
    expect(extractMediaPathsFromText(text)).toEqual(["docs/img_(1).png", "docs/my spec.pdf"]);
  });
});
