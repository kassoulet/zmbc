/**
 * Memory behaviour of the upload page's file-drop flow.
 *
 * A multi-gigabyte `.zmbc` used to crash the tab: `handleFile` called
 * `file.arrayBuffer()`, materialising the whole file as one contiguous
 * ArrayBuffer and then holding it in `state.bytes` for the life of the page.
 * Nothing on this page needs that — the header and the at-start ZIDX index are
 * at the front, and the upload body streams straight off the `File`.
 *
 * These tests pin the property that keeps it fixed: **the whole file is never
 * read**. They assert on which `File` methods were called, because that is the
 * thing that actually determines whether the tab survives — a test that only
 * checked the rendered summary would pass just as happily with a full read.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";

vi.mock("zmbc-encoder-wasm", () => ({
  default: vi.fn(async () => {}),
  probe_avi_details: vi.fn(() => null),
}));

// `handleAviFile` feature-detects WebCodecs AV1 encode to decide whether a
// high-bitrate source can be transcoded at all; jsdom has no WebCodecs, so
// stub the detector (default: the Chromium case).
vi.mock("../src/av1-encode", () => ({
  av1EncodeSupported: vi.fn(async () => true),
  av1WasmEncodeSupported: vi.fn(async () => true),
  AV1_CRF: 25,
  AV1_QUANTIZER: 96,
  AV1_BITRATE_KBPS: 3800,
  AV1_MAX_BITRATE_KBPS: 7600,
  AV1_RATE_CONTROL_WINDOW_SECS: 1,
  av1CrfToQuantizer: (crf: number) => Math.round(crf * 4 - 4),
  AV1_KEYFRAME_INTERVAL_SECS: 2,
  // The page now always uses the wasm encoder (10-bit 4:4:4); these stubs
  // keep the legacy WebCodecs probe available where a test imports it.
  av1WebCodecs444Supported: vi.fn(async () => true),
}));

// `renderUpload` is a signed-in view: without a session it renders the gate and
// returns before the portal exists. These tests are about the drop flow, so
// give them a session.
vi.mock("../src/auth", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/auth")>()),
  getCurrentUser: vi.fn(async () => ({
    id: "user_x",
    name: "Tester",
    username: "tester",
    email: "t@x.test",
    avatar: "👤",
  })),
}));

import { probe_avi_details } from "zmbc-encoder-wasm";
import { av1EncodeSupported, av1WasmEncodeSupported } from "../src/av1-encode";
import { renderUpload } from "../src/upload";

const HEADER_CHUNK = 44;
const GOP_LEADIN = 28;

/** A structurally valid `.zmbc` head: header chunk, at-start ZIDX, one GOP. */
function zmbcHead(gops: { frames: number; chunkSize: number }[]): Uint8Array {
  const totalFrames = gops.reduce((s, g) => s + g.frames, 0);
  const zidxContent = 4 + gops.length * 5;
  // Only the FIRST GOP's bytes are present — that is what a head slice of a
  // huge file looks like.
  const buf = new Uint8Array(HEADER_CHUNK + 12 + zidxContent + 12 + GOP_LEADIN);
  const dv = new DataView(buf.buffer);

  buf.set([0x5a, 0x4d, 0x42, 0x43], 0); // "ZMBC"
  dv.setUint32(4, 32, true);
  dv.setUint16(12, 1, true); // version
  dv.setUint16(12 + 2, 320, true); // width
  dv.setUint16(12 + 4, 200, true); // height
  buf[12 + 6] = 0x10; // RGB565
  buf[12 + 7] = 1; // zlib
  dv.setUint32(12 + 23, totalFrames, true);

  let p = HEADER_CHUNK;
  buf.set([0x5a, 0x49, 0x44, 0x58], p); // "ZIDX"
  dv.setUint32(p + 4, zidxContent, true);
  const zc = p + 12;
  dv.setUint32(zc, gops.length, true);
  gops.forEach((g, i) => {
    dv.setUint32(zc + 4 + i * 5, g.chunkSize, true);
    buf[zc + 4 + i * 5 + 4] = g.frames;
  });

  p = zc + zidxContent;
  buf.set([0x47, 0x4f, 0x50, 0x00], p); // "GOP\0"
  dv.setUint32(p + 4, gops[0].chunkSize - 12, true);
  dv.setUint16(p + 12 + 13, gops[0].frames, true);
  dv.setUint16(p + 12 + 23, 320, true);
  dv.setUint16(p + 12 + 25, 200, true);
  buf[p + 12 + 27] = 0xff;
  return buf;
}

