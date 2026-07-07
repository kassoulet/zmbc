/**
 * Wasm decoder wrapper — fetches .zmbz via range requests and decodes frames.
 */

export interface HeaderInfo {
  width: number;
  height: number;
  /** Exact rational framerate: `framerate_num / framerate_den` (e.g. `30000/1001` for NTSC). */
  framerate_num: number;
  framerate_den: number;
  /** Pixel format byte (see SPEC §3.1: 0x08 pal8, 0x0F rgb555, 0x10 rgb565, 0x20 xrgb8888). */
  pixel_format: number;
  /** Compression byte (0 = zlib, 1 = zstd). */
  compression: number;
  /** Audio codec byte (0 = none, 1 = FLAC). */
  audio_codec: number;
  audio_channels: number;
  audio_sample_rate: number;
  audio_bits_per_sample: number;
  /** Header flags byte (bit 0 = footer-index present). */
  flags: number;
  /** Frame count if pre-declared by the header (0 = streaming). */
  frame_count: number;
}

export interface WasmAPI {
  init(buffer: Uint8Array): HeaderInfo;
  decode_frame(buffer: Uint8Array, index: number, bpp: number): Uint8Array;
}

export class Decoder {
  private wasm: WasmAPI | null = null;
  private buffer: ArrayBuffer | null = null;
  private header: HeaderInfo | null = null;
  bpp = 16;

  /** Import the wasm module once. Safe to call multiple times. */
  async initWasm(): Promise<void> {
    if (this.wasm) return;
    const mod = await import("zmbv-web");
    this.wasm = mod as unknown as WasmAPI;
  }

  /** Load a .zmbz from a URL (fetches full file — MVP; range requests TBD). */
  async load(url: string): Promise<HeaderInfo> {
    await this.initWasm();

    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    this.buffer = await resp.arrayBuffer();

    const bytes = new Uint8Array(this.buffer);
    this.header = this.wasm!.init(bytes);
    return this.header;
  }

  /** Load from an ArrayBuffer (e.g., from a FileReader). */
  loadFromArrayBuffer(buf: ArrayBuffer): HeaderInfo {
    this.buffer = buf;
    if (!this.wasm) throw new Error("Wasm not initialized. Call initWasm() first.");
    this.header = this.wasm.init(new Uint8Array(this.buffer));
    return this.header;
  }

  decodeFrame(index: number): Uint8Array {
    if (!this.wasm || !this.buffer) throw new Error("Not loaded");
    return this.wasm.decode_frame(new Uint8Array(this.buffer), index, this.bpp);
  }

  getHeader(): HeaderInfo | null {
    return this.header;
  }

  get frameCount(): number {
    return this.header?.frame_count ?? 0;
  }
}
