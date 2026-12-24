#!/usr/bin/env node
import { readFileSync } from "node:fs";

const file = process.argv[2];
if (!file) {
  console.error("usage: node scripts/lint-commit-msg.mjs <commit-msg-file>");
  process.exit(2);
}

const raw = readFileSync(file, "utf8");
const lines = raw.split(/\r?\n/);
const subject = (lines[0] || "").trim();

const CONVENTIONAL_RE = /^(feat|fix|docs|ci|chore|test|refactor|build|perf)(\([a-z0-9._-]+\))?!?: [a-z0-9].*$/;
if (!CONVENTIONAL_RE.test(subject)) {
  console.error(`invalid commit subject: "${subject}"`);
  console.error("expected lowercase conventional commit, e.g. 'feat: add p2p transport'");
  process.exit(1);
}

for (const line of lines) {
  if (/^co-authored-by:\s*.*(?:claude|anthropic|openai|codex|gemini|copilot|cursor|ai)/i.test(line)) {
    console.error(`forbidden AI co-author trailer: ${line}`);
    process.exit(1);
  }
}
