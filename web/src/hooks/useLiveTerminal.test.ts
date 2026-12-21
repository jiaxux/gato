// @vitest-environment jsdom
//
// Core lifecycle and regression tests for useLiveTerminal:
// 1. Session switch resets readingRef and desiredRef.window so the new session
//    neither replays a prior reading window on open nor ignores enterReading.
// 2. Input buffered before size_owner(false) is discarded and does NOT flush
//    on a later size_owner(true).
// 3. sessionId -> null resets snapshot to INITIAL_STATE.
// 4. Backoff countdown, CLOSE_CODE_PTY_DEAD (4001) stopping retries,
//    manualReconnect, and visibilitychange wake reconnect.

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useLiveTerminal } from "./useLiveTerminal";

vi.mock("../lib/token", () => ({ getToken: () => null }));
vi.mock("../lib/deviceBinding", () => ({
  getOrCreateDeviceBindingSecret: () => "test-secret",
}));
vi.mock("../lib/api", () => ({
  reportTelemetrySeen: vi.fn(),
}));

interface FakeSocket {
  url: string;
  readyState: number;
  onopen: ((ev: Event) => void) | null;
  onclose: ((ev: CloseEvent) => void) | null;
  onmessage: ((ev: MessageEvent) => void) | null;
  sent: Array<string | Uint8Array>;
  close: () => void;
}

const sockets: FakeSocket[] = [];
let originalWebSocket: typeof WebSocket;

class FakeWebSocket implements FakeSocket {
  url: string;
  readyState = 0;
  onopen: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  binaryType = "blob";
  sent: Array<string | Uint8Array> = [];
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  constructor(url: string, _protocols?: string | string[]) {
    this.url = url;
    sockets.push(this);
  }
  close(): void {
    const wasOpen = this.readyState !== FakeWebSocket.CLOSED;
    this.readyState = FakeWebSocket.CLOSED;
    if (wasOpen && this.onclose) {
      this.onclose(new CloseEvent("close", { code: 1000 }));
    }
  }
  send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void {
    if (typeof data === "string") this.sent.push(data);
    else this.sent.push(new Uint8Array(data as ArrayBuffer));
  }
}

function openSocket(socket: FakeSocket) {
  socket.readyState = FakeWebSocket.OPEN;
  act(() => socket.onopen?.({} as Event));
}

function deliver(socket: FakeSocket, payload: unknown) {
  act(() => socket.onmessage?.({ data: JSON.stringify(payload) } as MessageEvent));
}

function closeSocket(socket: FakeSocket, code = 1006) {
  socket.readyState = FakeWebSocket.CLOSED;
  act(() => socket.onclose?.(new CloseEvent("close", { code })));
}

function parsedJsonMessages(socket: FakeSocket): Array<Record<string, unknown>> {
  return socket.sent
    .filter((m): m is string => typeof m === "string")
    .map((m) => JSON.parse(m) as Record<string, unknown>);
}

beforeEach(() => {
  sockets.length = 0;
  originalWebSocket = global.WebSocket;
  global.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
});

afterEach(() => {
  vi.useRealTimers();
  global.WebSocket = originalWebSocket;
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
});

