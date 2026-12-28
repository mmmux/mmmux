import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(path.join(root, rel), "utf8");

function collectFiles(dir) {
  const out = [];
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectFiles(full));
    else out.push(full);
  }
  return out;
}

test("user sees responsive low-overhead tray, extension, site, and motion budgets | Given built site assets, extension sources, tray UI, and shared contract | When auditing timer intervals, bundle sizes, external CDNs, and motion durations | Then every P1 performance budget holds", () => {
  // 1. No unconstrained <1000ms background spin-polling setInterval in tray/extension
  const uiSources = [
    ...collectFiles(path.join(root, "desktop/mmmux-tray")).filter((f) => /\.(ts|tsx)$/.test(f) && !f.endsWith(".test.tsx")),
    ...collectFiles(path.join(root, "extension")).filter((f) => /\.js$/.test(f) && !f.endsWith(".test.mjs")),
  ];
  for (const file of uiSources) {
    const txt = readFileSync(file, "utf8");
    const matches = txt.matchAll(/setInterval\s*\(([\s\S]*?),\s*(\d+)\s*\)/g);
    for (const m of matches) {
      const body = m[1];
      const ms = Number(m[2]);
      const isBounded = /clearInterval\s*\(/.test(body);
      assert.ok(
        ms >= 1000 || isBounded,
        `${path.relative(root, file)} uses unconstrained sub-1000ms setInterval(${ms})`,
      );
    }
  }

  // 2. Site & extension asset size budgets + zero external Google Fonts / script CDNs
  const extFiles = collectFiles(path.join(root, "extension"));
  const extTotalBytes = extFiles.reduce((acc, f) => acc + statSync(f).size, 0);
  assert.ok(extTotalBytes <= 2.5 * 1024 * 1024, `extension size ${extTotalBytes}B exceeds 2.5 MiB budget`);

  const siteCss = read("site/style.css");
  assert.ok(!siteCss.includes("fonts.googleapis.com"), "site/style.css must not import external Google Fonts");
  const siteSrcFiles = collectFiles(path.join(root, "site"));
  const siteSrcBytes = siteSrcFiles.reduce((acc, f) => acc + statSync(f).size, 0);
  assert.ok(siteSrcBytes <= 2 * 1024 * 1024, `site/ source size ${siteSrcBytes}B exceeds 2 MiB budget`);
  if (existsSync(path.join(root, "site-dist"))) {
    const siteFiles = collectFiles(path.join(root, "site-dist"));
    const siteTotalBytes = siteFiles.reduce((acc, f) => {
      try { return acc + statSync(f).size; } catch { return acc; }
    }, 0);
    assert.ok(siteTotalBytes <= 5 * 1024 * 1024, `site-dist size ${siteTotalBytes}B exceeds 5 MiB budget`);
  }

  // 3. Shared contract motion durations & hold window
  const contract = JSON.parse(read("contracts/mmmux-v2-shared-contract.json"));
  assert.equal(contract.approval_pending_receipt.hold_window_seconds, 20);
  assert.ok(contract.motion_tokens.tokens["approval-enter"].duration_ms <= 250);
  assert.ok(contract.motion_tokens.tokens["queue-shift"].duration_ms <= 250);
  assert.ok(contract.motion_tokens.tokens["status-color"].duration_ms <= 200);
});
