/**
 * JWT authentication module — Phase 0 (mock JWT token).
 *
 * Provides mock SceneID authentication for local development using
 * HMAC-SHA256 JWTs stored in sessionStorage.
 *
 * Phase 0 uses a hardcoded dev secret key. Phase 1 will replace this
 * with real SceneID OAuth 2.0.
 *
 * The mock is only active when:
 *   - `VITE_MOCK_AUTH=true` env var is set, OR
 *   - `window.location.hostname === 'localhost'`
 *
 * In production, these functions degrade gracefully — they never
 * generate mock tokens or expose auth UI.
 */

import { escapeHtml } from "zmbc-web-player-shared/dom";

// ── Constants ──────────────────────────────────────────────────────────

/** Dev-only secret key for HMAC-SHA256 JWT signing. Never used in prod. */
const MOCK_SECRET = "zmbc-mock-auth-dev-secret-2026";

/** Session storage key for the JWT token. */
const SESSION_KEY = "zmbc-auth-token";

/** TTL for mock tokens: 24 hours in seconds. */
const MOCK_TOKEN_TTL_SEC = 86400;

/** Build-time studio editor identity JSON — injected by Vite's `define`
 *  from `ZMBC_STUDIO_EDITOR` (studio install only). Absent in plain
 *  vitest and in every non-studio deployment. */
declare const __ZMBC_STUDIO_EDITOR__: string;

/**
 * The studio install's configured editor identity — the SceneID user that
 * the studio auto-logs in as and stamps on saved `.meta.json` edits.
 *
 * Read from the build-time `ZMBC_STUDIO_EDITOR` JSON (deploy/studio sets it
 * in `.env`); returns `null` when unset, so every other deployment keeps the
 * existing sign-in flow and no editor attribution.
 */
export function configuredStudioEditor(): MockIdentity | null {
  const raw =
    typeof __ZMBC_STUDIO_EDITOR__ === "string" ? __ZMBC_STUDIO_EDITOR__ : "";
  return parseStudioEditor(raw);
}

/**
 * Parse a `ZMBC_STUDIO_EDITOR` JSON blob into a `MockIdentity`. Returns
 * `null` for empty/invalid input or a missing `id`. The numeric SceneID
 * id is the only required field; name/username/avatar fall back to
 * generic values when omitted, e.g. `{"id":"29"}` → SceneID user 29.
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

/**
 * Auto-login the configured studio editor (studio install only).
 *
 * Mints a mock session token for the build-time `ZMBC_STUDIO_EDITOR`
 * identity so the studio's auth gate passes without the sign-in modal and
 * saves carry the editor's identity. No-op (`false`) when no editor is
 * configured — every deployment except the studio install.
 *
 * Deliberately failure-tolerant: `generateMockToken` needs the Web Crypto
 * `crypto.subtle`, which only exists in secure contexts (HTTPS or
 * localhost). A studio install served over plain HTTP on a LAN host would
 * otherwise throw here and break studio load — so any minting error is
 * swallowed and treated as "no auto-login" (the auth gate itself is a
 * no-op on non-mock deployments anyway, and `edited_by` stamping reads
 * `configuredStudioEditor()` directly, independent of this session).
 */
