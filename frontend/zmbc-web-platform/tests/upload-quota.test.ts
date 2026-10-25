/** @vitest-environment jsdom */

// The portal's pre-flight: ask the Worker whether an upload may start BEFORE
// the browser spends minutes encoding or hours uploading. A refusal has to be
// a clear message with the reset time, and anything that is not a refusal has
// to let the action through (presign is the enforcing check).

import { beforeEach, describe, expect, it, vi } from 'vitest';

const API = 'https://api.test';
const USER = { id: 'u1', name: 'Alice', email: 'a@x.test', admin: false };

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** Fake fetch: identity for `/api/auth/me`, `quota()` for `/api/auth/upload-ok`. */
function fakeFetch(quota: () => Response) {
  return vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith('/api/auth/me')) return json(200, USER);
    if (url.endsWith('/api/auth/upload-ok')) return quota();
    throw new Error(`unexpected fetch: ${url}`);
  });
}

const uploadOkCalls = (fetchMock: ReturnType<typeof fakeFetch>) =>
  fetchMock.mock.calls.filter(([input]) => String(input).endsWith('/api/auth/upload-ok'));

describe('checkUploadQuotaBeforeStarting', () => {
  beforeEach(() => {
    // Fresh module graph per test: auth.ts caches the resolved user.
    vi.resetModules();
    window.ZMBC_API_BASE_URL = API;
  });

  it('refuses a spent daily quota, naming the reset time', async () => {
    const fetchMock = fakeFetch(() =>
      json(429, { error: 'rate limit exceeded', limit: 'day', retry_after: 7200 }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const { checkUploadQuotaBeforeStarting } = await import('../src/upload');
    await expect(checkUploadQuotaBeforeStarting(API)).rejects.toThrow(
      "You have reached today's upload limit. It resets in about 2 hours. Nothing was uploaded.",
    );

    expect(fetchMock).toHaveBeenCalledWith(
      `${API}/api/auth/upload-ok`,
      expect.objectContaining({
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ action: 'upload' }),
      }),
    );
  });

  it('refuses a spent hourly quota in minutes', async () => {
    const fetchMock = fakeFetch(() =>
      json(429, { error: 'rate limit exceeded', limit: 'hour', retry_after: 600 }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const { checkUploadQuotaBeforeStarting } = await import('../src/upload');
    await expect(checkUploadQuotaBeforeStarting(API)).rejects.toThrow(
      /this hour's upload limit.*about 10 minutes/,
    );
  });

  it('lets the upload start when the Worker allows it', async () => {
    const fetchMock = fakeFetch(() => json(200, { ok: true }));
    vi.stubGlobal('fetch', fetchMock);

    const { checkUploadQuotaBeforeStarting } = await import('../src/upload');
    await expect(checkUploadQuotaBeforeStarting(API)).resolves.toBeUndefined();
    expect(uploadOkCalls(fetchMock)).toHaveLength(1);
  });

  it('does not block the upload when the pre-flight itself fails', async () => {
    // A 10 s timeout or a dead network must not cost the user their upload;
    // presign still refuses an over-quota one before any bytes are sent.
    const fetchMock = fakeFetch(() => {
      throw new Error('network down');
    });
    vi.stubGlobal('fetch', fetchMock);

    const { checkUploadQuotaBeforeStarting } = await import('../src/upload');
    await expect(checkUploadQuotaBeforeStarting(API)).resolves.toBeUndefined();
  });

  it('skips the check for a signed-out visitor', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/api/auth/me')) return json(401, { error: 'no session' });
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal('fetch', fetchMock);

    const { checkUploadQuotaBeforeStarting } = await import('../src/upload');
    await expect(checkUploadQuotaBeforeStarting(API)).resolves.toBeUndefined();
    expect(fetchMock.mock.calls.filter(([input]) => String(input).includes('upload-ok'))).toHaveLength(0);
  });
});
