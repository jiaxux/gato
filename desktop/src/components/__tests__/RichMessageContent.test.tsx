// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import {
  RichMessageContent,
  MAX_INLINE_MEDIA_CARDS,
  stripLocalFileHref,
} from "../RichMessageContent";
import {
  parseMarkdown,
  tableToCsv,
  tableToMarkdown,
  type TableNode,
} from "../../lib/markdownParser";
import {
  buildGatoMediaUrl,
  clearMediaResolveCache,
  detectMediaKind,
  formatFileSize,
  resolveLocalMediaSafe,
  type LocalMediaInfo,
} from "../../lib/mediaUrl";

function mockClipboard(): ReturnType<typeof vi.fn> {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  return writeText;
}

describe("mediaUrl helpers", () => {
  beforeEach(() => {
    clearMediaResolveCache();
  });

  it("detectMediaKind identifies image, pdf, and video extensions case-insensitively and strips query/hash", () => {
    expect(detectMediaKind("/tmp/shot.PNG?v=2#top")).toBe("image");
    expect(detectMediaKind("./photo.jpeg")).toBe("image");
    expect(detectMediaKind("assets/diagram.webp")).toBe("image");
    expect(detectMediaKind("icons/logo.svg")).toBe("image");
    expect(detectMediaKind("scan.tiff")).toBe("image");
    expect(detectMediaKind("photo.avif")).toBe("image");
    expect(detectMediaKind("docs/report.PDF#page=3")).toBe("pdf");
    expect(detectMediaKind("/tmp/demo.mp4?token=abc")).toBe("video");
    expect(detectMediaKind("clips/recording.MOV")).toBe("video");
    expect(detectMediaKind("clips/stream.webm")).toBe("video");
    expect(detectMediaKind("clips/capture.mkv")).toBe("video");
    expect(detectMediaKind("clips/old.avi")).toBe("video");
    expect(detectMediaKind("clips/apple.m4v")).toBe("video");
    expect(detectMediaKind("src/main.rs")).toBeNull();
    expect(detectMediaKind("javascript:alert(1).png")).toBeNull();
    expect(detectMediaKind("data:text/html,<script>alert(1)</script>")).toBeNull();
    expect(detectMediaKind("data:image/png;base64,iVBORw0KGgo=")).toBe("image");
  });

  it("buildGatoMediaUrl builds gato-media URLs, strips file://, appends root/artifact_dir, and rejects unsafe schemes", () => {
    expect(
      buildGatoMediaUrl("/tmp/my chart.png", "/repo", "/artifacts"),
    ).toBe(
      "gato-media://localhost/file?path=%2Ftmp%2Fmy%20chart.png&root=%2Frepo&artifact_dir=%2Fartifacts",
    );

    expect(buildGatoMediaUrl("file:///Users/dev/demo%20clip.mp4")).toBe(
      "gato-media://localhost/file?path=%2FUsers%2Fdev%2Fdemo%20clip.mp4",
    );

    expect(buildGatoMediaUrl("https://cdn.example.com/a.png")).toBe(
      "https://cdn.example.com/a.png",
    );
    expect(buildGatoMediaUrl("data:image/png;base64,AAAA")).toBe(
      "data:image/png;base64,AAAA",
    );
    expect(buildGatoMediaUrl("javascript:alert(1)")).toBe("");
    expect(buildGatoMediaUrl("vbscript:msgbox(1)")).toBe("");
    expect(buildGatoMediaUrl("data:text/html,<b>hi</b>")).toBe("");
  });

  it("resolveLocalMediaSafe caches results, handles nonexistent sentinel, and formats file sizes", async () => {
    const ok = await resolveLocalMediaSafe("/tmp/chart.png");
    expect(ok.exists).toBe(true);
    expect(ok.kind).toBe("image");
    expect(ok.filename).toBe("chart.png");

    const missing = await resolveLocalMediaSafe("/__nonexistent__/missing.pdf");
    expect(missing.exists).toBe(false);
    expect(missing.kind).toBe("pdf");

    expect(formatFileSize(0)).toBe("0 B");
    expect(formatFileSize(512)).toBe("512 B");
    expect(formatFileSize(1536)).toBe("1.5 KB");
    expect(formatFileSize(2.5 * 1024 * 1024)).toBe("2.5 MB");
    expect(formatFileSize(-1)).toBe("");
  });
});

