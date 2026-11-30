// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { classifyAuthError, installFetchErrorToasts, isLoginAttemptPath, isSameOrigin, toPath } from "./fetchInterceptor";
import { clearToken, saveToken } from "./token";

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

describe("classifyAuthError", () => {
  it("returns null for non-401 responses", async () => {
    expect(await classifyAuthError(jsonResponse(200, { ok: true }))).toBeNull();
    expect(await classifyAuthError(jsonResponse(403, { error: "x" }))).toBeNull();
    expect(await classifyAuthError(jsonResponse(500, { error: "x" }))).toBeNull();
  });

  // Regression: when the server returns 401 with `error: "login_required"`
  // (token valid, passphrase session missing), the client must NOT treat
  // this as a token rejection. Without this distinction the user pastes
  // a fresh token, the server responds login_required, and the SPA loops
  // them back to the token-entry page with "Invalid token" forever.
  it("classifies 401 login_required as login_required", async () => {
    const res = jsonResponse(401, {
      error: "login_required",
      message: "Passphrase login required",
    });
    expect(await classifyAuthError(res)).toBe("login_required");
  });

  it("classifies 401 unauthorized as unauthorized", async () => {
    const res = jsonResponse(401, {
      error: "unauthorized",
      message: "Invalid or missing auth token",
    });
    expect(await classifyAuthError(res)).toBe("unauthorized");
  });

  it("falls back to unauthorized on non-JSON 401 body", async () => {
    const res = new Response("not json", { status: 401 });
    expect(await classifyAuthError(res)).toBe("unauthorized");
  });

  it("falls back to unauthorized on JSON 401 without an error field", async () => {
    const res = jsonResponse(401, { message: "no error key" });
    expect(await classifyAuthError(res)).toBe("unauthorized");
  });

  // The classifier clones before reading; the original body must remain
  // readable so downstream handlers (fetchJson, etc.) can still parse it.
  it("leaves the original response body readable", async () => {
    const res = jsonResponse(401, { error: "login_required" });
    await classifyAuthError(res);
    const body = await res.json();
    expect(body).toEqual({ error: "login_required" });
  });
});

describe("isLoginAttemptPath", () => {
  // A 401 from these paths means the passphrase the user just typed
  // was wrong; LoginPage / ElevationPrompt own the error UI. The
  // interceptor must skip its global auth events for them. Without
  // the skip, a wrong-passphrase POST 401s, the interceptor fires
  // TOKEN_EXPIRED_EVENT, and App.tsx replaces LoginPage with
  // TokenEntryPage, leaving the user stuck on a token-entry screen
  // in `--auth=passphrase` mode where no token URL exists.
  it("recognizes the login and elevate endpoints", () => {
    expect(isLoginAttemptPath("/api/login")).toBe(true);
    expect(isLoginAttemptPath("/api/login/elevate")).toBe(true);
  });

  it("does not match unrelated /api/login/* paths", () => {
    // /api/login/status is a probe, not an auth attempt: its 401
    // means token is missing/stale and the global event must fire.
    expect(isLoginAttemptPath("/api/login/status")).toBe(false);
    expect(isLoginAttemptPath("/api/logout")).toBe(false);
    expect(isLoginAttemptPath("/api/sessions")).toBe(false);
    expect(isLoginAttemptPath("/api/login/something-else")).toBe(false);
  });
});

describe("isSameOrigin & toPath security hardening", () => {
  it("rejects protocol-relative URLs (//evil.example) as cross-origin", () => {
    expect(isSameOrigin("//evil.example/api/sessions")).toBe(false);
    expect(isSameOrigin("https://evil.example/api/sessions")).toBe(false);
    expect(isSameOrigin("/api/sessions")).toBe(true);
    expect(isSameOrigin(`${window.location.origin}/api/sessions`)).toBe(true);
  });

  it("strips query strings and hashes in toPath", () => {
    expect(toPath("/api/login?foo=1&token=secret#frag")).toBe("/api/login");
    expect(isLoginAttemptPath(toPath("/api/login?foo=1"))).toBe(true);
    expect(toPath(`${window.location.origin}/api/sessions/abc/acp/prompt?x=1`)).toBe("/api/sessions/abc/acp/prompt");
  });
});

describe("installFetchErrorToasts auth & Request header handling", () => {
  const originalFetch = window.fetch;

  afterEach(() => {
    clearToken();
    window.fetch = originalFetch;
    delete (window as unknown as { __aoeFetchPatched?: boolean }).__aoeFetchPatched;
    vi.restoreAllMocks();
  });

  it("does NOT attach Authorization or X-Aoe-Device-Binding to //evil.example requests", async () => {
    saveToken("super-secret-token");
    const spy = vi.fn().mockResolvedValue(new Response("ok", { status: 200 }));
    window.fetch = spy;
    installFetchErrorToasts();

    await window.fetch("//evil.example/api/steal");

    expect(spy).toHaveBeenCalledTimes(1);
    const [, init] = spy.mock.calls[0]!;
    const headers = new Headers(init?.headers);
    expect(headers.get("Authorization")).toBeNull();
    expect(headers.get("X-Aoe-Device-Binding")).toBeNull();
    expect(headers.get("X-Request-Id")).toBeNull();
  });

  it("preserves caller headers on Request inputs when init is omitted", async () => {
    saveToken("tok-123");
    const spy = vi.fn().mockResolvedValue(new Response("ok", { status: 200 }));
    window.fetch = spy;
    installFetchErrorToasts();

    const req = new Request(`${window.location.origin}/api/sessions`, {
      headers: { "X-Custom-Header": "keep-me" },
    });
    await window.fetch(req);

    expect(spy).toHaveBeenCalledTimes(1);
    const [, init] = spy.mock.calls[0]!;
    const headers = new Headers(init?.headers);
    expect(headers.get("X-Custom-Header")).toBe("keep-me");
    expect(headers.get("Authorization")).toBe("Bearer tok-123");
    expect(headers.get("X-Request-Id")).toBeTruthy();
  });
});
