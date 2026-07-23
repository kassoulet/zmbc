/**
 * Browse view — landing page that lists available captures as cards.
 */

import { navigate } from "./router";
import { loadManifest, ManifestEntry } from "./manifest";
import { Decoder, ZmbcMetadata } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";

/** Lazily load a thumbnail and metadata by decoding the keyframe specified
 *  in the zmbc metadata's `thumbnail_keyframe` field (defaulting to frame 0).
 *  Falls back to the placeholder if decoding fails.
 *  Returns the parsed metadata if available. */
async function loadThumbnail(url: string, imgEl: HTMLImageElement): Promise<ZmbcMetadata | null> {
  try {
    const decoder = new Decoder();
    await decoder.loadStreaming(url);
    if (decoder.frameCount === 0) return null;

    const header = decoder.getHeader();
    if (!header) return null;

    // Parse metadata from the decoder's metadata_json getter.
    let meta: ZmbcMetadata | null = null;
    const metaJson = decoder.metadata_json;
    if (metaJson) {
      try {
        meta = JSON.parse(metaJson) as ZmbcMetadata;
      } catch {
        // Ignore parse errors.
      }
    }

    // Use the THMB-encoded thumbnail keyframe, or frame 0 as default.
    const frameIdx = meta?.thumbnail_keyframe ?? 0;

    // Decode the thumbnail frame to RGBA, render to offscreen canvas,
    // convert to data URL.
    const pixels = await decoder.decodeFrame(frameIdx);
    const canvas = document.createElement("canvas");
    canvas.width = header.width;
    canvas.height = header.height;
    const ctx = canvas.getContext("2d")!;
    const imgData = new ImageData(
      new Uint8ClampedArray(pixels),
      header.width,
      header.height,
    );
    ctx.putImageData(imgData, 0, 0);
    imgEl.src = canvas.toDataURL("image/png");
    imgEl.classList.remove("placeholder");
    return meta;
  } catch {
    // Leave placeholder.
    return null;
  }
}

export function renderBrowse(container: HTMLElement): void {
  container.innerHTML = `
    <div class="browse">
      <header class="browse-header">
        <div class="browse-header-top">
          <h1>zmbv.tv</h1>
          <nav class="browse-nav">
            <a href="#/player" class="nav-link">▶ Player</a>
            <a href="#/encode" class="nav-link">⚡ Encode</a>
          </nav>
        </div>
        <p class="tagline">Browse & watch pixel-perfect captures</p>
      </header>
      <div class="browse-grid" id="grid">
        <div class="loading">Loading manifest…</div>
      </div>
    </div>
  `;

  const grid = document.getElementById("grid")!;

  loadManifest()
    .then((manifest) => {
      applyHeader(manifest.title, manifest.description);
      if (manifest.entries.length === 0) {
        grid.innerHTML = renderEmpty();
        return;
      }
      grid.innerHTML = "";
      grid.append(...manifest.entries.map((entry) => makeCard(entry)));
    })
    .catch((err) => {
      grid.innerHTML = renderError(err);
    });
}

function makeCard(entry: ManifestEntry): HTMLElement {
  const card = document.createElement("div");
  card.className = "card";
  card.setAttribute("role", "button");
  card.tabIndex = 0;

  const thumb = entry.thumbnail
    ? `<img class="card-thumb" src="${encodeURI(entry.thumbnail)}" alt="" loading="lazy">`
    : `<div class="card-thumb placeholder">▶</div>`;

  const tagsHtml = entry.tags?.length
    ? `<div class="card-tags">${entry.tags
        .map((tag) => `<span class="tag">${escapeHtml(tag)}</span>`)
        .join("")}</div>`
    : "";

  card.innerHTML = `
    ${thumb}
    <div class="card-body">
      <h3 class="card-title">${escapeHtml(entry.title)}</h3>
      <p class="card-desc">${escapeHtml(entry.description || "")}</p>
      ${tagsHtml}
      <div class="card-meta">${formatMeta(entry)}</div>
    </div>
  `;

  // Lazy-load thumbnail and metadata from the first frame.
  const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
  if (imgEl && imgEl.classList.contains("placeholder")) {
    loadThumbnail(entry.url, imgEl).then((meta) => {
      if (meta) {
        enhanceCardWithMetadata(card, meta, entry);
      }
    });
  }

  const open = () => navigate(`/watch?url=${encodeURIComponent(entry.url)}`);
  card.addEventListener("click", open);
  card.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      open();
    }
  });

  return card;
}

/** Fill in author/tags from zmbc metadata when the manifest entry didn't supply them. */
function enhanceCardWithMetadata(
  card: HTMLElement,
  meta: ZmbcMetadata,
  entry: ManifestEntry,
): void {
  const body = card.querySelector(".card-body");
  if (!body) return;

  // Show author if not already in the manifest title/description.
  if (meta.author && !entry.title?.includes(meta.author)) {
    const authorEl = document.createElement("div");
    authorEl.className = "card-author";
    authorEl.textContent = `by ${meta.author}`;
    // Insert after the title.
    const title = body.querySelector(".card-title");
    if (title?.nextSibling) {
      body.insertBefore(authorEl, title.nextSibling);
    } else {
      body.appendChild(authorEl);
    }
  }

  // Add metadata tags if the manifest has none.
  if (meta.tags?.length && !entry.tags?.length) {
    // Remove any existing card-tags div (might be empty from manifest).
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

function formatMeta(entry: ManifestEntry): string {
  const parts: string[] = [];
  if (entry.width && entry.height) {
    parts.push(`${entry.width}×${entry.height}`);
  }
  if (entry.frameCount && entry.framerateNum && entry.framerateDen) {
    const fps = entry.framerateNum / entry.framerateDen;
    const seconds = entry.frameCount / fps;
    parts.push(`${formatDuration(seconds)} @ ${fps.toFixed(2)} fps`);
  }
  if (entry.pixelFormat !== undefined) {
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
      <p>No captures in <code>manifest.json</code>.</p>
      <p>Add entries to start browsing.</p>
    </div>
  `;
}

function renderError(err: Error): string {
  return `
    <div class="empty error">
      <p>Could not load manifest.</p>
      <p class="error-detail">${escapeHtml(err.message)}</p>
    </div>
  `;
}

