import assert from "node:assert/strict";
import { canvasLink, isLocalExport } from "../../src/template-links";
import { assignableRoles, roleFromMe } from "../../src/ui/community/api";

const base = "https://api.example.org/api/v3";
const id = "12345678-1111-2222-3333-456789abcdef";
for (const format of ["charity", "wall-dev"] as const) {
  const link = new URL(canvasLink("https://wplace.live", base + "?session=private", id, format, "а &?"));
  assert.equal(link.origin, "https://wplace.live");
  assert(!link.href.includes("private"));
  const target = new URL(link.searchParams.get(format === "charity" ? "charity" : "the_wall_dev")!);
  assert.equal(target.searchParams.get("password"), "а &?");
  assert(isLocalExport(target.href, base));
  for (const other of ["https://api.example.org.invalid", "http://api.example.org", "https://api.example.org:9999"]) {
    assert(!isLocalExport(other + target.pathname, base));
  }
  assert(!isLocalExport(target.origin + "/api/v3/users/me", base));
}
assert.deepEqual(assignableRoles("member", "admin", 0), ["member","moderator"]);
assert.deepEqual(assignableRoles("admin", "member", 2), []);
assert.deepEqual(assignableRoles("owner", null, 2), ["member","moderator","admin"]);
assert.deepEqual(assignableRoles("owner", null, 3), []);
assert.deepEqual(assignableRoles("moderator", "member", 0), []);
assert.deepEqual(assignableRoles("not_owner", "member", 0), []);
assert.equal(roleFromMe({ globalRole: "user", role: "admin" }), "user");
assert.equal(roleFromMe({ role: "mod" }), "moderator");
