/**
 * Browse view — landing page that lists available captures as cards.
 *
 * Draws from two sources:
 *  1. Remote entries listed in `manifest.json`
 *  2. Local entries stored in IndexedDB (added via encode page or drag-drop)
 */

import { navigate } from "./router";
import { loadManifest, ManifestEntry } from "./manifest";
import { Decoder, ZmbcMetadata } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import {
  listVideos,
  getVideoUrl,
  removeVideo,
  addVideo,
  StoredVideoSummary,
} from "./storage";

/** Track all blob URLs created by this module so they can be revoked
 *  when the browse view is torn down. */
let _activeBlobUrls: string[] = [];

function trackBlobUrl(url: string): void {
  _activeBlobUrls.push(url);
}

function untrackBlobUrl(url: string): void {
  _activeBlobUrls = _activeBlobUrls.filter((u) => u !== url);
}

function revokeAllBlobUrls(): void {
  for (const url of _activeBlobUrls) {
    URL.revokeObjectURL(url);
  }
  _activeBlobUrls = [];
}

// ── Thumbnail helpers ──────────────────────────────────────────────────

/** Decode a thumbnail from a URL (remote or blob) into a data URL on the
 *  given image element.  Returns parsed ZmbcMetadata if available. */
async function loadThumbnail(url: string, imgEl: HTMLImageElement): Promise<ZmbcMetadata | null> {
  try {
    const decoder = new Decoder();
    await decoder.loadStreaming(url);
    if (decoder.frameCount === 0) return null;

    const header = decoder.getHeader();
    if (!header) return null;

    let meta: ZmbcMetadata | null = null;
    const metaJson = decoder.metadata_json;
    if (metaJson) {
      try {
        meta = JSON.parse(metaJson) as ZmbcMetadata;
      } catch {
        // Ignore parse errors.
      }
    }

    const frameIdx = meta?.thumbnail_keyframe ?? 0;

    const pixels = await decoder.decodeFrame(frameIdx);
    // Copy out of WASM memory before it's invalidated.
    const safe = new Uint8Array(pixels);
    const canvas = document.createElement("canvas");
    canvas.width = header.width;
    canvas.height = header.height;
    const ctx = canvas.getContext("2d")!;
    const imgData = new ImageData(
      new Uint8ClampedArray(safe.buffer, safe.byteOffset, safe.byteLength),
      header.width,
      header.height,
    );
    ctx.putImageData(imgData, 0, 0);
    imgEl.src = canvas.toDataURL("image/png");
    imgEl.classList.remove("placeholder");
    return meta;
  } catch {
    return null;
  }
}

/** Generate a thumbnail for a local stored-video card by decoding
 *  frame 0 from the .zmbc blob URL. */
async function loadLocalThumbnail(
  imgEl: HTMLImageElement,
  blobUrl: string,
): Promise<void> {
  await loadThumbnail(blobUrl, imgEl);
}

// ── Render ─────────────────────────────────────────────────────────────

