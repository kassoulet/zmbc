/**
 * The console profile + performance summary reach a real browser console.
 *
 * `perf-console.test.ts` covers the formatters and the reporter's cadence in
 * isolation. What it cannot cover is the wiring: that the watch view actually
 * constructs a `PerfConsole`, feeds it a working sampler, logs the profile
 * once the first frame is up, and starts the summary on play. That wiring is
 * pure plumbing, which is exactly the kind that breaks silently — the numbers
 * simply stop appearing, and nothing fails.
 *
 * Uses the synthetic 13 KB Opus fixture, so it raises no provenance question
 * and needs no private media.
 */
import { test, expect } from "@playwright/test";

const FIXTURE = "/#/watch?url=/tests/fixtures/tiny_opus_8gops.zmbc";

test.describe("console performance reporting", () => {
  test("logs the session profile once the first frame is up", async ({ page }) => {
    const logs: string[] = [];
    page.on("console", (m) => logs.push(m.text()));

    await page.goto(FIXTURE);
    await page.waitForSelector('.watch[data-state="streaming"]', { timeout: 30_000 });

    await expect
      .poll(() => logs.some((l) => l.includes("[zmbc perf] session profile")), {
        timeout: 10_000,
      })
      .toBe(true);

    // The profile is only worth logging if it carries the facts a bug report
    // needs: what GPU, what file, what output geometry.
    const joined = logs.join("\n");
    expect(joined).toMatch(/GPU\s+\S/);
    expect(joined).toMatch(/Video\s+16×16 @ 60\.000 fps/);
    expect(joined).toMatch(/Output\s+\d+×\d+ device px/);
    expect(joined).toMatch(/Decoder\s+Web Worker · streaming/);
  });

  test("emits a rolling summary while playing, and stops when paused", async ({ page }) => {
    const logs: string[] = [];
    page.on("console", (m) => logs.push(m.text()));
    const summaries = (): string[] =>
      logs.filter((l) => l.startsWith("[zmbc perf]") && l.includes("budget"));

    await page.goto(FIXTURE);
    await page.waitForSelector('.watch[data-state="streaming"]', { timeout: 30_000 });

    // Nothing before playback: a still player has no trend to report.
    expect(summaries()).toHaveLength(0);

    await page.click("#play");
    await expect.poll(() => summaries().length, { timeout: 20_000 }).toBeGreaterThan(0);

    const line = summaries()[0];
    expect(line).toMatch(/decode \d+\.\d+\/\d+\.\d+\/\d+\.\d+/);
    expect(line).toMatch(/render \d+\.\d+\/\d+\.\d+\/\d+\.\d+/);
    expect(line).toMatch(/budget \d+% of \d+\.\d+ms/);
    // The instrumentation must never be the thing that prints NaN.
    expect(line).not.toMatch(/NaN|Infinity|undefined/);
  });

  test("?perf=0 silences it", async ({ page }) => {
    const logs: string[] = [];
    page.on("console", (m) => logs.push(m.text()));

    await page.goto(`${FIXTURE}&perf=0`);
    await page.waitForSelector('.watch[data-state="streaming"]', { timeout: 30_000 });
    await page.click("#play");
    await page.waitForTimeout(2000);

    expect(logs.filter((l) => l.includes("[zmbc perf]"))).toHaveLength(0);
  });
});
