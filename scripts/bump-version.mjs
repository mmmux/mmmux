#!/usr/bin/env node
/**
 * Atomically bump mmmux version across all canonical manifests & lockfiles.
 * Supports SemVer 2.0 and CalVer `YY.MDD.BUILD` (e.g. `26.1228.1`) with
 * zero leading zeros and Chrome MV3 16-bit integer bounds (`<= 65535`).
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const bumpExtension = args.includes("--extension");
const versionArg = args.find((a) => !a.startsWith("-"));

if (!versionArg) {
  console.error("usage: node scripts/bump-version.mjs <X.Y.Z> [--extension]");
  process.exit(1);
}

const m = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?$/.exec(versionArg);
if (!m) {
  console.error(`invalid SemVer/CalVer version: ${versionArg}`);
  process.exit(1);
}
for (const [label, raw] of [["major", m[1]], ["minor", m[2]], ["patch", m[3]]]) {
  const n = Number(raw);
  if (!Number.isInteger(n) || n < 0 || n > 65535) {
    console.error(`${label} component '${raw}' exceeds Chrome MV3 / Apple 16-bit bound (0..65535)`);
    process.exit(1);
  }
}

function replaceOrThrow(relPath, replacer) {
  const abs = path.join(root, relPath);
  const before = readFileSync(abs, "utf8");
  const after = replacer(before);
  if (after === before) {
    throw new Error(`no version field updated in ${relPath}`);
  }
  writeFileSync(abs, after, "utf8");
}

replaceOrThrow("brand.toml", (s) => s.replace(/^version = "[^"]+"$/m, `version = "${versionArg}"`));

replaceOrThrow("package.json", (s) => {
  const j = JSON.parse(s);
  j.version = versionArg;
  return JSON.stringify(j, null, 2) + "\n";
});

replaceOrThrow("edge/cloudflare/src/version.ts", (s) =>
  s.replace(/export const MCP_SERVER_VERSION = "[^"]+";/, `export const MCP_SERVER_VERSION = "${versionArg}";`),
);

replaceOrThrow("contracts/mmmux-v2-shared-contract.json", (s) => {
  const j = JSON.parse(s);
  j.contract_version = versionArg;
  return JSON.stringify(j, null, 2) + "\n";
});

for (const crate of ["mmmux", "mmmux-core", "mmmux-proto", "mmmux-relay"]) {
  replaceOrThrow(`crates/${crate}/Cargo.toml`, (s) =>
    s.replace(/^version = "[^"]+"$/m, `version = "${versionArg}"`),
  );
}

replaceOrThrow("Cargo.lock", (s) => {
  let out = s;
  for (const pkg of ["mmmux", "mmmux-core", "mmmux-proto", "mmmux-relay"]) {
    out = out.replace(new RegExp(`(name = "${pkg}"\\nversion = )"[^"]+"`, "g"), `$1"${versionArg}"`);
  }
  return out;
});

replaceOrThrow("desktop/mmmux-tray/nsh.json", (s) => {
  const j = JSON.parse(s);
  j.version = versionArg;
  return JSON.stringify(j, null, 2) + "\n";
});

const skillMdPath = path.join(root, "assets/mmmux-skill/SKILL.md");
const skillBefore = readFileSync(skillMdPath, "utf8");
const skillAfter = skillBefore
  .replace(/^version: .+$/m, `version: ${versionArg}`)
  .replace(/^# mmmux Orchestration Skill \(`[^`]+`\)$/m, `# mmmux Orchestration Skill (\`${versionArg}\`)`)
  .replace(/\(Server `[^`]+`\)/g, `(Server \`${versionArg}\`)`);
writeFileSync(skillMdPath, skillAfter, "utf8");

replaceOrThrow("assets/mmmux-skill/manifest.json", (s) => {
  const j = JSON.parse(s);
  j.version = versionArg;
  j.server_version_pin = versionArg;
  j.sha256["SKILL.md"] = createHash("sha256").update(skillAfter).digest("hex");
  return JSON.stringify(j, null, 2) + "\n";
});

if (bumpExtension || existsSync(path.join(root, "extension/manifest.json"))) {
  replaceOrThrow("extension/manifest.json", (s) => {
    const j = JSON.parse(s);
    j.version = versionArg;
    return JSON.stringify(j, null, 2) + "\n";
  });
  replaceOrThrow("extension/background.js", (s) =>
    s.replace(/const H2W_SCRIPT_VERSION = "[^"]+";/, `const H2W_SCRIPT_VERSION = "${versionArg}";`),
  );
  replaceOrThrow("extension/content/wake.js", (s) =>
    s.replace(/const H2W_CONTENT_VERSION = "[^"]+";/, `const H2W_CONTENT_VERSION = "${versionArg}";`),
  );
}

console.log(JSON.stringify({ ok: true, version: versionArg, extension: bumpExtension }));
