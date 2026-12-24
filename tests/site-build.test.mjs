import test from "node:test";
import assert from "node:assert/strict";
import { access, readFile, readdir, rm } from "node:fs/promises";
import { constants } from "node:fs";
import { spawnSync } from "node:child_process";
import { join, basename } from "node:path";
import {
  DEFAULT_LOCALE,
  DOC_ORDER,
  LOCALES,
  LOCALE_NAMES,
  NAV_GROUPS,
  NAV_GROUP_LABELS,
  REDIRECTS,
  UI,
} from "../scripts/site-i18n.mjs";
import { checkLocale, formatReport } from "../scripts/i18n-doc-parity.mjs";

const ROOT = new URL("../", import.meta.url).pathname;
const OUT = join(ROOT, "site-dist");
const ORIGIN = "https://mmmux.com";

test("user verifies every locale source directory ships the maintained doc set | Given docs/i18n/en and docs/i18n/zh-CN | When directories are listed | Then both match DOC_ORDER exactly", async () => {
  const expected = [...DOC_ORDER].sort();
  for (const locale of LOCALES) {
    const entries = await readdir(join(ROOT, "docs", "i18n", locale), { withFileTypes: true });
    const slugs = entries
      .filter((entry) => entry.isFile() && entry.name.endsWith(".md"))
      .map((entry) => entry.name.replace(/\.md$/, ""))
      .sort();
    assert.deepEqual(slugs, expected, `docs/i18n/${locale} must contain exactly ${DOC_ORDER.length} docs`);
  }
});

test("user verifies site locale configuration keeps UI and nav parity | Given scripts/site-i18n.mjs | When locales and UI keys are compared | Then EN and ZH-CN match with zero missing keys", () => {
  assert.deepEqual(LOCALES, ["en", "zh-CN"]);
  assert.equal(DEFAULT_LOCALE, "en");
  assert.deepEqual(Object.keys(LOCALE_NAMES).sort(), [...LOCALES].sort());

  const enKeys = Object.keys(UI[DEFAULT_LOCALE]).sort();
  for (const locale of LOCALES) {
    assert.deepEqual(Object.keys(UI[locale]).sort(), enKeys);
    assert.equal(UI[locale].htmlLang, locale);
    assert.equal(NAV_GROUP_LABELS[locale].length, NAV_GROUPS.length);
  }
});

test("user resolves all relative markdown links in every locale | Given docs/i18n/en and docs/i18n/zh-CN | When links are checked | Then every target file exists", async () => {
  for (const locale of LOCALES) {
    const dir = join(ROOT, "docs", "i18n", locale);
    for (const slug of DOC_ORDER) {
      const source = await readFile(join(dir, `${slug}.md`), "utf8");
      for (const match of source.matchAll(/\]\(([^)\s]+\.md)(?:#[^)]*)?\)/g)) {
        const target = match[1];
        if (target.startsWith("../")) {
          await access(join(dir, target), constants.R_OK);
          continue;
        }
        const targetSlug = basename(target, ".md");
        assert.ok(DOC_ORDER.includes(targetSlug), `${locale}/${slug} links unknown doc ${target}`);
        await access(join(dir, `${targetSlug}.md`), constants.R_OK);
      }
    }
  }
});

test("user reads Simplified Chinese docs without technical drift | Given en and zh-CN markdown | When i18n-doc-parity runs | Then headings, fences, commands, and links match", async () => {
  const report = await checkLocale({ root: ROOT, locale: "zh-CN" });
  assert.equal(formatReport("zh-CN", report), "");
});

test("user builds bilingual mmmux documentation site | Given site/ and docs/i18n | When build-site.mjs runs | Then all pages, redirects, search index, and release.json are emitted cleanly", async () => {
  await rm(OUT, { recursive: true, force: true });
  const result = spawnSync(process.execPath, [join(ROOT, "scripts/build-site.mjs")], {
    cwd: ROOT,
    env: { ...process.env, MMMUX_SITE_ORIGIN: ORIGIN },
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr || result.stdout);

  const parsed = JSON.parse(result.stdout.trim());
  assert.equal(parsed.ok, true);
  assert.equal(parsed.docs, DOC_ORDER.length);

  for (const locale of LOCALES) {
    const hub = await readFile(join(OUT, "docs", locale, "index.html"), "utf8");
    assert.match(hub, new RegExp(`<link rel="canonical" href="${ORIGIN}/docs/${locale}/">`));
    for (const slug of DOC_ORDER) {
      await access(join(OUT, "docs", locale, `${slug}.html`), constants.R_OK);
    }
    for (const redirectSlug of Object.keys(REDIRECTS)) {
      await access(join(OUT, "docs", locale, `${redirectSlug}.html`), constants.R_OK);
    }
  }

  const releaseJson = JSON.parse(await readFile(join(OUT, "release.json"), "utf8"));
  assert.equal(releaseJson.docs, "./docs/");
  assert.ok(releaseJson.version);
});
