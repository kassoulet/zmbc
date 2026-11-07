/**
 * A rate-limited user must not start the work at all.
 *
 * An AVI transcode can run for a long time and an upload can take as long as
 * the link needs; being refused *afterwards* by `upload-complete` throws that
 * time away. The upload page therefore asks the Worker first
 * (`/api/auth/upload-ok`) and refuses up front. These tests pin the property
 * at the level the user experiences it: clicking **_Transcode_** while out of
 * quota creates no worker, and says why.
 *
 * @vitest-environment jsdom
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('zmbc-encoder-wasm', () => ({
  default: vi.fn(async () => {}),
  probe_avi_details: vi.fn(() => null),
}));

vi.mock('../src/av1-encode', () => ({
  av1EncodeSupported: vi.fn(async () => true),
  av1WasmEncodeSupported: vi.fn(async () => true),
  AV1_CRF: 25,
  AV1_QUANTIZER: 95,
  AV1_BITRATE_KBPS: 2000,
  AV1_MAX_BITRATE_KBPS: 4000,
  AV1_RATE_CONTROL_WINDOW_SECS: 1,
  av1CrfToQuantizer: (crf: number) => Math.round(crf * 4 - 4),
  AV1_KEYFRAME_INTERVAL_SECS: 2,
}));

import { probe_avi_details } from 'zmbc-encoder-wasm';

const API = 'https://api.test';
const USER = { id: 'u1', name: 'Alice', email: 'a@x.test', admin: false };

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

const aviMeta = {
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
  // Below the AV1 threshold: a plain lossless .zmbc transcode.
  video_bitrate_bps: 500_000,
  free() {},
};

let container: HTMLElement;
/** One entry per `new Worker(…)` the page attempted. */
let workers: unknown[];

/** jsdom has no Worker: stand in for it and count the constructions. */
class FakeWorker {
  postMessage = vi.fn();
  terminate = vi.fn();
  constructor() {
    workers.push(this);
  }
}

beforeEach(() => {
  vi.resetModules();
  document.body.innerHTML = '';
  container = document.createElement('div');
  document.body.appendChild(container);
  window.ZMBC_API_BASE_URL = API;
  workers = [];
  vi.stubGlobal('Worker', FakeWorker);
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/api/auth/me')) return json(200, USER);
      if (url.endsWith('/api/auth/upload-ok')) {
        return json(429, { error: 'rate limit exceeded', limit: 'hour', retry_after: 600 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }),
  );
  vi.mocked(probe_avi_details).mockReturnValue(aviMeta as never);
});

/** Drop `file` on the zone; the listener does not await `handleFile`. */
async function drop(file: File): Promise<void> {
  const zone = container.querySelector('#upload-drop-zone')!;
  const ev = new Event('drop', { bubbles: true, cancelable: true });
  Object.defineProperty(ev, 'dataTransfer', { value: { files: [file] } });
  zone.dispatchEvent(ev);
  await new Promise((r) => setTimeout(r, 0));
}

describe('starting a transcode while over quota', () => {
  it('refuses before the encoder starts and says when the limit resets', async () => {
    const { renderUpload } = await import('../src/upload');
    await renderUpload(container);

    await drop(new File([new Uint8Array(16)], 'capture.avi'));

    const btn = container.querySelector<HTMLButtonElement>('#upload-transcode-btn')!;
    expect(btn.disabled).toBe(false);

    btn.click();
    // doTranscode awaits the pre-flight before touching the encoder; the
    // result card appears after its 300 ms settle.
    await new Promise((r) => setTimeout(r, 400));

    expect(workers).toHaveLength(0);
    expect(container.querySelector('#upload-result-detail')!.textContent).toBe(
      "You have reached this hour's upload limit. It resets in about 10 minutes. Nothing was uploaded.",
    );
    // The button stays live: once the window resets, the same file can go.
    expect(btn.disabled).toBe(false);
  });

  it('starts the transcode when the Worker allows it', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/api/auth/me')) return json(200, USER);
        if (url.endsWith('/api/auth/upload-ok')) return json(200, { ok: true });
        throw new Error(`unexpected fetch: ${url}`);
      }),
    );

    const { renderUpload } = await import('../src/upload');
    await renderUpload(container);
    await drop(new File([new Uint8Array(16)], 'capture.avi'));

    container.querySelector<HTMLButtonElement>('#upload-transcode-btn')!.click();
    await new Promise((r) => setTimeout(r, 0));

    expect(workers).toHaveLength(1);
  });
});
