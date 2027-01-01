import assert from "node:assert/strict";
import { operations, verifyPage } from "../../scripts/gen-openapi";

const routes = operations(`
  // .route("/api/v3/ignored", get(foo))
  .route("/api/v2/legacy", get(foo))
  .route(
    "/api/v3/items/{id}", get(read).patch(update),
  )
  .route("/api/v3/items/{id}", delete(remove))
`);
assert.deepEqual([...routes], ["get /items/{}", "patch /items/{}", "delete /items/{}"]);
assert.throws(() => operations('.route("/api/v3/items", unknown(foo))'));

const pagination = { $ref: "#/components/schemas/Pagination" };
const row = { $ref: "#/components/schemas/Clan" };
assert.throws(() => verifyPage("ClanPage", { allOf: [row, pagination] }), /items array/);
const fields = { properties: { items: { type: "array", items: row } } };
assert.throws(() => verifyPage("ClanPage", fields), /required/);
verifyPage("ClanPage", { allOf: [pagination, { ...fields, required: ["items"] }] });