export function renderBrowse(container: HTMLElement): void {
  // Clean up any blob URLs from a previous browse render.
  revokeAllBlobUrls();

  // Stash the cleanup function so the router can call it when
  // navigating away (prevents blob URL leaks on browse → watch).
  (container as any).__browseCleanup = revokeAllBlobUrls;

  container.innerHTML = `
    <div class="browse">
      <header class="browse-header">
        <div class="browse-header-top">
          <h1>zmbc.stream</h1>
          <nav class="browse-nav">
            <a href="#/player" class="nav-link">▶ Player</a>
            <a href="#/encode" class="nav-link">⚡ Encode</a>
          </nav>
        </div>
        <p class="tagline">Browse & watch pixel-perfect captures</p>
      </header>

      <div class="browse-import" id="browse-import">
        <div class="drop-zone-mini" id="browse-drop">
          <span class="drop-icon-mini">⬇</span>
          <span>Drop .zmbc files here to add to collection</span>
          <input type="file" id="browse-file-input" accept=".zmbc" multiple
                 class="file-input" aria-label="Import .zmbc files" />
        </div>
      </div>

      <div class="browse-grid" id="grid">
        <div class="loading">Loading…</div>
      </div>
    </div>
  `;

  const grid = document.getElementById("grid")!;
  bindImport(container);

  Promise.all([
    loadManifest().catch(() => ({ version: 1, entries: [] as ManifestEntry[], title: undefined, description: undefined })),
    listVideos().catch(() => [] as StoredVideoSummary[]),
  ])
    .then(([manifest, localVideos]) => {
      applyHeader(manifest.title, manifest.description);
      const cards = buildCards(manifest.entries, localVideos);
      if (cards.length === 0) {
        grid.innerHTML = renderEmpty();
        return;
      }
      grid.innerHTML = "";
      cards.forEach((card) => grid.appendChild(card));
    })
    .catch((err) => {
      grid.innerHTML = renderError(err);
    });
}

// ── Card building ──────────────────────────────────────────────────────

function buildCards(
  manifestEntries: ManifestEntry[],
  localVideos: StoredVideoSummary[],
): HTMLElement[] {
  const cards: HTMLElement[] = [];

  // Manifest entries first.
  for (const entry of manifestEntries) {
    cards.push(makeManifestCard(entry));
  }

  // Local entries — each gets a blob URL for thumbnail + playback.
  for (const video of localVideos) {
    cards.push(makeLocalCard(video));
  }

  return cards;
}

function makeManifestCard(entry: ManifestEntry): HTMLElement {
  const card = document.createElement("div");
  card.className = "card";
  card.setAttribute("role", "button");
  card.tabIndex = 0;

  const thumbHtml = entry.thumbnail
    ? `<img class="card-thumb" src="${encodeURI(entry.thumbnail)}" alt="" loading="lazy">`
    : `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML = cardInnerHtml(entry.title, entry.description || "", entry.tags || [], entry, thumbHtml);

  const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
  if (imgEl && imgEl.classList.contains("placeholder")) {
    loadThumbnail(entry.url, imgEl).then((meta) => {
      if (meta) enhanceCardWithMetadata(card, meta, entry);
    });
  }

  const open = () => navigate(`/watch?url=${encodeURIComponent(entry.url)}`);
  bindCardClick(card, open);
  return card;
}

function makeLocalCard(video: StoredVideoSummary): HTMLElement {
  const card = document.createElement("div");
  card.className = "card local";
  card.setAttribute("role", "button");
  card.tabIndex = 0;

  const thumbHtml = `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML =
    cardInnerHtml(video.title, video.description, video.tags, video, thumbHtml) +
    `<button class="card-delete" title="Remove from collection" aria-label="Remove ${escapeHtml(video.title)}">✕</button>`;

  // Generate a blob URL for this local video.
  getVideoUrl(video.id).then((blobUrl) => {
    if (!blobUrl) {
      // IndexedDB read failed — mark the card as broken.
      card.classList.add("card-error");
      card.setAttribute("role", "presentation");
      card.removeAttribute("tabIndex");
      return;
    }
    // Store the blob URL for later cleanup.
    (card as any).__blobUrl = blobUrl;
    trackBlobUrl(blobUrl);

    // Lazy-load thumbnail.
    const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
    if (imgEl?.classList.contains("placeholder")) {
      loadLocalThumbnail(imgEl, blobUrl).catch(() => {});
    }

    const open = () => navigate(`/watch?url=${encodeURIComponent(blobUrl)}`);
    bindCardClick(card, open);
  });

  // Delete button — revoke blob URL on removal.
  const deleteBtn = card.querySelector(".card-delete") as HTMLButtonElement | null;
  if (deleteBtn) {
    deleteBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      const blobUrl = (card as any).__blobUrl as string | undefined;
      if (blobUrl) {
        URL.revokeObjectURL(blobUrl);
        untrackBlobUrl(blobUrl);
      }
      removeVideo(video.id).then(() => {
        card.remove();
        // If no cards remain, show empty state.
        const grid = document.getElementById("grid");
        if (grid && grid.querySelectorAll(".card").length === 0) {
          grid.innerHTML = renderEmpty();
        }
      }).catch(() => {});
    });
  }

  return card;
}

