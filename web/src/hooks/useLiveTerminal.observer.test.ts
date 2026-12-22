// @vitest-environment jsdom
//
// Non-resizing observer mode contract for useLiveTerminal:
// 1. Appends `?observe=1` (or `&observe=1`) to WS URL when `options.observe` is true.
// 2. On open in observe mode, sends `{"type":"observe","observe":true}` instead
//    of `claim_if_vacant` or initial `resize`.
// 3. Caches `desiredRef.current.resize` inside `sendResize` without emitting WS
//    `resize` frames while observing.
// 4. Surfaces `observing` from `size_owner` and `cols` from `frame`, and allows
//    `sendData` (including pre-handshake buffered input) when `ownerKnown && observing`.
// 5. Toggling `observe` `true -> false` sends `observe:false` + `claim` + cached
//    `resize` over the open socket; `false -> true` sends `observe:true` without
//    reconnecting, and subsequent reconnects honor the updated observe flag.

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
    this.readyState = FakeWebSocket.CLOSED;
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

function parsedJsonMessages(socket: FakeSocket): Array<Record<string, unknown>> {
  return socket.sent
    .filter((m): m is string => typeof m === "string")
    .map((m) => JSON.parse(m) as Record<string, unknown>);
}

function sentTextBytes(socket: FakeSocket): string[] {
  const dec = new TextDecoder();
  return socket.sent.filter((m): m is Uint8Array => m instanceof Uint8Array).map((b) => dec.decode(b));
}

beforeEach(() => {
  sockets.length = 0;
  originalWebSocket = global.WebSocket;
  global.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
});

afterEach(() => {
  global.WebSocket = originalWebSocket;
});

