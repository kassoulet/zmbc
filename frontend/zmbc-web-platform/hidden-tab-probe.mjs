import { chromium } from "playwright";

const URL = "http://localhost:5213/index.html#/player?url=data/bgtest4.zmbc";

const browser = await chromium.launch({
  headless: true,
  args: ["--autoplay-policy=no-user-gesture-required"],
});
const ctx = await browser.newContext();
const page = await ctx.newPage();
const cdp = await ctx.newCDPSession(page);

const errors = [];
page.on("console", (m) => {
  if (m.type() === "error") errors.push(m.text());
});
page.on("pageerror", (e) => errors.push(String(e)));

await page.goto(URL);
await page.waitForTimeout(1500);

const playBtn = page.locator("#btn-play");
if ((await playBtn.textContent())?.includes("Play")) {
  await playBtn.click();
}
await page.waitForTimeout(2000);

const readState = async () =>
  page.evaluate(() => ({
    frame: document.getElementById("frame-info")?.textContent ?? "?",
    status: document.getElementById("status-text")?.textContent ?? "?",
    scrub: (() => {
      const s = document.getElementById("scrubber");
      return s ? `${s.value}/${s.max}` : "?";
    })(),
    visible: document.visibilityState,
  }));

const t0 = await readState();
console.log("T0 (visible):", JSON.stringify(t0));

// Force the page into the hidden state via CDP — this suspends rAF exactly
// like a backgrounded tab, while timers keep firing (throttled to ~1/s).
await cdp.send("Emulation.setPageVisibilityOverride", { visibilityState: "hidden" });
await page.waitForTimeout(500);
const tHidden = await readState();
console.log("T1 (CDP-hidden):", JSON.stringify(tHidden));

// The audio clock keeps running; the keep-alive (if working) advances the
// frame counter to match it. Without the fix, rAF is suspended and the
// counter freezes → audio queue drains → silence.
await page.waitForTimeout(8000);
const t2 = await readState();
console.log("T2 (still hidden, +8s):", JSON.stringify(t2));

// Restore visibility.
await cdp.send("Emulation.setPageVisibilityOverride", { visibilityState: "visible" });
await page.waitForTimeout(1500);
const t3 = await readState();
console.log("T3 (visible again):", JSON.stringify(t3));

console.log("console errors:", errors.length ? errors : "none");

const frameNum = (s) => {
  const m = /Frame (\d+) \//.exec(s);
  return m ? parseInt(m[1], 10) : -1;
};

const f0 = frameNum(t0.frame);
const f2 = frameNum(t2.frame);
const dt = 8; // seconds hidden
const expectedMin = Math.floor(f0 + 1); // any advance proves keep-alive

console.log(
  `\nVERDICT: frame advanced while hidden: ${f2} > ${f0} => ${f2 > f0 ? "PASS (audio keep-alive keeps feeding the Web Audio queue)" : "FAIL (frozen — audio would go silent)"}`,
);

await browser.close();