function cardInnerHtml(
  title: string,
  description: string,
  tags: string[],
  meta: { width?: number; height?: number; frameCount?: number; framerateNum?: number; framerateDen?: number; pixelFormat?: number },
  thumbHtml: string,
): string {
  const tagsHtml = tags.length
    ? `<div class="card-tags">${tags
        .map((tag) => `<span class="tag">${escapeHtml(tag)}</span>`)
        .join("")}</div>`
    : "";

  return `
    ${thumbHtml}
    <div class="card-body">
      <h3 class="card-title">${escapeHtml(title)}</h3>
      <p class="card-desc">${escapeHtml(description || "")}</p>
      ${tagsHtml}
      <div class="card-meta">${formatMeta(meta)}</div>
    </div>
  `;
}

function bindCardClick(card: HTMLElement, handler: () => void): void {
  card.addEventListener("click", handler);
  card.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      handler();
    }
  });
}

// ── Import .zmbc files ─────────────────────────────────────────────────

function bindImport(container: HTMLElement): void {
  const dropZone = document.getElementById("browse-drop")!;
  const fileInput = document.getElementById("browse-file-input") as HTMLInputElement;

  let dragDepth = 0;

  dropZone.addEventListener("dragenter", (e) => {
    e.preventDefault();
    dragDepth++;
    dropZone.classList.add("drag-active");
  });
  dropZone.addEventListener("dragover", (e) => e.preventDefault());
  dropZone.addEventListener("dragleave", () => {
    dragDepth--;
    if (dragDepth <= 0) {
      dragDepth = 0;
      dropZone.classList.remove("drag-active");
    }
  });
  dropZone.addEventListener("drop", (e) => {
    e.preventDefault();
    dragDepth = 0;
    dropZone.classList.remove("drag-active");
    const files = e.dataTransfer?.files;
    if (files) importFiles(files, container);
  });
  dropZone.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", () => {
    if (fileInput.files) importFiles(fileInput.files, container);
    fileInput.value = "";
  });
}

async function importFiles(fileList: FileList, container: HTMLElement): Promise<void> {
  const grid = document.getElementById("grid")!;
  // Remove empty state if present.
  if (grid.querySelector(".empty")) {
    grid.innerHTML = "";
  }

  for (const file of fileList) {
    if (!file.name.toLowerCase().endsWith(".zmbc")) continue;

    const blob = new Blob([file], { type: "application/octet-stream" });
    const baseName = file.name.replace(/\.zmbc$/i, "");

    // Extract metadata by decoding the header.
    let meta: {
      width: number; height: number; frameCount: number;
      framerateNum: number; framerateDen: number;
      pixelFormat: number; compression: number; audioCodec: number;
    } | null = null;

    try {
      const blobUrl = URL.createObjectURL(blob);
      const decoder = new Decoder();
      const header = await decoder.loadStreaming(blobUrl);
      URL.revokeObjectURL(blobUrl);
      meta = {
        width: header.width,
        height: header.height,
        frameCount: decoder.frameCount,
        framerateNum: header.framerate_num,
        framerateDen: header.framerate_den,
        pixelFormat: header.pixel_format,
        compression: header.compression,
        audioCodec: header.audio_codec,
      };
    } catch {
      // Proceed without metadata if header can't be read.
    }

    try {
      const summary = await addVideo({
        title: baseName,
        description: "",
        tags: [],
        zmbcBlob: blob,
        thumbnailBlob: null,
        fileSize: blob.size,
        width: meta?.width ?? 0,
        height: meta?.height ?? 0,
        frameCount: meta?.frameCount ?? 0,
        framerateNum: meta?.framerateNum ?? 1,
        framerateDen: meta?.framerateDen ?? 1,
        pixelFormat: meta?.pixelFormat ?? 0,
        compression: meta?.compression ?? 0,
        audioCodec: meta?.audioCodec ?? 0,
      });

      const card = makeLocalCard(summary);
      grid.appendChild(card);
    } catch (err) {
      console.error(`Failed to save "${file.name}" to collection:`, err);
      // Continue with remaining files.
    }
  }
}

