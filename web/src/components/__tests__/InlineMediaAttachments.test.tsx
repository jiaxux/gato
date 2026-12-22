// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

const tokenMock = vi.hoisted(() => ({
  value: null as string | null,
}));

vi.mock("../../lib/token", () => ({
  getToken: () => tokenMock.value,
}));

vi.mock("../../hooks/useSessionFeed", () => ({
  useSessionFeed: () => ({
    supported: true,
    feed: {
      conversation: "conv-media",
      total: 2,
      start: 0,
      items: [
        {
          kind: "message" as const,
          role: "user" as const,
          text: "Check this photo\n/tmp/upload.png",
          ts: 1_700_000_000_000,
        },
        {
          kind: "message" as const,
          role: "agent" as const,
          text: "Saved report to docs/spec.pdf",
          ts: 1_700_000_005_000,
        },
      ],
      permission: null,
    },
    offline: false,
    loadingOlder: false,
    loadOlder: vi.fn(),
    refresh: vi.fn(),
  }),
}));

vi.mock("../../hooks/useMobileKeyboard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../hooks/useMobileKeyboard")>();
  return {
    ...actual,
    useMobileKeyboard: () => ({
      isMobile: true,
      keyboardOpen: false,
      keyboardHeight: 0,
      viewportHeight: 844,
      viewportOffsetTop: 0,
      iosPwaAccessoryOverlap: false,
    }),
  };
});

vi.mock("../acp/Markdown", () => ({
  Markdown: ({ text }: { text: string }) => <div>{text}</div>,
}));

import {
  InlineImageCard,
  InlineMediaFileViewer,
  InlineMediaGallery,
  InlinePdfCard,
  InlineVideoCard,
} from "../InlineMediaAttachments";
import { ChatFeedView } from "../chat/ChatFeedView";
import { MobileChatTimeline } from "../agent-chat/MobileChatTimeline";
import type { SessionResponse } from "../../lib/types";

let blobCounter = 0;
const createObjectURLSpy = vi.fn((_blob: Blob) => `blob:inline-${++blobCounter}`);
const revokeObjectURLSpy = vi.fn();
const origCreateObjectURL = URL.createObjectURL;
const origRevokeObjectURL = URL.revokeObjectURL;

beforeEach(() => {
  blobCounter = 0;
  tokenMock.value = null;
  window.localStorage.clear();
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

describe("InlineImageCard", () => {
  it("uses direct lazy /media URL in cookie auth mode and collapses to null on error", () => {
    const onOpen = vi.fn();
    const { container } = render(<InlineImageCard sessionId="s1" mediaPath="/tmp/shot.png" onOpen={onOpen} />);

    const img = screen.getByAltText("shot.png") as HTMLImageElement;
    expect(img.getAttribute("src")).toBe("/api/sessions/s1/media?path=%2Ftmp%2Fshot.png");
    expect(img.getAttribute("loading")).toBe("lazy");

    fireEvent.click(screen.getByTestId("inline-image-card"));
    expect(onOpen).toHaveBeenCalledWith("/tmp/shot.png");

    // 404 / decode error must collapse silently to null (no broken img icon).
    fireEvent.error(img);
    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toBe("");
  });

  it("uses auth-fetch -> blob URL in bearer token mode and revokes on unmount", async () => {
    tokenMock.value = "tok-abc";
    const fetchSpy = vi
      .spyOn(globalThis, "fetch")
      .mockResolvedValue(new Response(new Blob(["png"], { type: "image/png" }), { status: 200 }));

    const { unmount } = render(<InlineImageCard sessionId="s1" mediaPath="out/chart.png" />);

    const img = (await screen.findByAltText("chart.png")) as HTMLImageElement;
    expect(img.getAttribute("src")).toBe("blob:inline-1");
    expect(fetchSpy).toHaveBeenCalledWith(
      "/api/sessions/s1/media?path=out%2Fchart.png",
      expect.objectContaining({
        credentials: "same-origin",
        headers: { Authorization: "Bearer tok-abc" },
      }),
    );

    unmount();
    expect(revokeObjectURLSpy).toHaveBeenCalledWith("blob:inline-1");
  });

  it("silently collapses to null on 404/403 in bearer token mode and supports custom inert fallback", async () => {
    tokenMock.value = "tok-abc";
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("Not Found", { status: 404 }));

    const { container } = render(<InlineImageCard sessionId="s1" mediaPath="/tmp/missing.png" />);
    await waitFor(() => expect(globalThis.fetch).toHaveBeenCalledTimes(1));
    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toBe("");

    cleanup();
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("Forbidden", { status: 403 }));
    render(
      <InlineImageCard
        sessionId="s1"
        mediaPath="/etc/secret.png"
        fallback={<span className="acp-inert-path">secret alt</span>}
      />,
    );
    expect(await screen.findByText("secret alt")).toBeTruthy();
  });

  it("falls back to authenticated fetch when passphrase device-binding rejects a bare img", async () => {
    // Passphrase wall: no bearer token, but device binding secret exists in localStorage.
    window.localStorage.setItem("aoe_device_binding_secret_v1", "a".repeat(43));
    const fetchSpy = vi
      .spyOn(globalThis, "fetch")
      .mockResolvedValue(new Response(new Blob(["png"], { type: "image/png" }), { status: 200 }));

    render(<InlineImageCard sessionId="s1" mediaPath="/tmp/passphrase.png" />);
    const directImg = screen.getByAltText("passphrase.png") as HTMLImageElement;
    expect(directImg.getAttribute("src")).toBe("/api/sessions/s1/media?path=%2Ftmp%2Fpassphrase.png");

    fireEvent.error(directImg);
    await waitFor(() => {
      const recovered = screen.getByAltText("passphrase.png") as HTMLImageElement;
      expect(recovered.getAttribute("src")).toBe("blob:inline-1");
    });
    expect(fetchSpy).toHaveBeenCalledTimes(1);
  });
});

