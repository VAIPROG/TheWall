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

const trace = "123e4567-e89b-12d3-a456-426614174000";
async function failure(response: Response) {
  Object.defineProperty(globalThis, "fetch", { value: async () => response });
  const result = await client.post("/item?password=private&session=hidden", {}).catch(e => e);
  assert.ok(result instanceof Error);
  assert.doesNotMatch(result.message, /private|hidden/);
  assert.equal((result as any).path, "/item");
  return result as import("../../src/backend/types").BackendError;
}
const conflict = await failure(Response.json({ error: {
  code: "conflict", message: "changed".repeat(70), traceId: trace,
}}, { status: 409 }));
assert.equal(conflict.status, 409);
assert.equal(conflict.code, "conflict");
assert.equal(conflict.traceId, trace);
assert.match(conflict.message, /changed/);
const flat = await failure(Response.json({ error: "account_restricted", message: "Access blocked" }, {
  status: 403, headers: { "X-Trace-Id": trace },
}));
assert.equal(flat.code, "account_restricted");
assert.equal(flat.traceId, trace);
assert.match(flat.message, /Access blocked/);
const limited = await failure(new Response("slow down", { status: 429, headers: { "Retry-After": "20" } }));
assert.equal(limited.retryAfter, "20");
assert.match(limited.message, /slow down/);
assert.doesNotMatch((await failure(new Response("<html>proxy</html>", { status: 400 }))).message, /proxy/);
assert.doesNotMatch((await failure(Response.json({error:"db details"}, {status:500}))).message, /db details/);
