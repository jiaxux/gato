// @vitest-environment jsdom
//
// Tests for the structured view WS auto-reconnect machinery added in #1130.
// `acpRetryDelayMs` is unit-tested directly (pure function). The
// full reconnect lifecycle is exercised end-to-end by mounting the
// hook in jsdom with a fake WebSocket constructor that lets us drive
// open/close/error events on a captured instance.

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  ACP_MAX_RETRIES_EXPORT,
  ACP_WS_STALE_MS,
  ACP_WS_WAKE_STALE_MS,
  acpRetryDelayMs,
  clearAcpCache,
  useAcpSession,
} from "./useAcpSession";
import { emptyAcpState, type AcpState } from "../lib/acpTypes";
import { STORAGE_KEY_PREFIX } from "../lib/acpStateStorage";

describe("acpRetryDelayMs", () => {
  it("returns 1s for the first attempt", () => {
    expect(acpRetryDelayMs(1)).toBe(1000);
  });

  it("doubles for each attempt up to the 30s cap", () => {
    expect(acpRetryDelayMs(2)).toBe(2000);
    expect(acpRetryDelayMs(3)).toBe(4000);
    expect(acpRetryDelayMs(4)).toBe(8000);
    expect(acpRetryDelayMs(5)).toBe(16000);
    expect(acpRetryDelayMs(6)).toBe(30000);
    expect(acpRetryDelayMs(7)).toBe(30000);
    expect(acpRetryDelayMs(100)).toBe(30000);
  });

  it("clamps non-positive inputs to the 1s base", () => {
    expect(acpRetryDelayMs(0)).toBe(1000);
    expect(acpRetryDelayMs(-5)).toBe(1000);
  });
});

interface FakeSocket {
  url: string;
  protocols: string[] | string | undefined;
  readyState: number;
  onopen: ((ev: Event) => void) | null;
  onclose: ((ev: CloseEvent) => void) | null;
  onerror: ((ev: Event) => void) | null;
  onmessage: ((ev: MessageEvent) => void) | null;
  close: () => void;
  send: (data: string | ArrayBufferLike | Blob | ArrayBufferView) => void;
}

const sockets: FakeSocket[] = [];
let originalWebSocket: typeof WebSocket;

class FakeWebSocket implements FakeSocket {
  url: string;
  protocols: string[] | string | undefined;
  readyState: number = 0;
  onopen: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  constructor(url: string, protocols?: string | string[]) {
    this.url = url;
    this.protocols = protocols;
    sockets.push(this);
  }
  close(): void {
    this.readyState = FakeWebSocket.CLOSED;
    if (this.onclose) {
      this.onclose({
        code: 1000,
        reason: "test close",
        wasClean: true,
      } as CloseEvent);
    }
  }
  send(): void {
    /* no-op */
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  sockets.length = 0;
  // Mock fetch so both the `fetchReplay` call AND the elevation
  // pre-flight (`/api/login/status`) inside connect resolve without
  // hitting a real network. The status response must look like
  // `required: false` so preflight clears immediately and the
  // FakeWebSocket dials.
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/login/status")) {
        return new Response(
          JSON.stringify({
            required: false,
            authenticated: true,
            elevated: true,
            elevated_until_secs: null,
          }),
          { status: 200 },
        );
      }
      return new Response(JSON.stringify({ frames: [], lost: false, highest_seq: 0 }), { status: 200 });
    }),
  );
  originalWebSocket = global.WebSocket;
  global.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
});

