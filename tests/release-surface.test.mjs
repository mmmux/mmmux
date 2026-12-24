import test from "node:test";
import assert from "node:assert/strict";
import { access, readFile } from "node:fs/promises";
import { constants } from "node:fs";
import { join } from "node:path";

const ROOT = new URL("../", import.meta.url).pathname;
const pkg = JSON.parse(await readFile(join(ROOT, "package.json"), "utf8"));

test("user inspects the v2.0 package surface | Given package.json and Cargo.toml | When workspace and script surfaces are read | Then mmmux v2.0 metadata and test scripts stay clean", async () => {
  assert.equal(pkg.name, "mmmux");
  assert.equal(pkg.private, true, "the package is never published to npm");
  assert.equal(pkg.scripts?.test, "npm run test:built");
  assert.equal(pkg.scripts?.["test:edge"], "npm run test:edge:built");
  assert.match(pkg.scripts?.["build:site"] ?? "", /node scripts\/build-site\.mjs/);

  const cargoToml = await readFile(join(ROOT, "Cargo.toml"), "utf8");
  for (const member of ["crates/mmmux-relay", "crates/mmmux-proto", "crates/mmmux-core", "crates/mmmux"]) {
    assert.ok(cargoToml.includes(member), `Cargo.toml missing member ${member}`);
  }
  assert.doesNotMatch(cargoToml, new RegExp("crates/(?:herdr-relay|herdr-mcp)"));

  const brandToml = await readFile(join(ROOT, "brand.toml"), "utf8");
  assert.match(brandToml, /slug = "mmmux"/);
  assert.match(brandToml, /cli_primary = "mm"/);
  assert.match(brandToml, /daemon = "mmmuxd"/);
});

test("user upgrades from the 1.x Bash bridge | Given retired 1.x entrypoints | When the tree is inspected | Then legacy wrapper, Deno/Supabase relays, and 1.x scripts are absent", async () => {
  for (const rel of [
    "bin/mmmux",
    "bin/lib/i18n.sh",
    "bin/mmmux-self-update",
    "src/herdr.ts",
    "tsconfig.json",
    "relay/deno/server.ts",
    "relay/supabase/functions/mmmux-relay/index.ts",
    ["crates", "herdr-relay", "Cargo.toml"].join("/"),
    ["crates", "herdr-mcp", "Cargo.toml"].join("/"),
  ]) {
    await assert.rejects(
      () => access(join(ROOT, rel), constants.F_OK),
      `${rel} must stay retired`,
    );
  }
});

test("user reads the release tree | Given CI, packaging, and skill assets | When the tree is inspected | Then required v2.0 entrypoints are present", async () => {
  for (const rel of [
    ".github/workflows/ci.yml",
    ".github/workflows/rust-release.yml",
    ".github/workflows/windows-candidate.yml",
    ".github/workflows/pages.yml",
    "scripts/release-gate.sh",
    "scripts/ci-node-gate.sh",
    "scripts/select-ci-tests.mjs",
    "scripts/sign-macos-release.sh",
    "scripts/package-mmmux-macos-app.mjs",
    "scripts/build-site.mjs",
    "assets/mmmux-skill/SKILL.md",
    "assets/mmmux-skill/manifest.json",
    "site/index.html",
  ]) {
    await access(join(ROOT, rel), constants.R_OK);
  }

  const release = await readFile(join(ROOT, ".github/workflows/rust-release.yml"), "utf8");
  assert.match(release, /scripts\/release-gate\.sh full/);
  assert.match(release, /cargo build --locked --release -p mmmux/);
});
