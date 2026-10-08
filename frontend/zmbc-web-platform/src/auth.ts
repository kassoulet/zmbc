/**
 * JWT authentication module — local email/password auth for lowres.stream.
 *
 * Provides login/register with HMAC-SHA256 JWTs stored in localStorage.
 * No external OAuth dependencies.
 */

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { apiBase, turnstileSiteKey } from "./media-base";

// ── Constants ──────────────────────────────────────────────────────────

/**
 * F2 (OPUS.md 2026-09-28): the mock-auth signing secret used to ship in the
 * production bundle — anyone could forge a token the UI would trust, and a
 * matching string in production would let them forge Worker JWTs too. The
 * entire mock-auth machinery (secret, sign/verify, localStorage user DB,
 * mock login button) is now compiled in ONLY for `vite dev`
 * (`import.meta.env.DEV`), and `isMockAuthEnabled` additionally requires
 * an explicit `VITE_MOCK_AUTH=true` opt-in.
 */
const JWT_SECRET = "zmbc-auth-secret-change-in-production";

/** Use Worker API for auth (true in production, false on localhost). */
function useWorkerAuth(): boolean {
  try {
    if (typeof window === "undefined") return false;
    return !isMockAuthEnabled();
  } catch { return true; }
}

/** True only in a dev server with mock auth explicitly enabled. */
const MOCK_MACHINERY_ACTIVE: boolean =
  import.meta.env.DEV === true && import.meta.env.VITE_MOCK_AUTH === "true";

/** localStorage key for the JWT token. */
const SESSION_KEY = "zmbc-auth-token";

/** localStorage key for user database (email -> {passwordHash, name, createdAt}). */
const USER_DB_KEY = "zmbc-user-db";

/** TTL for tokens: 30 days in seconds. */
const TOKEN_TTL_SEC = 30 * 86400;

/** Build-time studio editor identity JSON — injected by Vite's `define`
 *  from `ZMBC_STUDIO_EDITOR` (studio install only). Absent in plain
 *  vitest and in every non-studio deployment. */
declare const __ZMBC_STUDIO_EDITOR__: string;

/**
 * The studio install's configured editor identity — the user that
 * the studio auto-logs in as and stamps on saved `.meta.json` edits.
 */
export function configuredStudioEditor(): MockIdentity | null {
  const raw =
    typeof __ZMBC_STUDIO_EDITOR__ === "string" ? __ZMBC_STUDIO_EDITOR__ : "";
  return parseStudioEditor(raw);
}

/**
 * Parse a `ZMBC_STUDIO_EDITOR` JSON blob into a `MockIdentity`.
 */
export function parseStudioEditor(raw: string): MockIdentity | null {
  if (!raw) return null;
  try {
    const o = JSON.parse(raw);
    if (!o || !o.id) return null;
    const id = String(o.id);
    return {
      id,
      name: o.name || `SceneID user ${id}`,
      username: o.username || id,
      email: o.email || "",
      avatar: o.avatar || "🎮",
    };
  } catch {
    return null;
  }
}

export async function autoLoginStudioEditor(): Promise<boolean> {
  if (!MOCK_MACHINERY_ACTIVE) return false;
  const identity = configuredStudioEditor();
  if (!identity) return false;
  try {
    const token = await generateMockToken(identity);
    setSession(token);
    return true;
  } catch {
    return false;
  }
}

// ── Types ──────────────────────────────────────────────────────────────

/** User object returned by getCurrentUser(). */
export interface ZmbcUser {
  id: string;
  name: string;
  username: string;
  email: string;
  avatar: string;
}

/** Shape of the decoded JWT payload. */
interface JwtPayload {
  sub: string;
  name: string;
  preferred_username?: string;
  email?: string;
  picture?: string;
  avatar?: string;
  iat?: number;
  exp: number;
  admin?: boolean;
  iss?: string;
  aud?: string;
}

/** Mock identity presets for the mock login modal (dev only). */
export interface MockIdentity {
  id: string;
  name: string;
  username: string;
  email: string;
  avatar: string;
}

