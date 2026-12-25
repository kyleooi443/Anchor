// Makes latest.json, the file installed copies read to learn about a new version.
// The release job runs it: node app/latest.js <tag> <folder with the installers>
import { readFileSync, readdirSync, writeFileSync } from "node:fs";

export function latest({ tag, config, repo, files, signature }) {
  if (tag !== `v${config.version}`) throw new Error(`The tag is ${tag}, but the version in tauri.conf.json is ${config.version}.`);
  if (!config.plugins.updater.pubkey) throw new Error("The updater public key in tauri.conf.json is empty.");
  if (!signature.trim()) throw new Error("The Windows installer has no signature.");
  const url = (ending) => {
    const file = files.find((name) => name.endsWith(ending));
    if (!file) throw new Error(`The ${ending} installer is missing.`);
    return `https://github.com/${repo}/releases/download/${tag}/${file}`;
  };
  // The Mac app only opens the download page, so its file needs no signature.
  const mac = { url: url(".dmg"), signature: "" };
  return {
    version: config.version,
    platforms: {
      "windows-x86_64": { url: url(".exe"), signature: signature.trim() },
      "darwin-aarch64": mac,
      "darwin-x86_64": mac,
    },
  };
}

if (import.meta.main) {
  const [tag, folder] = process.argv.slice(2);
  const files = readdirSync(folder);
  const signed = files.find((name) => name.endsWith(".exe.sig"));
  writeFileSync(`${folder}/latest.json`, JSON.stringify(latest({
    tag,
    config: JSON.parse(readFileSync(new URL("src-tauri/tauri.conf.json", import.meta.url))),
    repo: process.env.GITHUB_REPOSITORY,
    files,
    signature: signed ? readFileSync(`${folder}/${signed}`, "utf8") : "",
  }), null, 2));
}
