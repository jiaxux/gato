// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("../../lib/token", () => ({
  getToken: vi.fn(() => "tok-123"),
}));

import { WebMediaPreviewModal } from "../WebMediaPreviewModal";

let blobCounter = 0;
const createObjectURLSpy = vi.fn((_blob: Blob) => `blob:mock-${++blobCounter}`);
const revokeObjectURLSpy = vi.fn();
const origCreateObjectURL = URL.createObjectURL;
const origRevokeObjectURL = URL.revokeObjectURL;

beforeEach(() => {
  blobCounter = 0;
  createObjectURLSpy.mockClear();
  revokeObjectURLSpy.mockClear();
  URL.createObjectURL = createObjectURLSpy;
  URL.revokeObjectURL = revokeObjectURLSpy;
});

afterEach(() => {
  cleanup();
  URL.createObjectURL = origCreateObjectURL;
  URL.revokeObjectURL = origRevokeObjectURL;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("WebMediaPreviewModal", () => {
  it("loads an image into a blob URL and revokes it on unmount", async () => {
    const fetchSpy = vi
      .spyOn(globalThis, "fetch")
      .mockResolvedValue(new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }));

    const { unmount } = render(<WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/shot.png" onClose={vi.fn()} />);

    const img = (await screen.findByAltText("shot.png")) as HTMLImageElement;
    expect(img.src).toBe("blob:mock-1");
    expect(fetchSpy).toHaveBeenCalledWith(
      "/api/sessions/s1/media?path=%2Ftmp%2Fshot.png",
      expect.objectContaining({
        headers: { Authorization: "Bearer tok-123" },
        signal: expect.any(AbortSignal),
      }),
    );

    unmount();
    expect(revokeObjectURLSpy).toHaveBeenCalledWith("blob:mock-1");
  });

  it("renders a PDF inside an iframe and closes on Escape inside local keyboard scope", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["%PDF"], { type: "application/pdf" }), { status: 200 }),
    );
    const onClose = vi.fn();

    render(<WebMediaPreviewModal sessionId="s1" mediaPath="/docs/spec.pdf" onClose={onClose} />);
    const dialog = screen.getByRole("dialog");
    expect(dialog.hasAttribute("data-local-keyboard-scope")).toBe(true);

    const iframe = (await screen.findByTitle("spec.pdf")) as HTMLIFrameElement;
    expect(iframe.src).toBe("blob:mock-1");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("aborts an in-flight video fallback fetch on unmount without leaking a blob URL", async () => {
    let resolveFetch!: (res: Response) => void;
    let capturedSignal: AbortSignal | undefined;
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation((_url, init) => {
      capturedSignal = init?.signal as AbortSignal | undefined;
      return new Promise<Response>((resolve) => {
        resolveFetch = resolve;
      });
    });

    const { container, unmount } = render(
      <WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/clip.mp4" onClose={vi.fn()} />,
    );
    const video = container.querySelector("video") as HTMLVideoElement;
    expect(video).toBeTruthy();

    // Firing onError twice while the fallback fetch is pending triggers only 1 fetch.
    fireEvent.error(video);
    fireEvent.error(video);
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    expect(capturedSignal?.aborted).toBe(false);

    unmount();
    expect(capturedSignal?.aborted).toBe(true);

    // Resolve after unmount: must not allocate or leak a blob URL.
    resolveFetch(new Response(new Blob(["mp4"], { type: "video/mp4" }), { status: 200 }));
    await Promise.resolve();
    await Promise.resolve();
    expect(createObjectURLSpy).not.toHaveBeenCalled();
  });

  it("resets stale error state when mediaPath changes from a failed image to a video", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response("Not found", { status: 404 }));

    const { container, rerender } = render(
      <WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/missing.png" onClose={vi.fn()} />,
    );

    await screen.findByText("Unable to preview media");
    expect(screen.getByText("Not found")).toBeTruthy();

    rerender(<WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/demo.mp4" onClose={vi.fn()} />);

    await waitFor(() => expect(screen.queryByText("Unable to preview media")).toBeNull());
    const video = container.querySelector("video") as HTMLVideoElement;
    expect(video).toBeTruthy();
    expect(video.getAttribute("src")).toBe("/api/sessions/s1/media?path=%2Ftmp%2Fdemo.mp4");
  });

  it("applies iOS PWA z-[95], data-no-swipe-drawer, and Open Full PDF action bar", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["%PDF"], { type: "application/pdf" }), { status: 200 }),
    );
    render(<WebMediaPreviewModal sessionId="s1" mediaPath="/docs/multi.pdf" onClose={vi.fn()} />);

    const dialog = screen.getByRole("dialog");
    expect(dialog.className).toContain("z-[95]");
    expect(dialog.getAttribute("data-no-swipe-drawer")).toBe("true");

    await screen.findByTitle("multi.pdf");
    const openFullPdf = screen.getByRole("link", { name: /Open Full PDF/i });
    expect(openFullPdf.getAttribute("href")).toBe("blob:mock-1");
    expect(openFullPdf.getAttribute("target")).toBe("_blank");
  });

  it("toggles 1x/2x image zoom on double-click and zoom button", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }),
    );
    render(<WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/zoom.png" onClose={vi.fn()} />);

    const img = (await screen.findByAltText("zoom.png")) as HTMLImageElement;
    expect(img.getAttribute("data-zoom")).toBe("1");

    fireEvent.doubleClick(img);
    expect(img.getAttribute("data-zoom")).toBe("2");

    fireEvent.click(screen.getByRole("button", { name: "Zoom out to 1x" }));
    expect(img.getAttribute("data-zoom")).toBe("1");
  });

  it("dismisses on downward swipe past threshold and stays open below threshold", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }),
    );
    const onClose = vi.fn();
    render(<WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/swipe.png" onClose={onClose} />);
    await screen.findByAltText("swipe.png");

    const dialog = screen.getByRole("dialog");
    // Short drag (30px, slow) snaps back without closing.
    const perfSpy = vi.spyOn(performance, "now");
    perfSpy.mockReturnValue(1000);
    fireEvent.touchStart(dialog, { touches: [{ clientX: 120, clientY: 100 }] });
    perfSpy.mockReturnValue(1400);
    fireEvent.touchMove(dialog, { touches: [{ clientX: 120, clientY: 130 }] });
    fireEvent.touchEnd(dialog);
    expect(onClose).not.toHaveBeenCalled();

    // Long drag (150px) dismisses.
    perfSpy.mockReturnValue(2000);
    fireEvent.touchStart(dialog, { touches: [{ clientX: 120, clientY: 100 }] });
    perfSpy.mockReturnValue(2200);
    fireEvent.touchMove(dialog, { touches: [{ clientX: 122, clientY: 250 }] });
    fireEvent.touchEnd(dialog);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("invokes navigator.share with File when available", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }),
    );
    const shareSpy = vi.fn().mockResolvedValue(undefined);
    const canShareSpy = vi.fn().mockReturnValue(true);
    Object.defineProperty(navigator, "share", { value: shareSpy, configurable: true });
    Object.defineProperty(navigator, "canShare", { value: canShareSpy, configurable: true });

    render(<WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/share.png" onClose={vi.fn()} />);
    await screen.findByAltText("share.png");

    fireEvent.click(screen.getByRole("button", { name: "Share share.png" }));
    await waitFor(() => expect(shareSpy).toHaveBeenCalledTimes(1));
    expect(shareSpy.mock.calls[0]?.[0]).toEqual(
      expect.objectContaining({
        title: "share.png",
        files: [expect.any(File)],
      }),
    );

    // Clean up custom navigator props so other tests aren't affected.
    Object.defineProperty(navigator, "share", { value: undefined, configurable: true });
    Object.defineProperty(navigator, "canShare", { value: undefined, configurable: true });
  });
});
