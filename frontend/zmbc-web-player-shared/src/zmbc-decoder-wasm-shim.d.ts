// Type shim for zmbc-decoder-wasm (wasm-pack output).
// The real types come from the consumer's pkg/ directory.
// This declaration exists so that decoder.ts can use
// `typeof import("zmbc-decoder-wasm")` without a module-not-found error
// when the shared package is compiled by a consumer's tsc.
declare module "zmbc-decoder-wasm";
