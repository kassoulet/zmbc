/**
 * Schema-drift guard: `public/manifest.schema.json` must document every
 * field of the `ManifestEntry` interface in `src/manifest.ts` (and nothing
 * more).
 *
 * The interface is the runtime source of truth the browse/watch pages read;
 * the schema is its public, machine-readable contract. When someone adds a
 * field to `ManifestEntry` (or removes one), this test fails until the
 * schema is brought back in line — so the two can never silently drift.
 */

import { readFileSync } from "node:fs";
import { describe, it, expect } from "vitest";

/** Read a project file by its path relative to this test file (not the
 *  process cwd — vitest may be invoked from anywhere). */
function readProjectFile(rel: string): string {
  return readFileSync(new URL(rel, import.meta.url), "utf-8");
}

/**
 * Field names declared on the `ManifestEntry` interface, parsed from the
 * TypeScript source (the interface is erased at runtime, so we read its
 * declaration). Each field is a single `name?: type;` / `name: type;`
 * property signature on its own line, preceded by optional JSDoc — comments
 * are stripped first so they can't inject a stray brace or colon.
 */
function manifestEntryFields(): string[] {
  const source = readProjectFile("../src/manifest.ts");

  // Drop block + line comments so they can't confuse the brace/field scan.
  const noComments = source
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\/\/[^\n]*/g, "");

  const marker = "interface ManifestEntry";
  const start = noComments.indexOf(marker);
  if (start === -1) throw new Error("ManifestEntry interface not found in manifest.ts");
  const open = noComments.indexOf("{", start);
  const close = noComments.indexOf("}", open);
  if (open === -1 || close === -1) {
    throw new Error("Could not locate ManifestEntry interface body");
  }
  const body = noComments.slice(open + 1, close);

  // Each property starts at a line boundary: `  name?: type;`.
  const fields: string[] = [];
  const fieldRe = /^\s*([A-Za-z_$][\w$]*)\??\s*:/gm;
  let m: RegExpExecArray | null;
  while ((m = fieldRe.exec(body)) !== null) {
    fields.push(m[1]);
  }
  if (fields.length === 0) {
    throw new Error("No fields parsed from ManifestEntry interface");
  }
  return fields;
}

/** Documented entry property names from the JSON schema. */
function schemaEntryFields(): string[] {
  const raw = readProjectFile("../public/manifest.schema.json");
  const schema = JSON.parse(raw) as {
    properties: { entries: { items: { properties: Record<string, unknown> } } };
  };
  const props = schema.properties.entries.items.properties;
  if (!props || typeof props !== "object") {
    throw new Error("manifest.schema.json has no entry properties");
  }
  return Object.keys(props);
}

describe("manifest.schema.json ↔ ManifestEntry", () => {
  it("documents every ManifestEntry field", () => {
    const documented = new Set(schemaEntryFields());
    const missing = manifestEntryFields().filter((f) => !documented.has(f));

    expect(
      missing,
      () =>
        `manifest.schema.json is missing ${missing.length} field(s) from ` +
        `ManifestEntry: ${missing.join(", ")}`,
    ).toEqual([]);
  });

  it("documents no fields that ManifestEntry lacks", () => {
    const fields = new Set(manifestEntryFields());
    const undocumented = schemaEntryFields().filter((f) => !fields.has(f));

    expect(
      undocumented,
      () =>
        `manifest.schema.json documents ${undocumented.length} field(s) not ` +
        `present on ManifestEntry: ${undocumented.join(", ")}`,
    ).toEqual([]);
  });
});
