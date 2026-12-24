import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { DOC_ORDER, LOCALES, NAV_GROUPS } from "../scripts/site-i18n.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
let isolatedRoot = null;
let isolatedSiteDist = null;

before(() => {
  isolatedRoot = mkdtempSync(path.join(tmpdir(), "mmmux-site-qual-"));
  cpSync(path.join(ROOT, "site"), path.join(isolatedRoot, "site"), { recursive: true });
  for (const name of ["docs", "assets", "package.json", "crates", "node_modules"]) {
    const src = path.join(ROOT, name);
    if (existsSync(src)) {
      symlinkSync(src, path.join(isolatedRoot, name));
    }
  }
  const scriptsDir = path.join(isolatedRoot, "scripts");
  mkdirSync(scriptsDir, { recursive: true });
  symlinkSync(path.join(ROOT, "scripts", "site-i18n.mjs"), path.join(scriptsDir, "site-i18n.mjs"));
  copyFileSync(path.join(ROOT, "scripts", "build-site.mjs"), path.join(scriptsDir, "build-site.mjs"));

  const build = spawnSync(process.execPath, [path.join(scriptsDir, "build-site.mjs")], {
    cwd: isolatedRoot,
    encoding: "utf8",
  });
  assert.equal(build.status, 0, build.stderr || build.stdout || "isolated build-site.mjs failed");
  isolatedSiteDist = path.join(isolatedRoot, "site-dist");
});

after(() => {
  if (isolatedRoot) {
    rmSync(isolatedRoot, { recursive: true, force: true });
    isolatedRoot = null;
    isolatedSiteDist = null;
  }
});

const read = (rel) => readFile(path.join(ROOT, rel), "utf8");

function stripTomlInlineComment(rawLine) {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < rawLine.length; i += 1) {
    const ch = rawLine[i];
    if (inDouble) {
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inDouble = false;
      }
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === "#") {
      return rawLine.slice(0, i);
    }
  }
  return rawLine;
}

function unquoteTomlScalar(rawValue) {
  const v = rawValue.trim();
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) {
    return v.slice(1, -1).replace(/\\(["\\ntrbf])/g, (_m, c) => {
      if (c === "n") return "\n";
      if (c === "t") return "\t";
      if (c === "r") return "\r";
      return c;
    });
  }
  if (v.length >= 2 && v.startsWith("'") && v.endsWith("'")) {
    return v.slice(1, -1);
  }
  return null;
}

