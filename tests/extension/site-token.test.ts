import assert from "node:assert/strict";
import { siteToken } from "../../src/site-api";

let reads = 0;
Object.defineProperty(globalThis, "localStorage", { value: {
  getItem(key: string) { assert.equal(key, "auth-token"); reads++; return "fixture"; },
}});
const page = { origin: "" };
Object.defineProperty(globalThis, "location", { value: page });
for (const origin of ["https://wplace.live", "http://filianislost.com", "https://filianislost.com.example"]) {
  page.origin = origin;
  assert.equal(siteToken(), null);
}
assert.equal(reads, 0);
page.origin = "https://filianislost.com";
assert.equal(siteToken(), "fixture");
assert.equal(reads, 1);
