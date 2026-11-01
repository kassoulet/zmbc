/**
 * Authentication module — local email/password auth for lowres.stream.
 *
 * The session is an HttpOnly cookie the Worker sets on
 * login/register; page JS never holds the JWT. Identity comes from
 * `GET /api/auth/me` and is cached in memory only (a reload asks again).
 * No external OAuth dependencies.
 */

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { apiBase, turnstileSiteKey } from "./media-base";

// ── Constants ──────────────────────────────────────────────────────────

/**
 * The mock-auth machinery (localStorage user DB,
 * mock login button, mock identity in sessionStorage) is compiled in ONLY
 * for `vite dev` (`import.meta.env.DEV`), and `isMockAuthEnabled`
 * additionally requires an explicit `VITE_MOCK_AUTH=true` opt-in. Mock mode
 * mints no token: it only ever talked to the Worker with a forgeable one.
 */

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

/** Older builds kept the JWT in localStorage; drop it so no token lingers
 *  (the user signs in once more). */
try { localStorage.removeItem("zmbc-auth-token"); } catch {}

/** sessionStorage key for the dev mock identity (compiled out of production). */
const MOCK_SESSION_KEY = "zmbc-mock-user";

/** localStorage key for user database (email -> {passwordHash, name, createdAt}). */
const USER_DB_KEY = "zmbc-user-db";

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
  setMockSession(identity);
  return true;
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

// ── Mock password hashing (dev only, Web Crypto API) ──────────────────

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

// ── Session ───────────────────────────────────────────────────────────

/** The signed-in user from `/api/auth/me` — non-secret display data, in
 *  memory only. undefined = not asked yet, null = signed out. */
let currentUser: ZmbcUser | null | undefined;
let meRequest: Promise<ZmbcUser | null> | null = null;

/** The Worker's `{ id, name, email }` as a ZmbcUser. */
function toUser(u: { id?: unknown; name?: unknown; email?: unknown }): ZmbcUser {
  const name = String(u.name ?? "");
  const email = String(u.email ?? "");
  return { id: String(u.id ?? ""), name, username: email || name, email, avatar: "👤" };
}

/** Mirror the sign-in state onto <html data-signed-in> so CSS can hide
 *  sign-in-only controls (`.requires-auth`) without each view tracking auth. */
function reflectAuth<T extends ZmbcUser | null>(user: T): T {
  if (typeof document !== "undefined") document.documentElement.toggleAttribute("data-signed-in", !!user);
  return user;
}

function setMockSession(user: ZmbcUser): void {
  reflectAuth(user);
  try { sessionStorage.setItem(MOCK_SESSION_KEY, JSON.stringify(user)); } catch {}
}

export function clearSession(): void {
  currentUser = null;
  reflectAuth(null);
  try { sessionStorage.removeItem(MOCK_SESSION_KEY); } catch {}
}

/** fetch() for the Worker API: sends the session cookie, and a 401 drops
 *  the client session state (expired, revoked, or logged out elsewhere). */
export async function apiFetch(url: string, init: RequestInit = {}): Promise<Response> {
  const resp = await fetch(url, { ...init, credentials: "include" });
  if (resp.status === 401) {
    const wasSignedIn = !!currentUser;
    currentUser = null;
    reflectAuth(null);
    if (wasSignedIn) window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "logout" } }));
  }
  return resp;
}

/** Ask the Worker who the cookie belongs to. A 401 caches "signed out"; a
 *  network or server error answers null uncached, so the next call retries. */
async function fetchMe(): Promise<ZmbcUser | null> {
  const base = apiBase();
  if (!base) return (currentUser = null);
  try {
    const resp = await apiFetch(`${base}/api/auth/me`);
    return resp.ok ? (currentUser = toUser(await resp.json())) : null;
  } catch {
    return null;
  }
}

export async function getCurrentUser(): Promise<ZmbcUser | null> {
  return reflectAuth(await resolveCurrentUser());
}

