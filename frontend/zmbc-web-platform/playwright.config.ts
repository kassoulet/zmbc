import { defineConfig, devices } from "@playwright/test";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Overriding the port (the pre-push hook does, to dodge a running `up.sh`
// stack) also opts out of server reuse: the specs assert on the app's default
// env, and `reuseExistingServer` would hand them the dev stack's env instead
// (18 specs fail against it). CI has no server to reuse, so it always starts
// fresh — this gives the local hook the same clean slate.
const port = Number(process.env.ZMBC_E2E_PORT ?? 5173);
const baseURL = `http://localhost:${port}`;
const reuseServer = !process.env.CI && process.env.ZMBC_E2E_PORT === undefined;

/**
 * Playwright configuration for zmbc-web-platform browser E2E tests.
 *
 * Playwright manages the Vite dev server lifecycle via `webServer`.
 * Run with: `npx playwright test`
 */
export default defineConfig({
  testDir: "./tests",
  // Re-unites each recorded video with the audio `audio-tap.ts` captured, so
  // the artifacts can be reviewed by ear. Best-effort; see mux-audio.ts.
  globalTeardown: "./tests/mux-audio.ts",
  testMatch: "**/*.spec.ts",
  // The three measurement specs (audio-boundary-glitch,
  // backward-scrub-latency, decoded-residency, player-transport-keys) load
  // real captures from ZMBC_E2E_MEDIA_DIR (see e2e-helpers.ts
  // `mediaFixturePath`) — not part of this repo, so NOT present on a
  // fresh zmbc checkout. They still run locally where that dir is set;
  // CI skips them and runs the self-contained specs instead.
  // ZMBC_E2E_SKIP_MEASUREMENT does the same for the pre-push hook: on a dev
  // box that dir *does* exist, so the hook would otherwise spend ~14 min on
  // the load-sensitive measurement specs instead of the self-contained gate.
  testIgnore:
    process.env.CI || process.env.ZMBC_E2E_SKIP_MEASUREMENT === "1"
    ? [
        "**/audio-boundary-glitch.spec.ts",
        "**/backward-scrub-latency.spec.ts",
        "**/decoded-residency.spec.ts",
        "**/player-transport-keys.spec.ts",
      ]
    : [],
  // The measurement specs (decoded-residency, backward-scrub-latency,
  // audio-boundary-glitch) time browser decode/fetch latencies that are
  // sensitive to machine load — running them in parallel workers polluted
  // the figures (a marginal 44.8 ms boundary stall appeared only when two
  // heavy specs shared the machine). One worker keeps measurements
  // deterministic; the suite is small enough that serial is fine.
  workers: 1,
  fullyParallel: false,
  retries: process.env.CI ? 2 : 0,
  timeout: 120_000,
  expect: { timeout: 15_000 },
  use: {
    baseURL,
    trace: "on-first-retry",
    screenshot: "only-on-failure",
  },
  // Let Playwright start the dev server so it survives across test runs.
  //
  // The readiness URL decides whether an existing server may be reused
  // (`reuseExistingServer`) or must be (re)started — and it is checked ONCE
  // at startup, so a stale server that passes it is reused blindly for the
  // whole run. The bare root is NOT a valid probe: Vite serves index.html
  // with HTTP 200 even when its module-transform pipeline has wedged (seen
  // 2026-08-11: the app shell stopped mounting while `/` kept answering 200,
  // and a stale reused server silently ran every spec against a dead page
  // until manually restarted). Probe the app entry instead — `/src/main.ts`
  // only answers 200 when Vite's transform pipeline actually works, so a
  // wedged-but-alive server fails the check (500/hang). Playwright then
  // starts its own vite, `--strictPort` exits with "port in use", and the
  // run fails loudly instead of testing a dead page. Recover from that error
  // by killing the leftover process: `pkill -f 'node_modules/.bin/vite'`
  // (note: the vite argv carries no port, so a `vite.*5173` pattern misses it)
  // or `fuser -k 5173/tcp`.
  webServer: {
    command: `npx vite --host 0.0.0.0 --port ${port} --strictPort`,
    url: `${baseURL}/src/main.ts`,
    reuseExistingServer: reuseServer,
    timeout: 30_000,
    cwd: __dirname,
    // Mock auth is dev-only and opt-in (see auth.ts MOCK_MACHINERY_ACTIVE);
    // the studio specs sign in through the mock session identity.
    env: { VITE_MOCK_AUTH: "true" },
  },
  // Chromium runs the whole suite, as it always has. Firefox and WebKit run
  // ONLY `browser-matrix.spec.ts` (`@matrix` / `@throttled`): the other specs
  // were written against Chromium and several assume it (memory-regression
  // needs `performance.memory`), so pointing every project at every spec would
  // trade a real browser-support signal for a red suite. Widen per spec, once
  // each is known to pass elsewhere.
  //
  // WebKit is opt-in via PW_WEBKIT=1 because webkit-on-Linux needs system
  // packages (`libmanette-0.2-0`) that `npx playwright install --with-deps
  // webkit` pulls in but a plain `install` does not — defaulting it on would
  // break `npx playwright test` on a dev box that has not run that. CI sets it.
  projects: [
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
    },
    {
      name: "firefox",
      use: {
        ...devices["Desktop Firefox"],
        // CI runners have no GPU, and headless Firefox has no WebGL2 there,
        // so nothing renders. CI sets PW_FIREFOX_HEADED and runs under Xvfb,
        // where headed Firefox gets Mesa's software GL; the pref stops
        // Firefox blocklisting that driver.
        headless: !process.env.PW_FIREFOX_HEADED,
        launchOptions: { firefoxUserPrefs: { "webgl.force-enabled": true } },
      },
      grep: /@matrix/,
    },
    ...(process.env.PW_WEBKIT
      ? [
          {
            name: "webkit",
            use: { ...devices["Desktop Safari"] },
            grep: /@matrix/,
          },
        ]
      : []),
  ],
});
