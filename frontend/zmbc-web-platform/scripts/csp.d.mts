/** Type surface of scripts/csp.mjs (plain ESM, consumed by vite.config.ts,
 *  the vitest guard suite, and verifiable with plain `node`). */
export declare function inlineScriptHashes(): string[];
export declare function extraSourcesFromEnv(
  env?: Record<string, string | undefined>,
): string[];
export declare function buildCsp(extraSources?: string[]): string;
export declare function cspFromEnv(
  env?: Record<string, string | undefined>,
): string;
