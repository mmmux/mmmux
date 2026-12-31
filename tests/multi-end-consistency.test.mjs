import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(path.join(ROOT, rel), "utf8");

test(
  "user verifies multi-end version, contract, tool count, and pricing truth across cli, tray, extension, and docs | Given brand.toml as the canonical version and product source of truth | When checking shared contract, extension, tray, skill, and release notes | Then all surfaces match with zero version or capability drift",
  () => {
    const brandToml = read("brand.toml");
    const brandVersion = /^version = "([^"]+)"/m.exec(brandToml)?.[1];
    assert.ok(brandVersion, "brand.toml missing version");

    const contract = JSON.parse(read("contracts/mmmux-v2-shared-contract.json"));
    assert.equal(contract.contract_version, brandVersion);
    assert.equal(contract.mcp_core_tools.pro18.length, 23);
    assert.equal(contract.mcp_core_tools.consumer6.length, 8);

    for (const rel of ["README.md", "README.zh-CN.md", "site/index.html", "site/zh-CN/index.html"]) {
      const body = read(rel);
      assert.doesNotMatch(
        body,
        /左边三类入口|左侧三类入口|中间一条链路，右边|Three entry (?:types|tiers) on the left/i,
        `${rel} must not leak diagram-layout meta-prompt phrasing into user-facing copy`,
      );
    }

    const manifest = JSON.parse(read("extension/manifest.json"));
    assert.equal(manifest.version, brandVersion);

    const bg = read("extension/background.js");
    const wake = read("extension/content/wake.js");
    assert.ok(bg.includes(`const H2W_SCRIPT_VERSION = "${brandVersion}";`), "background.js version drift");
    assert.ok(wake.includes(`const H2W_CONTENT_VERSION = "${brandVersion}";`), "wake.js version drift");

    const nsh = JSON.parse(read("desktop/mmmux-tray/nsh.json"));
    assert.equal(nsh.version, brandVersion);

    const skillMd = read("assets/mmmux-skill/SKILL.md");
    assert.ok(skillMd.includes(`version: ${brandVersion}`), "SKILL.md frontmatter version drift");
    assert.ok(skillMd.includes(`(Server \`${brandVersion}\`)`), "SKILL.md server pin version drift");

    const skillManifest = JSON.parse(read("assets/mmmux-skill/manifest.json"));
    assert.equal(skillManifest.version, brandVersion);
    assert.equal(skillManifest.server_version_pin, brandVersion);

    const relNotes = read(`docs/releases/v${brandVersion}.md`);
    assert.ok(relNotes.includes(`# mmmux v${brandVersion}`), "release notes heading mismatch");

    for (const locale of ["en", "zh-CN"]) {
      const sh = read(`docs/i18n/${locale}/self-hosting.md`);
      assert.ok(sh.includes("device_rank = 1"), `${locale}/self-hosting.md missing DIY single-device truth`);
      assert.ok(sh.includes("https://app.mmmux.com/mcp"), `${locale}/self-hosting.md missing managed endpoint`);
    }

    for (const rel of [
      "README.md",
      "README.zh-CN.md",
      "site/index.html",
      "site/zh-CN/index.html",
      "docs/i18n/en/architecture.md",
      "docs/i18n/zh-CN/architecture.md",
      "docs/i18n/en/clients.md",
      "docs/i18n/zh-CN/clients.md",
    ]) {
      assert.equal(read(rel).includes("?profile=pro"), false, `${rel} must not contain ?profile=pro`);
    }
  },
);