/**
 * A `File` that *reports* `size` but only actually carries `content`, standing
 * in for a file far too large to hold in a test (or in a tab).
 */
function hugeFile(name: string, content: Uint8Array, size: number): File {
  const f = new File([content as BlobPart], name);
  Object.defineProperty(f, "size", { value: size });
  return f;
}

async function drop(container: HTMLElement, file: File): Promise<void> {
  const zone = container.querySelector("#upload-drop-zone")!;
  const ev = new Event("drop", { bubbles: true, cancelable: true });
  Object.defineProperty(ev, "dataTransfer", { value: { files: [file] } });
  zone.dispatchEvent(ev);
  // handleFile is async and not awaited by the listener; let it settle.
  await new Promise((r) => setTimeout(r, 0));
}

let container: HTMLElement;

beforeEach(async () => {
  container = document.createElement("div");
  document.body.appendChild(container);
  await renderUpload(container);
});

afterEach(() => {
  document.body.innerHTML = "";
  delete window.ZMBC_AV1_ENCODE;
  delete window.ZMBC_AV1_THRESHOLD_BPS;
  vi.restoreAllMocks();
});

const THREE_GB = 3 * 1024 * 1024 * 1024;

describe("dropping a very large .zmbc", () => {
  const GOPS = [
    { frames: 200, chunkSize: 12 + GOP_LEADIN + 1000 },
    { frames: 200, chunkSize: 12 + GOP_LEADIN + 1000 },
    { frames: 100, chunkSize: 12 + GOP_LEADIN + 500 },
  ];

  it("never reads the whole file, only a bounded head slice", async () => {
    const file = hugeFile("huge.zmbc", zmbcHead(GOPS), THREE_GB);
    const arrayBuffer = vi.spyOn(file, "arrayBuffer");
    const slice = vi.spyOn(file, "slice");

    await drop(container, file);

    // The crash: reading 3 GB into one ArrayBuffer.
    expect(arrayBuffer).not.toHaveBeenCalled();
    expect(slice).toHaveBeenCalledTimes(1);
    const [start, end] = slice.mock.calls[0];
    expect(start).toBe(0);
    expect(end).toBeLessThanOrEqual(16 * 1024 * 1024);
  });

  it("still parses the header from the head slice", async () => {
    await drop(container, hugeFile("huge.zmbc", zmbcHead(GOPS), THREE_GB));
    const status = container.querySelector("#upload-status")!;
    expect(status.textContent).toContain("Ready to upload");
    expect(status.className).toContain("ready");
  });

  it("reports totals for GOPs whose bytes were never read", async () => {
    // The ZIDX at the head describes all three GOPs even though only the first
    // one's body is in the slice. Deriving totals from the lead-in walk — as
    // this once did — would under-report them as 1 GOP / 200 frames.
    await drop(container, hugeFile("huge.zmbc", zmbcHead(GOPS), THREE_GB));
    const summary = container.querySelector("#upload-gop-toggle-summary")!;
    expect(summary.textContent).toBe("3 GOPs · 500 frames");
  });

  it("shows the real file size, not the slice length", async () => {
    await drop(container, hugeFile("huge.zmbc", zmbcHead(GOPS), THREE_GB));
    const info = container.querySelector("#upload-file-info")!;
    // `formatSize` tops out at MB by design (pinned in dom-helpers.test.ts).
    expect(info.textContent).toContain("3072.00 MB");
    // The head slice is a few hundred bytes; reporting that would mean the
    // size came from the buffer instead of the File.
    expect(info.textContent).not.toContain(" B\n");
  });

  it("enables the upload button — the payload is the File, not a buffer", async () => {
    await drop(container, hugeFile("huge.zmbc", zmbcHead(GOPS), THREE_GB));
    const start = container.querySelector("#upload-start-btn") as HTMLButtonElement;
    // Gating on an in-memory buffer would leave this dead for a large file.
    expect(start.disabled).toBe(false);
  });
});

