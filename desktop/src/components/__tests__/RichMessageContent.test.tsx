// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import {
  RichMessageContent,
  MAX_INLINE_MEDIA_CARDS,
  looksLikePureLatexMath,
  stripLocalFileHref,
} from "../RichMessageContent";
import {
  MediaLightboxModal,
  type MediaGalleryItem,
} from "../InlineMediaCard";
import {
  parseMarkdown,
  tableToCsv,
  tableToMarkdown,
  type ListNode,
  type ParagraphNode,
  type TableNode,
} from "../../lib/markdownParser";
import {
  buildGatoMediaUrl,
  clearMediaResolveCache,
  configureMediaServer,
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
    configureMediaServer(null, null);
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

    // PDF card renders iframe with height toggle (420px <-> 720px) & fullscreen lightbox
    const pdfCard = container.querySelector('[data-media-card="pdf"]')!;
    const iframe = pdfCard.querySelector("iframe") as HTMLIFrameElement;
    expect(iframe).toBeTruthy();
    expect(iframe.getAttribute("src")).toContain("gato-media://localhost/file?path=.%2Freport.pdf");
    expect(iframe.style.height).toBe("420px");

    fireEvent.click(screen.getByRole("button", { name: "Expand PDF height" }));
    expect(iframe.style.height).toBe("720px");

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

  it("extracts backtick media paths as inferred attachments while keeping code literal and hiding missing inferred files", async () => {
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => {
        if (path.includes("hypothetical")) {
          return {
            exists: false,
            kind: "image",
            mime: null,
            sizeBytes: 0,
            resolvedPath: null,
            filename: "hypothetical.png",
          };
        }
        return {
          exists: true,
          kind: detectMediaKind(path),
          mime: "image/png",
          sizeBytes: 8192,
          resolvedPath: path,
          filename: path.split("/").pop() ?? "file",
        };
      },
    );

    const md = [
      "Saved plot to `figures/loss.png` (ignoring `hypothetical.png`).",
      "",
      "Shell commands stay inert: `figures/cmd.png && echo ok`, `python plot.py --out out.png`, `cat paper.pdf | head`.",
    ].join("\n");

    const ast = parseMarkdown(md);
    const para0 = ast[0] as ParagraphNode;
    expect(para0.attachments).toEqual([
      { src: "figures/loss.png", alt: "loss.png", kind: "image", inferred: true },
      { src: "hypothetical.png", alt: "hypothetical.png", kind: "image", inferred: true },
    ]);
    const para1 = ast[1] as ParagraphNode;
    expect(para1.attachments).toHaveLength(0);

    const { container } = render(
      <RichMessageContent content={md} resolveMedia={resolveMedia} />,
    );

    // Code spans remain literal <code> nodes
    const codes = Array.from(container.querySelectorAll('code[data-chat-token="code"]'));
    expect(codes.map((c) => c.textContent)).toContain("figures/loss.png");
    expect(codes.map((c) => c.textContent)).toContain("hypothetical.png");

    // Existing backtick media renders card, while missing inferred filename renders ZERO broken pills
    await waitFor(() => {
      expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(1);
    });
    expect(container.querySelectorAll('[data-media-downgraded="true"]')).toHaveLength(0);
  });

  it("extracts and renders media trays in list items, blockquotes/callouts, bare filenames with #page=N, and space/paren paths, upgrading reactively on media server config", async () => {
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: null,
        sizeBytes: 12_345,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "file",
        modifiedMs: 1700000000456,
      }),
    );

    const md = [
      "- [Loss](figures/loss.png)",
      "- `demo.mp4`",
      "- `plot (1).png`",
      "",
      "> [!TIP]",
      "> Open paper.pdf#page=4 and `/Users/me/Screen Recording 2026.mov`",
    ].join("\n");

    const ast = parseMarkdown(md);
    const listNode = ast[0] as ListNode;
    expect(listNode.type).toBe("list");
    expect(listNode.items[0].attachments).toHaveLength(1);
    expect(listNode.items[0].attachments[0].src).toBe("figures/loss.png");
    expect(listNode.items[1].attachments[0]).toMatchObject({
      src: "demo.mp4",
      kind: "video",
      inferred: true,
    });
    expect(listNode.items[2].attachments[0]).toMatchObject({
      src: "plot (1).png",
      kind: "image",
      inferred: true,
    });

    const { container } = render(
      <RichMessageContent
        content={md}
        sessionRoot="/workspace"
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(2);
      expect(container.querySelectorAll('[data-media-card="video"]')).toHaveLength(2);
      expect(container.querySelectorAll('[data-media-card="pdf"]')).toHaveLength(1);
    });

    // PDF preserves #page=4 and cacheBust &v=<modifiedMs>
    const pdfIframe = container.querySelector('[data-media-card="pdf"] iframe') as HTMLIFrameElement;
    expect(pdfIframe.getAttribute("src")).toContain("v=1700000000456");
    expect(pdfIframe.getAttribute("src")).toMatch(/#page=4$/);
    expect(screen.getByText("p. 4")).toBeTruthy();

    // Space-containing path rendered cleanly inside callout
    const callout = container.querySelector('[data-callout="tip"]')!;
    expect(callout.querySelector('[data-media-card="pdf"]')).toBeTruthy();
    expect(callout.querySelector('[data-media-card="video"]')).toBeTruthy();

    // Reactive upgrade when loopback media server is configured after mount
    act(() => {
      configureMediaServer("http://127.0.0.1:45678", "secret-token");
    });
    await waitFor(() => {
      expect(pdfIframe.getAttribute("src")).toBe(
        "http://127.0.0.1:45678/media?token=secret-token&path=paper.pdf&root=%2Fworkspace&v=1700000000456#page=4",
      );
    });
  });

  it("groups consecutive standalone images into a 2-up gallery grid and renders clickable table cell media chips", async () => {
    const onInspectGallery = vi.fn();
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: null,
        sizeBytes: 1024,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "file",
      }),
    );

    const md = [
      "![Left](/tmp/left.png)",
      "",
      "![Right](/tmp/right.png)",
      "",
      "| Metric | Plot |",
      "| --- | --- |",
      "| Loss | [curve.png](figures/curve.png) |",
    ].join("\n");

    const { container } = render(
      <RichMessageContent
        content={md}
        resolveMedia={resolveMedia}
        onInspectGallery={onInspectGallery}
      />,
    );

    await waitFor(() => {
      const grid = container.querySelector('[data-media-gallery-grid="true"]');
      expect(grid).toBeTruthy();
      expect(grid?.querySelectorAll('[data-media-card="image"]')).toHaveLength(2);
    });

    const chip = container.querySelector(
      'button[data-table-media-chip="true"]',
    ) as HTMLButtonElement;
    expect(chip).toBeTruthy();
    expect(chip.getAttribute("data-media-kind")).toBe("image");
    fireEvent.click(chip);
    expect(onInspectGallery).toHaveBeenCalledWith("figures/curve.png");
  });

  it("renders Remote SSH media pill without local probing and copies path and scp command", async () => {
    const writeText = mockClipboard();
    const resolveMedia = vi.fn();

    const { container } = render(
      <RichMessageContent
        content="![Plot](/home/dev/my plots/loss.png)"
        sshHost="gpu-box"
        resolveMedia={resolveMedia}
      />,
    );

    const sshPill = container.querySelector('[data-media-ssh="true"]');
    expect(sshPill).toBeTruthy();
    expect(sshPill?.textContent).toContain("SSH · gpu-box");
    expect(sshPill?.textContent).toContain("loss.png");
    expect(resolveMedia).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Copy remote path" }));
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith("/home/dev/my plots/loss.png"),
    );

    fireEvent.click(screen.getByRole("button", { name: "Copy scp command" }));
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(
        "scp gpu-box:'/home/dev/my plots/loss.png' .",
      ),
    );
  });

  it("supports Image background toggle (Dark / Light / Checkerboard), Video speed/loop/metadata controls, and Gallery Lightbox carousel + zoom", async () => {
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: null,
        sizeBytes: 10_240,
        resolvedPath: path,
        filename: path.split("/").pop() ?? "file",
      }),
    );

    const md = "![Plot](/tmp/transparent.png)\n\n/tmp/walkthrough.mp4";
    const { container } = render(
      <RichMessageContent content={md} resolveMedia={resolveMedia} />,
    );

    // 1. Image background toggle: Dark -> Light -> Checkerboard
    const imageCard = await waitFor(() => {
      const el = container.querySelector('[data-media-card="image"]');
      expect(el).toBeTruthy();
      return el!;
    });
    const stage = imageCard.querySelector("[data-image-bg]")!;
    expect(stage.getAttribute("data-image-bg")).toBe("dark");

    fireEvent.click(screen.getByRole("button", { name: "Light background" }));
    expect(stage.getAttribute("data-image-bg")).toBe("light");

    fireEvent.click(screen.getByRole("button", { name: "Checkerboard background" }));
    expect(stage.getAttribute("data-image-bg")).toBe("checkerboard");
    expect(stage.className).toContain("gato-checkerboard-bg");

    // 2. Video speed cycle, loop toggle, and resolution + duration metadata
    const videoCard = container.querySelector('[data-media-card="video"]')!;
    const video = videoCard.querySelector("video") as HTMLVideoElement;
    expect(video).toBeTruthy();

    Object.defineProperty(video, "videoWidth", { configurable: true, value: 1920 });
    Object.defineProperty(video, "videoHeight", { configurable: true, value: 1080 });
    Object.defineProperty(video, "duration", { configurable: true, value: 24 });
    fireEvent.loadedMetadata(video);
    expect(videoCard.querySelector('[data-video-meta="true"]')?.textContent).toBe(
      "1920×1080 · 0:24",
    );

    const speedBtn = screen.getByRole("button", { name: "Playback speed" });
    expect(speedBtn.textContent).toBe("1x");
    fireEvent.click(speedBtn);
    expect(speedBtn.textContent).toBe("1.25x");
    expect(video.playbackRate).toBe(1.25);

    const loopBtn = screen.getByRole("button", { name: "Toggle video loop" });
    expect(loopBtn.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(loopBtn);
    expect(loopBtn.getAttribute("aria-pressed")).toBe("true");
    expect(video.loop).toBe(true);

    // 3. Multi-item Gallery Lightbox: ← / → carousel, filmstrip, and zoom controls
    const galleryItems: MediaGalleryItem[] = [
      { src: "/tmp/one.png", kind: "image", title: "one.png" },
      { src: "/tmp/two.pdf#page=2", kind: "pdf", title: "two.pdf" },
      { src: "/tmp/three.mp4", kind: "video", title: "three.mp4" },
    ];
    const onClose = vi.fn();
    render(
      <MediaLightboxModal
        open
        kind="image"
        mediaUrl=""
        filename="one.png"
        displayPath="/tmp/one.png"
        items={galleryItems}
        initialIndex={0}
        onClose={onClose}
        onOpenExternal={vi.fn()}
      />,
    );

    const lightbox = screen.getByTestId("media-lightbox");
    expect(lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent).toBe(
      "1 / 3",
    );
    expect(lightbox.querySelectorAll('[data-lightbox-filmstrip="true"] button')).toHaveLength(3);

    // Zoom in / Zoom out / Fit
    const zoomReadout = () =>
      lightbox.querySelector("[data-lightbox-zoom]")?.textContent;
    expect(zoomReadout()).toBe("Fit");
    fireEvent.click(screen.getByRole("button", { name: "Zoom in" }));
    expect(zoomReadout()).toBe("125%");
    fireEvent.click(screen.getByRole("button", { name: "Zoom out" }));
    expect(zoomReadout()).toBe("100%");
    fireEvent.click(screen.getByRole("button", { name: "Fit image to view" }));
    expect(zoomReadout()).toBe("Fit");

    // Keyboard & button carousel navigation
    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent).toBe(
      "2 / 3",
    );
    expect(lightbox.querySelector("iframe")?.getAttribute("src")).toMatch(/#page=2$/);

    fireEvent.click(screen.getByRole("button", { name: "Next media" }));
    expect(lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent).toBe(
      "3 / 3",
    );
    expect(lightbox.querySelector("video")).toBeTruthy();

    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent).toBe(
      "2 / 3",
    );

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("supports 3-state smart table sorting (numeric/duration/bytes + string), >8-row quick filter, and Fullscreen Table modal", () => {
    const md = [
      "| Model | Latency | Memory | Score |",
      "| :--- | ---: | ---: | ---: |",
      "| Zeta | 1.2s | 2 MB | 88.5% |",
      "| Alpha | 500ms | 512 KB | 95.2% |",
      "| Beta | 80ms | 1.5 GB | 91.0% |",
      "| Gamma | 250ms | 4 KB | 76.4% |",
      "| Delta | 2.1s | 128 MB | 99.1% |",
      "| Epsilon | 12ms | 64 KB | 84.0% |",
      "| Eta | 900ms | 8 MB | 70.0% |",
      "| Theta | 45ms | 32 MB | 92.3% |",
      "| Iota | 3.4s | 256 KB | 81.2% |",
    ].join("\n");

    const { container } = render(<RichMessageContent content={md} />);
    const tableCard = container.querySelector('[data-rich-table="true"]')!;
    expect(tableCard.innerHTML).not.toContain("backdrop-blur");

    const firstColValues = () =>
      Array.from(tableCard.querySelectorAll("tbody tr")).map(
        (tr) => tr.querySelector("td")?.textContent ?? "",
      );

    // Original order
    expect(firstColValues().slice(0, 3)).toEqual(["Zeta", "Alpha", "Beta"]);

    // 3-state string sort on "Model"
    const modelHeader = screen.getByRole("button", { name: "Model" });
    fireEvent.click(modelHeader); // asc
    expect(modelHeader.closest("th")?.getAttribute("aria-sort")).toBe("ascending");
    expect(firstColValues().slice(0, 3)).toEqual(["Alpha", "Beta", "Delta"]);

    fireEvent.click(modelHeader); // desc
    expect(modelHeader.closest("th")?.getAttribute("aria-sort")).toBe("descending");
    expect(firstColValues().slice(0, 2)).toEqual(["Zeta", "Theta"]);

    fireEvent.click(modelHeader); // none (original order restored)
    expect(modelHeader.closest("th")?.getAttribute("aria-sort")).toBe("none");
    expect(firstColValues().slice(0, 3)).toEqual(["Zeta", "Alpha", "Beta"]);

    // Smart duration sort on "Latency": 12ms < 45ms < 80ms < 250ms < 500ms < 900ms < 1.2s < 2.1s < 3.4s
    const latencyHeader = screen.getByRole("button", { name: "Latency" });
    fireEvent.click(latencyHeader); // asc
    expect(firstColValues().slice(0, 3)).toEqual(["Epsilon", "Theta", "Beta"]);
    expect(firstColValues().slice(-2)).toEqual(["Delta", "Iota"]);

    // Smart byte-size sort on "Memory": 4 KB < 64 KB < 256 KB < 512 KB < 2 MB < 8 MB < 32 MB < 128 MB < 1.5 GB
    const memoryHeader = screen.getByRole("button", { name: "Memory" });
    fireEvent.click(memoryHeader); // asc
    expect(firstColValues()[0]).toBe("Gamma"); // 4 KB
    expect(firstColValues()[firstColValues().length - 1]).toBe("Beta"); // 1.5 GB

    // Inline quick filter shown automatically for >8 rows (9 rows here)
    const filterInput = screen.getByLabelText("Filter table rows") as HTMLInputElement;
    fireEvent.change(filterInput, { target: { value: "ta" } });
    // Matches Zeta, Beta, Delta, Eta, Theta, Iota (6 rows)
    expect(tableCard.querySelectorAll("tbody tr")).toHaveLength(6);
    expect(screen.getByText("6 / 9 rows × 4 cols")).toBeTruthy();

    // Fullscreen Table modal portals to document.body & closes on Esc
    fireEvent.click(screen.getByRole("button", { name: "Fullscreen table" }));
    const modal = screen.getByTestId("table-fullscreen-modal");
    expect(modal).toBeTruthy();
    expect(modal.querySelectorAll("tbody tr")).toHaveLength(6);
    // Inline table card still has zero backdrop-blur
    expect(tableCard.innerHTML).not.toContain("backdrop-blur");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("table-fullscreen-modal")).toBeNull();
  });

  it("renders inline image preview and opens lightbox on clicking either the backtick ~/ path chip or image card without duplicating bare/link refs", async () => {
    const onOpenFile = vi.fn();
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: "image/png",
        sizeBytes: 856_530,
        resolvedPath: path.startsWith("~/")
          ? `/Users/jixing/${path.slice(2)}`
          : path,
        filename: path.split("/").pop() ?? "rico-icon.png",
        modifiedMs: 1700000123456,
      }),
    );

    const md = [
      "Here's Rico's 2D app icon — try clicking the path below to test the preview:",
      "",
      "- `~/Code/gato/desktop/assets/rico-icon.png`",
    ].join("\n");

    const { container, rerender } = render(
      <RichMessageContent
        content={md}
        sessionRoot="/Users/jixing/Code/other-project"
        resolveMedia={resolveMedia}
        onOpenFile={onOpenFile}
      />,
    );

    // 1. Inline image card renders immediately from bullet + backtick + ~/ path
    const img = await waitFor(() => {
      const el = container.querySelector('[data-media-card="image"] img');
      expect(el).toBeTruthy();
      return el as HTMLImageElement;
    });
    expect(img.getAttribute("src")).toContain("rico-icon.png");

    // 2. Clicking the backtick inline code path chip opens the in-app lightbox directly
    const pathChip = container.querySelector(
      'button[data-media-path-link="true"]',
    ) as HTMLButtonElement;
    expect(pathChip).toBeTruthy();
    expect(pathChip.querySelector('code[data-chat-token="code"]')?.textContent).toBe(
      "~/Code/gato/desktop/assets/rico-icon.png",
    );

    fireEvent.click(pathChip);
    const chipLightbox = screen.getByTestId("media-lightbox");
    expect(chipLightbox).toBeTruthy();
    await waitFor(() => {
      const lbImg = chipLightbox.querySelector("img") as HTMLImageElement | null;
      expect(lbImg).toBeTruthy();
      expect(lbImg?.getAttribute("src")).toContain("rico-icon.png");
    });
    expect(onOpenFile).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("media-lightbox")).toBeNull();

    // 3. Clicking the inline image preview card also opens the lightbox cleanly
    fireEvent.click(img);
    const cardLightbox = screen.getByTestId("media-lightbox");
    expect(cardLightbox).toBeTruthy();
    expect(cardLightbox.querySelector("img")?.getAttribute("src")).toContain(
      "rico-icon.png",
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("media-lightbox")).toBeNull();

    // 4. Bare ~/ path + backtick ~/ path + markdown link deduplicate to 1 card and all open lightbox
    const combinedMd = [
      "- `~/Code/gato/desktop/assets/rico-icon.png`",
      "",
      "Also see ~/Code/gato/desktop/assets/rico-icon.png and [Rico Icon](~/Code/gato/desktop/assets/rico-icon.png).",
    ].join("\n");

    rerender(
      <RichMessageContent
        content={combinedMd}
        sessionRoot="/Users/jixing/Code/other-project"
        resolveMedia={resolveMedia}
        onOpenFile={onOpenFile}
      />,
    );

    await waitFor(() => {
      expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(1);
    });
    const triggers = Array.from(
      container.querySelectorAll('button[data-media-path-link="true"]'),
    ) as HTMLButtonElement[];
    expect(triggers).toHaveLength(3);

    // Click bare path trigger -> opens lightbox (does not call onOpenFile)
    fireEvent.click(triggers[1]!);
    expect(screen.getByTestId("media-lightbox")).toBeTruthy();
    expect(onOpenFile).not.toHaveBeenCalled();
    fireEvent.keyDown(window, { key: "Escape" });

    // Click markdown media link trigger -> opens lightbox
    fireEvent.click(triggers[2]!);
    expect(screen.getByTestId("media-lightbox")).toBeTruthy();
    expect(onOpenFile).not.toHaveBeenCalled();
  });

  it("renders inline and display LaTeX math with KaTeX across prose, headings, lists, blockquotes, and tables, and copies LaTeX cleanly", async () => {
    const writeText = mockClipboard();
    const onNotify = vi.fn();

    const md = [
      "## Identity: $e^{i\\pi} + 1 = 0$",
      "",
      "Price is $10 to $20 (with $PATH set), while energy is $E = mc^2$ and \\(\\alpha + \\beta\\).",
      "",
      "$$",
      "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
      "$$",
      "",
      "\\begin{equation}",
      "\\mathcal{L}(\\theta) = \\frac{1}{N} \\sum_{i=1}^{N} \\ell_i \\label{eq:loss}",
      "\\end{equation}",
      "",
      "\\begin{multline*}",
      "a + b \\\\",
      "+ c",
      "\\end{multline*}",
      "",
      "> [!NOTE]",
      "> Norm $\\|x\\|_2$ in $\\mathbb{R}^3$",
      "",
      "- Complexity: $O(n \\log n)$",
      "",
      "| Metric | Formula |",
      "| --- | --- |",
      "| Abs | $|x|$ |",
    ].join("\n");

    const { container } = render(
      <RichMessageContent content={md} onNotify={onNotify} />,
    );

    await waitFor(() => {
      expect(
        container.querySelectorAll('[data-math-inline="true"][data-math-rendered="true"]'),
      ).toHaveLength(7);
      expect(
        container.querySelectorAll('[data-math-display="true"][data-math-rendered="true"]'),
      ).toHaveLength(3);
    });

    // KaTeX HTML + accessible MathML rendered cleanly with zero error spans
    expect(container.querySelectorAll(".katex").length).toBeGreaterThanOrEqual(10);
    expect(container.querySelectorAll(".katex-display")).toHaveLength(3);
    expect(container.querySelectorAll(".katex-mathml").length).toBeGreaterThanOrEqual(10);
    expect(container.querySelectorAll(".katex-error")).toHaveLength(0);

    // Currency & shell variables stayed untouched plain text
    expect(container.textContent).toContain("$10 to $20");
    expect(container.textContent).toContain("$PATH");

    // Copy LaTeX button copies exact raw TeX (including `\label{eq:loss}` on equation #2)
    const copyButtons = screen.getAllByRole("button", { name: "Copy LaTeX" });
    expect(copyButtons).toHaveLength(3);

    fireEvent.click(copyButtons[0]!);
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(
        "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
      ),
    );
    expect(onNotify).toHaveBeenCalledWith("Copied LaTeX", "success");

    fireEvent.click(copyButtons[1]!);
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(
        "\\begin{equation}\n\\mathcal{L}(\\theta) = \\frac{1}{N} \\sum_{i=1}^{N} \\ell_i \\label{eq:loss}\n\\end{equation}",
      ),
    );
  });

  it("falls back calmly to monospace on malformed or incomplete streaming math without crashing or showing red error boxes", async () => {
    const md = [
      "Streaming inline $\\frac{1}{$ mid-token.",
      "",
      "$$",
      "\\begin{align}",
      "x &= \\frac{1}{",
    ].join("\n");

    const { container } = render(<RichMessageContent content={md} />);

    // Wait a tick for KaTeX (already cached or loading) to evaluate
    await waitFor(() => {
      const inlineFallback = container.querySelector(
        '[data-math-inline="true"][data-math-fallback="true"]',
      );
      const displayFallback = container.querySelector(
        '[data-math-display="true"][data-math-fallback="true"]',
      );
      expect(inlineFallback).toBeTruthy();
      expect(displayFallback).toBeTruthy();
    });

    // Zero harsh red `.katex-error` elements!
    expect(container.querySelectorAll(".katex-error")).toHaveLength(0);
    expect(container.textContent).toContain("\\frac{1}{");
    expect(container.textContent).toContain("x &= \\frac{1}{");
  });

  it("renders fenced math blocks by default with Source|Rendered pill and offers 1-click Render toggle only for pure-math latex/tex blocks", async () => {
    expect(looksLikePureLatexMath("\\begin{align} a &= b \\end{align}")).toBe(true);
    expect(looksLikePureLatexMath("\\frac{1}{2} + \\sqrt{x}")).toBe(true);
    expect(
      looksLikePureLatexMath(
        "\\documentclass{article}\n\\usepackage{amsmath}\n\\section{Intro}",
      ),
    ).toBe(false);

    const md = [
      "```math",
      "\\nabla \\times \\mathbf{E} = -\\frac{\\partial \\mathbf{B}}{\\partial t}",
      "```",
      "",
      "```latex",
      "\\begin{align}",
      "  f(x) &= x^2 + 1",
      "\\end{align}",
      "```",
      "",
      "```latex",
      "\\documentclass{article}",
      "\\usepackage{amsmath}",
      "\\section{Introduction}",
      "Hello world.",
      "```",
    ].join("\n");

    const { container } = render(<RichMessageContent content={md} />);

    // 1. ```math renders as DisplayMath by default; ```latex defaults to code blocks (2 code blocks initially)
    await waitFor(() => {
      expect(
        container.querySelectorAll('[data-math-display="true"][data-math-rendered="true"]'),
      ).toHaveLength(1);
    });
    expect(container.querySelectorAll('[data-rich-code="true"]')).toHaveLength(2);

    // Toggle ```math from Rendered -> Source -> Rendered
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    expect(container.querySelectorAll('[data-rich-code="true"]')).toHaveLength(3);
    expect(container.querySelectorAll('[data-math-display="true"]')).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "Rendered" }));
    await waitFor(() => {
      expect(
        container.querySelectorAll('[data-math-display="true"][data-math-rendered="true"]'),
      ).toHaveLength(1);
    });

    // 2. Only the pure-math ```latex block has the 1-click Render button (not the \documentclass block!)
    const renderButtons = screen.getAllByRole("button", { name: "Render LaTeX math" });
    expect(renderButtons).toHaveLength(1);

    fireEvent.click(renderButtons[0]!);
    await waitFor(() => {
      expect(
        container.querySelectorAll('[data-math-display="true"][data-math-rendered="true"]'),
      ).toHaveLength(2);
    });
    // Only the full \documentclass block remains as code
    expect(container.querySelectorAll('[data-rich-code="true"]')).toHaveLength(1);

    // Switch the pure-math latex block back to source
    fireEvent.click(screen.getByRole("button", { name: "Show LaTeX source" }));
    expect(container.querySelectorAll('[data-rich-code="true"]')).toHaveLength(2);
  });
});
