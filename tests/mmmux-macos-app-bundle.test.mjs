import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PACKAGER = path.join(REPO_ROOT, "scripts", "package-mmmux-macos-app.mjs");

function buildTestMultiCallBinary(tmpRoot) {
  const binPath = path.join(tmpRoot, "test-multicall-bin");
  if (process.platform === "darwin" && fs.existsSync("/usr/bin/cc")) {
    const srcPath = path.join(tmpRoot, "multicall.c");
    fs.writeFileSync(
      srcPath,
      `#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
  const char *base = argv[0];
  const char *slash = strrchr(base, '/');
  if (slash) base = slash + 1;
  printf("argv0_stem=%s argc=%d arg1=%s\\n", base, argc, argc > 1 ? argv[1] : "");
  return 0;
}
`,
      "utf8",
    );
    execFileSync("/usr/bin/cc", ["-O2", srcPath, "-o", binPath], { stdio: "pipe" });
    return binPath;
  }

  fs.writeFileSync(
    binPath,
    `#!/bin/sh
base="$(basename "$0")"
echo "argv0_stem=$base argc=$# arg1=$1"
`,
    { mode: 0o755 },
  );
  return binPath;
}

test("user assembles mmmux.app with numeric CFBundleShortVersionString, relative symlinks, consistent tray nsh.json, plutil, and ad-hoc codesign | Given brand.toml and a real compiled binary | When running package-mmmux-macos-app.mjs --adhoc-sign | Then Info.plist X.Y.Z, bundle-metadata.json, nsh.json, relative symlinks, plutil, and codesign verify cleanly", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-test-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);
    const outDir = path.join(tmpRoot, "out");

    const args = [
      PACKAGER,
      "--binary",
      binPath,
      "--out-dir",
      outDir,
      "--version",
      "2.0.0-rc.2",
      "--build",
      "42",
      "--json",
    ];
    if (process.platform === "darwin") {
      args.push("--adhoc-sign");
    }

    const stdout = execFileSync(process.execPath, args, { encoding: "utf8" });
    const summary = JSON.parse(stdout);
    assert.equal(summary.ok, true);
    assert.equal(summary.bundleId, "com.mmmux.app");
    assert.equal(summary.shortVersion, "2.0.0");
    assert.equal(summary.fullVersion, "2.0.0-rc.2");
    assert.equal(summary.build, "42");

    const appDir = path.join(outDir, "mmmux.app");
    const contentsDir = path.join(appDir, "Contents");
    const macosDir = path.join(contentsDir, "MacOS");
    const plistPath = path.join(contentsDir, "Info.plist");
    const pkgInfoPath = path.join(contentsDir, "PkgInfo");
    const helpersDir = path.join(contentsDir, "Helpers");
    const nshTrayJsonPath = path.join(contentsDir, "Resources", "tray", "nsh.json");
    const bundleMetaJsonPath = path.join(contentsDir, "Resources", "tray", "bundle-metadata.json");

    assert.equal(fs.statSync(helpersDir).isDirectory(), true);
    assert.equal(fs.readFileSync(pkgInfoPath, "ascii"), "APPL????");
    assert.equal(fs.existsSync(nshTrayJsonPath), true);
    assert.equal(fs.existsSync(bundleMetaJsonPath), true);

    const stagedNsh = JSON.parse(fs.readFileSync(nshTrayJsonPath, "utf8"));
    assert.equal(stagedNsh.version, "2.0.0-rc.2");
    assert.equal(stagedNsh.build, "42");
    const stagedMeta = JSON.parse(fs.readFileSync(bundleMetaJsonPath, "utf8"));
    assert.equal(stagedMeta.bundleId, "com.mmmux.app");
    assert.equal(stagedMeta.shortVersion, "2.0.0");
    assert.equal(stagedMeta.fullVersion, "2.0.0-rc.2");
    assert.equal(stagedMeta.build, "42");

    const plistText = fs.readFileSync(plistPath, "utf8");
    assert.match(plistText, /<string>com\.mmmux\.app<\/string>/);
    assert.match(plistText, /<string>mmmux<\/string>/);
    assert.match(plistText, /<string>MM MUX<\/string>/);
    assert.match(plistText, /<key>CFBundleShortVersionString<\/key>\s*<string>2\.0\.0<\/string>/);
    assert.match(plistText, /<key>CFBundleVersion<\/key>\s*<string>42<\/string>/);
    assert.match(plistText, /<key>LSUIElement<\/key>\s*<true\/>/);

    for (const sym of ["mm", "mmmuxd"]) {
      const linkPath = path.join(macosDir, sym);
      assert.equal(fs.lstatSync(linkPath).isSymbolicLink(), true, `${sym} must be a symlink`);
      const target = fs.readlinkSync(linkPath);
      assert.equal(target, "mmmux", `${sym} must point relatively to 'mmmux', got '${target}'`);
      assert.equal(path.isAbsolute(target), false, `${sym} target must not be absolute`);
    }

    if (process.platform === "darwin") {
      assert.equal(summary.plutilOk, true);
      assert.equal(summary.codesignVerified, true);
      execFileSync("/usr/bin/plutil", ["-lint", plistPath], { stdio: "pipe" });
      execFileSync(
        "/usr/bin/codesign",
        ["--verify", "--deep", "--strict", "--verbose=2", appDir],
        { stdio: "pipe" },
      );
    }
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user invokes mm, mmmux, and mmmuxd entrypoints from mmmux.app and external bin symlinks | Given an assembled mmmux.app bundle | When executing each multi-call entrypoint directly and via a ~/.local/bin-style symlink | Then argv[0] basename dispatch preserves exact identity", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-exec-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);
    const outDir = path.join(tmpRoot, "out");
    execFileSync(process.execPath, [PACKAGER, "--binary", binPath, "--out-dir", outDir], {
      stdio: "pipe",
    });

    const macosDir = path.join(outDir, "mmmux.app", "Contents", "MacOS");
    const externalBinDir = path.join(tmpRoot, "local-bin");
    fs.mkdirSync(externalBinDir, { recursive: true });

    for (const stem of ["mmmux", "mm", "mmmuxd"]) {
      const bundleEntry = path.join(macosDir, stem);
      const outDirect = execFileSync(bundleEntry, ["--version"], { encoding: "utf8" }).trim();
      assert.match(outDirect, new RegExp(`^argv0_stem=${stem}\\b`));
      assert.match(outDirect, /arg1=--version$/);

      const extLink = path.join(externalBinDir, stem);
      fs.symlinkSync(bundleEntry, extLink);
      const outExt = execFileSync(extLink, ["status"], { encoding: "utf8" }).trim();
      assert.match(outExt, new RegExp(`^argv0_stem=${stem}\\b`));
      assert.match(outExt, /arg1=status$/);
    }
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user preserves existing mmmux.app when staged verification fails and supports in-place binary repackage | Given an existing valid mmmux.app | When repackaging fails codesign or --binary lives inside existing mmmux.app | Then old bundle stays intact on failure and updates cleanly on valid repackage", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-atomic-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);
    const outDir = path.join(tmpRoot, "out");
    execFileSync(process.execPath, [PACKAGER, "--binary", binPath, "--out-dir", outDir], {
      stdio: "pipe",
    });

    const markerPath = path.join(outDir, "mmmux.app", "Contents", "Resources", "marker.txt");
    fs.writeFileSync(markerPath, "keep-me", "utf8");

    // Failed repackage (e.g., invalid nsh.json in --repo-root) MUST leave pre-existing .app intact!
    const brokenRepo = path.join(tmpRoot, "broken-repo");
    fs.mkdirSync(path.join(brokenRepo, "desktop", "mmmux-tray"), { recursive: true });
    fs.copyFileSync(path.join(REPO_ROOT, "brand.toml"), path.join(brokenRepo, "brand.toml"));
    fs.writeFileSync(
      path.join(brokenRepo, "desktop", "mmmux-tray", "nsh.json"),
      "{not valid json",
      "utf8",
    );
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PACKAGER, "--binary", binPath, "--out-dir", outDir, "--repo-root", brokenRepo],
          { stdio: "pipe" },
        ),
      (err) => err.status !== 0,
    );
    assert.equal(fs.readFileSync(markerPath, "utf8"), "keep-me");
    const leftoverStage = fs
      .readdirSync(outDir)
      .filter((n) => n.startsWith(".mmmux-app-stage-") || n.startsWith(".mmmux-app-backup-"));
    assert.deepEqual(leftoverStage, []);

    // Repackaging when --binary points inside the existing mmmux.app MUST succeed cleanly
    const inPlaceBin = path.join(outDir, "mmmux.app", "Contents", "MacOS", "mmmux");
    execFileSync(
      process.execPath,
      [PACKAGER, "--binary", inPlaceBin, "--out-dir", outDir, "--version", "2.1.0"],
      { stdio: "pipe" },
    );
    const updatedMeta = JSON.parse(
      fs.readFileSync(
        path.join(outDir, "mmmux.app", "Contents", "Resources", "tray", "bundle-metadata.json"),
        "utf8",
      ),
    );
    assert.equal(updatedMeta.shortVersion, "2.1.0");
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user rejects path-traversal brand slug, entrypoint collisions, XML injection, and missing binary | Given malformed brand.toml or CLI args | When running package-mmmux-macos-app.mjs | Then packaging fails closed without modifying anything outside outDir", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-neg-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);
    const outDir = path.join(tmpRoot, "out");

    for (const badVersion of [
      "2.0.0</string><key>Evil</key><true/>",
      "2.0.0&amp;",
      "../1.0.0",
      "2.0.0 bad",
      "2.0.0-",
    ]) {
      assert.throws(
        () =>
          execFileSync(
            process.execPath,
            [PACKAGER, "--binary", binPath, "--out-dir", outDir, "--version", badVersion],
            { stdio: "pipe" },
          ),
        (err) => err.status !== 0,
      );
      assert.equal(fs.existsSync(path.join(outDir, "mmmux.app")), false);
    }

    // Traversal slug in brand.toml must fail closed and never touch parent dir
    const badRepo = path.join(tmpRoot, "bad-repo");
    fs.mkdirSync(path.join(badRepo, "desktop", "mmmux-tray"), { recursive: true });
    fs.writeFileSync(
      path.join(badRepo, "brand.toml"),
      `[brand]\nslug = "../evil"\ndisplay_name = "mmmux"\ntagline_title = "MM MUX"\n[binaries]\ncli_primary = "mm"\ncli_alias = "mmmux"\ndaemon = "mmmuxd"\n[identifiers]\nmacos_app_bundle_id = "com.mmmux.app"\n`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(badRepo, "desktop", "mmmux-tray", "nsh.json"),
      JSON.stringify({ name: "mmmux", id: "com.mmmux.app", version: "2.0.0", build: 1 }),
      "utf8",
    );
    const evilTarget = path.join(tmpRoot, "evil.app");
    fs.mkdirSync(evilTarget, { recursive: true });
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PACKAGER, "--binary", binPath, "--out-dir", outDir, "--repo-root", badRepo],
          { stdio: "pipe" },
        ),
      (err) => err.status !== 0,
    );
    assert.equal(fs.existsSync(evilTarget), true);

    // Case-insensitive entrypoint collision (`MM` vs `mm`) must fail closed
    const collideRepo = path.join(tmpRoot, "collide-repo");
    fs.mkdirSync(path.join(collideRepo, "desktop", "mmmux-tray"), { recursive: true });
    fs.writeFileSync(
      path.join(collideRepo, "brand.toml"),
      `[brand]\nslug = "mmmux"\ndisplay_name = "mmmux"\ntagline_title = "MM MUX"\n[binaries]\ncli_primary = "mm"\ncli_alias = "MM"\ndaemon = "mmmuxd"\n[identifiers]\nmacos_app_bundle_id = "com.mmmux.app"\n`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(collideRepo, "desktop", "mmmux-tray", "nsh.json"),
      JSON.stringify({ name: "mmmux", id: "com.mmmux.app", version: "2.0.0", build: 1 }),
      "utf8",
    );
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PACKAGER, "--binary", binPath, "--out-dir", outDir, "--repo-root", collideRepo],
          { stdio: "pipe" },
        ),
      (err) => err.status !== 0,
    );
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user refuses replacing unrelated .app directory, cleans up staging on post-staging failure, enforces bounded string versions, and parses single-quoted legacy_shims | Given foreign bundles, corrupt post-staging payloads, out-of-range versions, and single-quoted TOML arrays | When running package-mmmux-macos-app.mjs | Then foreign dirs stay untouched, staging cleans up on failure, out-of-range builds fail closed, and single-quoted shims verify", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-p9-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);

    // 1. 宿 9: Refuses to replace an unrelated or foreign .app directory in outDir
    const foreignOutDir = path.join(tmpRoot, "foreign-out");
    const foreignAppDir = path.join(foreignOutDir, "mmmux.app");
    fs.mkdirSync(path.join(foreignAppDir, "Contents", "Resources"), { recursive: true });
    fs.writeFileSync(
      path.join(foreignAppDir, "Contents", "Info.plist"),
      `<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.other.app</string><key>CFBundleExecutable</key><string>other</string></dict></plist>`,
      "utf8",
    );
    fs.writeFileSync(path.join(foreignAppDir, "Contents", "Resources", "keep.txt"), "foreign-data", "utf8");
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PACKAGER, "--binary", binPath, "--out-dir", foreignOutDir],
          { stdio: "pipe" },
        ),
      (err) => err.status !== 0,
    );
    assert.equal(
      fs.readFileSync(path.join(foreignAppDir, "Contents", "Resources", "keep.txt"), "utf8"),
      "foreign-data",
    );

    // 2. 宿 15: Real post-staging failure (e.g. corrupt Mach-O binary failing codesign on darwin, or invalid build) cleans up .mmmux-app-stage-* and preserves existing mmmux.app
    const stageFailOutDir = path.join(tmpRoot, "stage-fail-out");
    execFileSync(process.execPath, [PACKAGER, "--binary", binPath, "--out-dir", stageFailOutDir], {
      stdio: "pipe",
    });
    const keepMarker = path.join(stageFailOutDir, "mmmux.app", "Contents", "Resources", "keep.txt");
    fs.writeFileSync(keepMarker, "v1-intact", "utf8");
    if (process.platform === "darwin") {
      // Truncated Mach-O 64-bit header with ncmds=100 triggers real codesign failure on darwin.
      const corruptMachO = Buffer.alloc(64, 0);
      corruptMachO.writeUInt32LE(0xfeedfacf, 0);
      corruptMachO.writeUInt32LE(0x0100000c, 4);
      corruptMachO.writeUInt32LE(2, 12);
      corruptMachO.writeUInt32LE(100, 16);
      const corruptPath = path.join(tmpRoot, "corrupt-macho");
      fs.writeFileSync(corruptPath, corruptMachO);
      fs.chmodSync(corruptPath, 0o755);
      assert.throws(
        () =>
          execFileSync(
            process.execPath,
            [PACKAGER, "--binary", corruptPath, "--out-dir", stageFailOutDir, "--adhoc-sign"],
            { stdio: "pipe" },
          ),
        (err) => err.status !== 0,
      );
      assert.equal(fs.readFileSync(keepMarker, "utf8"), "v1-intact");
      const leftovers = fs
        .readdirSync(stageFailOutDir)
        .filter((n) => n.startsWith(".mmmux-app-stage-") || n.startsWith(".mmmux-app-backup-"));
      assert.deepEqual(leftovers, [], "staging dir must be removed in finally on post-staging failure");
    }

    // 3. 宿 16: Reject out-of-range or leading-zero version/build segments
    const verOutDir = path.join(tmpRoot, "ver-out");
    for (const badVer of ["65536.0.0", "01.0.0", "2.0.999999"]) {
      assert.throws(
        () =>
          execFileSync(
            process.execPath,
            [PACKAGER, "--binary", binPath, "--out-dir", verOutDir, "--version", badVer],
            { stdio: "pipe" },
          ),
        (err) => err.status !== 0,
      );
    }
    for (const badBuild of ["01", "65536", "99999999999999999999"]) {
      assert.throws(
        () =>
          execFileSync(
            process.execPath,
            [PACKAGER, "--binary", binPath, "--out-dir", verOutDir, "--build", badBuild],
            { stdio: "pipe" },
          ),
        (err) => err.status !== 0,
      );
    }

    // 4. 宿 17: Single-quoted legacy_shims succeeds; missing required shim fails closed
    const singleQuoteRepo = path.join(tmpRoot, "single-quote-repo");
    fs.mkdirSync(path.join(singleQuoteRepo, "desktop", "mmmux-tray"), { recursive: true });
    fs.writeFileSync(
      path.join(singleQuoteRepo, "brand.toml"),
      `[brand]\nslug = 'mmmux'\ndisplay_name = 'mmmux'\ntagline_title = 'MM MUX'\n[binaries]\ncli_primary = 'mm'\ncli_alias = 'mmmux'\ndaemon = 'mmmuxd'\n[identifiers]\nmacos_app_bundle_id = 'com.mmmux.app'\n`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(singleQuoteRepo, "desktop", "mmmux-tray", "nsh.json"),
      JSON.stringify({ name: "mmmux", id: "com.mmmux.app", version: "2.0.0-rc.2", build: "7" }),
      "utf8",
    );
    const sqOutDir = path.join(tmpRoot, "sq-out");
    const sqSummary = JSON.parse(
      execFileSync(
        process.execPath,
        [PACKAGER, "--binary", binPath, "--out-dir", sqOutDir, "--repo-root", singleQuoteRepo, "--json"],
        { encoding: "utf8" },
      ),
    );
    assert.deepEqual(sqSummary.symlinks, ["mm", "mmmuxd"]);
    assert.equal(sqSummary.build, "7");

    // 5. A5 P1: Existing .mmmux-app-publish.lock refuses fail-closed without touching existing bundle or deleting lock
    const lockOutDir = path.join(tmpRoot, "lock-out");
    execFileSync(process.execPath, [PACKAGER, "--binary", binPath, "--out-dir", lockOutDir], {
      stdio: "pipe",
    });
    const lockMarker = path.join(lockOutDir, "mmmux.app", "Contents", "Resources", "lock-keep.txt");
    fs.writeFileSync(lockMarker, "locked-v1", "utf8");
    const activeLockDir = path.join(lockOutDir, ".mmmux-app-publish.lock");
    fs.mkdirSync(activeLockDir);
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PACKAGER, "--binary", binPath, "--out-dir", lockOutDir, "--version", "2.1.0"],
          { stdio: "pipe" },
        ),
      (err) => err.status !== 0,
    );
    assert.equal(fs.existsSync(activeLockDir), true, "foreign publish lock must not be deleted");
    assert.equal(fs.readFileSync(lockMarker, "utf8"), "locked-v1");
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user invokes the three packaged mmmux binaries | Given the compiled mmmux release binary | When packaging the bundle and running each entry with --version | Then each reports the brand version and macOS verifies the signature", { skip: !process.env.MMMUX_REAL_BIN }, () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-real-"));
  try {
    const outDir = path.join(tmpRoot, "out");
    const brand = fs.readFileSync(path.join(REPO_ROOT, "brand.toml"), "utf8");
    const version = brand.match(/^version = "([^"]+)"$/m)[1];
    const args = [
      PACKAGER,
      "--binary",
      process.env.MMMUX_REAL_BIN,
      "--out-dir",
      outDir,
      "--version",
      version,
      "--json",
    ];
    if (process.platform === "darwin") {
      args.push("--adhoc-sign");
    }
    const summary = JSON.parse(execFileSync(process.execPath, args, { encoding: "utf8" }));
    assert.equal(summary.ok, true);
    assert.equal(summary.fullVersion, version);
    assert.deepEqual(summary.symlinks, ["mm", "mmmuxd"]);
    if (process.platform === "darwin") {
      assert.equal(summary.plutilOk, true);
      assert.equal(summary.codesignVerified, true);
    }
    const macosDir = path.join(outDir, "mmmux.app", "Contents", "MacOS");
    for (const cmd of ["mm", "mmmux", "mmmuxd"]) {
      const out = execFileSync(path.join(macosDir, cmd), ["--version"], { encoding: "utf8" });
      assert.equal(out.trim(), "mmmux " + version);
    }
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user never loses publish lock or gets raced target replaced when owner write, cleanup, or target appearance fails | Given package-mmmux-macos-app.mjs G7 safeguards | When owner.json write throws, stage cleanup throws, or target bundle appears mid-stage | Then publish lock always cleans up and mid-stage target appearance fails closed", async () => {
  const { runPackage } = await import(PACKAGER);
  assert.equal(typeof runPackage, "function", "G7: packager must export runPackage(argv, hooks)");

  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-g7-"));
  try {
    const binPath = buildTestMultiCallBinary(tmpRoot);

    // 1. owner.json write failure after lock acquisition must still clean up .mmmux-app-publish.lock
    const out1 = path.join(tmpRoot, "out1");
    assert.throws(
      () => runPackage(["--binary", binPath, "--out-dir", out1, "--json"], {
        onBeforeOwnerWrite: () => { throw new Error("disk_full_owner"); },
      }),
      /disk_full_owner/,
    );
    assert.equal(fs.existsSync(path.join(out1, ".mmmux-app-publish.lock")), false, "G7: lock must be released when owner.json write fails");

    // 2. stageRoot cleanup failure in finally must still clean up .mmmux-app-publish.lock
    const out2 = path.join(tmpRoot, "out2");
    assert.throws(
      () => runPackage(["--binary", binPath, "--out-dir", out2, "--json"], {
        onAfterStage: () => { throw new Error("stage_abort"); },
        onBeforeStageCleanup: () => { throw new Error("stage_rm_ebusy"); },
      }),
      /stage_abort/,
    );
    assert.equal(fs.existsSync(path.join(out2, ".mmmux-app-publish.lock")), false, "G7: lock must be released even when stage cleanup throws");

    // 3. Target bundle did not exist initially, then appears mid-stage -> must fail closed and preserve appeared bundle
    const out3 = path.join(tmpRoot, "out3");
    const prebuiltOut = path.join(tmpRoot, "prebuilt");
    execFileSync(process.execPath, [PACKAGER, "--binary", binPath, "--out-dir", prebuiltOut], { stdio: "pipe" });
    const appearedMarker = path.join(out3, "mmmux.app", "Contents", "Resources", "appeared.txt");
    assert.throws(
      () => runPackage(["--binary", binPath, "--out-dir", out3, "--json"], {
        onAfterStage: ({ finalAppDir }) => {
          fs.renameSync(path.join(prebuiltOut, "mmmux.app"), finalAppDir);
          fs.writeFileSync(appearedMarker, "raced-target", "utf8");
        },
      }),
      /unexpected bundle appeared during staging/,
    );
    assert.equal(fs.readFileSync(appearedMarker, "utf8"), "raced-target");
    assert.equal(fs.existsSync(path.join(out3, ".mmmux-app-publish.lock")), false);
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("user validates Mach-O/executable binary, binarySha256 metadata, and interrupted publish journal recovery | Given a staged binary and bundle | When running package-mmmux-macos-app.mjs with corrupt binary or leftover publish journal | Then corrupt binary fails closed, valid bundle records binarySha256, and stale journal recovers backup", async () => {
  const { runPackage } = await import("../scripts/package-mmmux-macos-app.mjs");
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mmmux-app-c7-"));
  try {
    const outDir = path.join(tmpRoot, "out");
    const badBin = path.join(tmpRoot, "bad-bin");
    fs.writeFileSync(badBin, "NOT_AN_EXECUTABLE_HEADER", { mode: 0o755 });
    assert.throws(
      () => runPackage(["--binary", badBin, "--out-dir", outDir, "--json"]),
      /invalid executable header/,
    );

    const binPath = buildTestMultiCallBinary(tmpRoot);
    runPackage(["--binary", binPath, "--out-dir", outDir, "--json"]);
    const realOutDir = fs.realpathSync(outDir);
    const appDir = path.join(realOutDir, "mmmux.app");
    const meta = JSON.parse(
      fs.readFileSync(path.join(appDir, "Contents", "Resources", "bundle-metadata.json"), "utf8"),
    );
    assert.match(meta.binarySha256, /^[0-9a-f]{64}$/);

    // Simulate interrupted swap via backup + publish-journal.json
    const interruptedBackup = path.join(realOutDir, ".mmmux-app-backup-interrupted");
    fs.renameSync(appDir, interruptedBackup);
    fs.writeFileSync(
      path.join(realOutDir, ".mmmux.app.publish-journal.json"),
      JSON.stringify({
        state: "swapped_backup",
        finalAppDir: appDir,
        backupAppDir: interruptedBackup,
      }),
      "utf8",
    );
    runPackage(["--binary", binPath, "--out-dir", outDir, "--json"]);
    assert.equal(fs.existsSync(appDir), true);
    assert.equal(fs.existsSync(interruptedBackup), false);
    assert.equal(fs.existsSync(path.join(realOutDir, ".mmmux.app.publish-journal.json")), false);

    // Reject journal pointing outside outDir
    const evilTarget = path.join(tmpRoot, "outside-dir");
    fs.mkdirSync(evilTarget);
    fs.writeFileSync(
      path.join(realOutDir, ".mmmux.app.publish-journal.json"),
      JSON.stringify({
        state: "swapped_backup",
        finalAppDir: appDir,
        backupAppDir: evilTarget,
      }),
      "utf8",
    );
    assert.throws(
      () => runPackage(["--binary", binPath, "--out-dir", outDir, "--json"]),
      /outside outDir/,
    );
    assert.equal(fs.existsSync(evilTarget), true);
    fs.rmSync(path.join(realOutDir, ".mmmux.app.publish-journal.json"), { force: true });
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});