describe("dropping an oversized .avi", () => {
  it("refuses before reading anything, and says what to do instead", async () => {
    const file = hugeFile("huge.avi", new Uint8Array([0x52, 0x49, 0x46, 0x46]), THREE_GB);
    const arrayBuffer = vi.spyOn(file, "arrayBuffer");

    await drop(container, file);

    // The read is the thing that kills the tab, so the refusal must precede it.
    expect(arrayBuffer).not.toHaveBeenCalled();
    const status = container.querySelector("#upload-status")!;
    expect(status.className).toContain("error");
    expect(status.textContent).toContain("limited to");
    expect(status.textContent).toContain("zmbc-encoder");
  });

  it("accepts an .avi under the cap (it reaches the probe)", async () => {
    const file = hugeFile("small.avi", new Uint8Array([0x52, 0x49, 0x46, 0x46]), 10 * 1024 * 1024);
    const arrayBuffer = vi.spyOn(file, "arrayBuffer");

    await drop(container, file);

    expect(arrayBuffer).toHaveBeenCalled();
    // The mocked probe returns null, so it fails as "not parseable" — proving
    // it got past the size gate rather than being refused by it.
    const status = container.querySelector("#upload-status")!;
    expect(status.textContent).not.toContain("limited to");
  });
});

describe("an AV1 + Opus .mkv rendition", () => {
  // Phase A: the container / codec / geometry checks belong to the server, so
  // the page must not read the file at all — a multi-gigabyte rendition has to
  // stream straight to the server, exactly like a `.zmbc`.
  const mkv = () => hugeFile("capture.mkv", new Uint8Array([0x1a, 0x45, 0xdf, 0xa3]), THREE_GB);

  it("accepts it without reading a single byte", async () => {
    const file = mkv();
    const arrayBuffer = vi.spyOn(file, "arrayBuffer");
    const slice = vi.spyOn(file, "slice");

    await drop(container, file);

    expect(arrayBuffer).not.toHaveBeenCalled();
    expect(slice).not.toHaveBeenCalled();
    const status = container.querySelector("#upload-status")!;
    expect(status.textContent).toContain("AV1 + Opus MKV");
    expect(status.className).toContain("ready");
  });

  it("offers the upload, with no transcode and no .zmbc to download", async () => {
    await drop(container, mkv());

    expect((container.querySelector("#upload-start-btn") as HTMLButtonElement).hidden).toBe(false);
    expect((container.querySelector("#upload-transcode-btn") as HTMLButtonElement).hidden).toBe(true);
    expect((container.querySelector("#upload-save-btn") as HTMLButtonElement).hidden).toBe(true);
  });

  it("says what will happen to it (checked, stored, listed in the library)", async () => {
    await drop(container, mkv());

    const note = container.querySelector("#upload-mkv-note") as HTMLElement;
    expect(note.hidden).toBe(false);
    expect(note.textContent).toMatch(/the video then\s+appears in\s+the library/);
    expect(note.textContent).toContain("AV1");
  });

  it("is what the file picker offers, and shows no .zmbc-only detail", async () => {
    await drop(container, mkv());

    expect(container.querySelector("#upload-file-input")!.getAttribute("accept")).toBe(
      ".zmbc,.avi,.mkv",
    );
    const grid = container.querySelector("#upload-file-info-grid")!.textContent || "";
    expect(grid).toContain("Matroska");
    expect(grid).toContain("Read by the server");
    expect(grid).not.toContain("Pixel Format"); // that is a .zmbc header field
  });
});

describe("unsupported types", () => {
  it("rejects any other extension without reading it", async () => {
    for (const name of ["clip.mov", "clip.webm", "clip.mp4", "clip"]) {
      const file = hugeFile(name, new Uint8Array([0]), THREE_GB);
      const arrayBuffer = vi.spyOn(file, "arrayBuffer");
      const slice = vi.spyOn(file, "slice");

      await drop(container, file);

      expect(arrayBuffer, name).not.toHaveBeenCalled();
      expect(slice, name).not.toHaveBeenCalled();
      expect(container.querySelector("#upload-status")!.textContent, name).toContain(
        "Unsupported file type",
      );
      vi.restoreAllMocks();
    }
  });
});

