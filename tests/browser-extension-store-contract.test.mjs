import test from "node:test";
import assert from "node:assert/strict";
import { readdir, readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CONTRACT = path.join(ROOT, "contracts", "browser-extension-store.json");
const CRATES_DIR = path.join(ROOT, "crates");

async function rustFiles(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...await rustFiles(full));
    else if (entry.isFile() && entry.name.endsWith(".rs")) out.push(full);
  }
  return out;
}

test("Chrome Web Store extension id has one machine-readable SSOT outside Rust source", async () => {
  const contract = JSON.parse(await readFile(CONTRACT, "utf8"));
  assert.equal(contract.schema_version, 1);
  const id = String(contract?.chrome_web_store?.extension_id || "");
  assert.match(id, /^[a-p]{32}$/);

  for (const file of await rustFiles(CRATES_DIR)) {
    const source = await readFile(file, "utf8");
    assert.equal(
      source.includes(id),
      false,
      `${path.relative(ROOT, file)} must consume the Store contract instead of hard-coding the extension id`,
    );
  }
});

test("runtime GitHub Release does not distribute a browser-extension zip", async () => {
  const workflowDir = path.join(ROOT, ".github/workflows");
  const workflowFiles = (await readdir(workflowDir)).filter((name) => /^rust-release.*\.ya?ml$/.test(name));
  assert.ok(workflowFiles.includes("rust-release.yml"), "rust-release.yml must exist");
  for (const file of workflowFiles) {
    const source = await readFile(path.join(workflowDir, file), "utf8");
    assert.doesNotMatch(source, /pack-extension\.mjs/);
    assert.doesNotMatch(source, /(?:mmmux|mmmux)-extension-/);
  }
});
