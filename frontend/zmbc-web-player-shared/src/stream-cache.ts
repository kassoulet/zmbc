/**
 * Whole-file downloads kept in IndexedDB, so the slow-link fallback pays for
 * its download once instead of once per page load.
 *
 * Both players take the same fallback when their first read shows a link too
 * slow to stream (see `stream-viability.ts`). Without this store a reload
 * measures the same link, reaches the same verdict and downloads the same
 * bytes again — the one case where "download instead of stall" costs the
 * viewer the whole file twice.
 *
 * Everything here is best-effort. A browser in private mode, a blocked
 * IndexedDB or a full quota all degrade to "no cached copy", which is exactly
 * the behaviour before this module existed: the caller downloads as usual.
 */

/** Object store name, also read by tests that inspect the store directly. */
export const CACHE_DB_NAME = "zmbc-stream-cache";
const STORE = "files";
const DB_VERSION = 1;

/** Largest single file worth keeping — a bigger one would evict everything. */
export const MAX_CACHED_FILE_BYTES = 256 * 1024 * 1024;

/** Total bytes across all entries; oldest downloads are evicted first. */
export const MAX_CACHE_TOTAL_BYTES = 1024 * 1024 * 1024;

/** One cached download. */
interface StoredFile {
  url: string;
  /** Byte length of `bytes` — the identity check on read. */
  size: number;
  /** When the download finished, for eviction order. */
  storedAt: number;
  bytes: ArrayBuffer;
}

/** What eviction needs to know about an entry. */
export interface CacheEntryMeta {
  url: string;
  size: number;
  storedAt: number;
}

function openDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(CACHE_DB_NAME, DB_VERSION);
    } catch {
      return resolve(null);
    }
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE, { keyPath: "url" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
}

/** Run `fn` in one transaction and wait for it to complete. */
function tx<T>(
  db: IDBDatabase,
  mode: IDBTransactionMode,
  fn: (store: IDBObjectStore) => IDBRequest<T>,
): Promise<T | null> {
  return new Promise((resolve) => {
    try {
      const transaction = db.transaction(STORE, mode);
      const request = fn(transaction.objectStore(STORE));
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => resolve(null);
      transaction.onabort = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

/**
 * Which entries to drop so the store fits `maxTotalBytes`.
 *
 * Oldest first, and never the entry named by `keepUrl` — that is the download
 * that just finished, and evicting it would mean the next reload pays for it
 * again. Exported for tests: the ordering is the whole policy.
 */
export function selectEvictions(
  entries: CacheEntryMeta[],
  maxTotalBytes: number,
  keepUrl = "",
): string[] {
  const total = entries.reduce((sum, entry) => sum + entry.size, 0);
  if (total <= maxTotalBytes) return [];
  const evicted: string[] = [];
  let remaining = total;
  for (const entry of [...entries].sort((a, b) => a.storedAt - b.storedAt)) {
    if (remaining <= maxTotalBytes) break;
    if (entry.url === keepUrl) continue;
    evicted.push(entry.url);
    remaining -= entry.size;
  }
  return evicted;
}

/**
 * The stored copy of `url`, or null.
 *
 * `expectedSize` (when non-zero) must match the stored byte length: a
 * rendition can be replaced under the same key, and without a hash the size is
 * the only identity there is. A mismatch is a miss, and the stale entry goes.
 */
export async function readCachedFile(
  url: string,
  expectedSize = 0,
): Promise<ArrayBuffer | null> {
  const db = await openDb();
  if (!db) return null;
  try {
    const record = await tx<StoredFile | undefined>(db, "readonly", (store) => store.get(url));
    const bytes = record?.bytes;
    if (!bytes || bytes.byteLength === 0) return null;
    if (expectedSize > 0 && bytes.byteLength !== expectedSize) {
      await tx(db, "readwrite", (store) => store.delete(url));
      return null;
    }
    return bytes;
  } catch {
    return null;
  } finally {
    db.close();
  }
}

/**
 * Keep a copy of a finished download.
 *
 * @returns whether it was stored. A false answer is not an error — the file
 *   plays either way, the next load just has to fetch it again.
 */
export async function storeCachedFile(
  url: string,
  bytes: ArrayBuffer | Uint8Array,
): Promise<boolean> {
  const buffer = toBuffer(bytes);
  if (!url || buffer.byteLength === 0 || buffer.byteLength > MAX_CACHED_FILE_BYTES) {
    return false;
  }
  const db = await openDb();
  if (!db) return false;
  try {
    const record: StoredFile = { url, size: buffer.byteLength, storedAt: Date.now(), bytes: buffer };
    const existing = (await tx<StoredFile[]>(db, "readonly", (store) => store.getAll())) ?? [];
    const meta = existing
      .filter((entry) => entry.url !== url)
      .map(({ url: u, size, storedAt }) => ({ url: u, size, storedAt }));
    meta.push({ url, size: record.size, storedAt: record.storedAt });
    for (const stale of selectEvictions(meta, MAX_CACHE_TOTAL_BYTES, url)) {
      await tx(db, "readwrite", (store) => store.delete(stale));
    }
    const put = await tx<IDBValidKey>(db, "readwrite", (store) => store.put(record));
    return put !== null;
  } catch {
    return false;
  } finally {
    db.close();
  }
}

/** Drop every stored download (used when the cache must not outlive a logout). */
export async function clearCachedFiles(): Promise<void> {
  const db = await openDb();
  if (!db) return;
  try {
    await tx(db, "readwrite", (store) => store.clear());
  } finally {
    db.close();
  }
}

/** A detached ArrayBuffer — IndexedDB stores a copy, so no view leaks in. */
function toBuffer(bytes: ArrayBuffer | Uint8Array): ArrayBuffer {
  if (bytes instanceof ArrayBuffer) return bytes;
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}