// ── Metadata enhancement ───────────────────────────────────────────────

function enhanceCardWithMetadata(
  card: HTMLElement,
  meta: ZmbcMetadata,
  entry: ManifestEntry,
): void {
  const body = card.querySelector(".card-body");
  if (!body) return;

  if (meta.author && !entry.title?.includes(meta.author)) {
    const authorEl = document.createElement("div");
    authorEl.className = "card-author";
    authorEl.textContent = `by ${meta.author}`;
    const title = body.querySelector(".card-title");
    if (title?.nextSibling) {
      body.insertBefore(authorEl, title.nextSibling);
    } else {
      body.appendChild(authorEl);
    }
  }

  if (meta.tags?.length && !entry.tags?.length) {
    const existingTags = body.querySelector(".card-tags");
    if (existingTags) existingTags.remove();

    const tagsDiv = document.createElement("div");
    tagsDiv.className = "card-tags";
    tagsDiv.innerHTML = meta.tags
      .map((tag) => `<span class="tag">${escapeHtml(tag)}</span>`)
      .join("");
    body.appendChild(tagsDiv);
  }
}

// ── Formatting helpers ─────────────────────────────────────────────────

function formatMeta(entry: {
  width?: number; height?: number;
  frameCount?: number; framerateNum?: number; framerateDen?: number;
  pixelFormat?: number;
}): string {
  const parts: string[] = [];
  if (entry.width && entry.height) {
    parts.push(`${entry.width}×${entry.height}`);
  }
  if (entry.frameCount && entry.framerateNum && entry.framerateDen && entry.framerateNum > 0 && entry.framerateDen > 0) {
    const fps = entry.framerateNum / entry.framerateDen;
    const seconds = entry.frameCount / fps;
    parts.push(`${formatDuration(seconds)} @ ${fps.toFixed(2)} fps`);
  }
  if (entry.pixelFormat !== undefined && entry.pixelFormat !== 0) {
    parts.push(pixelFormatLabel(entry.pixelFormat));
  }
  return parts.join(" · ");
}

function pixelFormatLabel(fmt: number): string {
  switch (fmt) {
    case 0x08: return "pal8";
    case 0x0f: return "rgb555";
    case 0x10: return "rgb565";
    case 0x18: return "rgb888";
    case 0x20: return "xrgb8888";
    default: return `0x${fmt.toString(16).padStart(2, "0")}`;
  }
}

function formatDuration(seconds: number): string {
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  return `${m}:${s.toString().padStart(2, "0")}`;
}

function applyHeader(title?: string, description?: string): void {
  const header = document.querySelector(".browse-header");
  if (!header) return;
  const h1 = header.querySelector("h1");
  const tagline = header.querySelector(".tagline");
  if (title && h1) h1.textContent = title;
  if (description && tagline) tagline.textContent = description;
}

function renderEmpty(): string {
  return `
    <div class="empty">
      <p>Your collection is empty.</p>
      <p>Drop <code>.zmbc</code> files above, or <a href="#/encode">encode an AVI</a> to get started.</p>
    </div>
  `;
}

function renderError(err: Error): string {
  return `
    <div class="empty error">
      <p>Could not load collection.</p>
      <p class="error-detail">${escapeHtml(err.message)}</p>
    </div>
  `;
}