describe("AVI pre-transcode checks", () => {
  const avi = () => hugeFile("capture.avi", new Uint8Array([0x52, 0x49, 0x46, 0x46]), 1024 * 1024);

  const meta = (over: Record<string, unknown> = {}) => ({
    width: 320,
    height: 200,
    fps_num: 70,
    fps_den: 1,
    is_zmbv: true,
    frame_count: 140,
    has_audio: true,
    audio_channels: 2,
    audio_sample_rate: 44100,
    audio_bits_per_sample: 16,
    video_bitrate_bps: 500_000,
    free() {},
    ...over,
  });

  afterEach(() => {
    vi.mocked(probe_avi_details).mockReturnValue(null);
    vi.mocked(av1EncodeSupported).mockResolvedValue(true);
    vi.mocked(av1WasmEncodeSupported).mockResolvedValue(true);
  });

  it("marks the accepted type and codecs with green checks", async () => {
    vi.mocked(probe_avi_details).mockReturnValue(meta() as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    const checks = [...grid.querySelectorAll(".upload-info-check")];
    const ok = checks.filter((el) => el.classList.contains("ok"));
    const fail = checks.filter((el) => el.classList.contains("fail"));
    expect(ok.map((el) => el.textContent)).toEqual(["✓", "✓", "✓"]);
    expect(fail).toHaveLength(0);
    expect(grid.textContent).toContain("ZMBV");
    expect(grid.textContent).toContain("PCM");
  });

  it("marks a rejected codec in red but still shows the AVI details", async () => {
    vi.mocked(probe_avi_details).mockReturnValue(meta({ is_zmbv: false }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    const fail = grid.querySelector(".upload-info-check.fail");
    expect(fail?.textContent).toBe("✗");
    expect(grid.textContent).toContain("not ZMBV");
    expect(grid.textContent).toContain("320 × 200");
  });

  it("offers to keep the original capture, showing what it adds to the upload", async () => {
    vi.mocked(probe_avi_details).mockReturnValue(meta() as never);
    await drop(container, avi());

    const box = container.querySelector<HTMLInputElement>("#upload-keep-source")!;
    expect(container.querySelector<HTMLElement>("#upload-keep-source-row")!.hidden).toBe(false);
    expect(box.checked).toBe(false); // off by default: the source doubles the upload
    expect(container.querySelector("#upload-keep-source-size")!.textContent).toBe("1.00 MB");

    // Ticking it is remembered for the next file — the row is redrawn from
    // `state.keepSource` on every probe, so this is what proves the change
    // listener reached the state the upload reads.
    box.checked = true;
    box.dispatchEvent(new Event("change"));
    await drop(container, avi());
    expect(container.querySelector<HTMLInputElement>("#upload-keep-source")!.checked).toBe(true);
  });

  it("keeps lossless .zmbc for a sub-2 Mbps source", async () => {
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 1_500_000 }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.textContent).toContain("1.50 Mbps");
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("ZMBC");
    expect(grid.textContent).toContain(".zmbc");
    expect(container.querySelector<HTMLElement>("#upload-av1-note")!.hidden).toBe(true);
    // A sub-threshold capture keeps both groups: the AV1 quality is still
    // settable because the .zmbc may turn out over budget.
    expect(container.querySelector<HTMLElement>("#upload-lossless-settings")!.hidden).toBe(false);
    expect(container.querySelector<HTMLElement>("#upload-av1-settings")!.hidden).toBe(false);
  });

  it("selects HQ AV1 and says so for a >= 2 Mbps source when AV1 encoding is enabled", async () => {
    window.ZMBC_AV1_ENCODE = "1";
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 3_200_000 }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("AV1");
    expect(grid.textContent).toContain("AV1 + Opus MKV (HQ)");
    const note = container.querySelector<HTMLElement>("#upload-av1-note")!;
    expect(note.hidden).toBe(false);
    expect(note.textContent).toContain("sub-optimal");
    // Forced AV1: only the AV1 group applies.
    expect(container.querySelector<HTMLElement>("#upload-lossless-settings")!.hidden).toBe(true);
    expect(container.querySelector<HTMLElement>("#upload-av1-settings")!.hidden).toBe(false);
  });

  it("disables Transcode when AV1 encoding is enabled and the browser cannot encode AV1", async () => {
    window.ZMBC_AV1_ENCODE = "1";
    vi.mocked(av1WasmEncodeSupported).mockResolvedValue(false);
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 13_000_000 }) as never);
    await drop(container, avi());
    // The rule still labels the source AV1 …
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("AV1");
    // … but there is no encoder here to make it, so Transcode is off.
    const note = container.querySelector<HTMLElement>("#upload-av1-note")!;
    expect(note.hidden).toBe(false);
    expect(note.textContent).toContain("cannot encode AV1");
    const btn = container.querySelector<HTMLButtonElement>("#upload-transcode-btn")!;
    expect(btn.disabled).toBe(true);
  });

  it("selects AV1 for a high-bitrate source with no deployment configuration", async () => {
    // The default: `ZMBC_AV1_ENCODE` unset means the 2 Mbps rule applies, so
    // a 13 Mbps capture is encoded as AV1 without anyone opting in.
    vi.mocked(av1EncodeSupported).mockResolvedValue(true);
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 13_000_000 }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("AV1");
    expect(grid.textContent).toContain("AV1 + Opus MKV (HQ)");
    expect(container.querySelector<HTMLElement>("#upload-av1-note")!.hidden).toBe(false);
    const btn = container.querySelector<HTMLButtonElement>("#upload-transcode-btn")!;
    expect(btn.disabled).toBe(false);
  });

  it("honours ZMBC_AV1_THRESHOLD_BPS instead of the 2 Mbps default", async () => {
    // A catalog of palette captures may want a higher bar: 3 Mbps keeps this
    // 2.5 Mbps source on the lossless path, where 2 Mbps would not.
    window.ZMBC_AV1_THRESHOLD_BPS = "3000000";
    vi.mocked(av1EncodeSupported).mockResolvedValue(true);
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 2_500_000 }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("ZMBC");
    expect(container.querySelector<HTMLElement>("#upload-av1-note")!.hidden).toBe(true);
  });

  it("says which threshold selected AV1", async () => {
    window.ZMBC_AV1_THRESHOLD_BPS = "1000000";
    vi.mocked(av1EncodeSupported).mockResolvedValue(true);
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 1_500_000 }) as never);
    await drop(container, avi());
    const note = container.querySelector<HTMLElement>("#upload-av1-note")!;
    expect(note.hidden).toBe(false);
    expect(note.textContent).toContain("1.00 Mbps");
  });

  it("keeps .zmbc for a high-bitrate source when the deployment turns AV1 off", async () => {
    // `ZMBC_AV1_ENCODE=0`: the bitrate rule selects nothing and the capture
    // transcode stays the `.zmbc` one — even in a browser that could not
    // encode AV1 at all.
    window.ZMBC_AV1_ENCODE = "0";
    vi.mocked(av1EncodeSupported).mockResolvedValue(false);
    // Call history outlives a test (restoreAllMocks does not reset a vi.fn),
    // so count only this drop's probe.
    vi.mocked(av1EncodeSupported).mockClear();
    vi.mocked(probe_avi_details).mockReturnValue(meta({ video_bitrate_bps: 13_000_000 }) as never);
    await drop(container, avi());
    const grid = container.querySelector("#upload-file-info-grid")!;
    expect(grid.querySelector(".upload-info-target")?.textContent).toBe("ZMBC");
    expect(grid.textContent).toContain(".zmbc");
    expect(container.querySelector<HTMLElement>("#upload-av1-note")!.hidden).toBe(true);
    expect(container.querySelector<HTMLElement>("#upload-av1-settings")!.hidden).toBe(true);
    const btn = container.querySelector<HTMLButtonElement>("#upload-transcode-btn")!;
    expect(btn.disabled).toBe(false);
    // The AV1 encoder is never even probed when the rendition is off.
    expect(av1EncodeSupported).not.toHaveBeenCalled();
  });
});
