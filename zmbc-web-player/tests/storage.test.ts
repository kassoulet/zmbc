/**
 * Unit tests for the IndexedDB-backed video storage module.
 *
 * Uses `fake-indexeddb` to provide an in-memory IndexedDB implementation
 * so the tests run in Node without a real browser.
 */

import { describe, it, expect, beforeEach } from "vitest";
import "fake-indexeddb/auto";

import {
  addVideo,
  removeVideo,
  listVideos,
  getVideo,
  getVideoBlob,
  getVideoUrl,
  StoredVideo,
} from "../src/storage";

// ── Polyfill crypto.randomUUID() for older Node versions ───────────────

if (!globalThis.crypto?.randomUUID) {
  let _counter = 0;
  (globalThis as any).crypto = {
    randomUUID: () => {
      const hex = (_counter++).toString(16).padStart(12, "0");
      return `00000000-0000-4000-8000-${hex}`;
    },
  };
}

// ── Test helpers ────────────────────────────────────────────────────────

/** Create a minimal video entry (without blob) for testing metadata handling. */
function makeTestBlob(name: string): Blob {
  return new Blob([`content of ${name}`], { type: "application/octet-stream" });
}

function makeTestVideo(overrides: Partial<StoredVideo> = {}): Omit<StoredVideo, "id" | "addedAt"> {
  return {
    title: overrides.title ?? "Test Video",
    description: overrides.description ?? "",
    tags: overrides.tags ?? [],
    zmbcBlob: overrides.zmbcBlob ?? makeTestBlob("test.zmbc"),
    thumbnailBlob: overrides.thumbnailBlob ?? null,
    thumbnailMime: overrides.thumbnailMime ?? "",
    fileSize: overrides.fileSize ?? 100,
    width: overrides.width ?? 320,
    height: overrides.height ?? 200,
    frameCount: overrides.frameCount ?? 100,
    framerateNum: overrides.framerateNum ?? 60,
    framerateDen: overrides.framerateDen ?? 1,
    pixelFormat: overrides.pixelFormat ?? 0x20,
    compression: overrides.compression ?? 1,
    audioCodec: overrides.audioCodec ?? 0,
  };
}

// ── Global state cleanup ────────────────────────────────────────────
// Every test starts with a clean database to prevent cross-test leakage.

beforeEach(async () => {
  const all = await listVideos();
  await Promise.all(all.map((v) => removeVideo(v.id)));
});

// ── Tests ──────────────────────────────────────────────────────────────

