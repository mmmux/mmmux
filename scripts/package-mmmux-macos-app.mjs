#!/usr/bin/env node

import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SEMVER_RE =
  /^((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const BUILD_RE = /^(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,2}$/;
const MAX_VERSION_SEGMENT = 65535;
const SAFE_BIN_NAME_RE = /^[A-Za-z0-9._-]+$/;
const SAFE_BUNDLE_ID_RE = /^[A-Za-z0-9.-]+$/;

function fail(message) {
  console.error(`package-mmmux-macos-app: ERROR: ${message}`);
  process.exit(1);
}

function escapeXml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

function stripTomlComment(rawLine) {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < rawLine.length; i += 1) {
    const ch = rawLine[i];
    if (inDouble) {
      if (escaped) escaped = false;
      else if (ch === "\\") escaped = true;
      else if (ch === '"') inDouble = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      continue;
    }
    if (ch === '"') inDouble = true;
    else if (ch === "'") inSingle = true;
    else if (ch === "#") return rawLine.slice(0, i);
  }
  return rawLine;
}

function unquoteTomlString(rawVal) {
  const s = rawVal.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    let out = "";
    for (let i = 1; i < s.length - 1; i += 1) {
      const ch = s[i];
      if (ch === "\\") {
        const next = s[i + 1];
        if (next === undefined) throw new Error(`unterminated escape in TOML string: ${s}`);
        if (next === '"' || next === "\\") out += next;
        else if (next === "n") out += "\n";
        else if (next === "r") out += "\r";
        else if (next === "t") out += "\t";
        else throw new Error(`unsupported escape '\\${next}' in TOML string: ${s}`);
        i += 1;
      } else {
        out += ch;
      }
    }
    return out;
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1);
  }
  return null;
}

function parseTomlStringArray(rawVal, key) {
  const inner = rawVal.slice(1, -1).trim();
  if (!inner) return [];
  const items = [];
  let i = 0;
  while (i < inner.length) {
    while (i < inner.length && /[\s,]/.test(inner[i])) i += 1;
    if (i >= inner.length) break;
    const quote = inner[i];
    if (quote !== '"' && quote !== "'") {
      throw new Error(`invalid non-string item in TOML array '${key}': ${rawVal}`);
    }
    let end = i + 1;
    let escaped = false;
    while (end < inner.length) {
      const ch = inner[end];
      if (quote === '"' && escaped) {
        escaped = false;
      } else if (quote === '"' && ch === "\\") {
        escaped = true;
      } else if (ch === quote) {
        break;
      }
      end += 1;
    }
    if (end >= inner.length || inner[end] !== quote) {
      throw new Error(`unterminated string in TOML array '${key}': ${rawVal}`);
    }
    const parsed = unquoteTomlString(inner.slice(i, end + 1));
    if (parsed === null) {
      throw new Error(`failed to decode item in TOML array '${key}': ${rawVal}`);
    }
    items.push(parsed);
    i = end + 1;
    while (i < inner.length && /\s/.test(inner[i])) i += 1;
    if (i < inner.length) {
      if (inner[i] !== ",") {
        throw new Error(`expected ',' between items in TOML array '${key}': ${rawVal}`);
      }
      i += 1;
    }
  }
  return items;
}

