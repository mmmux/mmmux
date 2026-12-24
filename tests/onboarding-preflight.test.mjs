import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (p) => readFileSync(path.join(ROOT, p), "utf8");

const QUICK_START = [
  "docs/i18n/en/quick-start.md",
  "docs/i18n/zh-CN/quick-start.md",
];
const SELF_HOSTING = [
  "docs/i18n/en/self-hosting.md",
  "docs/i18n/zh-CN/self-hosting.md",
];
const TROUBLESHOOTING = [
  "docs/i18n/en/migration-and-troubleshooting.md",
  "docs/i18n/zh-CN/migration-and-troubleshooting.md",
];

test("user follows quick-start local loopback and daemon setup | Given en and zh-CN quick-start docs | When checking build, bundle, and daemon commands | Then both locales document cargo build, macOS app packaging, 0600 IPC socket, and next-step links", () => {
  for (const rel of QUICK_START) {
    const doc = read(rel);
    assert.match(doc, /cargo build --release/);
    assert.match(doc, /package-mmmux-macos-app\.mjs/);
    assert.match(doc, /mm status/);
    assert.match(doc, /mmmuxd serve/);
    assert.match(doc, /mmmuxd\.sock/);
    assert.match(doc, /0600/);
    assert.match(doc, /self-hosting\.md/);
    assert.match(doc, /clients\.md/);
    assert.match(doc, /security-and-privacy\.md/);
  }
});

test("user follows self-hosting setup without R2 or custom domain lock-in | Given en and zh-CN self-hosting docs and wrangler template | When checking Workers Free, R2 optionality, and Custom Domain bounds | Then R2 is optional without payment method and wrangler.user.example.toml keeps r2_buckets commented out", () => {
  for (const rel of SELF_HOSTING) {
    const doc = read(rel);
    assert.match(doc, /Cloudflare Workers Free/);
    assert.match(doc, /wrangler deploy/);
    assert.match(doc, /OAUTH_ISSUER/);
    assert.match(doc, /workers\.dev/);
    assert.match(doc, /mm worker bootstrap --edge-url/);
    assert.match(doc, /Custom Domain/);
    assert.match(doc, /R2/);
    assert.match(doc, /no payment method|无需绑卡/);
    assert.doesNotMatch(doc, /R2 write is required|R2 写权限用于在 Worker 部署前/);
  }
  const template = read("edge/cloudflare/wrangler.user.example.toml");
  assert.doesNotMatch(template, /^\[\[r2_buckets\]\]/m);
  assert.match(template, /# \[\[r2_buckets\]\]/);
  assert.match(template, /R2 is NOT part of the core install/);
});

test("user inspects standalone layout and headless troubleshooting | Given en and zh-CN migration-and-troubleshooting docs | When checking ~/.config/mmmux, mmmuxd.sock, diagnostics, rollback, and fail-closed backend error | Then both locales document the standalone layout, doctor, service status/rollback, and backend_unavailable", () => {
  for (const rel of TROUBLESHOOTING) {
    const doc = read(rel);
    assert.match(doc, /~\/\.config\/mmmux\//);
    assert.match(doc, /mmmuxd\.sock/);
    assert.match(doc, /mm status/);
    assert.match(doc, /mm doctor/);
    assert.match(doc, /mm service status/);
    assert.match(doc, /mm service rollback/);
    assert.match(doc, /backend_unavailable/);
  }
});