export async function autoLoginStudioEditor(): Promise<boolean> {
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

/** Shape of the decoded JWT payload (before mapping to ZmbcUser). */
interface JwtPayload {
  sub: string;
  name: string;
  preferred_username: string;
  email: string;
  picture: string;
  iat: number;
  exp: number;
}

/** Mock identity presets for the mock login modal. */
export interface MockIdentity {
  id: string;
  name: string;
  username: string;
  email: string;
  avatar: string;
}

/** Available mock user presets. */
export const MOCK_USERS: MockIdentity[] = [
  {
    id: "user_admin_1",
    name: "Admin User",
    username: "admin",
    email: "admin@zmbc.test",
    avatar: "🛡️",
  },
  {
    id: "user_editor_1",
    name: "Editor User",
    username: "editor",
    email: "editor@zmbc.test",
    avatar: "✏️",
  },
  {
    id: "user_viewer_1",
    name: "Viewer User",
    username: "viewer",
    email: "viewer@zmbc.test",
    avatar: "👁️",
  },
];

// ── Detection ──────────────────────────────────────────────────────────

/** Returns true if mock auth should be enabled (dev mode). */
export function isMockAuthEnabled(): boolean {
  try {
    if (typeof window === "undefined") return false;
    // VITE_MOCK_AUTH env var takes precedence
    if (import.meta.env.VITE_MOCK_AUTH === "true") return true;
    // Fall back to localhost detection
    return window.location.hostname === "localhost" ||
           window.location.hostname === "127.0.0.1";
  } catch {
    return false;
  }
}

// ── JWT Helpers (Web Crypto API) ──────────────────────────────────────

/** Base64url-encode a Uint8Array (no padding). */
function base64urlEncode(data: Uint8Array): string {
  const base64 = btoa(String.fromCharCode(...data));
  return base64.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Base64url-decode a string to Uint8Array. */
function base64urlDecode(s: string): Uint8Array {
  s = s.replace(/-/g, "+").replace(/_/g, "/");
  while (s.length % 4) s += "=";
  const binary = atob(s);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/** Convert a string to Uint8Array. */
function strToBytes(s: string): Uint8Array {
  return new TextEncoder().encode(s);
}

/**
 * Generate an HMAC-SHA256 signature for the given data using the
 * mock secret key.
 */
async function hmacSign(data: Uint8Array): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(MOCK_SECRET).buffer as ArrayBuffer,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", key, data.buffer as ArrayBuffer);
  return new Uint8Array(sig);
}

/**
 * Verify an HMAC-SHA256 signature against the mock secret key.
 */
async function hmacVerify(data: Uint8Array, signature: Uint8Array): Promise<boolean> {
  const key = await crypto.subtle.importKey(
    "raw",
    strToBytes(MOCK_SECRET).buffer as ArrayBuffer,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["verify"],
  );
  return crypto.subtle.verify("HMAC", key, signature.buffer as ArrayBuffer, data.buffer as ArrayBuffer);
}

// ── JWT Operations ────────────────────────────────────────────────────

/**
 * Generate a mock JWT token for the given identity.
 * Payload: { sub, name, preferred_username, email, picture, iat, exp }.
 */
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
    exp: now + MOCK_TOKEN_TTL_SEC,
  };

  const headerB64 = base64urlEncode(strToBytes(JSON.stringify(header)));
  const payloadB64 = base64urlEncode(strToBytes(JSON.stringify(payload)));
  const signingInput = strToBytes(`${headerB64}.${payloadB64}`);
  const sig = await hmacSign(signingInput);

  return `${headerB64}.${payloadB64}.${base64urlEncode(sig)}`;
}

/**
 * Verify a JWT token and return its decoded payload, or null if invalid.
 * Checks signature, expiry, and basic structure.
 */
export async function verifyToken(token: string): Promise<JwtPayload | null> {
  try {
    const parts = token.split(".");
    if (parts.length !== 3) return null;

    const [headerB64, payloadB64, sigB64] = parts;

    // Verify signature
    const signingInput = strToBytes(`${headerB64}.${payloadB64}`);
    const sig = base64urlDecode(sigB64);
    const valid = await hmacVerify(signingInput, sig);
    if (!valid) return null;

    // Decode and parse payload
    const payloadJson = new TextDecoder().decode(base64urlDecode(payloadB64));
    const payload: JwtPayload = JSON.parse(payloadJson);

    // Check expiry
    const now = Math.floor(Date.now() / 1000);
    if (payload.exp < now) return null;

    // Validate required fields
    if (!payload.sub || !payload.name || !payload.preferred_username) return null;

    return payload;
  } catch {
    return null;
  }
}

// ── Session Management ─────────────────────────────────────────────────

/** Store a JWT token in sessionStorage. */
export function setSession(token: string): void {
  try {
    sessionStorage.setItem(SESSION_KEY, token);
  } catch {
    // Private browsing or disabled storage
  }
}