function parseBrandToml(tomlText) {
  const result = {};
  let section = "root";
  const rawLines = tomlText.split(/\r?\n/);
  for (let idx = 0; idx < rawLines.length; idx += 1) {
    const line = stripTomlComment(rawLines[idx]).trim();
    if (!line) continue;
    const secMatch = line.match(/^\[([A-Za-z0-9_.-]+)\]$/);
    if (secMatch) {
      section = secMatch[1];
      if (!result[section]) result[section] = {};
      continue;
    }
    const kvMatch = line.match(/^([A-Za-z0-9_.-]+)\s*=\s*(.+)$/);
    if (!kvMatch) continue;
    const key = kvMatch[1];
    let rawVal = kvMatch[2].trim();
    if (!result[section]) result[section] = {};
    if (rawVal.startsWith("[") && !rawVal.endsWith("]")) {
      const chunks = [rawVal];
      while (idx + 1 < rawLines.length) {
        idx += 1;
        const nextClean = stripTomlComment(rawLines[idx]).trim();
        if (!nextClean) continue;
        chunks.push(nextClean);
        if (nextClean.endsWith("]")) break;
      }
      rawVal = chunks.join(" ").trim();
    }
    if (rawVal.startsWith("[") && rawVal.endsWith("]")) {
      result[section][key] = parseTomlStringArray(rawVal, key);
    } else {
      const unquoted = unquoteTomlString(rawVal);
      result[section][key] = unquoted !== null ? unquoted : rawVal;
    }
  }
  return result;
}

function requireNonEmptyString(obj, key, sourceLabel) {
  const val = obj?.[key];
  if (typeof val !== "string" || val.trim().length === 0) {
    throw new Error(`missing required string '${key}' in ${sourceLabel}`);
  }
  return val.trim();
}

function assertSafeSingleSegment(name, label) {
  if (
    typeof name !== "string" ||
    !name ||
    name === "." ||
    name === ".." ||
    name.includes("/") ||
    name.includes("\\") ||
    !SAFE_BIN_NAME_RE.test(name)
  ) {
    throw new Error(`invalid ${label}: ${JSON.stringify(name)}`);
  }
}

function assertBoundedNumericSegments(dotSegments, label) {
  for (const seg of dotSegments.split(".")) {
    const n = Number(seg);
    if (!Number.isSafeInteger(n) || n < 0 || n > MAX_VERSION_SEGMENT) {
      throw new Error(
        `invalid ${label} segment '${seg}': each numeric segment must be 0..${MAX_VERSION_SEGMENT}`,
      );
    }
  }
}

function parseSemver(version) {
  if (typeof version !== "string") {
    throw new Error(`invalid --version ${JSON.stringify(version)}: expected string`);
  }
  const m = version.match(SEMVER_RE);
  if (!m) {
    throw new Error(
      `invalid --version ${JSON.stringify(version)}: must match strict X.Y.Z[-pre][+build] SemVer without leading zeros`,
    );
  }
  assertBoundedNumericSegments(m[1], "--version");
  return {
    fullVersion: version,
    shortVersion: m[1],
  };
}

function assertSafeBuild(build) {
  if (typeof build !== "string" || !BUILD_RE.test(build)) {
    throw new Error(
      `invalid --build ${JSON.stringify(build)}: must be 1..3 dot-separated numeric segments without leading zeros`,
    );
  }
  assertBoundedNumericSegments(build, "--build");
}

function parseArgs(argv) {
  const opts = {
    binary: null,
    outDir: null,
    version: null,
    build: null,
    adhocSign: false,
    withTray: false,
    repoRoot: path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."),
    json: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    switch (arg) {
      case "--binary":
        opts.binary = argv[++i] ?? null;
        break;
      case "--out-dir":
        opts.outDir = argv[++i] ?? null;
        break;
      case "--version":
        opts.version = argv[++i] ?? null;
        break;
      case "--build":
        opts.build = argv[++i] ?? null;
        break;
      case "--repo-root":
        opts.repoRoot = path.resolve(argv[++i] ?? "");
        break;
      case "--adhoc-sign":
        opts.adhocSign = true;
        break;
      case "--with-tray":
        opts.withTray = true;
        break;
      case "--json":
        opts.json = true;
        break;
      case "-h":
      case "--help":
        console.log(
          "Usage: package-mmmux-macos-app.mjs --binary <path> --out-dir <dir> [--version <ver>] [--build <num>] [--adhoc-sign] [--with-tray] [--repo-root <dir>] [--json]",
        );
        process.exit(0);
      default:
        throw new Error(`unknown argument: ${arg}`);
    }
  }
  if (!opts.binary) throw new Error("--binary is required");
  if (!opts.outDir) throw new Error("--out-dir is required");
  return opts;
}

