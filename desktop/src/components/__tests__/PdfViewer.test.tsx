import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import {
  PdfViewer,
  parsePdfPageFragment,
  withPdfCacheBuster,
  type PdfDocumentLike,
  type PdfJsModuleLike,
  type PdfPageLike,
  type PdfRenderTaskLike,
} from "../PdfViewer";
import {
  FilePreviewPane,
  isLatexFile,
  siblingPdfPathForTex,
} from "../FilePreviewPane";
import { gatoIpc, type GatoSession } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";
import {
  clearMediaResolveCache,
  configureMediaServer,
  type LocalMediaInfo,
} from "../../lib/mediaUrl";

interface MockRenderCall {
  pageNumber: number;
  scale: number;
  width: number;
  height: number;
  transform?: number[];
  canvasWidth: number;
  canvasHeight: number;
  styleWidth: string;
  styleHeight: string;
}

function createMockPdfJs(options?: {
  numPages?: number | ((callIdx: number) => number);
  pageWidth?: number;
  pageHeight?: number;
  deferFirstRender?: boolean;
}) {
  const pageWidth = options?.pageWidth ?? 600;
  const pageHeight = options?.pageHeight ?? 800;
  const loadUrls: string[] = [];
  const renderCalls: MockRenderCall[] = [];
  const destroyedDocs: number[] = [];
  let docCounter = 0;
  let deferredFirstRender: {
    resolve: () => void;
    reject: (err: unknown) => void;
    cancel: ReturnType<typeof vi.fn>;
  } | null = null;

  const pdfjs: PdfJsModuleLike = {
    GlobalWorkerOptions: { workerSrc: "" },
    getDocument: vi.fn(({ url }: { url: string }) => {
      const idx = docCounter;
      docCounter += 1;
      loadUrls.push(url);
      const totalPages =
        typeof options?.numPages === "function"
          ? options.numPages(idx)
          : (options?.numPages ?? 5);

      const doc: PdfDocumentLike = {
        numPages: totalPages,
        getPage: vi.fn(async (pageNumber: number): Promise<PdfPageLike> => ({
          getViewport: ({ scale }) => ({
            width: pageWidth * scale,
            height: pageHeight * scale,
          }),
          render: ({ canvas, viewport, transform }): PdfRenderTaskLike => {
            renderCalls.push({
              pageNumber,
              scale: viewport.width / pageWidth,
              width: viewport.width,
              height: viewport.height,
              transform,
              canvasWidth: canvas?.width ?? 0,
              canvasHeight: canvas?.height ?? 0,
              styleWidth: canvas?.style.width ?? "",
              styleHeight: canvas?.style.height ?? "",
            });

            if (options?.deferFirstRender && renderCalls.length === 1) {
              let resolveFn!: () => void;
              let rejectFn!: (err: unknown) => void;
              const promise = new Promise<void>((res, rej) => {
                resolveFn = res;
                rejectFn = rej;
              });
              const cancel = vi.fn(() => {
                const cancelledErr = new Error("Rendering cancelled");
                cancelledErr.name = "RenderingCancelledException";
                rejectFn(cancelledErr);
              });
              deferredFirstRender = { resolve: resolveFn, reject: rejectFn, cancel };
              return { promise, cancel };
            }

            return {
              promise: Promise.resolve(),
              cancel: vi.fn(),
            };
          },
        })),
        destroy: vi.fn(async () => {
          destroyedDocs.push(idx);
        }),
      };

      return {
        promise: Promise.resolve(doc),
        destroy: vi.fn(async () => {}),
      };
    }),
  };

  return {
    pdfjs,
    loader: vi.fn(async () => pdfjs),
    loadUrls,
    renderCalls,
    destroyedDocs,
    getDeferredFirstRender: () => deferredFirstRender,
  };
}