/** Clear the stored JWT token from sessionStorage. */
export function clearSession(): void {
  try {
    sessionStorage.removeItem(SESSION_KEY);
  } catch {
    // Private browsing or disabled storage
  }
}

/**
 * Get the currently authenticated user, or null if not logged in.
 * Verifies the stored token (signature + expiry) on each call.
 */
export async function getCurrentUser(): Promise<ZmbcUser | null> {
  try {
    const token = sessionStorage.getItem(SESSION_KEY);
    if (!token) return null;

    const payload = await verifyToken(token);
    if (!payload) {
      // Token is invalid or expired — clear it
      clearSession();
      return null;
    }

    return {
      id: payload.sub,
      name: payload.name,
      username: payload.preferred_username,
      email: payload.email,
      avatar: payload.picture,
    };
  } catch {
    return null;
  }
}

/**
 * Quick synchronous check: does a token exist in sessionStorage?
 * Does NOT verify the token — use getCurrentUser() for that.
 * Useful for optimistic UI decisions before async verification.
 */
export function hasSessionToken(): boolean {
  try {
    return sessionStorage.getItem(SESSION_KEY) !== null;
  } catch {
    return false;
  }
}

// ── Mock Login Modal ──────────────────────────────────────────────────

/**
 * Show the mock login modal with predefined test users.
 * Returns the selected MockIdentity, or null if cancelled.
 */
