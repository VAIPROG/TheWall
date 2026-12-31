import assert from "node:assert/strict";
import { BackendClient } from "../../src/backend/client";

Object.defineProperty(globalThis, "window", { value: globalThis });
const client = new BackendClient({ backend: {
  id: "test", label: "test", url: "https://example.org/api/v3",
  token: "", enabled: true, active: true,
}});
let calls = 0;
Object.defineProperty(globalThis, "fetch", { value: async () => {
  calls++;
  return calls === 1 ? new Response("", { status: 503 }) : Response.json({ ok: true });
}});
for (const method of ["POST", "PATCH", "DELETE"]) {
  calls = 0;
  await assert.rejects(client.req({ path: "/item", method }), /503/);
  assert.equal(calls, 1);
}
calls = 0;
await assert.rejects(client.req({ path: "/item", signal: AbortSignal.abort() }));
assert.equal(calls, 0);
assert.deepEqual(await client.req({ path: "/item" }), { ok: true });
assert.equal(calls, 2);