/** Available mock user presets (dev only). */
export const MOCK_USERS: MockIdentity[] = [
  { id: "user_admin_1", name: "Admin User", username: "admin", email: "admin@zmbc.test", avatar: "🛡️" },
  { id: "user_editor_1", name: "Editor User", username: "editor", email: "editor@zmbc.test", avatar: "✏️" },
  { id: "user_viewer_1", name: "Viewer User", username: "viewer", email: "viewer@zmbc.test", avatar: "👁️" },
];

/** Stored user record. */
interface StoredUser {
  email: string;
  passwordHash: string;
  name: string;
  username: string;
  avatar: string;
  createdAt: number;
}

/** User database in localStorage: email -> StoredUser. */
function getUserDb(): Map<string, StoredUser> {
  try {
    const data = localStorage.getItem(USER_DB_KEY);
    if (!data) return new Map();
    const obj = JSON.parse(data) as Record<string, StoredUser>;
    const map = new Map<string, StoredUser>();
    for (const [email, user] of Object.entries(obj)) {
      map.set(email, user);
    }
    return map;
  } catch {
    return new Map();
  }
}

function saveUserDb(db: Map<string, StoredUser>): void {
  try {
    const obj: Record<string, StoredUser> = {};
    for (const [email, user] of db) {
      obj[email] = user;
    }
    localStorage.setItem(USER_DB_KEY, JSON.stringify(obj));
  } catch {
    // Private browsing or disabled storage
  }
}

// ── JWT Helpers (Web Crypto API) ──────────────────────────────────────

function base64urlEncode(data: Uint8Array): string {
  const base64 = btoa(String.fromCharCode(...data));
  return base64.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function base64urlDecode(s: string): Uint8Array {
  s = s.replace(/-/g, "+").replace(/_/g, "/");
  while (s.length % 4) s += "=";
  const binary = atob(s);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function strToBytes(s: string): Uint8Array {
  const bytes = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) bytes[i] = s.charCodeAt(i);
  return bytes;
}

async function hmacSign(data: BufferSource): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(JWT_SECRET) as BufferSource,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", key, data);
  return new Uint8Array(sig);
}

async function hmacVerify(data: BufferSource, signature: BufferSource): Promise<boolean> {
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(JWT_SECRET) as BufferSource,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["verify"],
  );
  return crypto.subtle.verify("HMAC", key, signature, data);
}

// PBKDF2 password hashing - returns combined string "hash:salt"
async function hashPassword(password: string): Promise<string> {
  const saltBytes = crypto.getRandomValues(new Uint8Array(16));
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(password) as BufferSource,
    "PBKDF2",
    false,
    ["deriveBits"]
  );
  const hashBits = await crypto.subtle.deriveBits(
    { name: "PBKDF2", hash: "SHA-256", salt: saltBytes, iterations: 100000 },
    key,
    256
  );
  return `${base64urlEncode(new Uint8Array(hashBits))}:${base64urlEncode(saltBytes)}`;
}

async function verifyPassword(password: string, combinedHash: string): Promise<boolean> {
  const [hash, salt] = combinedHash.split(":");
  if (!hash || !salt) return false;
  const saltBytes = base64urlDecode(salt);
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(password) as BufferSource,
    "PBKDF2",
    false,
    ["deriveBits"]
  );
  const hashBits = await crypto.subtle.deriveBits(
    { name: "PBKDF2", hash: "SHA-256", salt: saltBytes as BufferSource, iterations: 100000 },
    key,
    256
  );
  return base64urlEncode(new Uint8Array(hashBits)) === hash;
}

// ── JWT Operations ────────────────────────────────────────────────────

