import assert from "node:assert";
import test from "node:test";
import { latest } from "./latest.js";

const release = {
  tag: "v1.2.3",
  config: { version: "1.2.3", plugins: { updater: { pubkey: "key" } } },
  repo: "someone/Anchor",
  files: ["Anchor_1.2.3_universal.dmg", "Anchor_1.2.3_x64-setup.exe", "Anchor_1.2.3_x64-setup.exe.sig"],
  signature: "signed\n",
};

test("each computer is sent to its own file in the release", () => {
  const { version, platforms } = latest(release);
  const folder = "https://github.com/someone/Anchor/releases/download/v1.2.3";
  assert.equal(version, "1.2.3");
  assert.deepEqual(platforms["windows-x86_64"], { url: `${folder}/Anchor_1.2.3_x64-setup.exe`, signature: "signed" });
  for (const mac of ["darwin-aarch64", "darwin-x86_64"]) assert.equal(platforms[mac].url, `${folder}/Anchor_1.2.3_universal.dmg`);
});

test("a release that installed copies could not use is refused", () => {
  assert.throws(() => latest({ ...release, tag: "v1.2.4" }), /version/);
  assert.throws(() => latest({ ...release, config: { version: "1.2.3", plugins: { updater: { pubkey: "" } } } }), /public key/);
  assert.throws(() => latest({ ...release, signature: "" }), /signature/);
  assert.throws(() => latest({ ...release, files: [] }), /missing/);
});