describe("RichMessageContent", () => {
  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
    vi.restoreAllMocks();
  });

  it("renders GFM tables with alignments, escaped pipes, code-span pipes, Copy MD/CSV, and Wide toggle", async () => {
    const writeText = mockClipboard();
    const onNotify = vi.fn();

    const md = [
      "| Metric | Formula | Score |",
      "| :--- | :---: | ---: |",
      "| Latency \\| p99 | `a | b` | 12.4ms |",
      '| "Quoted", cell | **fast** | 99% |',
    ].join("\n");

    const ast = parseMarkdown(md);
    expect(ast).toHaveLength(1);
    const tableNode = ast[0] as TableNode;
    expect(tableNode.type).toBe("table");
    expect(tableNode.alignments).toEqual(["left", "center", "right"]);
    expect(tableNode.rawRows[0]).toEqual(["Latency | p99", "`a | b`", "12.4ms"]);

    // Verify Markdown & RFC-4180 CSV export helpers
    const exportedMd = tableToMarkdown(tableNode);
    expect(exportedMd).toContain("| Metric | Formula | Score |");
    expect(exportedMd).toContain("| :--- | :---: | ---: |");
    expect(exportedMd).toContain("Latency \\| p99");
    expect(exportedMd).toContain("`a | b`");

    const exportedCsv = tableToCsv(tableNode);
    expect(exportedCsv).toBe(
      [
        "Metric,Formula,Score",
        "Latency | p99,a | b,12.4ms",
        '"""Quoted"", cell",fast,99%',
      ].join("\r\n"),
    );

    const { container } = render(
      <RichMessageContent content={md} onNotify={onNotify} />,
    );

    expect(screen.getByText("2 rows × 3 cols")).toBeTruthy();

    const headers = container.querySelectorAll("th");
    expect(headers).toHaveLength(3);
    expect(headers[0].getAttribute("data-align")).toBe("left");
    expect(headers[1].getAttribute("data-align")).toBe("center");
    expect(headers[2].getAttribute("data-align")).toBe("right");

    // Pipe inside code span & escaped pipe both render in their proper cells
    expect(screen.getByText("Latency | p99")).toBeTruthy();
    expect(screen.getByText("a | b")).toBeTruthy();
    expect(screen.getByText("12.4ms")).toBeTruthy();

    // Copy MD & Copy CSV buttons
    fireEvent.click(screen.getByRole("button", { name: "Copy table as Markdown" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(exportedMd));
    expect(onNotify).toHaveBeenCalledWith("Copied table as Markdown", "success");

    fireEvent.click(screen.getByRole("button", { name: "Copy table as CSV" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(exportedCsv));
    expect(onNotify).toHaveBeenCalledWith("Copied table as CSV", "success");

    // Wide breakout toggle
    const tableCard = container.querySelector('[data-rich-table="true"]')!;
    expect(tableCard.getAttribute("data-table-wide")).toBe("false");
    expect(tableCard.innerHTML).not.toContain("backdrop-blur");
    const wideBtn = screen.getByRole("button", { name: "Expand table width" });
    fireEvent.click(wideBtn);
    expect(tableCard.getAttribute("data-table-wide")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Reset table width" }));
    expect(tableCard.getAttribute("data-table-wide")).toBe("false");
  });

  it("intercepts file:// links, strips scheme & line fragments, and calls onOpenFile instead of bare anchors", () => {
    expect(
      stripLocalFileHref("file:///Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs#L10-L20"),
    ).toBe("/Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs");
    expect(stripLocalFileHref("file://localhost/tmp/my%20notes.md#L5")).toBe(
      "/tmp/my notes.md",
    );
    expect(stripLocalFileHref("file:///C:/repo/main.rs#L1-L5")).toBe("C:/repo/main.rs");
    expect(stripLocalFileHref("./docs/guide.md#L12")).toBe("./docs/guide.md");

    const onOpenFile = vi.fn();
    const md =
      "Updated [bridge.rs](file:///Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs#L10-L20) and [my notes](file://localhost/tmp/my%20notes.md#L5).";

    const { container } = render(
      <RichMessageContent content={md} onOpenFile={onOpenFile} />,
    );

    // Must not render bare <a href="file://..."> that WKWebView ignores
    expect(container.querySelectorAll("a")).toHaveLength(0);

    const fileButtons = Array.from(
      container.querySelectorAll('button[data-local-file-link="true"]'),
    ) as HTMLButtonElement[];
    expect(fileButtons).toHaveLength(2);

    fireEvent.click(fileButtons[0]!);
    expect(onOpenFile).toHaveBeenNthCalledWith(
      1,
      "/Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs",
    );

    fireEvent.click(fileButtons[1]!);
    expect(onOpenFile).toHaveBeenNthCalledWith(2, "/tmp/my notes.md");
  });

  it("renders fenced code blocks (including unclosed streaming fences) with copy button", async () => {
    const writeText = mockClipboard();
    const onNotify = vi.fn();

    const closedMd = [
      "```ts",
      "const count = 42; // answer",
      'return "ok";',
      "```",
    ].join("\n");

    const { container, rerender } = render(
      <RichMessageContent content={closedMd} onNotify={onNotify} />,
    );

    const codeBlock = container.querySelector('[data-rich-code="true"]')!;
    expect(codeBlock.getAttribute("data-code-lang")).toBe("ts");
    expect(codeBlock.getAttribute("data-code-streaming")).toBeNull();
    expect(screen.getByText("2 lines")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith('const count = 42; // answer\nreturn "ok";'),
    );
    expect(onNotify).toHaveBeenCalledWith("Copied code", "success");

    // Unclosed streaming fence at EOF closes gracefully
    const streamingMd = "```rust\nfn main() {\n    println!(\"hi\");";
    rerender(<RichMessageContent content={streamingMd} onNotify={onNotify} />);

    const streamingBlock = container.querySelector('[data-rich-code="true"]')!;
    expect(streamingBlock.getAttribute("data-code-lang")).toBe("rust");
    expect(streamingBlock.getAttribute("data-code-streaming")).toBe("true");
    expect(screen.getByText("streaming")).toBeTruthy();
    expect(streamingBlock.textContent).toContain('println!("hi");');
  });

  it("renders headings, GitHub callouts, task lists, nested lists, and inline formatting", () => {
    const md = [
      "# Main Heading",
      "### Sub Heading",
      "",
      "> [!WARNING]",
      "> Watch out for **breaking** changes in `foo_bar_baz`!",
      "",
      "- [x] Completed task with *italic* text",
      "- [ ] Open task with ~~old~~ text",
      "  - Nested bullet item",
      "  1. Nested ordered item",
      "",
      "---",
    ].join("\n");

    const { container } = render(<RichMessageContent content={md} />);

    expect(container.querySelector("h1")?.textContent).toBe("Main Heading");
    expect(container.querySelector("h3")?.textContent).toBe("Sub Heading");

    const callout = container.querySelector('[data-callout="warning"]');
    expect(callout).toBeTruthy();
    expect(callout?.textContent).toContain("Warning");
    expect(callout?.querySelector("strong")?.textContent).toBe("breaking");
    expect(callout?.querySelector("code")?.textContent).toBe("foo_bar_baz");

    const taskItems = container.querySelectorAll("[data-task-checked]");
    expect(taskItems).toHaveLength(2);
    expect(taskItems[0].getAttribute("data-task-checked")).toBe("true");
    expect(taskItems[1].getAttribute("data-task-checked")).toBe("false");

    expect(container.querySelector("em")?.textContent).toBe("italic");
    expect(container.querySelector("del")?.textContent).toBe("old");
    expect(screen.getByText("Nested bullet item")).toBeTruthy();
    expect(screen.getByText("Nested ordered item")).toBeTruthy();
    expect(container.querySelector("hr")).toBeTruthy();
  });

  it("renders inline Image, PDF (height toggle + lightbox), and Video cards and downgrades missing local files", async () => {
    const onOpenFile = vi.fn();
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => {
        if (path.includes("missing")) {
          return {
            exists: false,
            kind: "image",
            mime: null,
            sizeBytes: 0,
            resolvedPath: null,
            filename: "missing.png",
          };
        }
        const kind = detectMediaKind(path);
        return {
          exists: true,
          kind,
          mime:
            kind === "pdf"
              ? "application/pdf"
              : kind === "video"
                ? "video/mp4"
                : "image/png",
          sizeBytes: 245_760,
          resolvedPath: path,
          filename: path.split("/").pop() ?? "file",
        };
      },
    );

    const md = [
      "![Architecture](/tmp/arch.png)",
      "",
      "./report.pdf",
      "",
      "/tmp/demo.mp4",
      "",
      "![Broken](/tmp/missing.png)",
    ].join("\n");

    const { container } = render(
      <RichMessageContent
        content={md}
        sessionRoot="/workspace"
        resolveMedia={resolveMedia}
        onOpenFile={onOpenFile}
      />,
    );

    // Image card renders with gato-media URL and opens lightbox on click
    const img = await waitFor(() => {
      const el = container.querySelector('[data-media-card="image"] img');
      expect(el).toBeTruthy();
      return el as HTMLImageElement;
    });
    expect(img.getAttribute("src")).toContain("gato-media://localhost/file?path=%2Ftmp%2Farch.png");

    fireEvent.click(img);
    const imgLightbox = screen.getByTestId("media-lightbox");
    expect(imgLightbox).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("media-lightbox")).toBeNull();

    // PDF card renders iframe with height toggle (380px <-> 640px) & fullscreen lightbox
    const pdfCard = container.querySelector('[data-media-card="pdf"]')!;
    const iframe = pdfCard.querySelector("iframe") as HTMLIFrameElement;
    expect(iframe).toBeTruthy();
    expect(iframe.getAttribute("src")).toContain("gato-media://localhost/file?path=.%2Freport.pdf");
    expect(iframe.style.height).toBe("380px");

    fireEvent.click(screen.getByRole("button", { name: "Expand PDF height" }));
    expect(iframe.style.height).toBe("640px");

    fireEvent.click(screen.getByRole("button", { name: "Fullscreen PDF" }));
    const pdfLightbox = screen.getByTestId("media-lightbox");
    expect(pdfLightbox.querySelector("iframe")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close lightbox" }));
    expect(screen.queryByTestId("media-lightbox")).toBeNull();

    // Video card renders native HTML5 <video controls src="gato-media://...">
    const videoCard = container.querySelector('[data-media-card="video"]')!;
    const video = videoCard.querySelector("video") as HTMLVideoElement;
    expect(video).toBeTruthy();
    expect(video.hasAttribute("controls")).toBe(true);
    expect(video.getAttribute("src")).toMatch(/^gato-media:\/\//);

    // Non-existent local file gracefully downgrades to clickable pill (no <img>)
    const downgraded = container.querySelector('[data-media-downgraded="true"]')!;
    expect(downgraded).toBeTruthy();
    expect(downgraded.textContent).toContain("/tmp/missing.png");
    expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(1);

    fireEvent.click(downgraded);
    expect(onOpenFile).toHaveBeenCalledWith("/tmp/missing.png");
  });

  it("falls back to Blob URL for PDF iframe errors and revokes object URL on unmount", async () => {
    const createObjectURL = vi.fn(() => "blob:http://localhost/pdf-test-1");
    const revokeObjectURL = vi.fn();
    Object.defineProperty(URL, "createObjectURL", {
      configurable: true,
      value: createObjectURL,
    });
    Object.defineProperty(URL, "revokeObjectURL", {
      configurable: true,
      value: revokeObjectURL,
    });

    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue({
      ok: true,
      blob: async () => new Blob(["%PDF-1.4"], { type: "application/pdf" }),
    } as Response);

    const resolveMedia = vi.fn(
      async (): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: "pdf",
        mime: "application/pdf",
        sizeBytes: 1024,
        resolvedPath: "/tmp/spec.pdf",
        filename: "spec.pdf",
      }),
    );

    const { container, unmount } = render(
      <RichMessageContent content="/tmp/spec.pdf" resolveMedia={resolveMedia} />,
    );

    const iframe = await waitFor(() => {
      const el = container.querySelector('[data-media-card="pdf"] iframe');
      expect(el).toBeTruthy();
      return el as HTMLIFrameElement;
    });

    fireEvent.error(iframe);

    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledTimes(1);
      const updated = container.querySelector('[data-media-card="pdf"] iframe');
      expect(updated?.getAttribute("src")).toBe("blob:http://localhost/pdf-test-1");
    });

    unmount();
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:http://localhost/pdf-test-1");
  });

  it("shows fallback CTA card when PDF Blob fallback fails and when video playback errors", async () => {
    const onOpenFile = vi.fn();
    vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("network failed"));

    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: null,
        sizeBytes: 2048,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "media",
      }),
    );

    const { container } = render(
      <RichMessageContent
        content={"/tmp/broken.pdf\n\n/tmp/broken.mp4"}
        resolveMedia={resolveMedia}
        onOpenFile={onOpenFile}
      />,
    );

    const iframe = await waitFor(() => {
      const el = container.querySelector('[data-media-card="pdf"] iframe');
      expect(el).toBeTruthy();
      return el as HTMLIFrameElement;
    });
    fireEvent.error(iframe);

    await waitFor(() => {
      expect(screen.getByText("Inline PDF preview unavailable")).toBeTruthy();
    });
    fireEvent.click(screen.getByRole("button", { name: "Open in Default App" }));
    expect(onOpenFile).toHaveBeenCalledWith("/tmp/broken.pdf");

    const video = container.querySelector('[data-media-card="video"] video') as HTMLVideoElement;
    expect(video).toBeTruthy();
    fireEvent.error(video);
    await waitFor(() => {
      expect(screen.getByText(/Unable to play video inline/)).toBeTruthy();
    });
  });

  it("collects inline media referenced in prose into a clean deduplicated tray underneath the paragraph", async () => {
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: null,
        sizeBytes: 4096,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "file",
      }),
    );

    const md =
      "Check [Quarterly Deck](./deck.pdf) and /tmp/capture.mp4 (also see ./deck.pdf again).";

    const { container } = render(
      <RichMessageContent content={md} resolveMedia={resolveMedia} />,
    );

    await waitFor(() => {
      expect(container.querySelector('[data-media-tray="true"]')).toBeTruthy();
      expect(container.querySelectorAll('[data-media-card="pdf"]')).toHaveLength(1);
      expect(container.querySelectorAll('[data-media-card="video"]')).toHaveLength(1);
    });
    expect(container.querySelector("p")?.textContent).toContain("Quarterly Deck");
  });

  it("caps inline media cards per message and deduplicates repeated media references", async () => {
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: "image",
        mime: "image/png",
        sizeBytes: 512,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "img.png",
      }),
    );

    const paths = Array.from({ length: 10 }, (_, i) => `/tmp/img-${i + 1}.png`);
    const md = [
      "See /tmp/img-1.png and /tmp/img-1.png again.",
      ...paths.map((p) => `![Shot](${p})`),
    ].join("\n\n");

    const { container } = render(
      <RichMessageContent content={md} resolveMedia={resolveMedia} />,
    );

    await waitFor(() => {
      expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(
        MAX_INLINE_MEDIA_CARDS,
      );
    });
    expect(container.querySelectorAll('[data-media-overflow="true"]')).toHaveLength(
      10 - MAX_INLINE_MEDIA_CARDS,
    );
  });

  it("is strictly XSS-safe against raw HTML tags and dangerous URI schemes", () => {
    const payload = [
      "<script>alert(1)</script>",
      '<img src="x" onerror="alert(1)">',
      "[click me](javascript:alert(1))",
      "[sneaky](java\tscript:alert(2))",
      "[html-data](data:text/html,<script>alert(3)</script>)",
      "![bad](javascript:alert(4))",
      "[safe](https://example.com/docs)",
    ].join("\n\n");

    const { container } = render(<RichMessageContent content={payload} />);

    expect(container.querySelectorAll("script")).toHaveLength(0);
    expect(container.querySelectorAll("img")).toHaveLength(0);

    const links = Array.from(container.querySelectorAll("a"));
    expect(links).toHaveLength(1);
    expect(links[0].getAttribute("href")).toBe("https://example.com/docs");
    for (const a of links) {
      expect(a.getAttribute("href")?.toLowerCase()).not.toContain("javascript:");
      expect(a.getAttribute("href")?.toLowerCase()).not.toContain("data:text/html");
    }

    // Malicious link labels and raw HTML stay inert plain text
    expect(container.textContent).toContain("<script>alert(1)</script>");
    expect(container.textContent).toContain("click me");
  });

  it("tokenizes #seq, @mention, workspace file paths, and gato chat commands in chatTokens mode while keeping code spans literal", () => {
    const onJumpToMessage = vi.fn();
    const onOpenFile = vi.fn();

    const body = [
      'Ping @backend about #12 and run gato chat send @backend "ready" on src/foo.rs:42 or ./bar.ts.',
      "Contact dev@example.com for access.",
      "Literal code: `#99 @ignored src/literal.ts gato chat peers`.",
    ].join(" ");

    const { container } = render(
      <RichMessageContent
        content={body}
        chatTokens
        onJumpToMessage={onJumpToMessage}
        onOpenFile={onOpenFile}
      />,
    );

    const refBtn = container.querySelector('[data-chat-token="ref"]') as HTMLButtonElement;
    expect(refBtn).toBeTruthy();
    expect(refBtn.getAttribute("data-chat-ref")).toBe("12");
    fireEvent.click(refBtn);
    expect(onJumpToMessage).toHaveBeenCalledWith(12);

    const mentions = container.querySelectorAll('[data-chat-token="mention"]');
    expect(mentions).toHaveLength(1);
    expect(mentions[0].textContent).toBe("@backend");

    const cmd = container.querySelector('[data-chat-token="command"]');
    expect(cmd?.textContent).toBe('gato chat send @backend "ready"');

    const pathButtons = Array.from(
      container.querySelectorAll('button[data-chat-token="path"]'),
    );
    expect(pathButtons.map((b) => b.textContent)).toEqual([
      "src/foo.rs:42",
      "./bar.ts",
    ]);
    fireEvent.click(pathButtons[0]);
    expect(onOpenFile).toHaveBeenCalledWith("src/foo.rs:42");

    // Inline code stayed strictly literal (no nested ref/mention/path/command inside code)
    const codeSpan = container.querySelector('code[data-chat-token="code"]');
    expect(codeSpan?.textContent).toBe(
      "#99 @ignored src/literal.ts gato chat peers",
    );
    expect(container.querySelectorAll('[data-chat-token="ref"]')).toHaveLength(1);
  });

  it("parses adversarial 100 KB inputs in strictly linear O(N) time", () => {
    const adversarialInputs = [
      "`".repeat(100_000),
      "**a ".repeat(25_000),
      "[a](".repeat(25_000),
      "a|".repeat(50_000),
      ":a/".repeat(33_000),
      "gato chat < ".repeat(8_500) + "@agent #123 ".repeat(4_000),
      "| A | B | C |\n| --- | :---: | ---: |\n" +
        "| 1 | 2 | 3 |\n".repeat(7_000),
    ];

    for (const input of adversarialInputs) {
      const start = performance.now();
      const blocks = parseMarkdown(input, { chatTokens: true });
      const elapsedMs = performance.now() - start;

      expect(blocks.length).toBeGreaterThan(0);
      expect(elapsedMs).toBeLessThan(150);
    }
  });
});