function mockCanvas2dContext() {
  const ctx = {
    save: vi.fn(),
    restore: vi.fn(),
    clearRect: vi.fn(),
    fillRect: vi.fn(),
    scale: vi.fn(),
    setTransform: vi.fn(),
  } as unknown as CanvasRenderingContext2D;
  return vi
    .spyOn(HTMLCanvasElement.prototype, "getContext")
    .mockReturnValue(ctx);
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-latex-1",
    title: "Paper Draft",
    project_path: "/workspace/paper",
    artifact_dir: "",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: "main",
    main_repo_path: null,
    base_branch: "main",
    base_branch_override: null,
    is_sandboxed: false,
    ssh_host: null,
    ssh_remote_tmux: false,
    scratch: false,
    favorited: false,
    color: null,
    urgent: false,
    pinned_at: null,
    archived_at: null,
    snoozed_until: null,
    trashed_at: null,
    unread: false,
    has_managed_worktree: false,
    has_cleanable_worktree: false,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: true,
    profile: "default",
    cleanup_defaults: {
      delete_worktree: false,
      delete_branch: false,
      delete_sandbox: false,
      delete_to_trash: true,
    },
    remote_owner: null,
    remote_owner_key: null,
    view: "structured",
    acp_capable: false,
    acp_can_fork: false,
    acp_session_id: null,
    acp_agent: null,
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    ...overrides,
  };
}

describe("PdfViewer helpers & LaTeX utilities", () => {
  it("parses #page=N fragments and builds clean cache-busted PDF URLs", () => {
    expect(parsePdfPageFragment("http://127.0.0.1:45678/media?path=a.pdf#page=3")).toBe(3);
    expect(parsePdfPageFragment("paper.pdf#zoom=125&PAGE=11")).toBe(11);
    expect(parsePdfPageFragment("paper.pdf#page=0")).toBeNull();
    expect(parsePdfPageFragment("paper.pdf")).toBeNull();

    expect(
      withPdfCacheBuster("http://127.0.0.1:45678/media?token=abc&path=main.pdf#page=4", 1700001234),
    ).toBe("http://127.0.0.1:45678/media?token=abc&path=main.pdf&v=1700001234");

    expect(
      withPdfCacheBuster(
        "http://127.0.0.1:45678/media?token=abc&path=main.pdf&v=1000#page=4",
        2000,
        true,
      ),
    ).toBe("http://127.0.0.1:45678/media?token=abc&path=main.pdf&v=2000#page=4");

    expect(withPdfCacheBuster("http://127.0.0.1:45678/paper.pdf", 42)).toBe(
      "http://127.0.0.1:45678/paper.pdf?v=42",
    );
  });

  it("detects LaTeX file extensions and computes sibling .pdf paths for .tex files", () => {
    expect(isLatexFile("paper/main.tex")).toBe(true);
    expect(isLatexFile("styles/ieee.sty")).toBe(true);
    expect(isLatexFile("cls/rss.cls")).toBe(true);
    expect(isLatexFile("refs.bib")).toBe(true);
    expect(isLatexFile("appendix.LTX")).toBe(true);
    expect(isLatexFile("src/main.rs")).toBe(false);
    expect(isLatexFile("paper/main.pdf")).toBe(false);

    expect(siblingPdfPathForTex("paper/main.tex")).toBe("paper/main.pdf");
    expect(siblingPdfPathForTex("REPORT.TEX")).toBe("REPORT.pdf");
    expect(siblingPdfPathForTex("refs.bib")).toBeNull();
  });
});