describe("InlinePdfCard", () => {
  it("probes with Range: bytes=0-0, parses Content-Range size, and opens modal on tap", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Uint8Array([0x25]), {
        status: 206,
        headers: {
          "Content-Range": "bytes 0-0/245760",
          "Content-Type": "application/pdf",
        },
      }),
    );
    const onOpen = vi.fn();

    render(<InlinePdfCard sessionId="s1" mediaPath="docs/design-spec.pdf" onOpen={onOpen} />);

    const card = await screen.findByTestId("inline-pdf-card");
    expect(card.textContent).toContain("design-spec.pdf");
    expect(card.textContent).toContain("PDF · 240 KB");
    expect(fetchSpy).toHaveBeenCalledWith(
      "/api/sessions/s1/media?path=docs%2Fdesign-spec.pdf",
      expect.objectContaining({
        credentials: "same-origin",
        headers: { Range: "bytes=0-0" },
        signal: expect.any(AbortSignal),
      }),
    );

    fireEvent.click(card);
    expect(onOpen).toHaveBeenCalledWith("docs/design-spec.pdf");
  });

  it("hides cleanly on 404/403 probe responses", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("Not found", { status: 404 }));

    const { container } = render(<InlinePdfCard sessionId="s1" mediaPath="docs/missing.pdf" />);
    await waitFor(() => expect(globalThis.fetch).toHaveBeenCalledTimes(1));
    expect(container.querySelector("[data-testid='inline-pdf-card']")).toBeNull();
    expect(container.textContent).toBe("");
  });
});

describe("InlineVideoCard", () => {
  it("renders inline video with playsInline, VID footer, fullscreen trigger, and hides on error", () => {
    const onOpen = vi.fn();
    const { container } = render(<InlineVideoCard sessionId="s1" mediaPath="/tmp/demo.mp4" onOpen={onOpen} />);

    const video = container.querySelector("video") as HTMLVideoElement;
    expect(video).toBeTruthy();
    expect(video.hasAttribute("controls")).toBe(true);
    expect(video.hasAttribute("playsinline")).toBe(true);
    expect(video.getAttribute("preload")).toBe("metadata");
    expect(screen.getByText("VID")).toBeTruthy();
    expect(screen.getByText("demo.mp4")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Open video demo.mp4 fullscreen" }));
    expect(onOpen).toHaveBeenCalledWith("/tmp/demo.mp4");

    fireEvent.error(video);
    expect(container.querySelector("video")).toBeNull();
  });
});

describe("InlineMediaGallery", () => {
  it("stamps data-no-swipe-drawer and renders extracted media while skipping markdown images", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Uint8Array([0x25]), {
        status: 206,
        headers: { "Content-Range": "bytes 0-0/2048" },
      }),
    );
    render(
      <InlineMediaGallery
        sessionId="s1"
        text={"![inline](/tmp/already.png)\nSee /tmp/photo.png and docs/spec.pdf and /tmp/clip.mp4"}
      />,
    );

    const gallery = screen.getByTestId("inline-media-gallery");
    expect(gallery.getAttribute("data-no-swipe-drawer")).toBe("true");
    expect(screen.getByAltText("photo.png")).toBeTruthy();
    expect(screen.queryByAltText("already.png")).toBeNull();
    expect(await screen.findByTestId("inline-pdf-card")).toBeTruthy();
    expect(screen.getByTestId("inline-video-card")).toBeTruthy();
  });

  it("renders nothing when no local media paths exist", () => {
    const { container } = render(
      <InlineMediaGallery sessionId="s1" text="Check https://example.com/pic.png and src/main.rs" />,
    );
    expect(container.firstChild).toBeNull();
  });
});

describe("InlineMediaFileViewer", () => {
  it("renders PDF inline with Open Full PDF and Fullscreen buttons", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["%PDF"], { type: "application/pdf" }), { status: 200 }),
    );
    const onBack = vi.fn();
    const onOpenFullscreen = vi.fn();

    render(
      <InlineMediaFileViewer
        sessionId="s1"
        filePath="docs/manual.pdf"
        onBack={onBack}
        onOpenFullscreen={onOpenFullscreen}
      />,
    );

    const iframe = (await screen.findByTitle("manual.pdf")) as HTMLIFrameElement;
    expect(iframe.src).toBe("blob:inline-1");
    expect(screen.getByText("Open Full PDF")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Open fullscreen preview" }));
    expect(onOpenFullscreen).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Back to files" }));
    expect(onBack).toHaveBeenCalledTimes(1);
  });
});