afterEach(() => {
  global.WebSocket = originalWebSocket;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function flushAsync(): Promise<void> {
  // Drain pending microtasks so the connect closure progresses past
  // the awaited fetchReplay AND the elevation pre-flight (which also
  // calls `fetch` internally via `loginStatus()`) and instantiates a
  // FakeWebSocket. Each `await Promise.resolve()` advances exactly
  // one microtask; we need several to cover the chain.
  await act(async () => {
    for (let i = 0; i < 6; i++) {
      await Promise.resolve();
    }
  });
}

describe("useAcpSession reconnect (#1130)", () => {
  it("schedules a backoff retry on WS close and exposes the countdown", async () => {
    const { result } = renderHook(() => useAcpSession("sess-1"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;

    // Close the socket; the hook should schedule a retry and surface
    // reconnecting=true / retryCount=1 / retryCountdown >= 1.
    act(() => {
      first.readyState = FakeWebSocket.CLOSED;
      first.onclose?.({
        code: 1006,
        reason: "",
        wasClean: false,
      } as CloseEvent);
    });
    expect(result.current.reconnecting).toBe(true);
    expect(result.current.retryCount).toBe(1);
    expect(result.current.retryCountdown).toBeGreaterThanOrEqual(1);

    // Advance past the first backoff window (1s) and let the connect
    // closure run; a second FakeWebSocket should be instantiated.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(acpRetryDelayMs(1));
    });
    await flushAsync();
    expect(sockets).toHaveLength(2);
  });

  it("stops retrying after MAX_RETRIES and exposes manualReconnect", async () => {
    const { result } = renderHook(() => useAcpSession("sess-2"));
    await flushAsync();

    // Repeatedly close each new socket so the retry envelope walks
    // through all attempts up to MAX_RETRIES.
    for (let attempt = 1; attempt <= ACP_MAX_RETRIES_EXPORT; attempt++) {
      const sock = sockets[sockets.length - 1]!;
      act(() => {
        sock.readyState = FakeWebSocket.CLOSED;
        sock.onclose?.({
          code: 1006,
          reason: "",
          wasClean: false,
        } as CloseEvent);
      });
      if (attempt < ACP_MAX_RETRIES_EXPORT) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(acpRetryDelayMs(attempt));
        });
        await flushAsync();
      }
    }
    // One more close to push past MAX_RETRIES.
    const lastSock = sockets[sockets.length - 1]!;
    act(() => {
      lastSock.readyState = FakeWebSocket.CLOSED;
      lastSock.onclose?.({
        code: 1006,
        reason: "",
        wasClean: false,
      } as CloseEvent);
    });
    expect(result.current.reconnecting).toBe(false);
    expect(result.current.retryCount).toBe(ACP_MAX_RETRIES_EXPORT);
    expect(typeof result.current.manualReconnect).toBe("function");

    // manualReconnect should reset the counter and dial a fresh socket.
    const socketsBefore = sockets.length;
    act(() => {
      result.current.manualReconnect();
    });
    await flushAsync();
    expect(sockets.length).toBe(socketsBefore + 1);
    expect(result.current.retryCount).toBe(0);
  });

  it("does not call /api/login/status before dialing (structured view WS is not elevation-gated)", async () => {
    // Regression for #1137: the structured view WS upgrade no longer requires
    // step-up elevation. The hook must NOT preflight `/api/login/status`
    // before opening the socket, because (a) it adds latency every
    // visibilitychange + reconnect, and (b) the elevation gate was
    // narrowed to settings/profile writes only.
    const fetchSpy = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/login/status")) {
        throw new Error(
          "structured view dial should not preflight /api/login/status; the WS is no longer elevation-gated",
        );
      }
      return new Response(JSON.stringify({ frames: [], lost: false, highest_seq: 0 }), { status: 200 });
    });
    vi.stubGlobal("fetch", fetchSpy);

    renderHook(() => useAcpSession("sess-no-preflight"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    for (const call of fetchSpy.mock.calls) {
      const url = String(call[0]);
      expect(url).not.toContain("/api/login/status");
    }
  });

  it("resets the retry counter once the socket opens successfully", async () => {
    const { result } = renderHook(() => useAcpSession("sess-3"));
    await flushAsync();
    const first = sockets[0]!;
    // Force a close to bump retryCount to 1.
    act(() => {
      first.readyState = FakeWebSocket.CLOSED;
      first.onclose?.({
        code: 1006,
        reason: "",
        wasClean: false,
      } as CloseEvent);
    });
    expect(result.current.retryCount).toBe(1);

    // Run the scheduled retry; a second socket appears.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(acpRetryDelayMs(1));
    });
    await flushAsync();
    const second = sockets[1]!;
    act(() => {
      second.readyState = FakeWebSocket.OPEN;
      second.onopen?.({} as Event);
    });
    expect(result.current.retryCount).toBe(0);
    expect(result.current.reconnecting).toBe(false);
  });
});