export async function generateMockToken(identity: MockIdentity): Promise<string> {
  const header = { alg: "HS256", typ: "JWT" };
  const now = Math.floor(Date.now() / 1000);
  const payload: JwtPayload = {
    sub: identity.id,
    name: identity.name,
    preferred_username: identity.username,
    email: identity.email,
    picture: identity.avatar,
    iat: now,
    exp: now + TOKEN_TTL_SEC,
  };
  const headerB64 = base64urlEncode(strToBytes(JSON.stringify(header)));
  const payloadB64 = base64urlEncode(strToBytes(JSON.stringify(payload)));
  const signingInput = strToBytes(`${headerB64}.${payloadB64}`);
  const sig = await hmacSign(signingInput as BufferSource);
  return `${headerB64}.${payloadB64}.${base64urlEncode(sig)}`;
}

async function generateUserToken(user: StoredUser): Promise<string> {
  const header = { alg: "HS256", typ: "JWT" };
  const now = Math.floor(Date.now() / 1000);
  const payload: JwtPayload = {
    sub: user.email,
    name: user.name,
    preferred_username: user.username,
    email: user.email,
    picture: user.avatar,
    iat: now,
    exp: now + TOKEN_TTL_SEC,
  };
  const headerB64 = base64urlEncode(strToBytes(JSON.stringify(header)));
  const payloadB64 = base64urlEncode(strToBytes(JSON.stringify(payload)));
  const signingInput = strToBytes(`${headerB64}.${payloadB64}`);
  const sig = await hmacSign(signingInput as BufferSource);
  return `${headerB64}.${payloadB64}.${base64urlEncode(sig)}`;
}

export async function verifyToken(token: string): Promise<JwtPayload | null> {
  try {
    const parts = token.split(".");
    if (parts.length !== 3) return null;
    const [, payloadB64] = parts;
    const payloadJson = new TextDecoder().decode(base64urlDecode(payloadB64));
    const payload: JwtPayload = JSON.parse(payloadJson);
    const now = Math.floor(Date.now() / 1000);
    if (payload.exp < now) return null;
    // Worker JWT uses 'name' and 'email', map to expected fields
    if (!payload.sub || !payload.name) return null;
    const result: JwtPayload = {
      sub: payload.sub,
      name: payload.name,
      preferred_username: payload.preferred_username || payload.email || payload.name,
      email: payload.email || "",
      picture: payload.picture || payload.avatar || "👤",
      iat: payload.iat || 0,
      exp: payload.exp,
    };
    return result;
  } catch {
    return null;
  }
}

// ── Session Management ────────────────────────────────────────────────

export function setSession(token: string): void {
  try { localStorage.setItem(SESSION_KEY, token); } catch {}
}

export function clearSession(): void {
  try { localStorage.removeItem(SESSION_KEY); } catch {}
}

export async function getCurrentUser(): Promise<ZmbcUser | null> {
  try {
    const token = localStorage.getItem(SESSION_KEY);
    if (!token) return null;
    const payload = await verifyToken(token);
    if (!payload) { clearSession(); return null; }
    return {
      id: payload.sub,
      name: payload.name,
      username: payload.preferred_username || payload.name,
      email: payload.email || "",
      avatar: payload.picture || "👤",
    };
  } catch { return null; }
}

export function hasSessionToken(): boolean {
  try { return localStorage.getItem(SESSION_KEY) !== null; } catch { return false; }
}

// ── Auth Actions ──────────────────────────────────────────────────────

export async function registerUser(email: string, password: string, name: string): Promise<ZmbcUser | null> {
  const db = getUserDb();
  const normalizedEmail = email.toLowerCase().trim();
  if (db.has(normalizedEmail)) throw new Error("Email already registered");
  if (password.length < 8) throw new Error("Password must be at least 8 characters");
  
  const username = name.trim();
  const passwordHash = await hashPassword(password);
  
  const user: StoredUser = {
    email: normalizedEmail,
    passwordHash,
    name: name.trim(),
    username,
    avatar: "👤",
    createdAt: Date.now(),
  };
  db.set(normalizedEmail, user);
  saveUserDb(db);
  
  const token = await generateUserToken(user);
  setSession(token);
  return { id: user.email, name: user.name, username: user.username, email: user.email, avatar: user.avatar };
}