describe("PdfViewer Retina cross-platform pdf.js rendering", () => {
  const originalDpr = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");

  beforeEach(() => {
    vi.restoreAllMocks();
    clearMediaResolveCache();
    configureMediaServer(null, null);
    Object.defineProperty(window, "devicePixelRatio", {
      configurable: true,
      value: 2,
    });
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
    configureMediaServer(null, null);
    if (originalDpr) {
      Object.defineProperty(window, "devicePixelRatio", originalDpr);
    }
  });

  it("renders compact mode at exact Retina 2x DPR with page count badge, compact arrows, and hover-expand", async () => {
    mockCanvas2dContext();
    const mock = createMockPdfJs({ numPages: 4, pageWidth: 600, pageHeight: 400 });
    const onExpand = vi.fn();

    const { container } = render(
      <PdfViewer
        mode="compact"
        url="http://127.0.0.1:45678/media?token=t&path=fig1_overview.pdf"
        filename="fig1_overview.pdf"
        compactHeightPx={420}
        onExpandFullscreen={onExpand}
        pdfjsLoader={mock.loader}
      />,
    );

    await waitFor(() => {
      expect(mock.renderCalls.length).toBeGreaterThanOrEqual(1);
    });

    const firstRender = mock.renderCalls[0]!;
    expect(firstRender.pageNumber).toBe(1);
    expect(firstRender.transform).toEqual([2, 0, 0, 2, 0, 0]);
    expect(firstRender.canvasWidth).toBe(Math.floor(firstRender.width * 2));
    expect(firstRender.canvasHeight).toBe(Math.floor(firstRender.height * 2));
    expect(firstRender.styleWidth).toBe(`${Math.floor(firstRender.width)}px`);

    const badge = container.querySelector('[data-pdf-page-badge="true"]');
    expect(badge?.textContent).toBe("1 / 4");

    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => {
      expect(badge?.textContent).toBe("2 / 4");
      expect(mock.renderCalls.some((c) => c.pageNumber === 2)).toBe(true);
    });

    fireEvent.click(screen.getByRole("button", { name: "Previous page" }));
    await waitFor(() => {
      expect(badge?.textContent).toBe("1 / 4");
    });

    fireEvent.click(screen.getByRole("button", { name: "Expand PDF fullscreen" }));
    expect(onExpand).toHaveBeenCalledTimes(1);
  });

  it("renders single-page compact badge as '1 pg' without page-turn arrows and clamps DPR to 3", async () => {
    mockCanvas2dContext();
    Object.defineProperty(window, "devicePixelRatio", {
      configurable: true,
      value: 4,
    });
    const mock = createMockPdfJs({ numPages: 1, pageWidth: 500, pageHeight: 300 });

    const { container } = render(
      <PdfViewer
        mode="compact"
        url="http://127.0.0.1:45678/media?token=t&path=forest_times.pdf"
        filename="forest_times.pdf"
        pdfjsLoader={mock.loader}
      />,
    );

    await waitFor(() => {
      expect(container.querySelector('[data-pdf-page-badge="true"]')?.textContent).toBe("1 pg");
    });
    expect(screen.queryByRole("button", { name: "Next page" })).toBeNull();
    expect(mock.renderCalls[0]?.transform).toEqual([3, 0, 0, 3, 0, 0]);
  });

  it("honors #page=3 initial jump, page stepper, editable jump, zoom Fit/manual, keyboard shortcuts, and paper tint toggle in full mode", async () => {
    mockCanvas2dContext();
    const mock = createMockPdfJs({ numPages: 12, pageWidth: 612, pageHeight: 792 });

    const { container } = render(
      <PdfViewer
        mode="full"
        url="http://127.0.0.1:45678/media?token=t&path=main.pdf#page=3"
        filename="main.pdf"
        enableWindowKeyboard
        pdfjsLoader={mock.loader}
      />,
    );

    // Starts on Page 3 and passes clean URL without #page=3 to pdf.js
    await waitFor(() => {
      expect(mock.renderCalls.some((c) => c.pageNumber === 3)).toBe(true);
    });
    expect(mock.loadUrls[0]).toBe("http://127.0.0.1:45678/media?token=t&path=main.pdf");

    const pageInput = screen.getByRole("textbox", { name: "Page number" }) as HTMLInputElement;
    expect(pageInput.value).toBe("3");
    expect(container.querySelector("[data-pdf-page-total]")?.textContent).toBe("12");

    // Stepper & editable page jump
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => expect(pageInput.value).toBe("4"));

    fireEvent.change(pageInput, { target: { value: "9" } });
    fireEvent.keyDown(pageInput, { key: "Enter" });
    await waitFor(() => {
      expect(pageInput.value).toBe("9");
      expect(mock.renderCalls.some((c) => c.pageNumber === 9)).toBe(true);
    });

    // Out-of-range page input clamps cleanly to numPages
    fireEvent.change(pageInput, { target: { value: "99" } });
    fireEvent.blur(pageInput);
    await waitFor(() => expect(pageInput.value).toBe("12"));

    // Window keyboard navigation: ArrowLeft -> page 11, + -> manual zoom, 0 -> Fit
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    await waitFor(() => expect(pageInput.value).toBe("11"));

    const zoomReadout = () => container.querySelector("[data-pdf-zoom]")?.getAttribute("data-pdf-zoom");
    expect(zoomReadout()).toBe("fit");

    fireEvent.click(screen.getByRole("button", { name: "Zoom in PDF" }));
    await waitFor(() => {
      expect(zoomReadout()).not.toBe("fit");
    });
    const zoomedVal = zoomReadout();

    fireEvent.click(screen.getByRole("button", { name: "Zoom out PDF" }));
    await waitFor(() => {
      expect(zoomReadout()).not.toBe(zoomedVal);
    });

    fireEvent.keyDown(window, { key: "0" });
    await waitFor(() => {
      expect(zoomReadout()).toBe("fit");
    });

    // Paper tint segmented toggle: Original (default) -> Dim -> Dark -> Original
    const paperSurface = container.querySelector('[data-pdf-paper-surface="true"]') as HTMLElement;
    const rootEl = container.querySelector('[data-pdf-viewer="pdfjs"]') as HTMLElement;
    expect(rootEl.getAttribute("data-pdf-tint")).toBe("original");
    expect(paperSurface.style.filter).toBe("");

    fireEvent.click(screen.getByRole("button", { name: "Dim" }));
    expect(rootEl.getAttribute("data-pdf-tint")).toBe("dim");
    expect(paperSurface.style.filter).toContain("brightness");

    fireEvent.click(screen.getByRole("button", { name: "Dark" }));
    expect(rootEl.getAttribute("data-pdf-tint")).toBe("dark");
    expect(paperSurface.style.filter).toBe("invert(0.88) hue-rotate(180deg)");

    fireEvent.click(screen.getByRole("button", { name: "Original" }));
    expect(rootEl.getAttribute("data-pdf-tint")).toBe("original");
    expect(paperSurface.style.filter).toBe("");
  });

  it("cancels in-flight RenderTask cleanly on rapid page changes without leaking RenderingCancelledException", async () => {
    mockCanvas2dContext();
    const mock = createMockPdfJs({ numPages: 5, deferFirstRender: true });

    const { container } = render(
      <PdfViewer
        mode="full"
        url="http://127.0.0.1:45678/media?token=t&path=paper.pdf"
        filename="paper.pdf"
        pdfjsLoader={mock.loader}
      />,
    );

    await waitFor(() => {
      expect(mock.getDeferredFirstRender()).not.toBeNull();
    });
    const firstDeferred = mock.getDeferredFirstRender()!;

    // Trigger page 2 while page 1 is still mid-render
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));

    await waitFor(() => {
      expect(firstDeferred.cancel).toHaveBeenCalledTimes(1);
      expect(mock.renderCalls.some((c) => c.pageNumber === 2)).toBe(true);
    });

    // Still in pdf.js mode (did NOT fall back to iframe on RenderingCancelledException)
    expect(container.querySelector('[data-pdf-viewer="pdfjs"]')).toBeTruthy();
    expect(container.querySelector("iframe")).toBeNull();
  });

  it("falls back cleanly to native iframe if pdf.js fails to initialize", async () => {
    mockCanvas2dContext();
    const failingLoader = vi.fn(async () => {
      throw new Error("worker blocked");
    });

    const { container } = render(
      <PdfViewer
        mode="compact"
        url="http://127.0.0.1:45678/media?token=t&path=fallback.pdf#page=2"
        filename="fallback.pdf"
        pdfjsLoader={failingLoader}
      />,
    );

    await waitFor(() => {
      const iframe = container.querySelector("iframe") as HTMLIFrameElement | null;
      expect(iframe).toBeTruthy();
      expect(iframe?.getAttribute("src")).toContain("fallback.pdf#page=2");
    });
  });

  it("live auto-reloads when mtimeMs changes on disk, stays on current page and zoom, clamps if shrunk, and shows Updated pill", async () => {
    mockCanvas2dContext();
    // Load 0: 10 pages; Load 1 (recompile): 10 pages; Load 2 (shorter recompile): 2 pages
    const pageCounts = [10, 10, 2];
    const mock = createMockPdfJs({
      numPages: (idx) => pageCounts[idx] ?? 2,
    });

    let currentMtime = 1_700_000_001_000;
    let currentSize = 4096;
    const resolveMedia = vi.fn(
      async (): Promise<LocalMediaInfo & { mtimeMs: number }> => ({
        exists: true,
        kind: "pdf",
        mime: "application/pdf",
        sizeBytes: currentSize,
        resolvedPath: "/workspace/paper/main.pdf",
        filename: "main.pdf",
        modifiedMs: currentMtime,
        mtimeMs: currentMtime,
      }),
    );

    const { container } = render(
      <PdfViewer
        mode="full"
        url="http://127.0.0.1:45678/media?token=t&path=main.pdf#page=4"
        filename="main.pdf"
        localPath="/workspace/paper/main.pdf"
        sessionRoot="/workspace/paper"
        initialMtimeMs={currentMtime}
        initialSizeBytes={currentSize}
        autoReload
        pollIntervalMs={250}
        resolveMedia={resolveMedia}
        pdfjsLoader={mock.loader}
      />,
    );

    await waitFor(() => {
      expect(mock.renderCalls.some((c) => c.pageNumber === 4)).toBe(true);
    });

    // Switch to manual zoom so we verify zoom is preserved across recompile
    fireEvent.click(screen.getByRole("button", { name: "Zoom in PDF" }));
    const manualZoomBefore = container
      .querySelector("[data-pdf-zoom]")
      ?.getAttribute("data-pdf-zoom");
    expect(manualZoomBefore).not.toBe("fit");

    // Simulate latexmk recompiling main.pdf on disk (new mtimeMs & size)
    currentMtime = 1_700_000_005_000;
    currentSize = 8192;

    await waitFor(
      () => {
        expect(mock.loadUrls.length).toBe(2);
      },
      { timeout: 1500 },
    );

    // Reloaded with cache-buster `&v=<newMtimeMs>` and stayed on Page 4 + manual zoom + showed Updated pill
    expect(mock.loadUrls[1]).toContain("v=1700000005000");
    const pageInput = screen.getByRole("textbox", { name: "Page number" }) as HTMLInputElement;
    expect(pageInput.value).toBe("4");
    expect(container.querySelector("[data-pdf-zoom]")?.getAttribute("data-pdf-zoom")).toBe(
      manualZoomBefore,
    );
    expect(container.querySelector('[data-pdf-updated="true"]')?.textContent).toContain("Updated");
    expect(mock.destroyedDocs).toContain(0);

    // Simulate a second recompile that reduces the PDF to 2 pages -> page 4 clamps cleanly to page 2
    currentMtime = 1_700_000_009_000;
    currentSize = 2048;

    await waitFor(
      () => {
        expect(mock.loadUrls.length).toBe(3);
      },
      { timeout: 1500 },
    );
    await waitFor(() => {
      expect(pageInput.value).toBe("2");
      expect(container.querySelector("[data-pdf-page-total]")?.textContent).toBe("2");
    });
  });

  it("auto-fits PDF width when ResizeObserver reports a container resize and pauses polling while hidden", async () => {
    mockCanvas2dContext();
    const mock = createMockPdfJs({ numPages: 3, pageWidth: 600, pageHeight: 800 });

    let resizeCb: ResizeObserverCallback | null = null;
    const OriginalRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCb = cb;
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    const resolveMedia = vi.fn(
      async (): Promise<LocalMediaInfo & { mtimeMs: number }> => ({
        exists: true,
        kind: "pdf",
        mime: "application/pdf",
        sizeBytes: 1024,
        resolvedPath: "/workspace/paper/main.pdf",
        filename: "main.pdf",
        modifiedMs: 1000,
        mtimeMs: 1000,
      }),
    );

    const hiddenDesc = Object.getOwnPropertyDescriptor(document, "hidden");
    const visDesc = Object.getOwnPropertyDescriptor(document, "visibilityState");
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "hidden",
    });

    try {
      render(
        <PdfViewer
          mode="full"
          url="http://127.0.0.1:45678/media?token=t&path=main.pdf"
          filename="main.pdf"
          localPath="/workspace/paper/main.pdf"
          initialMtimeMs={1000}
          initialSizeBytes={1024}
          autoReload
          pollIntervalMs={250}
          resolveMedia={resolveMedia}
          pdfjsLoader={mock.loader}
        />,
      );

      await waitFor(() => {
        expect(mock.renderCalls.length).toBeGreaterThanOrEqual(1);
      });
      const countBeforeResize = mock.renderCalls.length;

      // Trigger ResizeObserver width change to 932px (available width = 900px -> scale = 1.5)
      act(() => {
        resizeCb?.(
          [{ contentRect: { width: 932 } } as ResizeObserverEntry],
          {} as ResizeObserver,
        );
      });

      await waitFor(() => {
        expect(mock.renderCalls.length).toBeGreaterThan(countBeforeResize);
        const latest = mock.renderCalls[mock.renderCalls.length - 1]!;
        expect(latest.scale).toBeCloseTo(1.5, 2);
      });

      // Wait >1 poll interval while hidden -> zero resolveMedia calls
      await new Promise((r) => setTimeout(r, 320));
      expect(resolveMedia).not.toHaveBeenCalled();
    } finally {
      globalThis.ResizeObserver = OriginalRO;
      if (hiddenDesc) Object.defineProperty(document, "hidden", hiddenDesc);
      else delete (document as unknown as Record<string, unknown>).hidden;
      if (visDesc) Object.defineProperty(document, "visibilityState", visDesc);
      else delete (document as unknown as Record<string, unknown>).visibilityState;
    }
  });
});