describe("useLiveTerminal observer mode", () => {
  it("appends ?observe=1 or &observe=1 to the WebSocket URL when observing", () => {
    renderHook(() => useLiveTerminal("s1", "live-ws", undefined, { observe: true }));
    expect(sockets[0]!.url).toMatch(/\/sessions\/s1\/live-ws\?observe=1$/);

    renderHook(() => useLiveTerminal("s1", "terminal/live-ws?index=2", undefined, { observe: true }));
    expect(sockets[1]!.url).toMatch(/\/sessions\/s1\/terminal\/live-ws\?index=2&observe=1$/);

    renderHook(() => useLiveTerminal("s1", "live-ws"));
    expect(sockets[2]!.url).toMatch(/\/sessions\/s1\/live-ws$/);
  });

  it("percent-encodes composite federated remote session IDs in the WebSocket URL", () => {
    renderHook(() => useLiveTerminal("remote::p16::fb44b305731d43a2", "live-ws", undefined, { observe: true }));
    expect(sockets[0]!.url).toMatch(/\/sessions\/remote%3A%3Ap16%3A%3Afb44b305731d43a2\/live-ws\?observe=1$/);

    renderHook(() => useLiveTerminal("remote::ubuntu@p16:2222::abc123", "live-ws"));
    expect(sockets[1]!.url).toMatch(/\/sessions\/remote%3A%3Aubuntu%40p16%3A2222%3A%3Aabc123\/live-ws$/);
  });

  it("sends observe:true on open instead of claim_if_vacant or resize, and caches sendResize without emitting", () => {
    const { result } = renderHook(() => useLiveTerminal("s1", "live-ws", undefined, { observe: true }));
    const ws = sockets[0]!;

    // Pre-open resize must be cached, NOT transmitted on open.
    act(() => result.current.sendResize(48, 32));
    openSocket(ws);

    const msgs = parsedJsonMessages(ws);
    expect(msgs).toContainEqual({ type: "observe", observe: true });
    expect(msgs.some((m) => m.type === "claim_if_vacant")).toBe(false);
    expect(msgs.some((m) => m.type === "resize")).toBe(false);

    // Subsequent viewport resizes while observing never send WS resize frames.
    ws.sent.length = 0;
    act(() => result.current.sendResize(52, 36));
    expect(parsedJsonMessages(ws)).toHaveLength(0);
  });

  it("surfaces observing state and frame cols, and allows sendData while observing", () => {
    const { result } = renderHook(() => useLiveTerminal("s1", "live-ws", undefined, { observe: true }));
    const ws = sockets[0]!;

    // Input typed before server acknowledges observer mode is buffered and flushed on confirmation.
    act(() => result.current.sendData("y\r"));
    openSocket(ws);
    expect(sentTextBytes(ws)).toHaveLength(0);

    deliver(ws, { type: "size_owner", is_owner: false, observing: true });
    expect(result.current.state.ownerKnown).toBe(true);
    expect(result.current.state.isOwner).toBe(false);
    expect(result.current.state.observing).toBe(true);
    expect(sentTextBytes(ws)).toEqual(["y\r"]);

    // Subsequent typing sends immediately while observing.
    ws.sent.length = 0;
    act(() => result.current.sendData("ok\r"));
    expect(sentTextBytes(ws)).toEqual(["ok\r"]);

    // Frame cols is surfaced on LiveFrame.
    deliver(ws, {
      type: "frame",
      content: "wide desktop output\n",
      cols: 160,
      rows: 48,
      history: 200,
      cursor: { x: 4, y: 10 },
      altScreen: false,
      mouse: false,
      mouseSgr: false,
    });
    expect(result.current.state.frame?.cols).toBe(160);
    expect(result.current.state.frame?.rows).toBe(48);
  });

  it("toggles observe true -> false -> true in-place without reconnecting", () => {
    const { result, rerender } = renderHook(
      ({ observe }: { observe: boolean }) => useLiveTerminal("s1", "live-ws", undefined, { observe }),
      { initialProps: { observe: true } },
    );
    const ws = sockets[0]!;
    openSocket(ws);
    deliver(ws, { type: "size_owner", is_owner: false, observing: true });

    // Cache a mobile viewport size while observing (no WS resize sent).
    ws.sent.length = 0;
    act(() => result.current.sendResize(50, 34));
    expect(parsedJsonMessages(ws)).toHaveLength(0);

    // Toggle observe true -> false ("Fit to screen"): sends observe:false, claim, and cached resize on same socket.
    rerender({ observe: false });
    expect(sockets).toHaveLength(1);
    expect(parsedJsonMessages(ws)).toEqual([
      { type: "observe", observe: false },
      { type: "claim" },
      { type: "resize", cols: 50, rows: 34 },
    ]);

    // Subsequent resizes while not observing emit normally.
    ws.sent.length = 0;
    act(() => result.current.sendResize(60, 34));
    expect(parsedJsonMessages(ws)).toEqual([{ type: "resize", cols: 60, rows: 34 }]);

    // Toggle observe false -> true (back to Observe): sends observe:true on same socket.
    ws.sent.length = 0;
    rerender({ observe: true });
    expect(sockets).toHaveLength(1);
    expect(parsedJsonMessages(ws)).toEqual([{ type: "observe", observe: true }]);

    // Subsequent resize is suppressed again.
    ws.sent.length = 0;
    act(() => result.current.sendResize(44, 30));
    expect(parsedJsonMessages(ws)).toHaveLength(0);
  });

  it("uses updated observe preference when reconnecting after a toggle", () => {
    const { rerender } = renderHook(
      ({ observe }: { observe: boolean }) => useLiveTerminal("s1", "live-ws", undefined, { observe }),
      { initialProps: { observe: true } },
    );
    const first = sockets[0]!;
    expect(first.url).toContain("?observe=1");
    openSocket(first);

    // Opt into Fit to screen, then simulate silent drop + online wake reconnect.
    rerender({ observe: false });
    first.readyState = FakeWebSocket.CLOSED;
    act(() => window.dispatchEvent(new Event("online")));

    expect(sockets).toHaveLength(2);
    const second = sockets[1]!;
    expect(second.url).not.toContain("observe=1");
    openSocket(second);
    expect(parsedJsonMessages(second)).toContainEqual({ type: "claim_if_vacant" });
  });
});
