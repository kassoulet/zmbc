/**
 * Local IndexedDB-backed video collection.
 *
 * Videos (raw .zmbc bytes + metadata) are stored in the browser's
 * IndexedDB so they survive page reloads and can be browsed without
 * a server.  The browse page merges these local entries with any
 * remote entries listed in `manifest.json`.
 */

const DB_NAME = "zmbc-collection";
const DB_VERSION = 1;
const STORE_NAME = "videos";

export interface StoredVideo {
  /** Unique ID (auto-generated). */
  id: string;
  /** Display title. */
  title: string;
  /** Optional description. */
  description: string;
  /** Optional tags. */
  tags: string[];
  /** The raw .zmbc file bytes. */
  zmbcBlob: Blob;
  /** Optional thumbnail blob (generated from keyframe, PNG or AVIF). */
  thumbnailBlob: Blob | null;
  /** MIME type of the thumbnail blob ("image/png", "image/avif", or ""). */
  thumbnailMime: string;
  /** ISO-8601 timestamp of when the video was added. */
  addedAt: string;
  /** Byte length of the .zmbc blob. */
  fileSize: number;

  /** Visibility: "public" (default), "private", or "unlisted". */
  visibility: "public" | "private" | "unlisted";

  /** Header-derived metadata (may be partial). */
  width: number;
  height: number;
  frameCount: number;
  framerateNum: number;
  framerateDen: number;
  pixelFormat: number;
  compression: number;
  audioCodec: number;
}

/** Lightweight summary returned by `listVideos()` (no blob data). */
export interface StoredVideoSummary {
  id: string;
  title: string;
  description: string;
  tags: string[];
  addedAt: string;
  fileSize: number;
  /** MIME type of the thumbnail blob ("image/png", "image/avif", or ""). */
  thumbnailMime: string;
  visibility: "public" | "private" | "unlisted";
  width: number;
  height: number;
  frameCount: number;
  framerateNum: number;
  framerateDen: number;
  pixelFormat: number;
  compression: number;
  audioCodec: number;
}

// ── Database helpers ──────────────────────────────────────────────────

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, DB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE_NAME)) {
        db.createObjectStore(STORE_NAME, { keyPath: "id" });
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

function generateId(): string {
  return crypto.randomUUID();
}

// ── Public API ────────────────────────────────────────────────────────

/** Add a video + metadata to the local collection. */
export async function addVideo(video: Omit<StoredVideo, "id" | "addedAt">): Promise<StoredVideo> {
  const db = await openDb();
  const entry: StoredVideo = {
    ...video,
    id: generateId(),
    addedAt: new Date().toISOString(),
  };

  return new Promise((resolve, reject) => {
    const txn = db.transaction(STORE_NAME, "readwrite");
    const store = txn.objectStore(STORE_NAME);
    const req = store.add(entry);
    req.onsuccess = () => resolve(entry);
    req.onerror = () => reject(req.error);
  });
}

/** Remove a video from the local collection. */
export async function removeVideo(id: string): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const txn = db.transaction(STORE_NAME, "readwrite");
    const store = txn.objectStore(STORE_NAME);
    const req = store.delete(id);
    req.onsuccess = () => resolve();
    req.onerror = () => reject(req.error);
  });
}

/** List all locally stored videos (summaries — no blob data). */
export async function listVideos(): Promise<StoredVideoSummary[]> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const txn = db.transaction(STORE_NAME, "readonly");
    const store = txn.objectStore(STORE_NAME);
    const req = store.getAll();
    req.onsuccess = () => {
      const summaries: StoredVideoSummary[] = req.result.map(
        (v: StoredVideo) => ({
          id: v.id,
          title: v.title,
          description: v.description,
          tags: v.tags,
          addedAt: v.addedAt,
          fileSize: v.fileSize,
          width: v.width,
          height: v.height,
          frameCount: v.frameCount,
          framerateNum: v.framerateNum,
          framerateDen: v.framerateDen,
          pixelFormat: v.pixelFormat,
          compression: v.compression,
          audioCodec: v.audioCodec,
          thumbnailMime: v.thumbnailMime,
          visibility: v.visibility ?? "public",
        })
      );
      resolve(summaries);
    };
    req.onerror = () => reject(req.error);
  });
}

/** Get the full stored video (including the .zmbc blob). */
export async function getVideo(id: string): Promise<StoredVideo | undefined> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const txn = db.transaction(STORE_NAME, "readonly");
    const store = txn.objectStore(STORE_NAME);
    const req = store.get(id);
    req.onsuccess = () => resolve(req.result as StoredVideo | undefined);
    req.onerror = () => reject(req.error);
  });
}

/** Get just the .zmbc blob for a stored video. */
export async function getVideoBlob(id: string): Promise<Blob | undefined> {
  const video = await getVideo(id);
  return video?.zmbcBlob;
}

/** Create an Object URL for a stored video's .zmbc blob.
 *  The caller must call `URL.revokeObjectURL()` when done. */
export async function getVideoUrl(id: string): Promise<string | undefined> {
  const blob = await getVideoBlob(id);
  if (!blob) return undefined;
  return URL.createObjectURL(blob);
}