describe("FilePreviewPane LaTeX highlighting & .tex <-> sibling .pdf toggle", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    clearMediaResolveCache();
    configureMediaServer(null, null);
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
    configureMediaServer(null, null);
  });

  it("highlights LaTeX syntax and shows a Source | PDF segmented toggle when a sibling .pdf exists", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["paper/main.tex", "paper/main.pdf", "paper/draft.tex"],
      truncated: false,
    });
    vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content: [
        "% NeurIPS camera-ready draft",
        "\\documentclass{article}",
        "\\section{Method}",
        "\\begin{equation}",
        "  \\mathcal{L}(\\theta) = \\frac{1}{2} $x^2$",
        "\\end{equation}",
        "See \\cite{vaswani2017} and Fig.~\\ref{fig:overview}.",
      ].join("\n"),
      is_binary: false,
      truncated: false,
    });

    const resolveMedia = vi.fn(async (path: string): Promise<LocalMediaInfo> => {
      if (path === "paper/main.pdf") {
        return {
          exists: true,
          kind: "pdf",
          mime: "application/pdf",
          sizeBytes: 32_768,
          resolvedPath: "/workspace/paper/paper/main.pdf",
          filename: "main.pdf",
          modifiedMs: 1_700_000_111_000,
        };
      }
      return {
        exists: false,
        kind: null,
        mime: null,
        sizeBytes: 0,
        resolvedPath: null,
        filename: path.split("/").pop() ?? "",
        modifiedMs: null,
      };
    });

    const { container, rerender } = render(
      <FilePreviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        selectedFilePath="paper/main.tex"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    // LaTeX syntax tokens rendered in Source mode
    await waitFor(() => {
      expect(container.querySelector('[data-latex-token="comment"]')?.textContent).toBe(
        "% NeurIPS camera-ready draft",
      );
      expect(container.querySelector('[data-latex-token="section"]')?.textContent).toBe(
        "\\documentclass",
      );
      expect(container.querySelector('[data-latex-token="env"]')?.textContent).toBe("\\begin");
      expect(container.querySelector('[data-latex-token="env-name"]')?.textContent).toBe(
        "equation",
      );
      expect(container.querySelector('[data-latex-token="math"]')?.textContent).toBe("$x^2$");
      expect(container.querySelector('[data-latex-token="ref"]')?.textContent).toBe("\\cite");
      expect(container.querySelector('[data-latex-token="brace"]')).toBeTruthy();
    });

    // Smart Source | PDF segmented toggle appears once sibling main.pdf is found
    const toggle = await waitFor(() => screen.getByTestId("tex-pdf-toggle"));
    const sourceBtn = toggle.querySelectorAll("button")[0]!;
    const pdfBtn = toggle.querySelectorAll("button")[1]!;
    expect(sourceBtn.getAttribute("aria-pressed")).toBe("true");
    expect(pdfBtn.getAttribute("aria-pressed")).toBe("false");

    // Flip to compiled sibling PDF preview in 1 click
    fireEvent.click(pdfBtn);
    await waitFor(() => {
      expect(pdfBtn.getAttribute("aria-pressed")).toBe("true");
      const pdfCard = container.querySelector('[data-media-card="pdf"]');
      expect(pdfCard).toBeTruthy();
      expect(pdfCard?.querySelector("iframe")?.getAttribute("src")).toContain("main.pdf");
    });

    // Flip right back to LaTeX Source
    fireEvent.click(sourceBtn);
    await waitFor(() => {
      expect(sourceBtn.getAttribute("aria-pressed")).toBe("true");
      expect(container.querySelector('[data-latex-token="section"]')).toBeTruthy();
    });

    // Selecting a .tex file without a sibling .pdf hides the toggle cleanly
    rerender(
      <FilePreviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        selectedFilePath="paper/draft.tex"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      expect(resolveMedia).toHaveBeenCalledWith("paper/draft.pdf", "/workspace/paper", undefined);
    });
    expect(screen.queryByTestId("tex-pdf-toggle")).toBeNull();
  });
});