function buildInfoPlistXml({
  bundleId,
  executable,
  bundleName,
  displayName,
  shortVersion,
  build,
}) {
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
\t<key>CFBundleDevelopmentRegion</key>
\t<string>en</string>
\t<key>CFBundleDisplayName</key>
\t<string>${escapeXml(displayName)}</string>
\t<key>CFBundleExecutable</key>
\t<string>${escapeXml(executable)}</string>
\t<key>CFBundleIdentifier</key>
\t<string>${escapeXml(bundleId)}</string>
\t<key>CFBundleInfoDictionaryVersion</key>
\t<string>6.0</string>
\t<key>CFBundleName</key>
\t<string>${escapeXml(bundleName)}</string>
\t<key>CFBundlePackageType</key>
\t<string>APPL</string>
\t<key>CFBundleShortVersionString</key>
\t<string>${escapeXml(shortVersion)}</string>
\t<key>CFBundleSignature</key>
\t<string>????</string>
\t<key>CFBundleVersion</key>
\t<string>${escapeXml(build)}</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>13.0</string>
\t<key>LSUIElement</key>
\t<true/>
\t<key>NSHighResolutionCapable</key>
\t<true/>
</dict>
</plist>
`;
}

function ensureSafeOutDir(outDirRaw) {
  const outDir = path.resolve(outDirRaw);
  if (fs.existsSync(outDir)) {
    const st = fs.lstatSync(outDir);
    if (st.isSymbolicLink() || !st.isDirectory()) {
      throw new Error(`--out-dir must be a real non-symlink directory: ${outDir}`);
    }
  } else {
    fs.mkdirSync(outDir, { recursive: true });
  }
  return fs.realpathSync(outDir);
}

function assertOwnedExistingBundle(finalAppDir, { bundleId, cliAlias }) {
  const st = fs.lstatSync(finalAppDir);
  if (st.isSymbolicLink() || !st.isDirectory()) {
    throw new Error(`existing bundle path must be a real non-symlink directory: ${finalAppDir}`);
  }
  const contentsDir = path.join(finalAppDir, "Contents");
  const plistPath = path.join(contentsDir, "Info.plist");
  if (!fs.existsSync(plistPath) || fs.lstatSync(plistPath).isSymbolicLink() || !fs.statSync(plistPath).isFile()) {
    throw new Error(`refusing to replace unmanaged bundle missing Contents/Info.plist: ${finalAppDir}`);
  }
  const plistText = fs.readFileSync(plistPath, "utf8");
  const idMatch = plistText.match(/<key>CFBundleIdentifier<\/key>\s*<string>([^<]*)<\/string>/);
  const execMatch = plistText.match(/<key>CFBundleExecutable<\/key>\s*<string>([^<]*)<\/string>/);
  const trayExecutable = "mmmux-tray";
  if (!idMatch || idMatch[1] !== bundleId || !execMatch || ![cliAlias, trayExecutable].includes(execMatch[1])) {
    throw new Error(
      `refusing to replace foreign bundle at ${finalAppDir}: expected CFBundleIdentifier=${bundleId}, CFBundleExecutable=${cliAlias}`,
    );
  }
  const metaCandidates = [
    path.join(contentsDir, "Resources", "bundle-metadata.json"),
    path.join(contentsDir, "Resources", "tray", "bundle-metadata.json"),
  ];
  let metaVerified = false;
  for (const metaPath of metaCandidates) {
    if (!fs.existsSync(metaPath)) continue;
    if (fs.lstatSync(metaPath).isSymbolicLink() || !fs.statSync(metaPath).isFile()) {
      throw new Error(`refusing to replace bundle with symlinked metadata: ${metaPath}`);
    }
    const meta = JSON.parse(fs.readFileSync(metaPath, "utf8"));
    const metaBundleId = meta?.bundleId ?? meta?.bundle_id;
    if (metaBundleId === bundleId && meta?.entrypoint === cliAlias
      && (execMatch[1] === cliAlias || meta?.tray_entrypoint === trayExecutable)) {
      metaVerified = true;
      break;
    }
  }
  if (!metaVerified) {
    throw new Error(
      `refusing to replace bundle without matching bundle-metadata.json ownership marker: ${finalAppDir}`,
    );
  }
  const entryPath = path.join(contentsDir, "MacOS", cliAlias);
  if (!fs.existsSync(entryPath) || fs.lstatSync(entryPath).isSymbolicLink() || !fs.statSync(entryPath).isFile()) {
    throw new Error(`refusing to replace bundle missing managed entrypoint Contents/MacOS/${cliAlias}: ${finalAppDir}`);
  }
  return { dev: st.dev, ino: st.ino };
}

function stageNativeTray({ repoRoot, stageRoot, macosDir, resourcesDir, bundleId, version, build, binarySrc }) {
  if (process.platform !== "darwin") throw new Error("--with-tray requires a macOS native build host");
  const output = path.join(stageRoot, "native-tray");
  const source = path.join(repoRoot, "desktop", "mmmux-tray");
  const name = "mmmux Native Tray";
  execFileSync("nsh", ["package", source, "--target", "macos", "--out", output, "--name", name,
    "--id", bundleId, "--app-version", version, "--build", build], { cwd: source, stdio: "pipe" });
  const nativeContents = path.join(output, name + ".app", "Contents");
  const runner = execFileSync("/usr/bin/plutil", ["-extract", "CFBundleExecutable", "raw", "-o", "-", path.join(nativeContents, "Info.plist")], { encoding: "utf8" }).trim();
  if (!runner || runner !== path.basename(runner)) throw new Error("invalid native tray executable name");
  const executable = "mmmux-tray";
  fs.copyFileSync(path.join(nativeContents, "MacOS", runner), path.join(macosDir, executable));
  fs.chmodSync(path.join(macosDir, executable), 0o755);
  const runtimeResources = path.join(resourcesDir, "nsh");
  fs.cpSync(path.join(nativeContents, "Resources", "nsh"), runtimeResources, { recursive: true });
  const bridge = path.join(runtimeResources, "assets", "@app", "mmmux-bridge");
  fs.mkdirSync(path.dirname(bridge), { recursive: true });
  fs.copyFileSync(binarySrc, bridge);
  fs.chmodSync(bridge, 0o755);
  execFileSync("/usr/bin/codesign", ["--force", "--sign", "-", bridge], { stdio: "pipe" });
  return executable;
}

function pathExistsLstat(p) {
  try {
    fs.lstatSync(p);
    return true;
  } catch {
    return false;
  }
}

function validateExecutableBinary(binaryPath) {
  const lst = fs.lstatSync(binaryPath);
  if (lst.isSymbolicLink() || !lst.isFile()) {
    throw new Error(`--binary must be a real regular file (not symlink): ${binaryPath}`);
  }
  const st = fs.statSync(binaryPath);
  if (st.size < 4) {
    throw new Error(`--binary is too small (${st.size} bytes): ${binaryPath}`);
  }
  if (process.platform !== "win32" && (st.mode & 0o111) === 0) {
    throw new Error(`--binary is not executable: ${binaryPath}`);
  }
  const bytes = fs.readFileSync(binaryPath);
  const magic = bytes.readUInt32BE(0);
  const isMachO =
    magic === 0xfeedface ||
    magic === 0xcefaedfe ||
    magic === 0xfeedfacf ||
    magic === 0xcffaedfe ||
    magic === 0xcafebabe ||
    magic === 0xbebafeca;
  const isShebang = bytes[0] === 0x23 && bytes[1] === 0x21;
  if (process.platform === "darwin" ? !isMachO : !isMachO && !isShebang) {
    throw new Error(
      `--binary has invalid executable header (expected Mach-O${process.platform === "darwin" ? "" : " or #!"}): ${binaryPath}`,
    );
  }
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function recoverInterruptedPublishJournal(
  journalPath,
  finalAppDir,
  { realOutDir, bundleId, cliAlias },
) {
  if (!pathExistsLstat(journalPath)) {
    return;
  }
  const jst = fs.lstatSync(journalPath);
  if (jst.isSymbolicLink() || !jst.isFile()) {
    throw new Error(`refusing non-regular publish journal: ${journalPath}`);
  }
  const journal = JSON.parse(fs.readFileSync(journalPath, "utf8"));
  if (journal?.state === "swapped_backup") {
    if (journal.finalAppDir !== finalAppDir) {
      throw new Error(
        `refusing publish journal recovery: finalAppDir mismatch (${journal.finalAppDir} !== ${finalAppDir})`,
      );
    }
    if (typeof journal.backupAppDir !== "string" || !journal.backupAppDir) {
      throw new Error("refusing publish journal recovery: missing backupAppDir");
    }
    const backupDir = journal.backupAppDir;
    const backupBase = path.basename(backupDir);
    if (
      path.dirname(backupDir) !== realOutDir
      || !backupBase.startsWith(".mmmux-app-backup-")
      || backupBase.includes("..")
      || backupBase !== path.normalize(backupBase)
    ) {
      throw new Error(`refusing publish journal recovery outside outDir: ${backupDir}`);
    }
    if (!pathExistsLstat(finalAppDir) && pathExistsLstat(backupDir)) {
      const lst = fs.lstatSync(backupDir);
      if (lst.isSymbolicLink() || !lst.isDirectory()) {
        throw new Error(`refusing publish journal recovery from symlink/non-dir: ${backupDir}`);
      }
      assertOwnedExistingBundle(backupDir, { bundleId, cliAlias });
      fs.renameSync(backupDir, finalAppDir);
    }
  }
  fs.rmSync(journalPath, { force: true });
}

export function runPackage(argv, hooks = {}) {
  const opts = parseArgs(argv);

  const binarySrc = path.resolve(opts.binary);
  if (!fs.existsSync(binarySrc) || !fs.statSync(binarySrc).isFile()) {
    throw new Error(`--binary does not exist or is not a regular file: ${binarySrc}`);
  }
  const binarySha256 = validateExecutableBinary(binarySrc);

  const brandPath = path.join(opts.repoRoot, "brand.toml");
  if (!fs.existsSync(brandPath)) {
    throw new Error(`brand.toml not found at ${brandPath}`);
  }
  const brand = parseBrandToml(fs.readFileSync(brandPath, "utf8"));
  const slug = requireNonEmptyString(brand.brand, "slug", "brand.toml [brand]");
  const displayName = requireNonEmptyString(brand.brand, "display_name", "brand.toml [brand]");
  const taglineTitle = requireNonEmptyString(brand.brand, "tagline_title", "brand.toml [brand]");
  const bundleId = requireNonEmptyString(
    brand.identifiers,
    "macos_app_bundle_id",
    "brand.toml [identifiers]",
  );
  const cliPrimary = requireNonEmptyString(brand.binaries, "cli_primary", "brand.toml [binaries]");
  const cliAlias = requireNonEmptyString(brand.binaries, "cli_alias", "brand.toml [binaries]");
  const daemonName = requireNonEmptyString(brand.binaries, "daemon", "brand.toml [binaries]");
  assertSafeSingleSegment(slug, "brand.slug");
  assertSafeSingleSegment(displayName, "brand.display_name");
  if (!SAFE_BUNDLE_ID_RE.test(bundleId)) {
    throw new Error(`invalid macos_app_bundle_id: ${bundleId}`);
  }
  const allEntrypoints = [cliAlias, cliPrimary, daemonName];
  const seenLower = new Set();
  for (const ep of allEntrypoints) {
    assertSafeSingleSegment(ep, "entrypoint");
    const lower = ep.toLowerCase();
    if (seenLower.has(lower)) {
      throw new Error(`entrypoint collision (case-insensitive) for '${ep}'`);
    }
    seenLower.add(lower);
  }

  const nshJsonPath = path.join(opts.repoRoot, "desktop", "mmmux-tray", "nsh.json");
  if (!fs.existsSync(nshJsonPath)) {
    throw new Error(`desktop/mmmux-tray/nsh.json not found at ${nshJsonPath}`);
  }
  let nshMeta;
  try {
    nshMeta = JSON.parse(fs.readFileSync(nshJsonPath, "utf8"));
  } catch (err) {
    throw new Error(`failed to parse desktop/mmmux-tray/nsh.json: ${err.message}`);
  }
  if (nshMeta.id !== bundleId || nshMeta.name !== displayName) {
    throw new Error(
      `nsh.json identity mismatch: expected id=${bundleId}, name=${displayName}; got id=${nshMeta.id}, name=${nshMeta.name}`,
    );
  }

  const rawVersion = opts.version ?? requireNonEmptyString(nshMeta, "version", "nsh.json");
  const versionInfo = parseSemver(rawVersion);
  const build = opts.build ?? String(nshMeta.build ?? "");
  assertSafeBuild(build);

  if (opts.adhocSign && process.platform !== "darwin") {
    throw new Error("--adhoc-sign requires macOS (darwin)");
  }

  const realOutDir = ensureSafeOutDir(opts.outDir);

  const bundleDirName = `${slug}.app`;
  const finalAppDir = path.join(realOutDir, bundleDirName);
  if (path.dirname(finalAppDir) !== realOutDir || path.basename(finalAppDir) !== bundleDirName) {
    throw new Error(`unsafe bundle output path: ${finalAppDir}`);
  }

  const publishLockDir = path.join(realOutDir, ".mmmux-app-publish.lock");
  const publishJournalPath = path.join(realOutDir, `.${slug}.app.publish-journal.json`);
  let acquiredLock = false;
  try {
    fs.mkdirSync(publishLockDir);
    acquiredLock = true;
  } catch (lockErr) {
    if (lockErr?.code === "EEXIST") {
      throw new Error(`concurrent publish lock active at ${publishLockDir}; refusing unsafe replace`);
    }
    throw lockErr;
  }

  let stageRoot = null;
  let backupAppDir = null;
  let plutilOk = false;
  let codesignVerified = false;
  let swappedBackup = false;
  let publishedNewBundle = false;
  let mainError = null;
  const symlinkNames = [cliPrimary, daemonName];

  try {
    if (typeof hooks.onBeforeOwnerWrite === "function") {
      hooks.onBeforeOwnerWrite({ publishLockDir, finalAppDir });
    }
    fs.writeFileSync(
      path.join(publishLockDir, "owner.json"),
      JSON.stringify({ pid: process.pid, startedAt: new Date().toISOString(), target: finalAppDir }),
      "utf8",
    );
    recoverInterruptedPublishJournal(publishJournalPath, finalAppDir, {
      realOutDir,
      bundleId,
      cliAlias,
    });

    const nonce = crypto.randomBytes(8).toString("hex");
    stageRoot = path.join(realOutDir, `.mmmux-app-stage-${nonce}`);
    backupAppDir = path.join(realOutDir, `.mmmux-app-backup-${nonce}`);
    const stagedAppDir = path.join(stageRoot, bundleDirName);
    const contentsDir = path.join(stagedAppDir, "Contents");
    const macosDir = path.join(contentsDir, "MacOS");
    const helpersDir = path.join(contentsDir, "Helpers");
    const resourcesDir = path.join(contentsDir, "Resources");
    const resourcesTrayDir = path.join(resourcesDir, "tray");
    const plistPath = path.join(contentsDir, "Info.plist");
    const pkgInfoPath = path.join(contentsDir, "PkgInfo");
    const stagedBinPath = path.join(macosDir, cliAlias);

    const initialTargetExisted = pathExistsLstat(finalAppDir);
    const initialOwnedIdentity = initialTargetExisted
      ? assertOwnedExistingBundle(finalAppDir, { bundleId, cliAlias })
      : null;

    fs.mkdirSync(macosDir, { recursive: true });
    fs.mkdirSync(helpersDir, { recursive: true });
    fs.mkdirSync(resourcesTrayDir, { recursive: true });

    // Copy binary into staging BEFORE touching any pre-existing finalAppDir.
    fs.copyFileSync(binarySrc, stagedBinPath);
    fs.chmodSync(stagedBinPath, 0o755);

    for (const linkName of symlinkNames) {
      fs.symlinkSync(cliAlias, path.join(macosDir, linkName));
    }

    const stagedNshMeta = {
      ...nshMeta,
      version: versionInfo.fullVersion,
      build,
    };
    fs.writeFileSync(
      path.join(resourcesTrayDir, "nsh.json"),
      `${JSON.stringify(stagedNshMeta, null, 2)}\n`,
      "utf8",
    );

    const trayEntrypoint = opts.withTray ? stageNativeTray({ repoRoot: opts.repoRoot, stageRoot, macosDir,
      resourcesDir, bundleId, version: versionInfo.shortVersion, build, binarySrc }) : null;
    const bundleMetadata = {
      managedBy: "mmmux-macos-app-packager",
      bundleId,
      bundle_id: bundleId,
      slug,
      display_name: displayName,
      cf_bundle_display_name: taglineTitle,
      shortVersion: versionInfo.shortVersion,
      fullVersion: versionInfo.fullVersion,
      build,
      entrypoint: cliAlias,
      ...(trayEntrypoint ? { tray_entrypoint: trayEntrypoint } : {}),
      binarySha256,
      symlinks: symlinkNames,
    };
    const bundleMetadataJson = `${JSON.stringify(bundleMetadata, null, 2)}\n`;
    fs.writeFileSync(path.join(resourcesDir, "bundle-metadata.json"), bundleMetadataJson, "utf8");
    fs.writeFileSync(path.join(resourcesTrayDir, "bundle-metadata.json"), bundleMetadataJson, "utf8");

    const plistXml = buildInfoPlistXml({
      bundleId,
      executable: trayEntrypoint ?? cliAlias,
      bundleName: displayName,
      displayName: taglineTitle,
      shortVersion: versionInfo.shortVersion,
      build,
    });
    fs.writeFileSync(plistPath, plistXml, "utf8");
    fs.writeFileSync(pkgInfoPath, "APPL????", "ascii");

    if (process.platform === "darwin") {
      if (trayEntrypoint) {
        execFileSync("/usr/bin/plutil", ["-insert", "CFBundleURLTypes", "-json",
          JSON.stringify([{ CFBundleURLName: bundleId, CFBundleURLSchemes: [slug] }]), plistPath], { stdio: "pipe" });
      }
      execFileSync("/usr/bin/plutil", ["-lint", plistPath], { stdio: "pipe" });
      plutilOk = true;

      if (opts.adhocSign || trayEntrypoint) {
        execFileSync(
          "/usr/bin/codesign",
          ["--force", "--deep", "--sign", "-", "--identifier", bundleId, stagedAppDir],
          { stdio: "pipe" },
        );
        execFileSync(
          "/usr/bin/codesign",
          ["--verify", "--deep", "--strict", "--verbose=2", stagedAppDir],
          { stdio: "pipe" },
        );
        codesignVerified = true;
      }
    }

    if (typeof hooks.onAfterStage === "function") {
      hooks.onAfterStage({ stageRoot, stagedAppDir, finalAppDir, publishLockDir });
    }

    const liveTargetExists = pathExistsLstat(finalAppDir);
    if (!initialTargetExisted && liveTargetExists) {
      throw new Error(`unexpected bundle appeared during staging at ${finalAppDir}; refusing to replace`);
    }
    if (initialTargetExisted && !liveTargetExists) {
      throw new Error(`existing bundle disappeared during staging at ${finalAppDir}; refusing unsafe replace`);
    }
    if (initialTargetExisted && liveTargetExists) {
      const liveIdentity = assertOwnedExistingBundle(finalAppDir, { bundleId, cliAlias });
      if (
        initialOwnedIdentity !== null
        && (liveIdentity.dev !== initialOwnedIdentity.dev || liveIdentity.ino !== initialOwnedIdentity.ino)
      ) {
        throw new Error(
          `existing bundle identity changed during staging at ${finalAppDir}; refusing to replace`,
        );
      }
      fs.writeFileSync(
        publishJournalPath,
        JSON.stringify({
          state: "swapped_backup",
          finalAppDir,
          backupAppDir,
          startedAt: new Date().toISOString(),
        }),
        "utf8",
      );
      fs.renameSync(finalAppDir, backupAppDir);
      swappedBackup = true;
    }
    fs.renameSync(stagedAppDir, finalAppDir);
    publishedNewBundle = true;
    if (swappedBackup && fs.existsSync(backupAppDir)) {
      fs.rmSync(backupAppDir, { recursive: true, force: true });
      swappedBackup = false;
    }
    fs.rmSync(publishJournalPath, { force: true });
  } catch (err) {
    const detail = err?.stderr?.toString()?.trim() || err?.message || String(err);
    if (swappedBackup && !publishedNewBundle && backupAppDir && fs.existsSync(backupAppDir)) {
      if (pathExistsLstat(finalAppDir)) {
        mainError = new Error(
          `${detail} (publish conflict: another target appeared at ${finalAppDir}; backup preserved at ${backupAppDir})`,
        );
        throw mainError;
      }
      try {
        fs.renameSync(backupAppDir, finalAppDir);
        swappedBackup = false;
      } catch (rollbackErr) {
        const rbDetail = rollbackErr?.message || String(rollbackErr);
        mainError = new Error(
          `${detail} (rollback failed: ${rbDetail}; backup preserved at ${backupAppDir})`,
        );
        throw mainError;
      }
    }
    mainError = new Error(detail);
    throw mainError;
  } finally {
    const cleanupErrors = [];
    if (stageRoot) {
      try {
        if (typeof hooks.onBeforeStageCleanup === "function") {
          hooks.onBeforeStageCleanup({ stageRoot });
        }
        fs.rmSync(stageRoot, { recursive: true, force: true });
      } catch (cleanupErr) {
        cleanupErrors.push(cleanupErr);
      }
    }
    if (publishedNewBundle && swappedBackup && backupAppDir && fs.existsSync(backupAppDir)) {
      try {
        fs.rmSync(backupAppDir, { recursive: true, force: true });
      } catch (cleanupErr) {
        cleanupErrors.push(cleanupErr);
      }
    }
    if (acquiredLock) {
      try {
        fs.rmSync(publishLockDir, { recursive: true, force: true });
      } catch (cleanupErr) {
        cleanupErrors.push(cleanupErr);
      }
    }
    if (mainError === null && cleanupErrors.length > 0) {
      throw cleanupErrors[0];
    }
  }

  const summary = {
    ok: true,
    appDir: finalAppDir,
    bundleId,
    shortVersion: versionInfo.shortVersion,
    fullVersion: versionInfo.fullVersion,
    version: versionInfo.fullVersion,
    build,
    executable: path.join(finalAppDir, "Contents", "MacOS", cliAlias),
    ...(opts.withTray ? { trayExecutable: path.join(finalAppDir, "Contents", "MacOS", "mmmux-tray") } : {}),
    symlinks: symlinkNames,
    plutilOk,
    codesignVerified,
  };
  if (opts.json) {
    console.log(JSON.stringify(summary, null, 2));
  } else {
    console.log(
      `Assembled ${finalAppDir} (${bundleId} ${versionInfo.shortVersion} [${versionInfo.fullVersion}] build ${build})`,
    );
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    runPackage(process.argv.slice(2));
  } catch (err) {
    console.error(`package-mmmux-macos-app: ERROR: ${err?.message || String(err)}`);
    process.exitCode = 1;
  }
}
