/**
 * @vitest-environment jsdom
 *
 * S4: the register form renders Cloudflare Turnstile when a site key is
 * configured, sends its token, and resets the widget after a failed attempt
 * (tokens are single-use). Login and key-less deployments never load it.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { showAuthModal } from "../src/auth";

const flush = () => new Promise((r) => setTimeout(r, 0));

function fill(root: HTMLElement) {
  const set = (id: string, v: string) => ((root.querySelector(id) as HTMLInputElement).value = v);
  set("#auth-name", "Kassoulet");
  set("#auth-email", "a@example.com");
  set("#auth-password", "correct horse battery");
  set("#auth-confirm", "correct horse battery");
}
const submit = (root: HTMLElement) =>
  (root.querySelector("#auth-form") as HTMLFormElement).dispatchEvent(new Event("submit", { cancelable: true }));
const sentBody = (fetch: ReturnType<typeof vi.fn>, call: number) =>
  JSON.parse((fetch.mock.calls[call][1] as RequestInit).body as string);

describe("register captcha (S4)", () => {
  let turnstile: { render: any; getResponse: any; reset: any; remove: any };
  let fetch: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    document.body.innerHTML = "";
    window.ZMBC_API_BASE_URL = "https://api.test";
    window.ZMBC_TURNSTILE_SITE_KEY = "site-key";
    turnstile = { render: vi.fn(() => "w1"), getResponse: vi.fn(() => "tok"), reset: vi.fn(), remove: vi.fn() };
    window.turnstile = turnstile;
    fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    delete window.turnstile;
    delete window.ZMBC_TURNSTILE_SITE_KEY;
    document.body.innerHTML = "";
    document.head.querySelectorAll("script").forEach((s) => s.remove());
  });

  it("sends the token and resets the widget after a refusal", async () => {
    fetch
      .mockResolvedValueOnce(Response.json({ error: "username or email already in use" }, { status: 409 }))
      .mockResolvedValueOnce(Response.json({ token: "jwt", user: { id: "u1", name: "Kassoulet" } }, { status: 201 }));
    const done = showAuthModal(document.body, "register");
    await flush();
    expect(turnstile.render).toHaveBeenCalledWith(document.querySelector("#auth-turnstile"), { sitekey: "site-key" });

    fill(document.body);
    submit(document.body);
    await flush();
    expect(sentBody(fetch, 0).turnstile_token).toBe("tok");
    expect(document.querySelector("#auth-error")?.textContent).toBe("username or email already in use");
    expect(turnstile.reset).toHaveBeenCalledWith("w1");

    submit(document.body);
    expect(await done).toMatchObject({ id: "u1" });
    expect(turnstile.remove).toHaveBeenCalledWith("w1");
  });

  it("refuses to submit before the captcha is solved", async () => {
    turnstile.getResponse.mockReturnValue(undefined);
    showAuthModal(document.body, "register");
    await flush();
    fill(document.body);
    submit(document.body);
    await flush();
    expect(fetch).not.toHaveBeenCalled();
    expect(document.querySelector("#auth-error")?.textContent).toBe("Please complete the captcha");
  });

  it("loads api.js lazily, only once the register form opens", async () => {
    delete window.turnstile;
    const script = () => document.querySelector('script[src^="https://challenges.cloudflare.com/turnstile/v0/api.js"]');
    showAuthModal(document.body, "login");
    await flush();
    expect(script()).toBeNull();
    (document.querySelector("#auth-switch-mode") as HTMLElement).click();
    await flush();
    expect(script()).not.toBeNull();
  });

  it("is absent from the login form and without a site key", async () => {
    showAuthModal(document.body, "login");
    await flush();
    expect(document.querySelector("#auth-turnstile")).toBeNull();
    document.body.innerHTML = "";

    delete window.ZMBC_TURNSTILE_SITE_KEY;
    delete window.turnstile;
    fetch.mockResolvedValueOnce(Response.json({ token: "jwt", user: { id: "u1" } }, { status: 201 }));
    const done = showAuthModal(document.body, "register");
    await flush();
    expect(document.querySelector("#auth-turnstile")).toBeNull();
    expect(document.querySelector('script[src*="challenges.cloudflare.com"]')).toBeNull();
    fill(document.body);
    submit(document.body);
    await done;
    expect(sentBody(fetch, 0).turnstile_token).toBeUndefined();
  });
});