describe("addVideo", () => {
  it("adds a video and returns it with auto-generated id and addedAt", async () => {
    const input = makeTestVideo({ title: "Demo" });
    const result = await addVideo(input);

    expect(result.id).toBeTypeOf("string");
    expect(result.id.length).toBeGreaterThan(0);
    expect(result.addedAt).toBeTypeOf("string");
    // addedAt should be a valid ISO timestamp.
    expect(new Date(result.addedAt).getTime()).toBeGreaterThan(0);

    // All input fields should be preserved.
    expect(result.title).toBe("Demo");
    expect(result.description).toBe("");
    expect(result.tags).toEqual([]);
    expect(result.fileSize).toBe(100);
    expect(result.width).toBe(320);
    expect(result.height).toBe(200);
    expect(result.frameCount).toBe(100);
    expect(result.framerateNum).toBe(60);
    expect(result.framerateDen).toBe(1);
    expect(result.pixelFormat).toBe(0x20);
    expect(result.compression).toBe(1);
    expect(result.audioCodec).toBe(0);

    // Blobs should be preserved.
    expect(result.zmbcBlob).toBeInstanceOf(Blob);
    expect(result.thumbnailBlob).toBeNull();
  });

  it("generates unique IDs for each video", async () => {
    const a = await addVideo(makeTestVideo({ title: "A" }));
    const b = await addVideo(makeTestVideo({ title: "B" }));
    expect(a.id).not.toBe(b.id);
  });

  it("preserves tags and description", async () => {
    const result = await addVideo(
      makeTestVideo({
        title: "Tagged",
        description: "A test capture",
        tags: ["demoscene", "dos", "pal8"],
      }),
    );
    expect(result.tags).toEqual(["demoscene", "dos", "pal8"]);
    expect(result.description).toBe("A test capture");
  });

  it("preserves the zmbc blob contents", async () => {
    const blob = new Blob(["hello world bytes"], { type: "application/octet-stream" });
    const result = await addVideo(makeTestVideo({ zmbcBlob: blob }));
    const text = await result.zmbcBlob.text();
    expect(text).toBe("hello world bytes");
  });

  it("preserves thumbnailBlob when provided", async () => {
    const thumb = new Blob(["png-data"], { type: "image/png" });
    const result = await addVideo(makeTestVideo({ thumbnailBlob: thumb }));
    expect(result.thumbnailBlob).not.toBeNull();
    const text = await result.thumbnailBlob!.text();
    expect(text).toBe("png-data");
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("removeVideo", () => {
  it("removes an existing video", async () => {
    const video = await addVideo(makeTestVideo({ title: "To Delete" }));
    await removeVideo(video.id);

    const found = await getVideo(video.id);
    expect(found).toBeUndefined();
  });

  it("does not throw when removing a non-existent video", async () => {
    // Should resolve without error.
    await expect(removeVideo("nonexistent-id")).resolves.not.toThrow();
  });

  it("only removes the specified video", async () => {
    const a = await addVideo(makeTestVideo({ title: "A" }));
    const b = await addVideo(makeTestVideo({ title: "B" }));

    await removeVideo(a.id);

    expect(await getVideo(a.id)).toBeUndefined();
    expect(await getVideo(b.id)).toBeDefined();
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("listVideos", () => {
  it("returns an empty array when no videos are stored", async () => {
    const list = await listVideos();
    expect(list).toEqual([]);
  });

  it("returns all videos after multiple adds", async () => {
    await addVideo(makeTestVideo({ title: "First" }));
    await addVideo(makeTestVideo({ title: "Second" }));
    await addVideo(makeTestVideo({ title: "Third" }));

    const list = await listVideos();
    expect(list).toHaveLength(3);
  });

  it("returns summaries without blob data", async () => {
    await addVideo(makeTestVideo({ title: "Blob Test" }));

    const list = await listVideos();
    expect(list).toHaveLength(1);
    const summary = list[0];

    // Summaries must NOT have zmbcBlob or thumbnailBlob properties.
    expect("zmbcBlob" in (summary as any)).toBe(false);
    expect("thumbnailBlob" in (summary as any)).toBe(false);

    // Metadata fields should be present.
    expect(summary.title).toBe("Blob Test");
    expect(summary.width).toBe(320);
    expect(summary.height).toBe(200);
    expect(summary.frameCount).toBe(100);
    expect(summary.fileSize).toBe(100);
  });

  it("reflects removals", async () => {
    const a = await addVideo(makeTestVideo({ title: "A" }));
    await addVideo(makeTestVideo({ title: "B" }));

    await removeVideo(a.id);
    const list = await listVideos();
    expect(list).toHaveLength(1);
    expect(list[0].title).toBe("B");
  });

  it("preserves metadata fields accurately", async () => {
    await addVideo(
      makeTestVideo({
        title: "Meta Test",
        framerateNum: 5012,
        framerateDen: 100,
        pixelFormat: 0x08,
        compression: 0,
        audioCodec: 1,
        width: 640,
        height: 480,
        frameCount: 12345,
      }),
    );

    const list = await listVideos();
    expect(list).toHaveLength(1);
    const s = list[0];
    expect(s.framerateNum).toBe(5012);
    expect(s.framerateDen).toBe(100);
    expect(s.pixelFormat).toBe(0x08);
    expect(s.compression).toBe(0);
    expect(s.audioCodec).toBe(1);
    expect(s.width).toBe(640);
    expect(s.height).toBe(480);
    expect(s.frameCount).toBe(12345);
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("getVideo", () => {
  it("returns the full video entry for an existing ID", async () => {
    const added = await addVideo(makeTestVideo({ title: "Full Entry" }));
    const retrieved = await getVideo(added.id);

    expect(retrieved).toBeDefined();
    expect(retrieved!.id).toBe(added.id);
    expect(retrieved!.title).toBe("Full Entry");
    expect(retrieved!.zmbcBlob).toBeInstanceOf(Blob);
    expect(retrieved!.thumbnailBlob).toBeNull();
  });

  it("returns undefined for a non-existent ID", async () => {
    const result = await getVideo("nonexistent");
    expect(result).toBeUndefined();
  });

  it("returns different blob references for different videos", async () => {
    const blobA = new Blob(["AAA"], { type: "application/octet-stream" });
    const blobB = new Blob(["BBB"], { type: "application/octet-stream" });

    const a = await addVideo(makeTestVideo({ title: "A", zmbcBlob: blobA }));
    const b = await addVideo(makeTestVideo({ title: "B", zmbcBlob: blobB }));

    const ra = await getVideo(a.id);
    const rb = await getVideo(b.id);

    expect(await ra!.zmbcBlob.text()).toBe("AAA");
    expect(await rb!.zmbcBlob.text()).toBe("BBB");
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("getVideoBlob", () => {
  it("returns the .zmbc blob for an existing video", async () => {
    const blob = new Blob(["my-cool-video"], { type: "application/octet-stream" });
    const added = await addVideo(makeTestVideo({ zmbcBlob: blob }));

    const result = await getVideoBlob(added.id);
    expect(result).toBeDefined();
    expect(await result!.text()).toBe("my-cool-video");
  });

  it("returns undefined for a non-existent video", async () => {
    const result = await getVideoBlob("nope");
    expect(result).toBeUndefined();
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("getVideoUrl", () => {
  it("creates a valid blob URL for a stored video", async () => {
    const blob = new Blob(["url-test-data"], { type: "application/octet-stream" });
    const added = await addVideo(makeTestVideo({ zmbcBlob: blob }));

    const url = await getVideoUrl(added.id);
    expect(url).toBeDefined();
    expect(url).toMatch(/^blob:/);

    // Verify the blob URL actually resolves to the correct content.
    const resp = await fetch(url!);
    const text = await resp.text();
    expect(text).toBe("url-test-data");

    // Clean up.
    URL.revokeObjectURL(url!);
  });

  it("returns undefined for a non-existent video", async () => {
    const url = await getVideoUrl("nope");
    expect(url).toBeUndefined();
  });

  it("creates unique blob URLs for different videos", async () => {
    const a = await addVideo(makeTestVideo({ title: "A", zmbcBlob: new Blob(["A"]) }));
    const b = await addVideo(makeTestVideo({ title: "B", zmbcBlob: new Blob(["B"]) }));

    const urlA = await getVideoUrl(a.id);
    const urlB = await getVideoUrl(b.id);

    expect(urlA).not.toBe(urlB);

    const textA = await (await fetch(urlA!)).text();
    const textB = await (await fetch(urlB!)).text();
    expect(textA).toBe("A");
    expect(textB).toBe("B");

    URL.revokeObjectURL(urlA!);
    URL.revokeObjectURL(urlB!);
  });
});

// ────────────────────────────────────────────────────────────────────────

describe("storage lifecycle (integration)", () => {
  beforeEach(async () => {
    // Clean slate: remove all videos before each test.
    const all = await listVideos();
    await Promise.all(all.map((v) => removeVideo(v.id)));
  });

  it("handles add → list → get → remove → list cycle", async () => {
    // Start empty.
    expect(await listVideos()).toHaveLength(0);

    // Add two videos.
    const v1 = await addVideo(makeTestVideo({ title: "One" }));
    const v2 = await addVideo(makeTestVideo({ title: "Two" }));
    expect(await listVideos()).toHaveLength(2);

    // Get individually.
    expect((await getVideo(v1.id))!.title).toBe("One");
    expect((await getVideo(v2.id))!.title).toBe("Two");

    // Remove one.
    await removeVideo(v1.id);
    const remaining = await listVideos();
    expect(remaining).toHaveLength(1);
    expect(remaining[0].title).toBe("Two");
    expect(await getVideo(v1.id)).toBeUndefined();

    // Remove the other.
    await removeVideo(v2.id);
    expect(await listVideos()).toHaveLength(0);
  });

  it("handles many videos without issue", async () => {
    const count = 50;
    const entries: StoredVideo[] = [];
    for (let i = 0; i < count; i++) {
      entries.push(await addVideo(makeTestVideo({ title: `Video ${i}`, frameCount: i })));
    }

    const list = await listVideos();
    expect(list).toHaveLength(count);

    // Spot-check a random entry.
    const mid = await getVideo(entries[25].id);
    expect(mid!.title).toBe("Video 25");
    expect(mid!.frameCount).toBe(25);

    // Remove half.
    for (let i = 0; i < count; i += 2) {
      await removeVideo(entries[i].id);
    }
    expect(await listVideos()).toHaveLength(count / 2);
  });

  it("survives multiple open/close cycles (new openDb each call)", async () => {
    // Each storage function opens a new IndexedDB connection.
    // This test verifies that repeated opens work correctly.
    const v = await addVideo(makeTestVideo({ title: "Persistent" }));

    // Call listVideos multiple times — each opens a new connection.
    for (let i = 0; i < 10; i++) {
      const list = await listVideos();
      expect(list).toHaveLength(1);
      expect(list[0].title).toBe("Persistent");
    }

    const retrieved = await getVideo(v.id);
    expect(retrieved).toBeDefined();
    expect(retrieved!.title).toBe("Persistent");
  });
});

// ────────────────────────────────────────────────────────────────────────

// NOTE: Quota exceeded and database-blocked error scenarios are not
// tested here because `fake-indexeddb` is an in-memory implementation
// that doesn't enforce storage quotas or connection limits. These
// paths should be validated manually in a real browser.

describe("IndexedDB unavailability", () => {
  it("addVideo throws when IndexedDB is not available", async () => {
    // Temporarily remove indexedDB to simulate an unsupported environment.
    const original = (globalThis as any).indexedDB;
    delete (globalThis as any).indexedDB;

    try {
      await expect(
        addVideo(makeTestVideo({ title: "Should Fail" })),
      ).rejects.toThrow();
    } finally {
      (globalThis as any).indexedDB = original;
    }
  });

  it("listVideos throws when IndexedDB is not available", async () => {
    const original = (globalThis as any).indexedDB;
    delete (globalThis as any).indexedDB;

    try {
      await expect(listVideos()).rejects.toThrow();
    } finally {
      (globalThis as any).indexedDB = original;
    }
  });

  it("removeVideo throws when IndexedDB is not available", async () => {
    const original = (globalThis as any).indexedDB;
    delete (globalThis as any).indexedDB;

    try {
      await expect(removeVideo("any-id")).rejects.toThrow();
    } finally {
      (globalThis as any).indexedDB = original;
    }
  });

  it("getVideo throws when IndexedDB is not available", async () => {
    const original = (globalThis as any).indexedDB;
    delete (globalThis as any).indexedDB;

    try {
      await expect(getVideo("any-id")).rejects.toThrow();
    } finally {
      (globalThis as any).indexedDB = original;
    }
  });

  it("getVideoUrl returns undefined when IndexedDB is not available", async () => {
    const original = (globalThis as any).indexedDB;
    delete (globalThis as any).indexedDB;

    try {
      // getVideoUrl calls getVideo which calls openDb — should throw.
      await expect(getVideoUrl("any-id")).rejects.toThrow();
    } finally {
      (globalThis as any).indexedDB = original;
    }
  });
});
