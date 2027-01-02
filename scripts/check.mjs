#!/usr/bin/env node
import { execFileSync } from "node:child_process";

function run(cmd, args) {
  console.log(`\n==> ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { stdio: "inherit" });
}

run("node", ["scripts/lint-findings.mjs"]);
run("node", ["scripts/check-windows-imports.mjs"]);
run("npm", ["run", "build:site"]);
run("node", ["--test", "tests/mmmux-skill.test.mjs", "tests/release-surface.test.mjs", "tests/v20-open-core-surface.test.mjs", "tests/v20-brand-story-and-doc-links.test.mjs", "tests/site-build.test.mjs"]);
run("npm", ["run", "test:edge"]);
run("node", ["tests/manual/extension_smoke.mjs"]);
