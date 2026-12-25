import test from "node:test";
import assert from "node:assert/strict";
import { once } from "./src/once.js";

test("calls during a run share one more run instead of piling up", async () => {
  let runs = 0, finish;
  const look = once(() => { runs++; return new Promise((done) => { finish = done; }); });
  const all = Array.from({ length: 50 }, look);
  assert.equal(runs, 1);
  finish();
  await new Promise(setImmediate);
  assert.equal(runs, 2);
  finish();
  await Promise.all(all);
  assert.equal(runs, 2);
});

test("a failed run does not block the next one", async () => {
  let runs = 0;
  const look = once(async () => { if (++runs === 1) throw new Error("no"); });
  await assert.rejects(look());
  await look();
  assert.equal(runs, 2);
});
