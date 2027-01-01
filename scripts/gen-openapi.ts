/** Compare the bundled, hand-authored OpenAPI tree to literal Axum v3 routes.
 * Fail before publishing if the two sets of HTTP operations diverge. */
import { readFileSync } from "node:fs";
import { join } from "node:path";
const normalize = (path: string) => path.replace(/\{[^}]+\}/g, "{}");

const verbs = /^(get|put|post|delete|patch|head|options|trace)$/;
export function operations(src: string): Set<string> {
  const result = new Set<string>();
  const code = src.replace(/^\s*\/\/.*$/gm, "");
  for (const m of code.matchAll(/\.route\s*\(\s*"\/api\/v3(\/[^"]*)"\s*,/g)) {
    const path = m[1];
    const start = m.index! + m[0].length;
    let end = start, depth = 1;
    for (; depth && end < code.length; end++) {
      if (code[end] === "(") depth++;
      if (code[end] === ")") depth--;
    }
    if (depth) throw Error("Unclosed route " + path);
    const methods = code.slice(start, end - 1).matchAll(/\b(\w+)\s*\(/g);
    let found = false;
    for (const [, verb] of methods) {
      if (!verbs.test(verb)) continue;
      result.add(verb + " " + normalize(path));
      found = true;
    }
    if (!found) throw Error("Unknown method for " + path);
  }
  if (!result.size) throw Error("No v3 routes found");
  return result;
}

interface Schema {
  $ref?: string;
  type?: string;
  required?: string[];
  properties?: Record<string, Schema>;
  items?: Schema;
  allOf?: Schema[];
}

// Offset pages serialize a collection alongside pagination metadata.
// A direct allOf reference to the row schema incorrectly flattens one item.
export function verifyPage(name: string, schema: Schema) {
  const parts = [schema, ...(schema.allOf ?? [])];
  const hasItems = parts.some(p => p.required?.includes("items"));
  const array = parts.find(p => p.properties?.items)?.properties?.items;
  if (!hasItems || array?.type !== "array" || !array.items) {
    throw Error(name + " must declare a required items array with an item schema");
  }
}

export function verifyBundle(file: string) {
  const routes = operations(readFileSync(join(import.meta.dir, "../backend/src/main.rs"), "utf8"));
  const spec = Bun.YAML.parse(readFileSync(file, "utf8")) as {
    paths: Record<string, Record<string, unknown>>;
    components: { schemas: Record<string, Schema> };
  };
  for (const [name, schema] of Object.entries(spec.components.schemas)) {
    if (schema.properties?.perPage || schema.allOf?.some(p => p.$ref === "#/components/schemas/Pagination")) {
      if (name !== "Pagination") verifyPage(name, schema);
    }
  }
  const docs = new Set<string>();
  for (const [path, item] of Object.entries(spec.paths)) {
    for (const key of Object.keys(item)) if (verbs.test(key)) docs.add(key + " " + normalize(path));
  }
  const errors = [
    ...[...routes].filter(k => !docs.has(k)).map(k => "Undocumented: " + k),
    ...[...docs].filter(k => !routes.has(k)).map(k => "Unregistered: " + k),
  ];
  if (errors.length) throw Error(errors.join("\n"));
  console.log("Verified " + routes.size + " v3 operations");
}
