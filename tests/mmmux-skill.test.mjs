import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";

const ROOT = new URL("../", import.meta.url);
const read = (rel) => readFileSync(new URL(rel, ROOT), "utf8");

const EXPECTED_SKILL_FILES = [
  "SKILL.md",
  "references/middleware-backends.md",
  "references/orchestration-protocol.md",
  "references/upper-clients-and-mcp.md",
];

test("user loads mmmux orchestration skill | Given assets/mmmux-skill | When size, manifest hashes, and core orchestration rules are checked | Then SKILL.md stays <= 150 lines & < 12 KiB with exact SHA-256 parity", () => {
  const skill = read("assets/mmmux-skill/SKILL.md");
  const lines = skill.split("\n").length;
  const bytes = Buffer.byteLength(skill, "utf8");
  assert.ok(lines <= 150, `SKILL.md must be <= 150 lines (got ${lines})`);
  assert.ok(bytes < 12288, `SKILL.md must be < 12 KiB (got ${bytes})`);

  const brandToml = read("brand.toml");
  const versionMatch = brandToml.match(/^version\s*=\s*"([^"]+)"/m);
  assert.ok(versionMatch, "brand.toml must declare version");

  const manifest = JSON.parse(read("assets/mmmux-skill/manifest.json"));
  assert.equal(manifest.version, versionMatch[1]);
  assert.equal(manifest.version, JSON.parse(read("package.json")).version);
  assert.equal(skill.match(/^version: (.+)$/m)?.[1], manifest.version);
  assert.equal(manifest.server_version_pin, versionMatch[1]);
  assert.equal(manifest.entrypoint, "SKILL.md");

  assert.deepEqual(
    Object.keys(manifest.sha256 || {}).sort(),
    [...EXPECTED_SKILL_FILES].sort(),
    "manifest.sha256 must cover SKILL.md and all 3 reference files",
  );

  for (const relPath of EXPECTED_SKILL_FILES) {
    const actual = createHash("sha256")
      .update(readFileSync(new URL(`assets/mmmux-skill/${relPath}`, ROOT)))
      .digest("hex");
    assert.equal(actual, manifest.sha256[relPath], `SHA-256 mismatch for ${relPath}`);
  }

  for (const token of [
    "Run",
    "Task",
    "Dispatch",
    "Decision Gate",
    "SessionStream",
    "worker_done",
    "Settled",
    "Ended",
    "Destroyed",
    "Harness",
    "Loop",
    "Graph",
    "accepted",
    "blocked",
    "exhausted",
    "HEAD SHA",
    "[mmmux wake]",
    "SemiAutoDraft",
    "AutoSendWhenIdle",
    "final_excerpt",
    "hc",
    "rex",
    "tmux",
    "/supervisor",
  ]) {
    assert.ok(skill.includes(token), `SKILL.md missing required token: ${token}`);
  }

  for (const rel of EXPECTED_SKILL_FILES.map((f) => `assets/mmmux-skill/${f}`).concat("assets/mmmux-skill/manifest.json")) {
    assert.doesNotMatch(read(rel), /\/Users\/|\/home\/|@gmail\.com|@qq\.com/i, `${rel} must not contain local paths or emails`);
  }
});
