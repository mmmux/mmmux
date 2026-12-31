import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";

const ROOT = new URL("../", import.meta.url);
const read = (rel) => readFileSync(new URL(rel, ROOT), "utf8");

const EXPECTED_SKILL_FILES = [
  "SKILL.md",
  "references/bootstrap-and-self-optimization.md",
  "references/delegation-policy-templates.md",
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
    "manifest.sha256 must cover SKILL.md and all reference files",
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

test("user reads self-teaching mmmux skill bootstrap and budget rules | Given SKILL.md and bootstrap-and-self-optimization.md | When onboarding, routing, PAT scoping, and async budget markers are checked | Then both files guide AI orchestration in 10-14 steps without local paths", () => {
  const skill = read("assets/mmmux-skill/SKILL.md");
  const bootstrap = read("assets/mmmux-skill/references/bootstrap-and-self-optimization.md");

  for (const token of [
    "mmmux_skill(action=\"load\")",
    "mmmux_devices",
    "mmmux_inspect",
    "mmmux_fs_read(reads=[...])",
    "direct_enrolled",
    "hc_remote",
    "task_wait",
    "approval_id",
    "upgrade_required",
    "mm mcp --print-config",
    "allowed_devices",
    "allowed_tools",
    "allowed_workspace_prefixes",
    "bootstrap-and-self-optimization.md",
  ]) {
    assert.ok(skill.includes(token), `SKILL.md missing self-teaching token: ${token}`);
  }

  for (const token of [
    "mm status --json",
    "mm computers --json",
    "mm native-host status --json",
    "mm mcp --print-config",
    "https://app.mmmux.com/mcp",
    "allowed_devices",
    "allowed_tools",
    "allowed_workspace_prefixes",
    "direct_enrolled",
    "hc_remote",
    "10–14",
    "task_wait",
    "mmmux_exec_read",
    "[mmmux wake]",
  ]) {
    assert.ok(bootstrap.includes(token), `bootstrap reference missing token: ${token}`);
  }
  assert.doesNotMatch(skill, /\?profile=pro/);
  assert.doesNotMatch(bootstrap, /\?profile=pro/);
});