describe("useAcpSession liveness watchdog (#2287)", () => {
  // Deliver a server heartbeat frame on the captured socket.
  function heartbeat(sock: FakeSocket): void {
    sock.onmessage?.({ data: JSON.stringify({ kind: "heartbeat" }) } as MessageEvent);
  }

  it("force-redials a stale OPEN socket the browser still reports as alive (zombie)", async () => {
    renderHook(() => useAcpSession("sess-zombie"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;
    act(() => {
      first.readyState = FakeWebSocket.OPEN;
      first.onopen?.({} as Event);
    });

    // No frames or heartbeats arrive: the proxy reset the socket without
    // the browser seeing onclose, so readyState stays OPEN forever. The
    // watchdog must notice the silence and re-dial without any user
    // action and WITHOUT depending on the dead socket firing onclose.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ACP_WS_STALE_MS + 15000);
    });
    await flushAsync();

    expect(first.readyState).toBe(FakeWebSocket.CLOSED);
    expect(sockets.length).toBeGreaterThanOrEqual(2);
  });

  it("does not reconnect while heartbeats keep the socket fresh", async () => {
    renderHook(() => useAcpSession("sess-alive"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;
    act(() => {
      first.readyState = FakeWebSocket.OPEN;
      first.onopen?.({} as Event);
    });

    // Heartbeat every 30s for two minutes; the watchdog must never trip.
    for (let i = 0; i < 4; i++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30000);
      });
      act(() => heartbeat(first));
    }
    await flushAsync();

    expect(sockets).toHaveLength(1);
    expect(first.readyState).toBe(FakeWebSocket.OPEN);
  });

  it("watchdog never dials a socket that is not OPEN (no resurrection)", async () => {
    // The watchdog redial is gated on readyState === OPEN precisely so it
    // can't fire on a socket that is connecting, closed, or
    // retry-exhausted (wsRef nulled) and step on the backoff / manual
    // affordance that owns those states. Hold the dial in CONNECTING (the
    // canonical non-OPEN state with no pending backoff timer) and prove
    // the watchdog stays idle across several intervals.
    renderHook(() => useAcpSession("sess-connecting"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    expect(sockets[0]!.readyState).toBe(FakeWebSocket.CONNECTING);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(ACP_WS_STALE_MS + 30000);
    });
    await flushAsync();
    expect(sockets).toHaveLength(1);
  });
});

