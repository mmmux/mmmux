#!/usr/bin/env node
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));

function rustFiles(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) return rustFiles(file);
    return entry.isFile() && file.endsWith(".rs") ? [file] : [];
  });
}

// Recognize cfg predicates that exclude Windows, even when combined with test or feature gates.
function excludesWindows(predicate) {
  const terms = [];
  const group = /^(all|any|not)\((.*)\)$/.exec(predicate.trim());
  if (!group) {
    return /^(unix|target_family\s*=\s*"unix"|target_os\s*=\s*"(?:macos|linux|ios|android|freebsd|openbsd|netbsd|dragonfly)")$/.test(predicate.trim());
  }
  let start = 0;
  let depth = 0;
  for (const [index, char] of [...group[2]].entries()) {
    if (char === "(") depth++;
    if (char === ")") depth--;
    if (char === "," && depth === 0) {
      terms.push(group[2].slice(start, index));
      start = index + 1;
    }
  }
  if (group[2].slice(start).trim()) terms.push(group[2].slice(start));
  if (group[1] === "all") return terms.some(excludesWindows);
  if (group[1] === "any") return terms.length > 0 && terms.every(excludesWindows);
  return /^\s*(windows|target_family\s*=\s*"windows"|target_os\s*=\s*"windows")\s*$/.test(group[2]);
}

const files = new Map(rustFiles(path.join(root, "crates")).map((file) => [file, readFileSync(file, "utf8")]));
const owners = new Map();
const fileGates = new Set();
const cfg = (attributes) => [...attributes.matchAll(/#\!?\[cfg\(([\s\S]*?)\)\]/g)]
  .some((match) => excludesWindows(match[1].replace(/\s+/g, " ")));

// Resolve standard out-of-line mod declarations. rustfmt keeps module-level items unindented.
for (const [file, source] of files) {
  if (cfg([...source.matchAll(/^#!\[cfg\([^\n]*?\)\]/gm)].map(([attr]) => attr).join("\n"))) fileGates.add(file);
  const moduleDir = /^(lib|main|mod)\.rs$/.test(path.basename(file)) ? path.dirname(file) : file.slice(0, -3);
  for (const match of source.matchAll(/^((?:#\[[^\n]*\]\r?\n)*)(?:pub(?:\([^)]*\))? )?mod (\w+);/gm)) {
    const child = [path.join(moduleDir, match[2] + ".rs"), path.join(moduleDir, match[2], "mod.rs")]
      .find((candidate) => files.has(candidate));
    if (child) owners.set(child, [...(owners.get(child) ?? []), { file, gated: cfg(match[1]) }]);
  }
}

function isGated(file) {
  if (fileGates.has(file)) return true;
  return owners.get(file)?.every((owner) => owner.gated || isGated(owner.file)) ?? false;
}

const problems = [];
for (const [file, source] of files) {
  if (isGated(file)) continue;
  for (const match of source.matchAll(/^((?:#\[[^\n]*\]\r?\n)*)(?:pub(?:\([^)]*\))? )?use ([^;]+);/gm)) {
    const imported = match[2];
    const unixOnly = (/\bstd\b/.test(imported) && /\bos\s*::\s*(?:\{[^;]*\b)?(?:unix|fd)\b/.test(imported))
      || (/\b(?:tokio|std)\b/.test(imported) && /\bUnix(?:Datagram|Listener|Stream|Socket)\b/.test(imported))
      || /^\s*rustix\s*::/.test(imported);
    if (unixOnly && !cfg(match[1])) {
      const line = source.slice(0, match.index + match[1].length).split("\n").length;
      problems.push(path.relative(root, file) + ":" + line + ": Unix-only import needs a Windows-excluding cfg");
    }
  }
}

if (problems.length) {
  console.error(problems.join("\n"));
  process.exitCode = 1;
} else {
  console.log("Windows import preflight passed for " + files.size + " Rust files");
}
