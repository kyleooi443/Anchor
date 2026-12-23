import assert from "node:assert";
import test from "node:test";
import { webAddress } from "./src/address.js";

test("only web addresses are accepted, and bare ones get https", () => {
  for (const [typed, saved] of [
    ["github.com", "https://github.com/"],
    ["  http://a.test/x?y=1#z ", "http://a.test/x?y=1#z"],
    ["HTTPS://A.test", "https://a.test/"],
    ["localhost:3000/a", "https://localhost:3000/a"],
    ["a.test/?next=https://b.test", "https://a.test/?next=https://b.test"],
  ]) assert.equal(webAddress(typed), saved);
  for (const typed of ["", "  ", "two words", "https://", "file:///etc/hosts", "javascript:alert(1)", "chrome://settings", "mailto:a@b.test"]) {
    assert.equal(webAddress(typed), null, typed);
  }
});