export async function showMockLoginModal(
  container: HTMLElement,
): Promise<MockIdentity | null> {
  return new Promise((resolve) => {
    let settled = false;
    let keydownHandler: ((e: KeyboardEvent) => void) | null = null;
    let teardownObserver: MutationObserver | null = null;

    const cleanup = () => {
      backdrop.remove();
      if (keydownHandler) document.removeEventListener("keydown", keydownHandler);
      teardownObserver?.disconnect();
    };

    /** Settle the promise exactly once, releasing the modal either way. */
    const settle = (identity: MockIdentity | null) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(identity);
    };

    // Create modal backdrop
    const backdrop = document.createElement("div");
    backdrop.className = "auth-modal-backdrop";
    backdrop.innerHTML = `
      <div class="auth-modal" role="dialog" aria-label="Sign in">
        <div class="auth-modal-header">
          <h2 class="auth-modal-title">Sign in with SceneID (Mock)</h2>
          <p class="auth-modal-subtitle">Choose a test identity for local development</p>
        </div>
        <div class="auth-modal-body">
          ${MOCK_USERS.map(
            (user, i) => `
            <button class="auth-user-card" data-index="${i}">
              <span class="auth-user-avatar">${user.avatar}</span>
              <div class="auth-user-info">
                <span class="auth-user-name">${escapeHtml(user.name)}</span>
                <span class="auth-user-username">@${escapeHtml(user.username)}</span>
              </div>
              <span class="auth-user-select-hint">→</span>
            </button>
          `
          ).join("")}
          <div class="auth-divider"><span>or</span></div>
          <div class="auth-custom-row">
            <input type="text" id="auth-custom-name" class="auth-input"
                   placeholder="Custom display name" maxlength="40" />
            <input type="text" id="auth-custom-username" class="auth-input"
                   placeholder="Custom username" maxlength="20" />
            <button id="auth-custom-confirm" class="auth-btn auth-btn-primary">
              Sign in with custom identity
            </button>
          </div>
        </div>
        <div class="auth-modal-footer">
          <button id="auth-modal-cancel" class="auth-btn auth-btn-outline">
            Cancel
          </button>
        </div>
      </div>
    `;

    container.appendChild(backdrop);

    // Escape closes the modal (was missing entirely).
    keydownHandler = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        settle(null);
      }
    };
    document.addEventListener("keydown", keydownHandler);

    // If the container is torn down (route change) while the modal is open,
    // the promise must still settle — otherwise every awaiting caller hangs
    // forever. A MutationObserver on the container catches the removal.
    teardownObserver = new MutationObserver((mutations) => {
      for (const m of mutations) {
        for (const node of m.removedNodes) {
          if (node === backdrop || (node instanceof Element && node.contains(backdrop))) {
            settle(null);
            return;
          }
        }
      }
    });
    teardownObserver.observe(container, { childList: true, subtree: true });

    // Predefined user cards
    backdrop.querySelectorAll(".auth-user-card").forEach((el) => {
      el.addEventListener("click", async () => {
        const idx = parseInt((el as HTMLElement).dataset.index || "0", 10);
        const identity = MOCK_USERS[idx];
        const token = await generateMockToken(identity);
        setSession(token);
        settle(identity);
      });
    });

    // Custom identity. Queried within the backdrop (not document-wide) so
    // two open modals can never cross-talk through shared IDs.
    const customName = backdrop.querySelector("#auth-custom-name") as HTMLInputElement;
    const customUsername = backdrop.querySelector("#auth-custom-username") as HTMLInputElement;
    const customConfirm = backdrop.querySelector("#auth-custom-confirm")!;

    customConfirm.addEventListener("click", async () => {
      const name = customName.value.trim() || "Custom User";
      const username = customUsername.value.trim() || "custom_user";
      const identity: MockIdentity = {
        id: `user_custom_${Date.now()}`,
        name,
        username,
        email: `${username}@zmbc.test`,
        avatar: "🧑‍💻",
      };
      const token = await generateMockToken(identity);
      setSession(token);
      settle(identity);
    });

    // Cancel
    const cancelBtn = backdrop.querySelector("#auth-modal-cancel")!;
    cancelBtn.addEventListener("click", () => settle(null));

    // Close on backdrop click
    backdrop.addEventListener("click", (e) => {
      if (e.target === backdrop) settle(null);
    });

    // Minimal focus management: move focus into the modal on open and trap
    // Tab within it, so keyboard users aren't stranded behind the backdrop.
    const focusables = Array.from(
      backdrop.querySelectorAll<HTMLElement>(
        "button, input, [tabindex]:not([tabindex=\"-1\"])",
      ),
    );
    focusables[0]?.focus();
    backdrop.addEventListener("keydown", (e) => {
      if (e.key !== "Tab" || focusables.length === 0) return;
      const active = document.activeElement as HTMLElement;
      const isInside = active && backdrop.contains(active);
      if (e.shiftKey && (!isInside || active === focusables[0])) {
        e.preventDefault();
        focusables[focusables.length - 1].focus();
      } else if (!e.shiftKey && (!isInside || active === focusables[focusables.length - 1])) {
        e.preventDefault();
        focusables[0].focus();
      }
    });
  });
}

// ── Auth Gate Utility ─────────────────────────────────────────────────

/**
 * Auth gate callback. Call this from route handlers that require auth.
 * If not authenticated, shows a prompt and returns false.
 * If authenticated, returns true.
 *
 * ⚠️ **Phase-0 caveat:** when mock auth is disabled — i.e. on any real
 * deployment, where `isMockAuthEnabled()` is false — this function is a
 * deliberate no-op that returns `true` without prompting. Client-side auth
 * is not yet implemented, so anything gated behind `requireAuth` is NOT
 * protected in production. Real authorisation must live server-side (in
 * the presign and metadata endpoints); this gate only applies in dev/mock
 * mode. Surfaced explicitly per OPUS-REVIEW finding 5 — do not add new
 * protected behavior behind this call without also enforcing it server-side.
 */