function parseBrandToml(source) {
  const out = {};
  let section = "";
  const lines = String(source || "").split(/\r?\n/);
  for (let i = 0; i < lines.length; i += 1) {
    const line = stripTomlInlineComment(lines[i]).trim();
    if (!line) continue;
    const sec = line.match(/^\[([a-z0-9_.-]+)\]$/i);
    if (sec) {
      section = sec[1];
      out[section] ||= {};
      continue;
    }
    const eqIdx = line.indexOf("=");
    if (eqIdx <= 0) continue;
    const key = line.slice(0, eqIdx).trim();
    let rhs = line.slice(eqIdx + 1).trim();
    if (rhs.startsWith("[")) {
      while (!rhs.endsWith("]") && i + 1 < lines.length) {
        i += 1;
        rhs += ` ${stripTomlInlineComment(lines[i]).trim()}`;
      }
      const items = [...rhs.matchAll(/"([^"\\]*(?:\\.[^"\\]*)*)"|'([^']*)'/g)]
        .map((m) => (m[1] !== undefined ? unquoteTomlScalar(`"${m[1]}"`) : m[2]));
      const bucket = section || "__root__";
      out[bucket] ||= {};
      out[bucket][key] = items;
      continue;
    }
    const scalar = unquoteTomlScalar(rhs);
    if (scalar !== null) {
      const bucket = section || "__root__";
      out[bucket] ||= {};
      out[bucket][key] = scalar;
    }
  }
  return out;
}

// Mirrors `headingSlug` in scripts/build-site.mjs so markdown and built HTML
// anchor verification stay deterministic.
function headingSlug(text) {
  return (
    String(text)
      .toLowerCase()
      .replace(/<[^>]*>/g, "")
      .replace(/[`*_~]/g, "")
      .replace(/[^\p{L}\p{N}\s-]/gu, "")
      .trim()
      .replace(/\s+/g, "-")
      .replace(/-+/g, "-") || "section"
  );
}

function ensureBuiltSite() {
  const probe = path.join(isolatedSiteDist, "docs", "en", "architecture.html");
  assert.ok(existsSync(probe), `missing isolated built site artifact: ${probe}`);
}

function collectHtmlIds(html) {
  const ids = new Set();
  for (const match of html.matchAll(/\bid="([^"]+)"/g)) {
    ids.add(match[1]);
  }
  return ids;
}

function validateHtmlRelativeLinks({ htmlPath, html, distRoot, htmlCache, idCache }) {
  const broken = [];
  let checkedLinks = 0;
  let checkedAnchors = 0;
  const baseDir = path.dirname(htmlPath);

  for (const match of html.matchAll(/<a\b[^>]*\bhref="([^"]+)"/gi)) {
    const rawHref = match[1].replaceAll("&amp;", "&").trim();
    if (!rawHref || /^(?:https?:|mailto:|javascript:|data:)/i.test(rawHref)) continue;

    checkedLinks += 1;
    const hashIdx = rawHref.indexOf("#");
    const rawPathPart = hashIdx >= 0 ? rawHref.slice(0, hashIdx) : rawHref;
    const rawFragment = hashIdx >= 0 ? rawHref.slice(hashIdx + 1) : "";
    const pathPart = rawPathPart.split("?")[0];

    let targetPath;
    if (!pathPart) {
      targetPath = htmlPath;
    } else {
      const candidate = path.resolve(baseDir, pathPart);
      if (candidate !== distRoot && !candidate.startsWith(distRoot + path.sep)) {
        broken.push({ source: htmlPath, href: rawHref, reason: "escapes_site_dist" });
        continue;
      }
      targetPath = rawPathPart.endsWith("/") ? path.join(candidate, "index.html") : candidate;
      if (!existsSync(targetPath) && existsSync(path.join(candidate, "index.html"))) {
        targetPath = path.join(candidate, "index.html");
      }
    }

    if (!existsSync(targetPath)) {
      broken.push({ source: htmlPath, href: rawHref, reason: "missing_target_file" });
      continue;
    }

    if (rawFragment) {
      checkedAnchors += 1;
      const decodedFragment = decodeURIComponent(rawFragment);
      let ids = idCache.get(targetPath);
      if (!ids) {
        let targetHtml = htmlCache.get(targetPath);
        if (targetHtml === undefined) {
          targetHtml = null;
        }
        if (targetHtml === null) {
          broken.push({ source: htmlPath, href: rawHref, reason: "unloaded_target_html" });
          continue;
        }
        ids = collectHtmlIds(targetHtml);
        idCache.set(targetPath, ids);
      }
      if (!ids.has(decodedFragment)) {
        broken.push({
          source: htmlPath,
          href: rawHref,
          reason: `missing_anchor:${decodedFragment}`,
        });
      }
    }
  }

  return { broken, checkedLinks, checkedAnchors };
}

function collectMarkdownHeadingIds(markdown) {
  const seen = new Map();
  const ids = new Set();
  for (const match of markdown.matchAll(/^#{2,3}\s+(.+)$/gm)) {
    const base = headingSlug(match[1]);
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    ids.add(count === 0 ? base : `${base}-${count + 1}`);
  }
  return ids;
}

async function validateMarkdownRelativeLinks({ mdPath, source, mdCache, headingCache }) {
  const broken = [];
  let checkedLinks = 0;
  let checkedAnchors = 0;
  const stripped = source.replace(/```[\s\S]*?```/g, "");
  const baseDir = path.dirname(mdPath);

  for (const match of stripped.matchAll(/\[[^\]]+\]\(([^)\s]+)\)/g)) {
    const rawHref = match[1].trim();
    if (!rawHref || /^(?:https?:|mailto:)/i.test(rawHref)) continue;

    checkedLinks += 1;
    const hashIdx = rawHref.indexOf("#");
    const relPath = hashIdx >= 0 ? rawHref.slice(0, hashIdx) : rawHref;
    const rawFragment = hashIdx >= 0 ? rawHref.slice(hashIdx + 1) : "";
    const targetPath = relPath ? path.resolve(baseDir, relPath) : mdPath;

    if (!existsSync(targetPath)) {
      broken.push({ source: mdPath, href: rawHref, reason: "missing_markdown_target" });
      continue;
    }

    if (rawFragment && targetPath.endsWith(".md")) {
      checkedAnchors += 1;
      const decodedFragment = decodeURIComponent(rawFragment);
      let headings = headingCache.get(targetPath);
      if (!headings) {
        let targetMd = mdCache.get(targetPath);
        if (targetMd === undefined) {
          targetMd = await readFile(targetPath, "utf8");
          mdCache.set(targetPath, targetMd);
        }
        headings = collectMarkdownHeadingIds(targetMd);
        headingCache.set(targetPath, headings);
      }
      if (!headings.has(decodedFragment)) {
        broken.push({
          source: mdPath,
          href: rawHref,
          reason: `missing_markdown_anchor:${decodedFragment}`,
        });
      }
    }
  }

  return { broken, checkedLinks, checkedAnchors };
}

test("user navigates bilingual mmmux docs and all NAV_GROUPS pages without broken links or anchors | Given built site-dist HTML and source markdown across en and zh-CN | When every internal relative link and heading anchor is resolved | Then zero broken targets or anchors exist and invalid links are rejected", async () => {
  ensureBuiltSite();

  assert.ok(DOC_ORDER.includes("architecture"));
  const navSlugs = NAV_GROUPS.flatMap((group) => group.slugs);
  assert.deepEqual([...navSlugs].sort(), [...DOC_ORDER].sort());
  assert.ok(NAV_GROUPS[0].slugs.includes("architecture"));

  const htmlCache = new Map();
  const idCache = new Map();
  const htmlPages = [];

  for (const rel of ["index.html", "zh-CN/index.html"]) {
    const abs = path.join(isolatedSiteDist, rel);
    htmlCache.set(abs, await readFile(abs, "utf8"));
    htmlPages.push(abs);
  }
  for (const locale of LOCALES) {
    const hub = path.join(isolatedSiteDist, "docs", locale, "index.html");
    htmlCache.set(hub, await readFile(hub, "utf8"));
    htmlPages.push(hub);
    for (const slug of navSlugs) {
      const abs = path.join(isolatedSiteDist, "docs", locale, `${slug}.html`);
      htmlCache.set(abs, await readFile(abs, "utf8"));
      htmlPages.push(abs);
    }
  }

  let totalHtmlLinks = 0;
  let totalHtmlAnchors = 0;
  const allHtmlBroken = [];
  for (const htmlPath of htmlPages) {
    const res = validateHtmlRelativeLinks({
      htmlPath,
      html: htmlCache.get(htmlPath),
      distRoot: isolatedSiteDist,
      htmlCache,
      idCache,
    });
    totalHtmlLinks += res.checkedLinks;
    totalHtmlAnchors += res.checkedAnchors;
    allHtmlBroken.push(...res.broken);
  }

  assert.deepEqual(allHtmlBroken, [], `broken HTML links: ${JSON.stringify(allHtmlBroken)}`);
  assert.ok(totalHtmlLinks > 100, `expected >100 built HTML links, checked ${totalHtmlLinks}`);
  assert.ok(totalHtmlAnchors >= 0, `checked ${totalHtmlAnchors}`);

  const mdCache = new Map();
  const headingCache = new Map();
  let totalMdLinks = 0;
  let totalMdAnchors = 0;
  const allMdBroken = [];

  for (const locale of LOCALES) {
    for (const slug of navSlugs) {
      const mdPath = path.join(ROOT, "docs", "i18n", locale, `${slug}.md`);
      const source = await readFile(mdPath, "utf8");
      mdCache.set(mdPath, source);
      const res = await validateMarkdownRelativeLinks({
        mdPath,
        source,
        mdCache,
        headingCache,
      });
      totalMdLinks += res.checkedLinks;
      totalMdAnchors += res.checkedAnchors;
      allMdBroken.push(...res.broken);
    }
  }

  assert.deepEqual(allMdBroken, [], `broken markdown links: ${JSON.stringify(allMdBroken)}`);
  assert.ok(totalMdLinks >= 10, `expected >=10 markdown links, checked ${totalMdLinks}`);
  assert.ok(totalMdAnchors >= 0, `checked ${totalMdAnchors}`);

  // Self-check that our pure link/anchor validator fails closed on broken targets.
  const guidePath = path.join(isolatedSiteDist, "docs", "en", "architecture.html");
  const syntheticBroken = validateHtmlRelativeLinks({
    htmlPath: guidePath,
    html: '<a href="./does-not-exist-v2.html">bad</a><a href="./cli-reference.html#missing-anchor-v2">bad</a>',
    distRoot: isolatedSiteDist,
    htmlCache,
    idCache,
  });
  assert.deepEqual(
    syntheticBroken.broken.map((entry) => entry.reason),
    ["missing_target_file", "missing_anchor:missing-anchor-v2"],
  );
});

test("user reads consistent MM MUX brand identity, CLI, daemon, and endpoint names across brand.toml and bilingual docs | Given brand.toml and bilingual architecture markdown and built HTML | When brand dictionary values and localized taglines are compared | Then both locales match brand.toml with zero drift", async () => {
  ensureBuiltSite();

  const brand = parseBrandToml(await read("brand.toml"));
  assert.equal(brand.brand.slug, "mmmux");
  assert.equal(brand.brand.display_name, "mmmux");
  assert.equal(brand.brand.tagline_title, "MM MUX");
  assert.equal(brand.brand.tagline_en, "Not a terminal. Beyond terminal, beyond multiplexer.");
  assert.equal(brand.brand.github_org, "mmmux");
  assert.equal(brand.brand.public_repo, "mmmux/mmmux");
  assert.equal(brand.binaries.cli_primary, "mm");
  assert.equal(brand.binaries.cli_alias, "mmmux");
  assert.equal(brand.binaries.daemon, "mmmuxd");
  assert.equal(brand.binaries.legacy_shims, undefined);
  assert.equal(brand.identifiers.macos_app_bundle_id, "com.mmmux.app");
  assert.equal(brand.identifiers.service_identifier, "dev.mmmux.mmmuxd");
  assert.equal(brand.identifiers.systemd_unit, "mmmuxd.service");
  assert.equal(brand.identifiers.windows_run_key, "mmmuxd");
  assert.equal(brand.identifiers.keychain_service, "dev.mmmux.mmmuxd");
  assert.equal(brand.identifiers.config_dir_name, "mmmux");
  assert.equal(brand.identifiers.legacy_config_dir_name, undefined);
  assert.equal(brand.identifiers.ipc_socket_name, "mmmuxd.sock");
  assert.equal(brand.identifiers.env_prefix, "MMMUX_");
  assert.equal(brand.identifiers.legacy_env_prefix, undefined);
  assert.equal(brand.endpoints.portal_origin, "https://mmmux.com");
  assert.equal(brand.endpoints.console_origin, "https://app.mmmux.com");
  assert.equal(brand.endpoints.mcp_endpoint, "https://app.mmmux.com/mcp");
  assert.equal(brand.endpoints.oauth_issuer, "https://app.mmmux.com");

  const localizedTaglines = {
    en: brand.brand.tagline_en,
    "zh-CN": "不是终端。超越终端，超越多路复用。",
  };

  for (const locale of LOCALES) {
    const md = await read(`docs/i18n/${locale}/architecture.md`);
    const html = await readFile(path.join(isolatedSiteDist, "docs", locale, "architecture.html"), "utf8");

    assert.ok(md.includes(localizedTaglines[locale]), `${locale} md missing canonical tagline`);
    assert.ok(html.includes(localizedTaglines[locale]), `${locale} html missing canonical tagline`);
    assert.doesNotMatch(md, /mmm\s*\+\s*ux/i, `${locale} guide must not use forbidden mmm + ux etymology`);

    const requiredBrandTokens = [
      brand.brand.tagline_title,
      `\`${brand.binaries.cli_primary}\``,
      `\`${brand.binaries.cli_alias}\``,
      `\`${brand.binaries.daemon}\``,
      `${brand.brand.slug}.app`,
      brand.identifiers.macos_app_bundle_id,
      brand.identifiers.service_identifier,
      brand.identifiers.systemd_unit,
      `~/.config/${brand.identifiers.config_dir_name}/${brand.identifiers.ipc_socket_name}`,
      brand.endpoints.mcp_endpoint,
    ];
    for (const token of requiredBrandTokens) {
      assert.ok(md.includes(token), `${locale}/architecture.md missing brand token ${token}`);
      assert.ok(
        html.includes(token.replaceAll("`", "")),
        `${locale}/architecture.html missing brand token ${token}`,
      );
    }
  }
});

test("user sees consistent wire capability boundaries without public pricing leaks across proto code and bilingual docs | Given crates/mmmux-proto entitlement and authz definitions and bilingual docs | When tool capability contracts and public docs are audited | Then Rust wire protocol remains intact and public docs omit pricing or paywall copy", async () => {
  ensureBuiltSite();

  const entitlementRs = await read("crates/mmmux-proto/src/entitlement.rs");
  const authzRs = await read("crates/mmmux-proto/src/authz.rs");

  for (const tier of ["FreeStarter", "Personal", "Pro"]) {
    assert.match(entitlementRs, new RegExp(`\\b${tier}\\b`), `PlanTier missing ${tier}`);
  }
  const freeBundleMatch = entitlementRs.match(/fn free_starter_capabilities\(\)[\s\S]*?vec!\[([\s\S]*?)\]/);
  assert.ok(freeBundleMatch, "free_starter_capabilities() must exist in entitlement.rs");
  for (const cap of ["Capability::ReadFs", "Capability::ReadGit", "Capability::InspectDevices"]) {
    assert.ok(freeBundleMatch[1].includes(cap), `free_starter_capabilities missing ${cap}`);
  }
  for (const forbiddenCap of ["Capability::WriteFs", "Capability::ExecCmd", "Capability::DispatchAgent"]) {
    assert.equal(freeBundleMatch[1].includes(forbiddenCap), false, `FreeStarter must not grant ${forbiddenCap}`);
  }

  assert.match(authzRs, /UPGRADE_BILLING_URL:\s*&str\s*=\s*"https:\/\/app\.mmmux\.com\/billing\?intent=unlock_write"/);
  assert.match(authzRs, /error_code:\s*"upgrade_required_for_write_and_exec"\.to_owned\(\)/);
  assert.match(authzRs, /retry_same_session_supported:\s*true/);
  assert.match(authzRs, /"list_computers"\s*=>\s*Some\(Capability::InspectDevices\)/);
  assert.match(authzRs, /"browse_files"\s*\|\s*"read_files"\s*=>\s*Some\(Capability::ReadFs\)/);
  assert.match(authzRs, /"write_file"\s*=>\s*Some\(Capability::WriteFs\)/);
  assert.match(authzRs, /"run_command"\s*=>\s*Some\(Capability::ExecCmd\)/);
  assert.match(authzRs, /"dispatch_agent"\s*=>\s*Some\(Capability::DispatchAgent\)/);

  for (const locale of LOCALES) {
    for (const slug of DOC_ORDER) {
      const md = await read(`docs/i18n/${locale}/${slug}.md`);
      const html = await readFile(path.join(isolatedSiteDist, "docs", locale, `${slug}.html`), "utf8");
      assert.doesNotMatch(md, /\$\d+(?:\.\d+)?\/mo|paywall|billing\?intent=/i, `${locale}/${slug}.md must not contain pricing or paywall copy`);
      assert.doesNotMatch(html, /\$\d+(?:\.\d+)?\/mo|paywall|billing\?intent=/i, `${locale}/${slug}.html must not contain pricing or paywall copy`);
    }
  }
});

test("user reads the Golden Paradigm, 5 flagship cloud agents, and 3-tier entry ladder across README, bilingual docs, site HTML, and skill reference | Given updated brand and client docs | When required paradigm and tier markers are checked | Then both locales and built landing HTML present the unified positioning cleanly", async () => {
  ensureBuiltSite();

  const flagshipAgents = ["Gemini Agent", "Claude Duet", "ChatGPT Dots", "Grokbot", "Muse"];
  const targets = [
    await read("README.md"),
    await read("README.zh-CN.md"),
    await read("docs/i18n/en/architecture.md"),
    await read("docs/i18n/zh-CN/architecture.md"),
    await read("docs/i18n/en/clients.md"),
    await read("docs/i18n/zh-CN/clients.md"),
    await read("assets/mmmux-skill/references/upper-clients-and-mcp.md"),
    await readFile(path.join(isolatedSiteDist, "index.html"), "utf8"),
    await readFile(path.join(isolatedSiteDist, "zh-CN/index.html"), "utf8"),
  ];

  for (const content of targets) {
    for (const agent of flagshipAgents) {
      assert.ok(content.includes(agent), `missing flagship cloud agent ${agent}`);
    }
    assert.ok(content.includes("[mmmux wake]") || content.includes("Wake Router"), "missing Wake Router / [mmmux wake] reference");
    assert.ok(content.includes("Tier 1") && content.includes("Tier 2") && content.includes("Tier 3"), "missing 3-tier entry ladder");
    assert.ok(
      /no wrapper[- ]browser|without wrapper[- ]browser|avoiding the wrapper[- ]browser|不走套壳浏览器/i.test(content),
      "missing explicit no-wrapper-browser positioning",
    );
  }
});

test("user reads unified three-layer task event backbone contract across bilingual architecture docs, built HTML, and skill protocol | Given architecture docs and orchestration-protocol.md | When Layer 1-3 contracts and read-only MCP tools are checked | Then both locales and skill reference document cloud_cursor, task_events, task_wait, still_running, status_confidence, and Secret Redactor", async () => {
  ensureBuiltSite();

  const markers = [
    "status_confidence",
    "cloud_cursor",
    "Secret Redactor",
    "task_events",
    "task_wait",
    "still_running",
  ];
  const docs = [
    await read("docs/i18n/en/architecture.md"),
    await read("docs/i18n/zh-CN/architecture.md"),
    await readFile(path.join(isolatedSiteDist, "docs", "en", "architecture.html"), "utf8"),
    await readFile(path.join(isolatedSiteDist, "docs", "zh-CN", "architecture.html"), "utf8"),
    await read("assets/mmmux-skill/references/orchestration-protocol.md"),
  ];
  for (const content of docs) {
    for (const marker of markers) {
      assert.ok(content.includes(marker), `missing three-layer event backbone marker ${marker}`);
    }
  }
});
