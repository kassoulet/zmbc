/**
 * @vitest-environment jsdom
 *
 * Unit tests for the shared DOM helpers.
 *
 * - `formatSize()` — pure function
 * - `setupDropZone()` — drag-and-drop event handling
 *
 * jsdom doesn't implement DragEvent or DataTransfer, so we polyfill
 * minimal versions. The polyfills cover only what setupDropZone
 * actually accesses: `event.dataTransfer?.files ?? null`.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatSize, setupDropZone } from "./dom-helpers";

// ── DragEvent + DataTransfer polyfill ────────────────────────────────────

if (typeof DragEvent === "undefined") {
  (globalThis as any).DataTransfer = class MockDataTransfer {
    files: FileList;
    constructor(files?: File[]) {
      // FileList is array-like; assign directly so indexes work.
      this.files = Object.assign([], files ?? []) as unknown as FileList;
      this.files.length = files?.length ?? 0;
    }
  };

  (globalThis as any).DragEvent = class MockDragEvent extends MouseEvent {
    readonly dataTransfer: DataTransfer | null;
    constructor(type: string, init?: DragEventInit) {
      super(type, init);
      this.dataTransfer = (init as any)?.dataTransfer ?? null;
    }
  };
}

// Flag the file as a module so TS doesn't see a scope conflict.
export {};

// ── Helpers ──────────────────────────────────────────────────────────────

/** Factory for DataTransfer-like objects with optional files. */
function makeDataTransfer(files?: File[]): DataTransfer {
  return new DataTransfer(files);
}

// ═══════════════════════════════════════════════════════════════════════
// formatSize
// ═══════════════════════════════════════════════════════════════════════

