import assert from "node:assert/strict";
import { tileLoader } from "../../src/wall-tiles";

let calls = 0;
let active = 0;
let peak = 0;
const read = tileLoader(async (x, y) => {
  calls++;
  peak = Math.max(peak, ++active);
  await Bun.sleep(1);
  active--;
  return x + y;
}, 3);
const first = Array.from({ length: 18 }, (_, x) => read(x, 2));
const second = Array.from({ length: 18 }, (_, x) => read(x, 2));
assert.deepEqual(await Promise.all(first), await Promise.all(second));
assert.equal(calls, 18);
assert.equal(peak, 3);
await read(0, 2);
assert.equal(calls, 19, "settled tiles must be reloaded");

let attempts = 0;
const recover = tileLoader(async () => {
  if (++attempts === 1) throw new Error("offline");
  return "fresh";
}, 1);
const failed = recover(1, 1);
const queued = recover(2, 2);
await assert.rejects(failed, /offline/);
assert.equal(await queued, "fresh");
assert.equal(await recover(1, 1), "fresh");
assert.throws(() => tileLoader(async () => 0, 0), RangeError);
