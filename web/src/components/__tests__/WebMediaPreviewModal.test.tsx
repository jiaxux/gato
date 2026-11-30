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

beforeEach(() => {
  blobCounter = 0;
  createObjectURLSpy.mockClear();
  revokeObjectURLSpy.mockClear();
  vi.stubGlobal("URL", {
    ...URL,
    createObjectURL: createObjectURLSpy,
    revokeObjectURL: revokeObjectURLSpy,
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("WebMediaPreviewModal", () => {
  it("loads an image into a blob URL and revokes it on unmount", async () => {
    const fetchSpy = vi
      .spyOn(globalThis, "fetch")
      .mockResolvedValue(new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }));

    const { unmount } = render(
      <WebMediaPreviewModal sessionId="s1" mediaPath="/tmp/shot.png" onClose={vi.fn()} />,
    );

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
});