export async function requireAuth(
  container: HTMLElement,
  action: string,
): Promise<boolean> {
  if (!isMockAuthEnabled()) {
    // In production (no mock auth), auth is not yet implemented — let users
    // through. See the docstring above: this is a known Phase-0 no-op.
    return true;
  }

  const user = await getCurrentUser();
  if (user) return true;

  // Show auth-required overlay
  const overlay = document.createElement("div");
  overlay.className = "auth-gate-overlay";
  overlay.innerHTML = `
    <div class="auth-gate-card">
      <div class="auth-gate-icon">🔐</div>
      <h3 class="auth-gate-title">Sign in required</h3>
      <p class="auth-gate-text">You need to sign in to ${escapeHtml(action)}.</p>
      <button class="auth-gate-btn" id="auth-gate-signin-btn">
        Sign in with SceneID (Mock)
      </button>
      <button class="auth-gate-skip" id="auth-gate-skip-btn">
        Back
      </button>
    </div>
  `;

  container.appendChild(overlay);

  return new Promise((resolve) => {
    const signinBtn = document.getElementById("auth-gate-signin-btn")!;
    const skipBtn = document.getElementById("auth-gate-skip-btn")!;

    const handleSignin = async () => {
      const user = await showMockLoginModal(container);
      overlay.remove();
      resolve(user !== null);
    };

    signinBtn.addEventListener("click", handleSignin);
    skipBtn.addEventListener("click", () => {
      overlay.remove();
      resolve(false);
    });
  });
}

// ── Auth button in header ─────────────────────────────────────────────

/** Render the sign-in button / user avatar into a header element. */
export function renderAuthButton(headerEl: HTMLElement): void {
  if (!isMockAuthEnabled()) return;

  const authContainer = document.createElement("div");
  authContainer.className = "auth-header-btn-container";
  headerEl.appendChild(authContainer);

  /** Tracked outside-click listener so re-renders don't accumulate handlers. */
  let outsideClickHandler: ((e: Event) => void) | null = null;

  const updateButton = async () => {
    // Detach the previous dropdown's outside-click listener before re-rendering.
    if (outsideClickHandler) {
      document.removeEventListener("click", outsideClickHandler);
      outsideClickHandler = null;
    }

    const user = await getCurrentUser();
    authContainer.innerHTML = "";

    if (user) {
      // Logged-in: show avatar + name + logout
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
          <button class="auth-dropdown-item" id="auth-switch-btn">
            <span>🔄</span> Switch identity
          </button>
        </div>
      `;
      authContainer.appendChild(dropdown);

      // Toggle dropdown
      const avatarBtn = document.getElementById("auth-avatar-btn")!;
      const dropdownMenu = document.getElementById("auth-dropdown-menu")!;
      let dropdownOpen = false;

      const closeDropdown = () => {
        dropdownMenu.hidden = true;
        dropdownOpen = false;
      };

      avatarBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        dropdownOpen = !dropdownOpen;
        dropdownMenu.hidden = !dropdownOpen;
      });

      // Close dropdown on outside click
      outsideClickHandler = (e) => {
        if (dropdownOpen && !dropdown.contains(e.target as Node)) {
          closeDropdown();
        }
      };
      document.addEventListener("click", outsideClickHandler);

      // Logout
      const logoutBtn = document.getElementById("auth-logout-btn")!;
      logoutBtn.addEventListener("click", () => {
        clearSession();
        closeDropdown();
        updateButton();
        // Dispatch a custom event so other components can react
        window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "logout" } }));
      });

      // Switch identity
      const switchBtn = document.getElementById("auth-switch-btn")!;
      switchBtn.addEventListener("click", async () => {
        closeDropdown();
        const identity = await showMockLoginModal(document.getElementById("app") || document.body);
        if (identity) {
          updateButton();
          window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "login", user: identity } }));
        }
      });
    } else {
      // Not logged in: show sign-in button
      const btn = document.createElement("button");
      btn.className = "auth-signin-btn";
      btn.textContent = "🔑 Sign in";
      btn.addEventListener("click", async () => {
        const identity = await showMockLoginModal(document.getElementById("app") || document.body);
        if (identity) {
          updateButton();
          window.dispatchEvent(new CustomEvent("zmbc-auth-changed", { detail: { action: "login", user: identity } }));
        }
      });
      authContainer.appendChild(btn);
    }
  };

  // Initial render
  updateButton();

  // Re-render on auth changes
  window.addEventListener("zmbc-auth-changed", () => updateButton());
}


