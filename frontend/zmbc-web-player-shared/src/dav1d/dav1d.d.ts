/** Typings for the emscripten module built by `wasm-dav1d/build-dav1d-wasm.sh`. */
export interface Dav1dModule {
  HEAPU8: Uint8Array;
  HEAPU32: Uint32Array;
  HEAPF64: Float64Array;
  _init_decoder(threads: number): number;
  _input_buffer(size: number): number;
  _decode_packet(data: number, size: number, pts: number): number;
  _get_frame(): number;
  _frame_info(): number;
  _free_frame(): void;
  _flush_decoder(): void;
  _destroy_decoder(): void;
}

export default function createDav1d(options?: {
  locateFile?: (path: string) => string;
  wasmBinary?: ArrayBuffer | Uint8Array;
}): Promise<Dav1dModule>;