describe("formatSize", () => {
  it("returns '0 B' for zero bytes", () => {
    expect(formatSize(0)).toBe("0 B");
  });

  it("returns raw byte count for values < 1024", () => {
    expect(formatSize(1)).toBe("1 B");
    expect(formatSize(512)).toBe("512 B");
    expect(formatSize(1023)).toBe("1023 B");
  });

  it("returns KB with one decimal for values in [1024, 1_048_576)", () => {
    expect(formatSize(1024)).toBe("1.0 KB");
    expect(formatSize(1536)).toBe("1.5 KB");
    expect(formatSize(999_424)).toBe("976.0 KB");
  });

  it("boundary at 1_048_575 still returns KB", () => {
    expect(formatSize(1_048_575)).toBe("1024.0 KB");
  });

  it("returns MB with two decimals for values >= 1_048_576", () => {
    expect(formatSize(1_048_576)).toBe("1.00 MB");
    expect(formatSize(2_621_440)).toBe("2.50 MB");
    expect(formatSize(104_857_600)).toBe("100.00 MB");
    expect(formatSize(524_288_000)).toBe("500.00 MB");
  });

  it("handles very large byte counts (GB-range) without overflow", () => {
    expect(formatSize(1_073_741_824)).toBe("1024.00 MB");
    expect(formatSize(10_737_418_240)).toBe("10240.00 MB");
  });

  it("coerces string inputs that Number arithmetic accepts", () => {
    expect(formatSize("1024" as unknown as number)).toBe("1.0 KB");
  });

  it("returns 'NaN MB' for NaN input", () => {
    expect(formatSize(NaN)).toBe("NaN MB");
  });

  it("returns raw-byte format for negative input (always < 1024)", () => {
    expect(formatSize(-1)).toBe("-1 B");
    expect(formatSize(-1024)).toBe("-1024 B");
    expect(formatSize(-1_048_576)).toBe("-1048576 B");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// setupDropZone
// ═══════════════════════════════════════════════════════════════════════

describe("setupDropZone", () => {
  let zone: HTMLElement;
  /** Mock onDrop callback — typed as `any` so .mock.calls works in TS. */
  let onDrop: any;

  beforeEach(() => {
    zone = document.createElement("div");
    onDrop = vi.fn();
  });

  afterEach(() => {
    zone.remove();
  });

  // ── class toggling ─────────────────────────────────────────────────

  it("adds 'drag-active' class on dragenter", () => {
    setupDropZone(zone, { onDrop });
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);
  });

  it("removes 'drag-active' class on dragleave when depth reaches 0", () => {
    setupDropZone(zone, { onDrop });
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);

    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-active")).toBe(false);
  });

  // ── preventDefault ─────────────────────────────────────────────────

  it("prevents default on dragover so the browser treats it as a valid drop target", () => {
    setupDropZone(zone, { onDrop });
    const over = new DragEvent("dragover", { dataTransfer: makeDataTransfer() });
    const spy = vi.spyOn(over, "preventDefault");
    zone.dispatchEvent(over);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("prevents default on the drop event so the browser doesn't navigate", () => {
    setupDropZone(zone, { onDrop });
    const drop = new DragEvent("drop", { dataTransfer: makeDataTransfer() });
    const spy = vi.spyOn(drop, "preventDefault");
    zone.dispatchEvent(drop);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  // ── depth tracking ─────────────────────────────────────────────────

  it("tracks drag depth to handle nested child-element enter/leave", () => {
    setupDropZone(zone, { onDrop });

    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);

    // Second enter simulates cursor moving over a child element.
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);

    // First leave — cursor leaves the child but stays inside the zone.
    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-active")).toBe(true);

    // Second leave — cursor leaves the zone entirely.
    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-active")).toBe(false);
  });

  it("recovers from negative depth by clamping to 0 on dragleave", () => {
    setupDropZone(zone, { onDrop });

    // dragleave without prior dragenter (defensive edge case).
    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-active")).toBe(false);

    // Subsequent enter still works.
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);
  });

  // ── onDrop callback ────────────────────────────────────────────────

  it("calls onDrop with files when a file is dropped", () => {
    setupDropZone(zone, { onDrop });
    const file = new File(["content"], "test.txt", { type: "text/plain" });
    const drop = new DragEvent("drop", { dataTransfer: makeDataTransfer([file]) });
    zone.dispatchEvent(drop);

    expect(onDrop).toHaveBeenCalledTimes(1);
    const arg: FileList = onDrop.mock.calls[0][0];
    expect(arg).not.toBeNull();
    expect(arg.length).toBe(1);
    expect(arg[0].name).toBe("test.txt");
  });

  it("passes null to onDrop when dataTransfer is absent from the event", () => {
    // When DragEvent is dispatched with no dataTransfer, the source code
    // does `e.dataTransfer?.files ?? null` → null → onDrop(null).
    setupDropZone(zone, { onDrop });
    const drop = new DragEvent("drop");  // no dataTransfer in init
    zone.dispatchEvent(drop);
    expect(onDrop).toHaveBeenCalledWith(null);
  });

  // ── drop resets state ──────────────────────────────────────────────

  it("resets dragDepth and removes active class on drop", () => {
    setupDropZone(zone, { onDrop });

    // Enter the zone and simulate a nested enter to raise depth > 1.
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));

    // Drop resets depth to 0 and removes class regardless of depth.
    zone.dispatchEvent(new DragEvent("drop", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(false);

    // Subsequent dragleave stays clean (no spurious class removal).
    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-active")).toBe(false);
  });

  // ── custom activeClass ─────────────────────────────────────────────

  it("uses the custom activeClass option when provided", () => {
    setupDropZone(zone, { onDrop, activeClass: "drag-over" });
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));

    expect(zone.classList.contains("drag-over")).toBe(true);
    expect(zone.classList.contains("drag-active")).toBe(false);

    zone.dispatchEvent(new DragEvent("dragleave"));
    expect(zone.classList.contains("drag-over")).toBe(false);
  });

  it("uses 'drag-active' as the default activeClass when none given", () => {
    setupDropZone(zone, { onDrop });
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);
  });

  // ── returned cleanup ──────────────────────────────────────────────

  it("returns a cleanup that detaches all four listeners", () => {
    const cleanup = setupDropZone(zone, { onDrop });

    // Listeners active: dragenter toggles the class.
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(true);

    // After cleanup, none of the four listeners respond anymore.
    cleanup();
    zone.classList.remove("drag-active");
    zone.dispatchEvent(new DragEvent("dragenter", { dataTransfer: makeDataTransfer() }));
    expect(zone.classList.contains("drag-active")).toBe(false);

    // The drop listener is detached too: onDrop must not fire.
    const file = new File(["content"], "test.txt", { type: "text/plain" });
    zone.dispatchEvent(new DragEvent("drop", { dataTransfer: makeDataTransfer([file]) }));
    expect(onDrop).not.toHaveBeenCalled();
  });
});
