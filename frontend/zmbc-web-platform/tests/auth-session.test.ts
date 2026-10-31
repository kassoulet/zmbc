/**
 * @vitest-environment jsdom
 *
 * The session is an HttpOnly cookie the Worker sets — the SPA keeps
 * no token anywhere, sends every API call with credentials, reads its identity
 * from GET /api/auth/me (never by decoding a JWT), drops its state on any 401,
 * logs out server-side, and escapes what it renders.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const API = "https://api.test";
const ME = { id: "u1", name: "Alice", email: "a@x.test", admin: false };

/** A fresh auth module: its in-memory session must not leak between tests. */
async function auth() {
  vi.resetModules();
  return import("../src/auth");
}

let fetchMock: ReturnType<typeof vi.fn>;
const calls = () => fetchMock.mock.calls.map(([url, init]) => [String(url), init as RequestInit]);

beforeEach(() => {
  window.ZMBC_API_BASE_URL = API;
  localStorage.clear();
  sessionStorage.clear();
  document.body.innerHTML = "";
  fetchMock = vi.fn(async (url: string) =>
    url.endsWith("/api/auth/me") ? Response.json(ME) : Response.json({ ok: true }),
  );
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
  vi.unstubAllGlobals();
  delete window.ZMBC_API_BASE_URL;
});

describe("cookie session", () => {
  it("drops the legacy localStorage token on load", async () => {
    localStorage.setItem("zmbc-auth-token", "old.jwt.value");
    await auth();
    expect(localStorage.getItem("zmbc-auth-token")).toBeNull();
  });

  it("login sends credentials and stores no token anywhere", async () => {
    const { loginWithWorker, getCurrentUser } = await auth();
    // The module resolves the cookie session on load; let that `/me` settle
    // before the login mock takes over.
    await getCurrentUser();
    fetchMock.mockClear();
    fetchMock.mockResolvedValueOnce(Response.json({ user: { id: "u1", name: "Alice", email: "a@x.test" } }));
    expect(await loginWithWorker("a@x.test", "pw-long-enough")).toMatchObject({ id: "u1", name: "Alice" });
    expect(calls()[0][1].credentials).toBe("include");
    expect(localStorage.length + sessionStorage.length).toBe(0);
    // Identity is cached from the login answer: no /me round trip.
    expect((await getCurrentUser())?.id).toBe("u1");
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});

describe("identity from the server", () => {
  it("asks /api/auth/me once, with credentials, and caches the answer", async () => {
    const { getCurrentUser } = await auth();
    const [a, b] = await Promise.all([getCurrentUser(), getCurrentUser()]);
    expect(a).toMatchObject({ id: "u1", name: "Alice", email: "a@x.test" });
    expect(b).toEqual(a);
    await getCurrentUser();
    expect(calls()).toEqual([[`${API}/api/auth/me`, expect.objectContaining({ credentials: "include" })]]);
  });

  it("a 401 from any API call drops the session state", async () => {
    const { getCurrentUser, apiFetch } = await auth();
    expect(await getCurrentUser()).not.toBeNull();
    const changed = vi.fn();
    window.addEventListener("zmbc-auth-changed", changed);
    fetchMock.mockResolvedValueOnce(new Response("", { status: 401 }));
    await apiFetch(`${API}/api/presign-upload`, { method: "POST" });
    expect(changed).toHaveBeenCalledTimes(1);
    expect(await getCurrentUser()).toBeNull();
    expect(fetchMock).toHaveBeenCalledTimes(2); // no /me retry after a 401
    window.removeEventListener("zmbc-auth-changed", changed);
  });

  it("logout revokes server-side, then clears local state", async () => {
    const { getCurrentUser, logoutUser } = await auth();
    await getCurrentUser();
    await logoutUser();
    const [url, init] = calls()[1];
    expect([url, init.method, init.credentials]).toEqual([`${API}/api/auth/logout`, "POST", "include"]);
    expect(await getCurrentUser()).toBeNull();
  });

  it("renders a hostile display name as text", async () => {
    fetchMock.mockImplementation(async () => Response.json({ ...ME, name: '<img src=x onerror="alert(1)">' }));
    const { renderAuthButton } = await auth();
    renderAuthButton(document.body);
    await vi.waitFor(() => expect(document.querySelector(".auth-avatar-name")).not.toBeNull());
    expect(document.querySelector("img")).toBeNull();
    expect(document.querySelector(".auth-avatar-name")?.textContent).toBe('<img src=x onerror="alert(1)">');
  });
});
