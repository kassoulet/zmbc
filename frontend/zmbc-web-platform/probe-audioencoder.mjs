// Variant 2: decode the decoderConfig.description ArrayBuffer directly in-page
// and check magic/pre-skip; also confirm 256 packets = packets_for_span math.
import { chromium } from "playwright";
import { createServer } from "http";

const srv = createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end("<!doctype html><html><body>hi</body></html>");
});
await new Promise((r) => srv.listen(18924, r));

const browser = await chromium.launch({ headless: false });
const page = await browser.newPage();
await page.goto("http://127.0.0.1:18924/");

const out = await page.evaluate(async () => {
  const res = {};
  let firstMeta = null;
  let count = 0;
  let total = 0;
  const enc = new AudioEncoder({
    output: (chunk, meta) => {
      count++;
      total += chunk.byteLength;
      if (meta && meta.decoderConfig && !firstMeta) firstMeta = meta;
    },
    error: (e) => { res.error = String(e); },
  });
  enc.configure({
    codec: "opus", sampleRate: 48000, numberOfChannels: 2, bitrate: 128000,
    opus: { format: "opus" },
  });
  const samplesPerChunk = 960;
  for (let i = 0; i < 255; i++) {
    const data = new Float32Array(samplesPerChunk * 2);
    enc.encode(new AudioData({
      format: "f32", sampleRate: 48000, numberOfFrames: samplesPerChunk,
      numberOfChannels: 2, timestamp: i * 20000, data,
    }));
  }
  await enc.flush();
  enc.close();
  res.count = count;
  res.total = total;
  // expected: packets_for_span(255*960 samples, pre_skip) — pre_skip ~312 → ceil((244800+312)/960)=256
  const d = firstMeta && firstMeta.decoderConfig;
  if (d) {
    res.descType = Object.prototype.toString.call(d.description);
    const bytes = new Uint8Array(d.description);
    res.headLen = bytes.length;
    res.headMagic = String.fromCharCode(...bytes.slice(0, 8));
    res.headChannels = bytes[9];
    res.headPreSkip = bytes[10] | (bytes[11] << 8);
    res.headRate = (bytes[12] | (bytes[13] << 8) | (bytes[14] << 16) | (bytes[15] << 24)) >>> 0;
    res.headHex = [...bytes.slice(0, 19)].map((b) => b.toString(16).padStart(2, "0")).join(" ");
  }
  return res;
});

console.log(JSON.stringify(out, null, 2));
await browser.close();
srv.close();