describe("ChatFeedView and MobileChatTimeline inline media integration", () => {
  it("renders inline media under user & agent messages in ChatFeedView and lazy-opens WebMediaPreviewModal", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      if (url.includes("spec.pdf")) {
        return new Response(new Uint8Array([0x25]), {
          status: 206,
          headers: { "Content-Range": "bytes 0-0/10240" },
        });
      }
      return new Response(new Blob(["img"], { type: "image/png" }), { status: 200 });
    });

    const session = {
      id: "sess-media",
      title: "Media session",
      project_path: "/tmp/repo",
      group_path: "dev",
      tool: "claude",
      status: "Idle",
      yolo_mode: false,
      created_at: new Date().toISOString(),
      last_accessed_at: null,
      last_error: null,
      branch: "main",
      main_repo_path: null,
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
    } as SessionResponse;

    render(<ChatFeedView session={session} active onShowTerminal={vi.fn()} onUnsupported={vi.fn()} hideMobileHeader />);

    // User uploaded photo renders inline.
    const uploadImg = screen.getByAltText("upload.png") as HTMLImageElement;
    expect(uploadImg.getAttribute("src")).toBe("/api/sessions/sess-media/media?path=%2Ftmp%2Fupload.png");

    // Agent PDF renders inline via Range probe.
    expect(await screen.findByText("PDF · 10 KB")).toBeTruthy();

    // Tapping the inline image opens the lazy WebMediaPreviewModal.
    fireEvent.click(screen.getByTestId("inline-image-card"));
    expect(await screen.findByRole("dialog", { name: "Preview upload.png" })).toBeTruthy();
  });

  it("resolves mediaSessionId (from_id -> to_id -> selectedDmPeer.id) and makes media tokens tappable in MobileChatTimeline", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(new Blob(["img"], { type: "image/png" }), { status: 200 }),
    );

    const messages = [
      {
        seq: 1,
        ts: new Date().toISOString(),
        from_id: "sess-agent-1",
        from_title: "Designer",
        from_tool: "claude",
        to_id: "human",
        to_group: null,
        to_title: "You",
        reply_to: null,
        kind: "message" as const,
        body: "Check out docs/mockup.png and `/tmp/alt.png`",
        delivered: true,
      },
      {
        seq: 2,
        ts: new Date().toISOString(),
        from_id: "human",
        from_title: "You",
        from_tool: "web",
        to_id: null,
        to_group: null,
        to_title: "Designer",
        reply_to: null,
        kind: "message" as const,
        body: "Sending /tmp/photo.png",
        delivered: true,
      },
    ];

    render(
      <MobileChatTimeline
        channel={{ kind: "dm", peerId: "sess-dm-peer" }}
        selectedDmPeer={{
          id: "sess-dm-peer",
          title: "Designer",
          tool: "claude",
          status: "idle",
          state: "live",
          group: "",
          path: "/repo",
          is_self: false,
          is_structured: false,
          unread: 0,
          branch: null,
          planSummary: null,
          chatActive: true,
          isLiveSession: true,
        }}
        selectedGroup={null}
        activePeerCount={1}
        otherUnreadCount={0}
        messages={messages}
        allMessagesBySeq={new Map(messages.map((m) => [m.seq, m]))}
        peersById={new Map()}
        liveSessionIds={new Set(["sess-agent-1", "sess-dm-peer"])}
        threadIndex={{ rootBySeq: new Map(), membersByRoot: new Map() }}
        loading={false}
        refreshing={false}
        loadError={null}
        readOnly={false}
        onBack={vi.fn()}
        onRefresh={vi.fn()}
        onOpenThread={vi.fn()}
        onStartReply={vi.fn()}
        onMentionClick={vi.fn()}
        onRetryOptimistic={vi.fn()}
        onDismissOptimistic={vi.fn()}
      />,
    );

    // Message 1 resolves to from_id (`sess-agent-1`); message 2 (from human, to_id null) falls back to selectedDmPeer.id (`sess-dm-peer`).
    const mockupImg = screen.getByAltText("mockup.png") as HTMLImageElement;
    expect(mockupImg.getAttribute("src")).toBe("/api/sessions/sess-agent-1/media?path=docs%2Fmockup.png");

    const photoImg = screen.getByAltText("photo.png") as HTMLImageElement;
    expect(photoImg.getAttribute("src")).toBe("/api/sessions/sess-dm-peer/media?path=%2Ftmp%2Fphoto.png");

    // Inline code token `/tmp/alt.png` is a tappable button that opens WebMediaPreviewModal.
    const codeMediaBtn = screen.getByRole("button", { name: "/tmp/alt.png" });
    fireEvent.click(codeMediaBtn);
    expect(await screen.findByRole("dialog", { name: "Preview alt.png" })).toBeTruthy();
  });
});
