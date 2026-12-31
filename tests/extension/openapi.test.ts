import assert from "node:assert/strict";
import { operations } from "../../scripts/gen-openapi";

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
