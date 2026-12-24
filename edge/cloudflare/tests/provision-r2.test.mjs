import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  isAlreadyExistsError,
  parseR2Bindings,
  provisionR2Buckets,
} from "../provision-r2.mjs";

const DIR = path.dirname(fileURLToPath(import.meta.url));

test("user parses ARTIFACT_BUCKET bindings from public wrangler configs | Given wrangler.toml and wrangler.user.example.toml | When parseR2Bindings runs | Then bindings match expected defaults", () => {
  const dev = parseR2Bindings(readFileSync(path.join(DIR, "../wrangler.toml"), "utf8"));
  const user = parseR2Bindings(readFileSync(path.join(DIR, "../wrangler.user.example.toml"), "utf8"));
  assert.deepEqual(dev, [{ binding: "ARTIFACT_BUCKET", bucket_name: "mmmux-edge-dev-artifacts" }]);
  assert.deepEqual(user, []);
});

test("user verifies public wrangler.toml uses a neutral workers.dev OAUTH_ISSUER | Given edge/cloudflare/wrangler.toml | When OAUTH_ISSUER is parsed | Then it uses https and a neutral placeholder workers.dev host", () => {
  const dev = readFileSync(path.join(DIR, "../wrangler.toml"), "utf8");
  const devIssuer = dev.match(/^OAUTH_ISSUER\s*=\s*"([^"]+)"$/m)?.[1];
  assert.ok(devIssuer, "wrangler.toml must declare OAUTH_ISSUER");
  const devUrl = new URL(devIssuer);
  assert.equal(devUrl.protocol, "https:");
  assert.equal(devUrl.hostname, "your-worker.workers.dev");
});

test("user sees R2 provisioner treat already-exists as success | Given a synthetic wrangler config with ARTIFACT_BUCKET | When provisionR2Buckets runs with deploy=true | Then create and deploy succeed idempotently", async () => {
  assert.equal(isAlreadyExistsError("A bucket with the name example-artifacts already exists."), true);
  const tmpDir = mkdtempSync(path.join(tmpdir(), "mmmux-r2-test-"));
  try {
    const syntheticToml = path.join(tmpDir, "wrangler.toml");
    writeFileSync(
      syntheticToml,
      'name = "example-worker"\n[[r2_buckets]]\nbinding = "ARTIFACT_BUCKET"\nbucket_name = "example-artifacts"\n',
    );
    const calls = [];
    const result = await provisionR2Buckets({
      configPath: syntheticToml,
      wrangler: "npx --yes wrangler@4",
      deploy: true,
      run: async (bin, args) => {
        calls.push([bin, ...args]);
        if (args.includes("create")) {
          return { code: 1, stdout: "", stderr: "The bucket you are trying to create already exists" };
        }
        return { code: 0, stdout: "deployed", stderr: "" };
      },
    });
    assert.equal(result.ok, true);
    assert.deepEqual(result.existing, ["example-artifacts"]);
    assert.equal(result.deployed, true);
    assert.equal(calls[0].includes("r2"), true);
    assert.equal(calls[0].includes("create"), true);
    assert.equal(calls[1].includes("deploy"), true);
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("user runs R2 provisioner in dry-run mode without invoking Cloudflare | Given edge/cloudflare/wrangler.toml | When dryRun is true | Then zero commands are executed", async () => {
  let called = false;
  const result = await provisionR2Buckets({
    configPath: path.join(DIR, "../wrangler.toml"),
    dryRun: true,
    run: async () => {
      called = true;
      return { code: 1, stdout: "", stderr: "should not run" };
    },
  });
  assert.equal(result.dryRun, true);
  assert.equal(called, false);
  assert.equal(result.buckets[0].bucket_name, "mmmux-edge-dev-artifacts");
});