async function resolveCurrentUser(): Promise<ZmbcUser | null> {
  if (MOCK_MACHINERY_ACTIVE && !useWorkerAuth()) {
    try {
      const raw = sessionStorage.getItem(MOCK_SESSION_KEY);
      return raw ? (JSON.parse(raw) as ZmbcUser) : null;
    } catch { return null; }
  }
  if (currentUser !== undefined) return currentUser;
  meRequest ??= fetchMe().finally(() => { meRequest = null; });
  return meRequest;
}

// ── Auth Actions ──────────────────────────────────────────────────────

// Resolve once at load so sign-in-only controls are right from first paint.
void getCurrentUser();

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

  const session = { id: user.email, name: user.name, username: user.username, email: user.email, avatar: user.avatar };
  setMockSession(session);
  return session;
}

export async function loginUser(email: string, password: string): Promise<ZmbcUser | null> {
  const db = getUserDb();
  const normalizedEmail = email.toLowerCase().trim();
  const user = db.get(normalizedEmail);
  if (!user) throw new Error("Invalid email or password");
  
  const valid = await verifyPassword(password, user.passwordHash);
  if (!valid) throw new Error("Invalid email or password");

  const session = { id: user.email, name: user.name, username: user.username, email: user.email, avatar: user.avatar };
  setMockSession(session);
  return session;
}

/** Login via Worker API — used in production. The Worker answers with the
 *  user and sets the HttpOnly session cookie; no token reaches JS. */
export async function loginWithWorker(email: string, password: string): Promise<ZmbcUser | null> {
  const base = apiBase();
  if (!base) throw new Error("API base not configured");
  
  const response = await apiFetch(`${base}/api/auth/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email, password }),
  });
  
  if (!response.ok) {
    const err = await response.json().catch(() => ({ error: "Login failed" }));
    throw new Error(err.error || "Login failed");
  }
  
  const data = await response.json();
  return reflectAuth(currentUser = toUser(data.user ?? {}));
}

/** Register via Worker API — used in production. The Worker enforces the
 *  unique (case-insensitive) username and answers one generic 409 for a
 *  taken username or email, and 403 without a valid Turnstile token
 *  when it has a TURNSTILE_SECRET. */
export async function registerWithWorker(email: string, password: string, name: string, turnstileToken?: string): Promise<ZmbcUser | null> {
  const base = apiBase();
  if (!base) throw new Error("API base not configured");

  const response = await apiFetch(`${base}/api/auth/register`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email, password, name, turnstile_token: turnstileToken }),
  });

  if (!response.ok) {
    const err = await response.json().catch(() => ({ error: "Registration failed" }));
    throw new Error(err.error || "Registration failed");
  }

  const data = await response.json();
  return reflectAuth(currentUser = toUser(data.user ?? {}));
}

export async function logoutUser(): Promise<void> {
  // Revoke server-side first (bumps token_version, killing every
  // session of this user, and clears the HttpOnly cookie, which only the
  // server can do). Then drop local state, whatever the server said.
  const base = apiBase();
  if (base && useWorkerAuth()) {
    await apiFetch(`${base}/api/auth/logout`, { method: "POST" }).catch(() => {});
  }
  clearSession();
  window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "logout" } }));
}

// ── Turnstile (register captcha) ──────────────────────────────────────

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
    // Register-form captcha widget; only when a site key is configured.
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
          // from production — a runtime check alone keeps them alive.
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
        setMockSession(mockUser);
        settle({ ...mockUser });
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

/** Whether the signed-in session is an administrator.
 *
 *  The same `/api/admin/check` the admin panel and the menu's Admin link gate
 *  on, so a view that hides operator-only detail uses exactly one rule. A guest
 *  and a failed probe both answer false: a caller never has to tell "not an
 *  admin" from "could not ask", and neither may be read as "yes". */
export async function isAdminUser(): Promise<boolean> {
  if (!(await getCurrentUser())) return false;
  try {
    return (await apiFetch(`${apiBase()}/api/admin/check`)).ok;
  } catch {
    return false;
  }
}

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
          <span class="auth-avatar-icon">${escapeHtml(user.avatar)}</span>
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

      dropdown.querySelector("#auth-logout-btn")?.addEventListener("click", async () => {
        closeDropdown();
        await logoutUser();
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