describe("useAcpSession mobile background & iOS wake hygiene", () => {
  function setVisibility(state: DocumentVisibilityState): void {
    Object.defineProperty(document, "visibilityState", { configurable: true, value: state });
    Object.defineProperty(document, "hidden", { configurable: true, value: state === "hidden" });
  }

  afterEach(() => {
    setVisibility("visible");
  });

  it("pauses reconnect retries while hidden and redials immediately on return to visible", async () => {
    const { result, unmount } = renderHook(() => useAcpSession("sess-mobile-bg"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;

    // Background the PWA and drop the socket (as iOS does on screen lock).
    act(() => {
      setVisibility("hidden");
      document.dispatchEvent(new Event("visibilitychange"));
      first.readyState = FakeWebSocket.CLOSED;
      first.onclose?.({ code: 1006, reason: "", wasClean: false } as CloseEvent);
    });

    // While hidden, no backoff retries should fire or burn attempts.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    await flushAsync();
    expect(sockets).toHaveLength(1);
    expect(result.current.retryCount).toBe(0);

    // Return to foreground: immediate clean reconnect.
    act(() => {
      setVisibility("visible");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await flushAsync();
    expect(sockets).toHaveLength(2);
    unmount();
  });

  it("redials a quiet OPEN socket immediately on wake past ACP_WS_WAKE_STALE_MS", async () => {
    const { unmount } = renderHook(() => useAcpSession("sess-mobile-wake-stale"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;
    act(() => {
      first.readyState = FakeWebSocket.OPEN;
      first.onopen?.({} as Event);
    });

    // Lock phone for 40s (past ACP_WS_WAKE_STALE_MS=35s, under foreground 75s).
    act(() => {
      setVisibility("hidden");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ACP_WS_WAKE_STALE_MS + 5000);
    });
    // Watchdog did not dial while hidden.
    expect(sockets).toHaveLength(1);

    // Unlock phone: immediate redial instead of waiting another 35s.
    act(() => {
      setVisibility("visible");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await flushAsync();
    expect(sockets).toHaveLength(2);
    unmount();
  });

  it("forces reconnect on bfcache pageshow (event.persisted = true)", async () => {
    const { unmount } = renderHook(() => useAcpSession("sess-mobile-bfcache"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    const first = sockets[0]!;
    act(() => {
      first.readyState = FakeWebSocket.OPEN;
      first.onopen?.({} as Event);
    });

    const ev = new Event("pageshow") as PageTransitionEvent;
    Object.defineProperty(ev, "persisted", { value: true });
    act(() => {
      window.dispatchEvent(ev);
    });
    await flushAsync();
    expect(sockets).toHaveLength(2);
    unmount();
  });
});

describe("warm replay cursor, seq-reset, dialGen & lagged dedupe (#97 P0 #5, P1 #6, P2 #20)", () => {
  beforeEach(() => {
    clearAcpCache();
    window.localStorage.clear();
  });

  afterEach(() => {
    clearAcpCache();
    window.localStorage.clear();
  });

  it("synchronously advances lastSeqRef on warm replay before dialing WS ?since=", async () => {
    // Hydrated cache sits at lastSeq=100; server has advanced to highest_seq=125.
    const persisted: AcpState = { ...emptyAcpState(), lastSeq: 100 };
    window.localStorage.setItem(
      STORAGE_KEY_PREFIX + "sess-warm-advance",
      JSON.stringify({ savedAt: Date.now(), state: persisted }),
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input.toString();
        if (url.includes("/acp/replay")) {
          return new Response(
            JSON.stringify({
              frames: [{ session_id: "sess-warm-advance", seq: 125, event: { Stopped: { reason: "end_turn" } } }],
              rows: [],
              lost: false,
              highest_seq: 125,
              has_more: false,
            }),
            { status: 200 },
          );
        }
        return new Response("[]", { status: 200 });
      }),
    );

    renderHook(() => useAcpSession("sess-warm-advance"));
    await flushAsync();
    expect(sockets).toHaveLength(1);
    expect(sockets[0]!.url).toContain("/acp/ws?since=125");
  });

  it("recovers from a server-side seq reset by re-fetching from since=0 and dialing ?since=highest_seq", async () => {
    // Cached lastSeq=200 (firstSince=150), but server restarted with highest_seq=3.
    const persisted: AcpState = {
      ...emptyAcpState(),
      lastSeq: 200,
      activity: [{ id: "old-row", kind: "user_prompt", text: "stale", at: "t0" }],
    };
    window.localStorage.setItem(
      STORAGE_KEY_PREFIX + "sess-seq-reset",
      JSON.stringify({ savedAt: Date.now(), state: persisted }),
    );
    const seenSince: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input.toString();
        if (url.includes("/acp/replay")) {
          const q = new URL(url, "http://x").searchParams;
          const since = q.get("since") ?? "";
          if (!q.get("view")) seenSince.push(since);
          if (Number(since) > 3) {
            return new Response(JSON.stringify({ frames: [], rows: [], lost: false, highest_seq: 3, has_more: false }), {
              status: 200,
            });
          }
          return new Response(
            JSON.stringify({
              frames: [
                { session_id: "sess-seq-reset", seq: 1, event: { UserPromptSent: { text: "fresh" } } },
                { session_id: "sess-seq-reset", seq: 3, event: { Stopped: { reason: "end_turn" } } },
              ],
              rows: [{ id: "user-seq-1", group_id: "g1", kind: "user_prompt", at: "t1", text: "fresh" }],
              lost: false,
              highest_seq: 3,
              has_more: false,
            }),
            { status: 200 },
          );
        }
        return new Response("[]", { status: 200 });
      }),
    );

    const { result } = renderHook(() => useAcpSession("sess-seq-reset"));
    await flushAsync();
    await flushAsync();

    // First hit since=150, noticed highest_seq=3 < 150, reset and re-fetched since=0.
    expect(seenSince).toEqual(["150", "0"]);
    expect(result.current.state.activity.map((r) => r.id)).toEqual(["user-seq-1"]);
    expect(result.current.state.lastSeq).toBe(3);
    expect(sockets).toHaveLength(1);
    expect(sockets[0]!.url).toContain("/acp/ws?since=3");
  });

  it("drops stale fetchReplay responses superseded by manualReconnect (dialGen guard)", async () => {
    let releaseFirst: (() => void) | null = null;
    let call = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input.toString();
        if (url.includes("/acp/replay")) {
          const isRows = url.includes("view=rows");
          if (!isRows) call += 1;
          const myCall = call;
          if (myCall === 1) {
            await new Promise<void>((resolve) => {
              if (!isRows) releaseFirst = resolve;
              else resolve();
            });
            return new Response(
              JSON.stringify({
                frames: [{ session_id: "sess-gen", seq: 1, event: { UserPromptSent: { text: "stale" } } }],
                rows: [{ id: "stale-row", group_id: "g1", kind: "user_prompt", at: "t1", text: "stale" }],
                lost: false,
                highest_seq: 1,
                has_more: false,
              }),
              { status: 200 },
            );
          }
          return new Response(
            JSON.stringify({
              frames: [{ session_id: "sess-gen", seq: 2, event: { UserPromptSent: { text: "fresh" } } }],
              rows: [{ id: "fresh-row", group_id: "g2", kind: "user_prompt", at: "t2", text: "fresh" }],
              lost: false,
              highest_seq: 2,
              has_more: false,
            }),
            { status: 200 },
          );
        }
        return new Response("[]", { status: 200 });
      }),
    );

    const { result } = renderHook(() => useAcpSession("sess-gen"));
    await flushAsync();
    // Dial 1 is blocked mid-replay; trigger manualReconnect (dial 2).
    act(() => {
      result.current.manualReconnect();
    });
    await flushAsync();
    expect(result.current.state.activity.map((r) => r.id)).toEqual(["fresh-row"]);

    // Now resolve the stale dial-1 replay: it must be ignored completely.
    releaseFirst?.();
    await flushAsync();
    expect(result.current.state.activity.map((r) => r.id)).toEqual(["fresh-row"]);
  });

  it("deduplicates concurrent lagged replays on the same socket and runs one coalesced follow-up", async () => {
    let replayFetches = 0;
    let releaseLagged: (() => void) | null = null;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input.toString();
        if (url.includes("/acp/replay")) {
          if (!url.includes("view=rows")) replayFetches += 1;
          if (replayFetches === 2 && !url.includes("view=rows")) {
            await new Promise<void>((resolve) => {
              releaseLagged = resolve;
            });
          }
          return new Response(JSON.stringify({ frames: [], rows: [], lost: false, highest_seq: 0, has_more: false }), {
            status: 200,
          });
        }
        return new Response("[]", { status: 200 });
      }),
    );

    renderHook(() => useAcpSession("sess-lag-dedupe"));
    await flushAsync();
    expect(replayFetches).toBe(1);
    const ws = sockets[0]!;
    act(() => {
      ws.readyState = FakeWebSocket.OPEN;
      ws.onopen?.({} as Event);
    });

    // Fire 3 lagged frames back-to-back while the first recovery fetch is blocked.
    act(() => {
      ws.onmessage?.({ data: JSON.stringify({ kind: "lagged", skipped: 5 }) } as MessageEvent);
      ws.onmessage?.({ data: JSON.stringify({ kind: "lagged", skipped: 6 }) } as MessageEvent);
      ws.onmessage?.({ data: JSON.stringify({ kind: "lagged", skipped: 7 }) } as MessageEvent);
    });
    await flushAsync();
    // Only 1 recovery replay started while in flight (initial + 1 = 2).
    expect(replayFetches).toBe(2);

    releaseLagged?.();
    await flushAsync();
    // Exactly 1 coalesced follow-up ran for the queued lag notices (total = 3, not 4).
    expect(replayFetches).toBe(3);
  });

  it("flushes buffered wsQueue synchronously on visibilitychange -> hidden", async () => {
    const { result, unmount } = renderHook(() => useAcpSession("sess-vis-flush"));
    await flushAsync();
    const ws = sockets[0]!;
    act(() => {
      ws.readyState = FakeWebSocket.OPEN;
      ws.onopen?.({} as Event);
    });

    // Enqueue a WS frame, then immediately background the tab before microtasks/rAF drain.
    act(() => {
      ws.onmessage?.({
        data: JSON.stringify({
          session_id: "sess-vis-flush",
          seq: 1,
          event: { UserPromptSent: { text: "buffered before hide" } },
        }),
      } as MessageEvent);
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(result.current.state.lastSeq).toBe(1);
    expect(result.current.state.turnActive).toBe(true);
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    unmount();
  });
});
