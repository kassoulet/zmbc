import { defineConfig, devices } from "@playwright/test";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/**
 * Playwright configuration for zmbc-web-platform browser E2E tests.
 *
 * Playwright manages the Vite dev server lifecycle via `webServer`.
 * Run with: `npx playwright test`
 */
export default defineConfig({
  testDir: "./tests",
  testMatch: "**/*.spec.ts",
  fullyParallel: false,
  retries: 0,
  timeout: 120_000,
  expect: { timeout: 15_000 },
  use: {
    baseURL: "http://localhost:5173",
    trace: "on-first-retry",
    screenshot: "only-on-failure",
  },
  // Let Playwright start the dev server so it survives across test runs.
  webServer: {
    command: "npx vite --host 0.0.0.0 --port 5173 --strictPort",
    url: "http://localhost:5173/",
    reuseExistingServer: !process.env.CI,
    timeout: 30_000,
    cwd: __dirname,
  },
  projects: [
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
    },
  ],
});