describe("useLiveTerminal lifecycle & regressions", () => {
  it("resets readingRef and desiredRef.window across session switches", () => {
    const { result, rerender } = renderHook(({ id }: { id: string | null }) => useLiveTerminal(id), {
      initialProps: { id: "s1" as string | null },
    });
    const s1 = sockets[0];
    openSocket(s1);
    deliver(s1, { type: "frame", content: "old\n", rows: 24, history: 1500 });

    act(() => result.current.enterReading(24));
    expect(result.current.state.reading).toBe(true);
    expect(parsedJsonMessages(s1)).toContainEqual({ type: "window", lines: 1524 });

    // Switch to s2: s2 must not replay s1's huge reading window on open, and
    // enterReading must work on s2 instead of silently no-oping.
    rerender({ id: "s2" });
    const s2 = sockets[1];
    expect(result.current.state.reading).toBe(false);
    openSocket(s2);
    expect(parsedJsonMessages(s2).filter((m) => m.type === "window")).toHaveLength(0);

    deliver(s2, { type: "frame", content: "new\n", rows: 20, history: 80 });
    act(() => result.current.enterReading(20));
    expect(result.current.state.reading).toBe(true);
    expect(parsedJsonMessages(s2)).toContainEqual({ type: "window", lines: 100 });
  });

  it("discards input buffered before size_owner(false) so it does not flush on a later takeover", () => {
    const { result } = renderHook(() => useLiveTerminal("s1"));
    const socket = sockets[0];

    // Buffer input before size_owner arrives.
    act(() => result.current.sendData("stale-secret"));
    openSocket(socket);
    socket.sent.length = 0;

    // Server denies ownership: buffered pre-handshake bytes must be dropped.
    deliver(socket, { type: "size_owner", is_owner: false });
    expect(socket.sent.some((m) => m instanceof Uint8Array)).toBe(false);

    // Later explicit takeover grants ownership: stale bytes must NOT flush.
    deliver(socket, { type: "size_owner", is_owner: true });
    expect(socket.sent.some((m) => m instanceof Uint8Array)).toBe(false);
  });

  it("resets snapshot to INITIAL_STATE when sessionId transitions to null", () => {
    const { result, rerender } = renderHook(({ id }: { id: string | null }) => useLiveTerminal(id), {
      initialProps: { id: "s1" as string | null },
    });
    const socket = sockets[0];
    openSocket(socket);
    deliver(socket, { type: "size_owner", is_owner: true });
    deliver(socket, { type: "frame", content: "hello\n", rows: 10, history: 5 });
    act(() => result.current.enterReading(10));

    expect(result.current.state.connected).toBe(true);
    expect(result.current.state.frame?.content).toBe("hello\n");
    expect(result.current.state.reading).toBe(true);
    expect(result.current.state.isOwner).toBe(true);

    rerender({ id: null });
    expect(result.current.state).toEqual({
      connected: false,
      reconnecting: false,
      retryCount: 0,
      retryCountdown: 0,
      frame: null,
      reading: false,
      isOwner: false,
      ownerKnown: false,
      observing: false,
    });
  });

  it("tracks backoff countdown on disconnect and stops immediately on CLOSE_CODE_PTY_DEAD (4001)", () => {
    vi.useFakeTimers();
    const { result } = renderHook(() => useLiveTerminal("s1"));
    const first = sockets[0];
    openSocket(first);

    // Unexpected close schedules retry #1 with a positive countdown.
    closeSocket(first, 1006);
    expect(result.current.state.connected).toBe(false);
    expect(result.current.state.reconnecting).toBe(true);
    expect(result.current.state.retryCount).toBe(1);
    const initialCountdown = result.current.state.retryCountdown;
    expect(initialCountdown).toBeGreaterThan(0);

    // Advance enough time for retry #1 to fire and open socket #2.
    act(() => {
      vi.advanceTimersByTime(initialCountdown * 1000 + 2000);
    });
    expect(sockets.length).toBeGreaterThanOrEqual(2);
    const second = sockets[1];
    openSocket(second);
    expect(result.current.state.connected).toBe(true);

    // PTY dead (4001) exhausts the retry budget immediately with no reconnect.
    closeSocket(second, 4001);
    expect(result.current.state.connected).toBe(false);
    expect(result.current.state.reconnecting).toBe(false);
    expect(result.current.state.retryCount).toBe(result.current.maxRetries);

    const countBefore = sockets.length;
    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(sockets.length).toBe(countBefore);

    // manualReconnect resets the retry budget and opens a fresh socket.
    act(() => result.current.manualReconnect());
    expect(sockets.length).toBe(countBefore + 1);
    expect(result.current.state.retryCount).toBe(0);
  });

  it("reconnects on visibilitychange wake when the socket was dropped while backgrounded", () => {
    const { result } = renderHook(() => useLiveTerminal("s1"));
    const first = sockets[0];
    openSocket(first);

    // Simulate iOS dropping the socket silently without delivering onclose.
    first.readyState = FakeWebSocket.CLOSED;
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });

    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(sockets).toHaveLength(2);
    openSocket(sockets[1]);
    expect(result.current.state.connected).toBe(true);
  });
});