export async function loginUser(email: string, password: string): Promise<ZmbcUser | null> {
  const db = getUserDb();
  const normalizedEmail = email.toLowerCase().trim();
  const user = db.get(normalizedEmail);
  if (!user) throw new Error("Invalid email or password");
  
  const valid = await verifyPassword(password, user.passwordHash);
  if (!valid) throw new Error("Invalid email or password");
  
  const token = await generateUserToken(user);
  setSession(token);
  return { id: user.email, name: user.name, username: user.username, email: user.email, avatar: user.avatar };
}

/** Login via Worker API — used in production. */
export async function loginWithWorker(email: string, password: string): Promise<ZmbcUser | null> {
  const base = apiBase();
  if (!base) throw new Error("API base not configured");
  
  const response = await fetch(`${base}/api/auth/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email, password }),
  });
  
  if (!response.ok) {
    const err = await response.json().catch(() => ({ error: "Login failed" }));
    throw new Error(err.error || "Login failed");
  }
  
  const data = await response.json();
  const token = data.token;
  setSession(token);
  return data.user;
}

/** Register via Worker API — used in production. The Worker enforces the
 *  unique (case-insensitive) username and answers one generic 409 for a
 *  taken username or email (S4), and 403 without a valid Turnstile token
 *  when it has a TURNSTILE_SECRET. */
export async function registerWithWorker(email: string, password: string, name: string, turnstileToken?: string): Promise<ZmbcUser | null> {
  const base = apiBase();
  if (!base) throw new Error("API base not configured");

  const response = await fetch(`${base}/api/auth/register`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email, password, name, turnstile_token: turnstileToken }),
  });

  if (!response.ok) {
    const err = await response.json().catch(() => ({ error: "Registration failed" }));
    throw new Error(err.error || "Registration failed");
  }

  const data = await response.json();
  setSession(data.token);
  return data.user;
}

export function logoutUser(): void {
  // Revoke server-side first (S14: bumps token_version, killing every
  // session of this user). Fire-and-forget: local logout never waits on it.
  const token = localStorage.getItem(SESSION_KEY);
  const base = apiBase();
  if (token && base && useWorkerAuth()) {
    fetch(`${base}/api/auth/logout`, { method: "POST", headers: { Authorization: `Bearer ${token}` } }).catch(() => {});
  }
  clearSession();
  window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "logout" } }));
}

// ── Turnstile (S4 register captcha) ───────────────────────────────────

interface TurnstileApi {
  render(el: HTMLElement, opts: { sitekey: string }): string | undefined;
  getResponse(id: string): string | undefined;
  reset(id: string): void;
  remove(id: string): void;
}
declare global {
  interface Window { turnstile?: TurnstileApi }
}

let turnstileLoad: Promise<TurnstileApi> | null = null;

/** Load Turnstile's api.js once, on first need (the register form). */
function loadTurnstile(): Promise<TurnstileApi> {
  if (window.turnstile) return Promise.resolve(window.turnstile);
  turnstileLoad ??= new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
    script.onload = () => (window.turnstile ? resolve(window.turnstile) : reject(new Error("Captcha failed to load")));
    script.onerror = () => {
      turnstileLoad = null;
      script.remove();
      reject(new Error("Captcha failed to load — check your connection and retry"));
    };
    document.head.appendChild(script);
  });
  return turnstileLoad;
}

// ── Login/Register Modal ──────────────────────────────────────────────

type AuthMode = "login" | "register";

export async function showAuthModal(
  container: HTMLElement,
  initialMode: AuthMode = "login"
): Promise<ZmbcUser | null> {
  return new Promise((resolve) => {
    let settled = false;
    let mode: AuthMode = initialMode;
    let keydownHandler: ((e: KeyboardEvent) => void) | null = null;
    let teardownObserver: MutationObserver | null = null;
    // Register-form captcha widget (S4); only when a site key is configured.
    let captcha: { api: TurnstileApi; id: string } | null = null;
    const dropCaptcha = () => {
      if (captcha) captcha.api.remove(captcha.id);
      captcha = null;
    };

    const cleanup = () => {
      dropCaptcha();
      backdrop.remove();
      if (keydownHandler) document.removeEventListener("keydown", keydownHandler);
      teardownObserver?.disconnect();
    };

    const settle = (user: ZmbcUser | null) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(user);
    };

    const renderModal = () => {
      dropCaptcha();
      const isLogin = mode === "login";
      const siteKey = !isLogin && useWorkerAuth() ? turnstileSiteKey() : "";
      backdrop.innerHTML = `
        <div class="auth-modal-backdrop">
          <div class="auth-modal" role="dialog" aria-label="${isLogin ? "Sign in" : "Create account"}">
            <div class="auth-modal-header">
              <h2 class="auth-modal-title">${isLogin ? "Sign in to lowres.stream" : "Create account"}</h2>
              <p class="auth-modal-subtitle">${isLogin ? "Enter your credentials to continue" : "Join lowres.stream to upload and edit videos"}</p>
            </div>
            <div class="auth-modal-body">
              <form id="auth-form" class="auth-form">
                ${!isLogin ? `
                <div class="auth-field">
                  <label for="auth-name" class="auth-label">Display name</label>
                  <input type="text" id="auth-name" class="auth-input" placeholder="Your name" required maxlength="40" autocomplete="name" />
                </div>
                ` : ""}
                <div class="auth-field">
                  <label for="auth-email" class="auth-label">Email</label>
                  <input type="email" id="auth-email" class="auth-input" placeholder="you@example.com" required maxlength="100" autocomplete="email" />
                </div>
                <div class="auth-field">
                  <label for="auth-password" class="auth-label">Password</label>
                  <input type="password" id="auth-password" class="auth-input" placeholder="${isLogin ? "Your password" : "At least 8 characters"}" required minlength="8" autocomplete="${isLogin ? "current-password" : "new-password"}" />
                </div>
                ${!isLogin ? `
                <div class="auth-field">
                  <label for="auth-confirm" class="auth-label">Confirm password</label>
                  <input type="password" id="auth-confirm" class="auth-input" placeholder="Confirm password" required minlength="8" autocomplete="new-password" />
                </div>
                ` : ""}
                ${siteKey ? `<div id="auth-turnstile" class="auth-field"></div>` : ""}
                <div id="auth-error" class="auth-error" hidden></div>
                <button type="submit" class="auth-btn auth-btn-primary auth-btn-lg auth-submit-btn">
                  ${isLogin ? "Sign in" : "Create account"}
                </button>
              </form>
              <div class="auth-divider"><span>or</span></div>
              <button id="auth-switch-mode" class="auth-btn auth-btn-outline auth-btn-full">
                ${isLogin ? "Don't have an account? Sign up" : "Already have an account? Sign in"}
              </button>
              ${MOCK_MACHINERY_ACTIVE && isMockAuthEnabled() ? `
              <div class="auth-divider"><span>dev only</span></div>
              <button id="auth-dev-mock" class="auth-btn auth-btn-ghost auth-btn-full">
                🔧 Continue with mock user (dev)
              </button>
              ` : ""}
            </div>
          </div>
        </div>
      `;

      if (siteKey) {
        const slot = backdrop.querySelector("#auth-turnstile") as HTMLElement;
        loadTurnstile().then((api) => {
          // The modal may have switched mode or closed while loading.
          if (!slot.isConnected) return;
          const id = api.render(slot, { sitekey: siteKey });
          if (id) captcha = { api, id };
        }, (err: Error) => {
          const errorEl = backdrop.querySelector("#auth-error") as HTMLElement | null;
          if (errorEl && slot.isConnected) { errorEl.textContent = err.message; errorEl.hidden = false; }
        });
      }

      // Form submit
      const form = backdrop.querySelector("#auth-form") as HTMLFormElement;
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const errorEl = backdrop.querySelector("#auth-error") as HTMLElement;
        errorEl.hidden = true;
        errorEl.textContent = "";

        const email = (backdrop.querySelector("#auth-email") as HTMLInputElement).value.trim().toLowerCase();
        const password = (backdrop.querySelector("#auth-password") as HTMLInputElement).value;

        let tokenSent = false;
        try {
          let user: ZmbcUser | null = null;
          // `MOCK_MACHINERY_ACTIVE` is a build-time constant: testing it
          // first lets the bundler drop the mock user DB / signing secret
          // from production (F2) — a runtime check alone keeps them alive.
          const mock = MOCK_MACHINERY_ACTIVE && !useWorkerAuth();
          if (mode === "login") {
            user = mock
              ? await loginUser(email, password)
              : await loginWithWorker(email, password);
          } else {
            const name = (backdrop.querySelector("#auth-name") as HTMLInputElement).value.trim();
            const confirm = (backdrop.querySelector("#auth-confirm") as HTMLInputElement).value;
            if (password !== confirm) throw new Error("Passwords do not match");
            let token: string | undefined;
            if (siteKey) {
              token = captcha ? captcha.api.getResponse(captcha.id) : undefined;
              if (!token) throw new Error("Please complete the captcha");
              tokenSent = true;
            }
            user = mock
              ? await registerUser(email, password, name)
              : await registerWithWorker(email, password, name, token);
          }
          if (user) settle(user);
        } catch (err: any) {
          errorEl.textContent = err.message || "Authentication failed";
          errorEl.hidden = false;
          // A Turnstile token is single-use: get a fresh one for the retry.
          if (tokenSent && captcha) captcha.api.reset(captcha.id);
        }
      });

      // Switch mode
      backdrop.querySelector("#auth-switch-mode")?.addEventListener("click", () => {
        mode = mode === "login" ? "register" : "login";
        renderModal();
      });

      // Dev mock login (compiled out of production, see above)
      if (MOCK_MACHINERY_ACTIVE) backdrop.querySelector("#auth-dev-mock")?.addEventListener("click", async () => {
        const mockUser = MOCK_USERS[0];
        const token = await generateMockToken(mockUser);
        setSession(token);
        settle({ id: mockUser.id, name: mockUser.name, username: mockUser.username, email: mockUser.email, avatar: mockUser.avatar });
      });

      // Cancel on backdrop click
      backdrop.addEventListener("click", (e) => {
        if (e.target === backdrop) settle(null);
      });
    };

    // Create modal backdrop
    const backdrop = document.createElement("div");
    backdrop.className = "auth-modal-backdrop";
    container.appendChild(backdrop);

    // Escape closes modal
    keydownHandler = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.stopPropagation(); settle(null); }
    };
    document.addEventListener("keydown", keydownHandler);

    // Handle route change teardown
    teardownObserver = new MutationObserver((mutations) => {
      for (const m of mutations) {
        for (const node of m.removedNodes) {
          if (node === backdrop || (node instanceof Element && node.contains(backdrop))) {
            settle(null); return;
          }
        }
      }
    });
    teardownObserver.observe(container, { childList: true, subtree: true });

    // Initial render
    renderModal();

    // Focus first input
    setTimeout(() => {
      const firstInput = backdrop.querySelector("input") as HTMLInputElement;
      firstInput?.focus();
    }, 0);
  });
}

// ── Mock auth detection (dev only) ────────────────────────────────────

export function isMockAuthEnabled(): boolean {
  if (!MOCK_MACHINERY_ACTIVE) return false;
  try {
    if (typeof window === "undefined") return false;
    return window.location.hostname === "localhost" || window.location.hostname === "127.0.0.1";
  } catch { return false; }
}

// ── Auth Gate Utility ────────────────────────────────────────────────

export async function requireAuth(
  container: HTMLElement,
  action: string
): Promise<boolean> {
  const user = await getCurrentUser();
  if (user) return true;

  const overlay = document.createElement("div");
  overlay.className = "auth-gate-overlay";
  overlay.innerHTML = `
    <div class="auth-gate-card">
      <div class="auth-gate-icon">🔐</div>
      <h3 class="auth-gate-title">Sign in required</h3>
      <p class="auth-gate-text">You need to sign in to ${escapeHtml(action)}.</p>
      <button class="auth-gate-btn" id="auth-gate-signin-btn">Sign in</button>
      <button class="auth-gate-skip" id="auth-gate-skip-btn">Back</button>
    </div>
  `;
  container.appendChild(overlay);

  return new Promise((resolve) => {
    const signinBtn = overlay.querySelector("#auth-gate-signin-btn")!;
    const skipBtn = overlay.querySelector("#auth-gate-skip-btn")!;
    signinBtn.addEventListener("click", async () => {
      overlay.remove();
      const user = await showAuthModal(container);
      resolve(user !== null);
    });
    skipBtn.addEventListener("click", () => { overlay.remove(); resolve(false); });
  });
}

// ── Auth button in header ────────────────────────────────────────────

/** Refresh of the most recently rendered header button. Views re-render the
 *  button on every render, so ONE window listener (added on first use) drives
 *  whichever button is current instead of one leaked listener per render. */
let refreshAuthButton: (() => void) | null = null;

export function renderAuthButton(headerEl: HTMLElement): void {
  const authContainer = document.createElement("div");
  authContainer.className = "auth-header-btn-container";
  headerEl.appendChild(authContainer);

  let outsideClickHandler: ((e: Event) => void) | null = null;

  const updateButton = async () => {
    if (outsideClickHandler) {
      document.removeEventListener("click", outsideClickHandler);
      outsideClickHandler = null;
    }
    const user = await getCurrentUser();
    authContainer.innerHTML = "";

    if (user) {
      const dropdown = document.createElement("div");
      dropdown.className = "auth-dropdown";
      dropdown.innerHTML = `
        <button class="auth-avatar-btn" id="auth-avatar-btn" title="Signed in as ${escapeHtml(user.name)}">
          <span class="auth-avatar-icon">${user.avatar}</span>
          <span class="auth-avatar-name">${escapeHtml(user.name)}</span>
          <span class="auth-avatar-arrow">▾</span>
        </button>
        <div class="auth-dropdown-menu" id="auth-dropdown-menu" hidden>
          <div class="auth-dropdown-user">
            <span class="auth-dd-name">${escapeHtml(user.name)}</span>
            <span class="auth-dd-username">@${escapeHtml(user.username)}</span>
          </div>
          <hr class="auth-dropdown-divider" />
          <button class="auth-dropdown-item" id="auth-logout-btn">
            <span>🚪</span> Sign out
          </button>
        </div>
      `;
      authContainer.appendChild(dropdown);

      const avatarBtn = dropdown.querySelector("#auth-avatar-btn")!;
      const dropdownMenu = dropdown.querySelector("#auth-dropdown-menu") as HTMLElement;
      let dropdownOpen = false;

      const closeDropdown = () => { dropdownMenu.hidden = true; dropdownOpen = false; };

      avatarBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        dropdownOpen = !dropdownOpen;
        dropdownMenu.hidden = !dropdownOpen;
      });

      outsideClickHandler = (e) => {
        if (dropdownOpen && !dropdown.contains(e.target as Node)) closeDropdown();
      };
      document.addEventListener("click", outsideClickHandler);

      dropdown.querySelector("#auth-logout-btn")?.addEventListener("click", () => {
        logoutUser();
        closeDropdown();
        updateButton();
      });
    } else {
      const btn = document.createElement("button");
      btn.className = "auth-signin-btn";
      btn.textContent = "🔑 Sign in";
      btn.addEventListener("click", async () => {
        const user = await showAuthModal(document.getElementById("app") || document.body);
        if (user) updateButton();
      });
      authContainer.appendChild(btn);
    }
  };

  updateButton();
  if (!refreshAuthButton) window.addEventListener("zmbc-auth-changed", () => refreshAuthButton?.());
  refreshAuthButton = updateButton;
}