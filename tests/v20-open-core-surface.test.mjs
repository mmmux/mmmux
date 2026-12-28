import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { inflateRawSync } from "node:zlib";
import { checkLocale, formatReport } from "../scripts/i18n-doc-parity.mjs";
import { DOC_ORDER, LOCALES, NAV_GROUPS } from "../scripts/site-i18n.mjs";
import { packExtension } from "../scripts/pack-extension.mjs";
import { MMMUX_NATIVE_HOST } from "../extension/local-auth.js";
import { MMMUX_MANAGED_CLOUD_MCP_URL } from "../extension/mmmux-dual-engine.js";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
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

function decodeTomlBasicStringBody(body, allowMultiline = false) {
  let src = body;
  if (allowMultiline && (src.startsWith("\r\n") || src.startsWith("\n"))) {
    src = src.startsWith("\r\n") ? src.slice(2) : src.slice(1);
  }
  let out = "";
  for (let i = 0; i < src.length; i += 1) {
    const ch = src[i];
    if (ch !== "\\") {
      out += ch;
      continue;
    }
    const next = src[i + 1];
    if (next === undefined) return null;
    if (allowMultiline && (next === "\n" || next === "\r" || next === " " || next === "\t")) {
      let j = i + 1;
      let sawNewline = false;
      while (j < src.length && (src[j] === " " || src[j] === "\t" || src[j] === "\r" || src[j] === "\n")) {
        if (src[j] === "\n" || src[j] === "\r") sawNewline = true;
        j += 1;
      }
      if (!sawNewline) return null;
      i = j - 1;
      continue;
    }
    if (next === "b") { out += "\b"; i += 1; }
    else if (next === "t") { out += "\t"; i += 1; }
    else if (next === "n") { out += "\n"; i += 1; }
    else if (next === "f") { out += "\f"; i += 1; }
    else if (next === "r") { out += "\r"; i += 1; }
    else if (next === '"' || next === "\\") { out += next; i += 1; }
    else if (next === "u") {
      const hex = src.slice(i + 2, i + 6);
      if (!/^[0-9A-Fa-f]{4}$/.test(hex)) return null;
      out += String.fromCodePoint(parseInt(hex, 16));
      i += 5;
    } else if (next === "U") {
      const hex = src.slice(i + 2, i + 10);
      if (!/^[0-9A-Fa-f]{8}$/.test(hex)) return null;
      const cp = parseInt(hex, 16);
      if (cp > 0x10ffff) return null;
      out += String.fromCodePoint(cp);
      i += 9;
    } else {
      return null;
    }
  }
  return out;
}

function unquoteTomlScalar(rawValue) {
  const v = rawValue.trim();
  if (v.length >= 6 && v.startsWith('"""') && v.endsWith('"""')) {
    return decodeTomlBasicStringBody(v.slice(3, -3), true);
  }
  if (v.length >= 6 && v.startsWith("'''") && v.endsWith("'''")) {
    let body = v.slice(3, -3);
    if (body.startsWith("\r\n")) body = body.slice(2);
    else if (body.startsWith("\n")) body = body.slice(1);
    return body;
  }
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) {
    return decodeTomlBasicStringBody(v.slice(1, -1), false);
  }
  if (v.length >= 2 && v.startsWith("'") && v.endsWith("'")) {
    return v.slice(1, -1);
  }
  return null;
}

function parseTomlKeyPath(rawKey) {
  const parts = [];
  let cursor = rawKey.trim();
  while (cursor.length > 0) {
    if (cursor.startsWith('"') || cursor.startsWith("'")) {
      const quote = cursor[0];
      let end = 1;
      while (end < cursor.length) {
        if (quote === '"' && cursor[end] === "\\") {
          end += 2;
          continue;
        }
        if (cursor[end] === quote) break;
        end += 1;
      }
      if (end >= cursor.length) return null;
      parts.push(unquoteTomlScalar(cursor.slice(0, end + 1)));
      cursor = cursor.slice(end + 1).trim();
    } else {
      const m = cursor.match(/^([A-Za-z0-9_-]+)/);
      if (!m) return null;
      parts.push(m[1]);
      cursor = cursor.slice(m[1].length).trim();
    }
    if (cursor.startsWith(".")) {
      cursor = cursor.slice(1).trim();
      if (!cursor) return null;
    } else if (cursor.length > 0) {
      return null;
    }
  }
  return parts.length > 0 ? parts : null;
}

function splitTomlInlineTableEntries(inner) {
  const entries = [];
  let start = 0;
  let braceDepth = 0;
  let bracketDepth = 0;
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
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
    if (ch === '"') {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === "{") {
      braceDepth += 1;
    } else if (ch === "}") {
      braceDepth -= 1;
      if (braceDepth < 0) return null;
    } else if (ch === "[") {
      bracketDepth += 1;
    } else if (ch === "]") {
      bracketDepth -= 1;
      if (bracketDepth < 0) return null;
    } else if (ch === "," && braceDepth === 0 && bracketDepth === 0) {
      entries.push(inner.slice(start, i).trim());
      start = i + 1;
    }
  }
  if (inDouble || inSingle || braceDepth !== 0 || bracketDepth !== 0) return null;
  const tail = inner.slice(start).trim();
  if (tail) entries.push(tail);
  return entries;
}

function findUnquotedEquals(expr) {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < expr.length; i += 1) {
    const ch = expr[i];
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
    else if (ch === "=") return i;
  }
  return -1;
}

export function parseSimpleTomlTables(source) {
  const out = {};
  let sectionParts = [];
  const rawLines = String(source || "").split(/\r?\n/);
  for (let i = 0; i < rawLines.length; i += 1) {
    const line = stripTomlInlineComment(rawLines[i]).trim();
    if (!line) continue;
    const isArrayTable = line.startsWith("[[") && line.endsWith("]]");
    const isStdTable = !isArrayTable && line.startsWith("[") && line.endsWith("]");
    if (isArrayTable || isStdTable) {
      const inner = line.slice(isArrayTable ? 2 : 1, isArrayTable ? -2 : -1).trim();
      const parsedHeader = parseTomlKeyPath(inner);
      if (!parsedHeader) continue;
      sectionParts = parsedHeader;
      const bucket = sectionParts.join(".");
      out[bucket] ||= {};
      continue;
    }
    const eqIdx = line.indexOf("=");
    if (eqIdx > 0) {
      const keyParts = parseTomlKeyPath(line.slice(0, eqIdx));
      if (!keyParts) continue;
      let rhs = line.slice(eqIdx + 1).trim();
      // Join multiline triple-quoted string values (`"""..."""` or `'''...'''`)
      for (const delim of ['"""', "'''"]) {
        if (rhs.startsWith(delim)) {
          const restAfterOpen = rhs.slice(3);
          let hasClosing = restAfterOpen.includes(delim);
          if (!hasClosing) {
            const chunks = [rawLines[i].slice(rawLines[i].indexOf("=") + 1).trimStart()];
            while (i + 1 < rawLines.length) {
              i += 1;
              const nextRaw = rawLines[i];
              const closeIdx = nextRaw.indexOf(delim);
              if (closeIdx >= 0) {
                const afterClose = stripTomlInlineComment(nextRaw.slice(closeIdx + 3)).trim();
                chunks.push(nextRaw.slice(0, closeIdx + 3));
                if (afterClose) chunks[chunks.length - 1] += ` ${afterClose}`;
                hasClosing = true;
                break;
              }
              chunks.push(nextRaw);
            }
            if (hasClosing) rhs = chunks.join("\n").trim();
          }
          break;
        }
      }
      const val = unquoteTomlScalar(rhs);
      if (val !== null) {
        const fullParts = [...sectionParts, ...keyParts];
        const bucket = fullParts.length > 1 ? fullParts.slice(0, -1).join(".") : "__root__";
        const leaf = fullParts.at(-1);
        out[bucket] ||= {};
        out[bucket][leaf] = val;
      } else if (rhs.startsWith("{")) {
        if (!rhs.endsWith("}")) {
          out.__malformed__ = true;
          continue;
        }
        const entries = splitTomlInlineTableEntries(rhs.slice(1, -1).trim());
        if (entries === null) {
          out.__malformed__ = true;
          continue;
        }
        for (const pair of entries) {
          const pEq = findUnquotedEquals(pair);
          if (pEq <= 0) {
            out.__malformed__ = true;
            break;
          }
          const subKey = parseTomlKeyPath(pair.slice(0, pEq));
          const subValRaw = pair.slice(pEq + 1).trim();
          const subVal = unquoteTomlScalar(subValRaw);
          if (!subKey) {
            out.__malformed__ = true;
            break;
          }
          if (subVal === null) continue;
          const fullParts = [...sectionParts, ...keyParts, ...subKey];
          const bucket = fullParts.slice(0, -1).join(".");
          out[bucket] ||= {};
          out[bucket][fullParts.at(-1)] = subVal;
        }
      }
    }
  }
  return out;
}

export function inspectCargoManifest(tomlSource) {
  const parsed = parseSimpleTomlTables(tomlSource);
  return {
    hasWorkspace: Boolean(parsed.workspace),
    hasPackage: Boolean(parsed.package),
    malformed: Boolean(parsed.__malformed__),
    packageName: !parsed.__malformed__ && typeof parsed.package?.name === "string" && parsed.package.name.trim()
      ? parsed.package.name.trim()
      : null,
  };
}

export function parseCargoPackageName(tomlSource) {
  return inspectCargoManifest(tomlSource).packageName;
}

function listTrackedFiles() {
  const raw = execFileSync("git", ["ls-files", "-z"], {
    cwd: ROOT,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  return raw.split("\0").filter(Boolean);
}

const SAFE_HOME_USERS = new Set([
  "example", "user", "runner", "yourname", "alice", "bob", "dev", "build",
  "ubuntu", "debian", "admin", "operator", "test", "tester", "ci", "you",
  "box", "nobody", "me", "other", "u", "x", "good", "bad", "secret",
  "fresh-host", "remote-user", "example-tcc2", "...", ".git",
]);
const SAFE_PROD_EMAIL_DOMAINS = new Set([
  "example.com", "example.org", "example.test", "example.invalid",
  "anthropic.com", "users.noreply.github.com",
]);
const SAFE_TEST_FIXTURE_EMAIL_DOMAINS = new Set([
  ...SAFE_PROD_EMAIL_DOMAINS,
  "gmail.com", "github.com", "foo.com", "bar-.com",
]);
const SAFE_TEST_FIXTURE_LOCALPARTS = new Set([
  "alice", "bob", "user", "test", "tester", "dev", "octocat", "noreply", "git", "foo",
  "owner", "member", "admin", "example", "acct-a", "acct-b", "person", "a", "b",
]);
const CLOSED_SOURCE_PACKAGES = new Set(["mmmux-hub", "mmmux-relayd", "mmmux-cloud"]);

// Zero legacy exemptions allowed in the public repository.
const PINNED_LEGACY_FIXTURE_LINE_HASHES = new Map();

const ALLOWED_WORKERS_DEV_SUBDOMAINS = new Set([
  "your-worker",
  "your-account",
  "example",
  "my-worker",
  "test-worker",
  "backend",
  "already-paired",
  "demo",
  "foo",
  "bar",
  "test",
  "staging",
  "dev",
  "prod",
  "alice",
  "bob",
  "acct",
]);
const ALLOWED_WORKERS_DEV_TEST_FIXTURE_SUBDOMAINS = new Set([
  "spoofed",
  "caller-spoofed",
  "herdr-sub",
]);
const WORKERS_DEV_RE = /\b([a-z0-9-]+)\.workers\.dev\b/gi;
const PUBLIC_DOC_PRICING_PATTERNS = [
  ["public_pricing_literal", /\$\d+(?:\.\d+)?\/mo\b/i],
  ["public_billing_url", /billing\?intent=/i],
  ["public_paywall_copy", /\bpaywall\b/i],
];

const SECRET_PATTERNS = [
  [
    "closed_source_env_secret",
    new RegExp(
      `\\b(?:${[
        ["STRIPE", "SECRET"].join("_"),
        ["STRIPE", "WEBHOOK", "SECRET"].join("_"),
        ["MMMUX", "CLUSTER", "SECRET"].join("_"),
        ["CLUSTER", "SECRET"].join("_"),
        ["MMMUX", "ADMIN", "SECRET"].join("_"),
        ["ADMIN", "SECRET"].join("_"),
      ].join("|")})\\b`,
    ),
  ],
  ["live_stripe_key", new RegExp(`\\b${["sk", "live"].join("_")}_[0-9A-Za-z]{8,}\\b`)],
  ["stripe_webhook_secret", new RegExp(`\\b${"whsec"}_[0-9A-Za-z]{8,}\\b`)],
];

const HOME_PATH_RE = /(?:\/Users\/|\/home\/|C:\\\\?Users\\\\)([A-Za-z0-9._-]+)(?=[\\/\s"'`]|$)/g;
const EMAIL_RE = /(?:^|[\s"'`<(\[=])([A-Za-z0-9._%+-]+)@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b(?!:)/g;

function isTestFixtureSourcePath(relPath) {
  return (
    relPath.startsWith("tests/")
    || relPath.includes("/tests/")
    || relPath.endsWith(".test.mjs")
    || relPath.endsWith(".test.ts")
    || relPath.endsWith(".test.tsx")
    || relPath.endsWith("_tests.rs")
  );
}

function findRustCfgTestLineSet(relPath, lines) {
  const testLines = new Set();
  if (!relPath.endsWith(".rs") || isTestFixtureSourcePath(relPath)) return testLines;

  let blockCommentDepth = 0;
  let inString = false;
  let stringEscaped = false;
  let rawStringHashes = -1;
  let pendingCfgTest = false;
  let activeCfgTestDepth = -1;
  let braceDepth = 0;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (activeCfgTestDepth >= 0) testLines.add(i);

    for (let j = 0; j < line.length; j += 1) {
      const ch = line[j];
      const next = line[j + 1];

      if (blockCommentDepth > 0) {
        if (ch === "/" && next === "*") {
          blockCommentDepth += 1;
          j += 1;
        } else if (ch === "*" && next === "/") {
          blockCommentDepth -= 1;
          j += 1;
        }
        continue;
      }

      if (rawStringHashes >= 0) {
        if (ch === '"') {
          let hashes = 0;
          while (j + 1 + hashes < line.length && line[j + 1 + hashes] === "#") hashes += 1;
          if (hashes >= rawStringHashes) {
            j += rawStringHashes;
            rawStringHashes = -1;
          }
        }
        continue;
      }

      if (inString) {
        if (stringEscaped) {
          stringEscaped = false;
        } else if (ch === "\\") {
          stringEscaped = true;
        } else if (ch === '"') {
          inString = false;
        }
        continue;
      }

      if (ch === "/" && next === "/") break;
      if (ch === "/" && next === "*") {
        blockCommentDepth += 1;
        j += 1;
        continue;
      }

      // Raw string literal (`r"..."`, `r#"..."#`, `br#"..."#`)
      const prevChar = j > 0 ? line[j - 1] : "";
      if (!/[A-Za-z0-9_]/.test(prevChar)
          && (ch === "r" || (ch === "b" && next === "r"))
          && (ch === "r" || line[j + 2] === "#" || line[j + 2] === '"')) {
        let k = ch === "b" ? j + 2 : j + 1;
        let hashes = 0;
        while (k < line.length && line[k] === "#") {
          hashes += 1;
          k += 1;
        }
        if (line[k] === '"') {
          rawStringHashes = hashes;
          j = k;
          continue;
        }
      }

      if (ch === '"') {
        inString = true;
        stringEscaped = false;
        continue;
      }

      // Char literal vs lifetime (`'a`)
      if (ch === "'") {
        if (next === "\\") {
          let k = j + 2;
          while (k < line.length && line[k] !== "'") {
            if (line[k] === "\\") k += 2;
            else k += 1;
          }
          if (line[k] === "'") {
            j = k;
            continue;
          }
        } else if (next !== undefined && line[j + 2] === "'") {
          j += 2;
          continue;
        }
      }

      if (activeCfgTestDepth < 0 && !pendingCfgTest && line.slice(j).startsWith("#[cfg(test)]")) {
        pendingCfgTest = true;
        j += "#[cfg(test)]".length - 1;
        continue;
      }

      if (ch === "{") {
        braceDepth += 1;
        if (pendingCfgTest) {
          activeCfgTestDepth = braceDepth;
          pendingCfgTest = false;
          testLines.add(i);
        }
      } else if (ch === "}") {
        if (activeCfgTestDepth >= 0 && braceDepth === activeCfgTestDepth) {
          activeCfgTestDepth = -1;
        }
        braceDepth = Math.max(0, braceDepth - 1);
      } else if (ch === ";" && pendingCfgTest) {
        pendingCfgTest = false;
      }
    }
  }
  return testLines;
}

export function scanPublicContent({
  relPath,
  content,
  extraDenylist = [],
  checkPersonalLeaks = true,
  checkTestWorkersDev = !String(relPath || "").endsWith(".rs"),
}) {
  const findings = [];
  const lines = String(content || "").split(/\r?\n/);
  const normalizedDenylist = extraDenylist.map((item) => String(item || "").trim()).filter(Boolean);
  const pinnedHashes = PINNED_LEGACY_FIXTURE_LINE_HASHES.get(relPath) || null;
  const pureTestPath = isTestFixtureSourcePath(relPath);
  const cfgTestLines = findRustCfgTestLineSet(relPath, lines);

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const lineNo = i + 1;
    const allowSyntheticTestMail = pureTestPath || cfgTestLines.has(i);
    const lineHash = pinnedHashes
      ? createHash("sha256").update(line.trim(), "utf8").digest("hex")
      : null;
    const isPinnedLegacyLine = Boolean(lineHash && pinnedHashes.has(lineHash));

    for (const [category, pattern] of SECRET_PATTERNS) {
      if (pattern.test(line)) {
        findings.push({ file: relPath, line: lineNo, category });
      }
    }

    if (checkPersonalLeaks) {
      for (const match of line.matchAll(HOME_PATH_RE)) {
        const user = String(match[1] || "").toLowerCase();
        if (!SAFE_HOME_USERS.has(user) && !isPinnedLegacyLine) {
          findings.push({ file: relPath, line: lineNo, category: "personal_home_path" });
        }
      }

      for (const match of line.matchAll(EMAIL_RE)) {
        const localPart = String(match[1] || "").toLowerCase();
        const domain = String(match[2] || "").toLowerCase();
        const allowedProd = SAFE_PROD_EMAIL_DOMAINS.has(domain);
        const allowedFixture = allowSyntheticTestMail
          && SAFE_TEST_FIXTURE_EMAIL_DOMAINS.has(domain)
          && (SAFE_PROD_EMAIL_DOMAINS.has(domain)
            || SAFE_TEST_FIXTURE_LOCALPARTS.has(localPart)
            || /^(?:user|acct|test|member|owner|alice|bob)[0-9_.-]*$/.test(localPart));
        if (!allowedProd && !allowedFixture && !isPinnedLegacyLine) {
          findings.push({ file: relPath, line: lineNo, category: "non_example_email" });
        }
      }
    }

    for (const token of normalizedDenylist) {
      if (line.includes(token)) {
        findings.push({ file: relPath, line: lineNo, category: "env_denylist_match" });
      }
    }

    if (!allowSyntheticTestMail || checkTestWorkersDev) {
      for (const match of line.matchAll(WORKERS_DEV_RE)) {
        const sub = String(match[1] || "").toLowerCase();
        const allowedSub = ALLOWED_WORKERS_DEV_SUBDOMAINS.has(sub)
          || (allowSyntheticTestMail && ALLOWED_WORKERS_DEV_TEST_FIXTURE_SUBDOMAINS.has(sub));
        if (!allowedSub) {
          findings.push({ file: relPath, line: lineNo, category: "non_example_workers_dev" });
        }
      }
    }

    if (relPath === "README.md" || relPath === "README.zh-CN.md" || relPath.startsWith("docs/") || relPath.startsWith("site/")) {
      for (const [category, pattern] of PUBLIC_DOC_PRICING_PATTERNS) {
        if (pattern.test(line)) {
          findings.push({ file: relPath, line: lineNo, category });
        }
      }
    }
  }

  return findings;
}

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i += 1) {
    let c = i;
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) !== 0 ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    }
    table[i] = c >>> 0;
  }
  return table;
})();

export function crc32Ieee(bytes) {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i += 1) {
    crc = CRC32_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export function readZipEntriesStrict(zipBytes) {
  const localEntries = new Map();
  const localMeta = new Map();
  let offset = 0;
  while (offset + 4 <= zipBytes.length && zipBytes.readUInt32LE(offset) === 0x04034b50) {
    assert.ok(offset + 30 <= zipBytes.length, "truncated local file header");
    const flags = zipBytes.readUInt16LE(offset + 6);
    assert.equal(flags & 0x0008, 0, "data-descriptor streaming zip headers are forbidden in deterministic archives");
    const method = zipBytes.readUInt16LE(offset + 8);
    const crc32 = zipBytes.readUInt32LE(offset + 14);
    const compressedSize = zipBytes.readUInt32LE(offset + 18);
    const uncompressedSize = zipBytes.readUInt32LE(offset + 22);
    const nameLen = zipBytes.readUInt16LE(offset + 26);
    const extraLen = zipBytes.readUInt16LE(offset + 28);
    const nameStart = offset + 30;
    const dataStart = nameStart + nameLen + extraLen;
    assert.ok(dataStart + compressedSize <= zipBytes.length, "truncated local entry payload");
    const name = zipBytes.subarray(nameStart, nameStart + nameLen).toString("utf8");
    assert.equal(localEntries.has(name), false, `duplicate local zip entry: ${name}`);
    const raw = zipBytes.subarray(dataStart, dataStart + compressedSize);
    let body;
    if (method === 0) {
      body = raw;
    } else if (method === 8) {
      body = inflateRawSync(raw);
    } else {
      throw new Error(`unsupported zip compression method ${method} for ${name}`);
    }
    assert.equal(body.length, uncompressedSize, `uncompressed size mismatch for ${name}`);
    assert.equal(crc32Ieee(body), crc32, `payload CRC-32 mismatch for ${name}`);
    localEntries.set(name, body);
    localMeta.set(name, { method, crc32, compressedSize, uncompressedSize, headerOffset: offset });
    offset = dataStart + compressedSize;
  }

  // Locate End of Central Directory (0x06054b50) and verify Central Directory (0x02014b50)
  let eocdOffset = -1;
  for (let p = zipBytes.length - 22; p >= Math.max(0, zipBytes.length - 65557); p -= 1) {
    if (zipBytes.readUInt32LE(p) === 0x06054b50) {
      eocdOffset = p;
      break;
    }
  }
  assert.ok(eocdOffset >= offset, "missing End of Central Directory record");
  const eocdCommentLen = zipBytes.readUInt16LE(eocdOffset + 20);
  assert.equal(
    eocdOffset + 22 + eocdCommentLen,
    zipBytes.length,
    "EOCD comment length does not match archive tail",
  );
  const expectedCount = zipBytes.readUInt16LE(eocdOffset + 10);
  const cdSize = zipBytes.readUInt32LE(eocdOffset + 12);
  const cdOffset = zipBytes.readUInt32LE(eocdOffset + 16);
  assert.equal(cdOffset, offset, "central directory must immediately follow local entries");
  assert.equal(cdOffset + cdSize, eocdOffset, "central directory size must match EOCD offset");

  const centralNames = new Set();
  let cdCursor = cdOffset;
  while (cdCursor < eocdOffset) {
    assert.ok(cdCursor + 46 <= eocdOffset, "truncated central directory header");
    assert.equal(zipBytes.readUInt32LE(cdCursor), 0x02014b50, "invalid central directory signature");
    const method = zipBytes.readUInt16LE(cdCursor + 10);
    const crc32 = zipBytes.readUInt32LE(cdCursor + 16);
    const compressedSize = zipBytes.readUInt32LE(cdCursor + 20);
    const uncompressedSize = zipBytes.readUInt32LE(cdCursor + 24);
    const nameLen = zipBytes.readUInt16LE(cdCursor + 28);
    const extraLen = zipBytes.readUInt16LE(cdCursor + 30);
    const commentLen = zipBytes.readUInt16LE(cdCursor + 32);
    assert.ok(
      cdCursor + 46 + nameLen + extraLen + commentLen <= eocdOffset,
      "central directory variable fields overflow EOCD boundary",
    );
    const localHeaderOffset = zipBytes.readUInt32LE(cdCursor + 42);
    const name = zipBytes.subarray(cdCursor + 46, cdCursor + 46 + nameLen).toString("utf8");
    assert.equal(centralNames.has(name), false, `duplicate central directory entry: ${name}`);
    centralNames.add(name);
    const meta = localMeta.get(name);
    assert.ok(meta, `central directory entry missing local header: ${name}`);
    assert.deepEqual(
      { method, crc32, compressedSize, uncompressedSize, headerOffset: localHeaderOffset },
      meta,
      `central directory metadata mismatch for ${name}`,
    );
    cdCursor += 46 + nameLen + extraLen + commentLen;
  }
  assert.equal(cdCursor, eocdOffset, "central directory cursor did not end at EOCD");
  assert.equal(centralNames.size, expectedCount, "central directory entry count mismatch");
  assert.equal(localEntries.size, centralNames.size, "local vs central entry count mismatch");

  return localEntries;
}

test("user verifies brand.toml constants match extension and desktop tray | Given brand.toml as the single source of truth | When checking extension/manifest.json, extension/local-auth.js, extension/mmmux-dual-engine.js, and desktop/mmmux-tray/nsh.json | Then display slug, bundle id, native host, managed MCP URL, and 2.0.0 version match", async () => {
  const brand = parseSimpleTomlTables(await read("brand.toml"));
  assert.equal(brand.brand.slug, "mmmux");
  assert.equal(brand.brand.display_name, "mmmux");
  assert.equal(brand.binaries.cli_primary, "mm");
  assert.equal(brand.binaries.cli_alias, "mmmux");
  assert.equal(brand.binaries.daemon, "mmmuxd");
  assert.equal(brand.identifiers.macos_app_bundle_id, "com.mmmux.app");
  assert.equal(brand.identifiers.service_identifier, "dev.mmmux.mmmuxd");
  assert.equal(brand.endpoints.mcp_endpoint, "https://app.mmmux.com/mcp");

  const brandVersion = brand.brand.version;
  const manifest = JSON.parse(await read("extension/manifest.json"));
  assert.equal(manifest.short_name, brand.brand.slug);
  assert.equal(manifest.version, brandVersion);
  assert.ok(manifest.name.startsWith(brand.brand.display_name));
  assert.ok(manifest.description.length <= 132);

  const background = await read("extension/background.js");
  const wake = await read("extension/content/wake.js");
  assert.ok(background.includes(`const H2W_SCRIPT_VERSION = "${brandVersion}";`));
  assert.ok(wake.includes(`const H2W_CONTENT_VERSION = "${brandVersion}";`));

  assert.equal(MMMUX_NATIVE_HOST, brand.identifiers.service_identifier);
  assert.equal(MMMUX_MANAGED_CLOUD_MCP_URL, brand.endpoints.mcp_endpoint);

  const nsh = JSON.parse(await read("desktop/mmmux-tray/nsh.json"));
  assert.equal(nsh.name, brand.brand.display_name);
  assert.equal(nsh.id, brand.identifiers.macos_app_bundle_id);
});

test("user reads synchronized bilingual mmmux v2.0 guides without drift or personal leaks | Given docs/i18n/en and zh-CN docs plus site-i18n catalog | When running i18n-doc-parity and inspecting required v2.0 topics | Then both locales match structurally and pass generic privacy checks", async () => {
  assert.ok(DOC_ORDER.includes("architecture"));
  assert.ok(NAV_GROUPS[0].slugs.includes("architecture"));

  const report = await checkLocale({
    root: ROOT,
    locale: "zh-CN",
    slugs: DOC_ORDER.map((s) => `${s}.md`),
  });
  assert.equal(formatReport("zh-CN", report), "", "zh-CN v2.0 docs drifted from en");

  for (const locale of LOCALES) {
    const brand = parseSimpleTomlTables(await read("brand.toml"));
    const brandVersion = brand.brand.version;
    const arch = await read(`docs/i18n/${locale}/architecture.md`);
    for (const token of [
      "https://app.mmmux.com/mcp",
      "dev.mmmux.mmmuxd",
      "backend_unavailable",
      "PostSendUnknownFailClosed",
    ]) {
      assert.ok(arch.includes(token), `${locale}/architecture.md missing ${token}`);
    }
    const ext = await read(`docs/i18n/${locale}/extension.md`);
    assert.ok(ext.includes(brandVersion) || ext.includes("26.1228"), `${locale}/extension.md missing version`);
    assert.ok(ext.includes("dev.mmmux.mmmuxd"), `${locale}/extension.md missing dev.mmmux.mmmuxd`);
    const mig = await read(`docs/i18n/${locale}/migration-and-troubleshooting.md`);
    assert.ok(mig.includes("~/.config/mmmux/"), `${locale}/migration-and-troubleshooting.md missing ~/.config/mmmux/`);

    for (const slug of DOC_ORDER) {
      const md = await read(`docs/i18n/${locale}/${slug}.md`);
      const findings = scanPublicContent({ relPath: `docs/i18n/${locale}/${slug}.md`, content: md });
      assert.deepEqual(findings, [], `privacy findings in ${locale}/${slug}.md: ${JSON.stringify(findings)}`);
    }
  }
});

test("user confirms public repository keeps closed-source cloud services and billing secrets excluded | Given all git-tracked files across the repository | When auditing Cargo manifests, source trees, workflows, and docs | Then zero closed-source packages or billing/cluster secrets exist and synthetic leaks are caught", async () => {
  const workspaceToml = await read("Cargo.toml");
  assert.doesNotMatch(workspaceToml, /mmmux-hub|mmmux-relayd|mmmux-cloud/);

  for (const forbiddenDir of [
    "crates/mmmux-hub",
    "crates/mmmux-relayd",
    "crates/mmmux-cloud",
    "services/mmmux-hub",
    "services/mmmux-relayd",
    "cloud",
  ]) {
    assert.equal(existsSync(path.join(ROOT, forbiddenDir)), false, `closed-source dir must not exist: ${forbiddenDir}`);
  }

  const extraDenylist = (process.env.MMMUX_PRIVACY_DENYLIST || "")
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);

  for (const htmlRel of ["site/index.html", "site/zh-CN/index.html"]) {
    const html = await read(htmlRel);
    assert.match(html, /Chrome MV3 (?:2\.0\.0|\d+\.\d+\.\d+)/, `${htmlRel} missing Chrome MV3 version`);
    assert.doesNotMatch(html, /\b(?:Windsurf|VS Code|Roo Code)\b/);
  }
  for (const locale of ["en", "zh-CN"]) {
    const clients = await read(`docs/i18n/${locale}/clients.md`);
    assert.doesNotMatch(clients, /\b(?:Windsurf|VS Code|Roo Code)\b/);
    assert.match(clients, /\bCline\b/);
  }

  const tracked = listTrackedFiles();
  assert.equal(tracked.includes("AGENTS.local.md"), false, "AGENTS.local.md must stay gitignored");

  const allFindings = [];
  for (const rel of tracked) {
    if (rel.endsWith("Cargo.toml")) {
      const manifestInfo = inspectCargoManifest(await read(rel));
      if (manifestInfo.malformed
          || (manifestInfo.hasPackage && !manifestInfo.packageName)
          || (!manifestInfo.hasWorkspace && !manifestInfo.packageName)) {
        allFindings.push({ file: rel, line: 1, category: "unparseable_cargo_manifest" });
      } else if (manifestInfo.packageName && CLOSED_SOURCE_PACKAGES.has(manifestInfo.packageName)) {
        allFindings.push({ file: rel, line: 1, category: "closed_source_cargo_package" });
      }
    }
    const rawBytes = await readFile(path.join(ROOT, rel));
    if (rawBytes.includes(0)) continue;
    const content = rawBytes.toString("utf8");
    allFindings.push(...scanPublicContent({ relPath: rel, content, extraDenylist, checkPersonalLeaks: true }));
  }

  assert.deepEqual(allFindings, [], `open-core audit findings: ${JSON.stringify(allFindings)}`);

  // Quote-aware TOML parser handles inline comments, spaced headers, quoted keys, dotted keys, unicode escapes, and multiline strings.
  assert.equal(parseCargoPackageName('[package]\nname = \'mmmux-hub\' # closed-source hub\nversion = "0.1.0"'), "mmmux-hub");
  assert.equal(parseCargoPackageName('[package]\nname = "mmmux-relayd" # regional relay\nversion = "0.1.0"'), "mmmux-relayd");
  assert.equal(parseCargoPackageName('[package]\nname = "mmmux-core" # public # crate\nversion = "2.0.0"'), "mmmux-core");
  assert.equal(parseCargoPackageName('[ package ]\n"name" = "mmmux-hub"\nversion = "0.1.0"'), "mmmux-hub");
  assert.equal(parseCargoPackageName('package.name = "mmmux-relayd"\npackage.version = "0.1.0"'), "mmmux-relayd");
  assert.equal(parseCargoPackageName('package = { name = "mmmux-cloud", version = "0.1.0" }'), "mmmux-cloud");
  assert.equal(parseCargoPackageName('[package]\nname = "\\u006dmmux-hub"\nversion = "0.1.0"'), "mmmux-hub");
  assert.equal(parseCargoPackageName('[package]\nname = "\\U0000006dmmux-relayd"\nversion = "0.1.0"'), "mmmux-relayd");
  assert.equal(parseCargoPackageName('[package]\nname = """\nmmmux-hub"""\nversion = "0.1.0"'), "mmmux-hub");
  assert.equal(parseCargoPackageName("[package]\nname = '''\nmmmux-cloud'''\nversion = \"0.1.0\""), "mmmux-cloud");
  const virtualWs = inspectCargoManifest('[ workspace ]\nmembers = ["crates/mmmux-core"]');
  assert.equal(virtualWs.hasWorkspace, true);
  assert.equal(virtualWs.hasPackage, false);
  assert.equal(virtualWs.packageName, null);
  const hybridMalformed = inspectCargoManifest('[workspace]\n[package]\nversion = "0.1.0"');
  assert.equal(hybridMalformed.hasWorkspace, true);
  assert.equal(hybridMalformed.hasPackage, true);
  assert.equal(hybridMalformed.packageName, null);

  // 扩 6: Quote/bracket-aware inline table splitting never splits on commas inside quotes and fails closed on malformed inline tables.
  assert.equal(
    parseCargoPackageName(`package = { name = "mmmux-hub", description = "foo, name = 'public'" }`),
    "mmmux-hub",
  );
  assert.equal(
    parseCargoPackageName(`package = { authors = ["Alice, Bob"], name = 'mmmux-relayd' }`),
    "mmmux-relayd",
  );
  const malformedInline = inspectCargoManifest('package = { name = "mmmux-core", bad_pair }');
  assert.equal(malformedInline.malformed, true);
  assert.equal(malformedInline.packageName, null);

  // 扩 5: Raw string r#"..."# inside #[cfg(test)] mod tests {} must NOT desync brace tracking and hide production leaks after the module.
  const prodAfterRawStringCfgTest = scanPublicContent({
    relPath: "crates/mmmux/src/synthetic_raw_string_check.rs",
    content: [
      "#[cfg(test)]",
      "mod tests {",
      '  const FIXTURE_EMAIL: &str = r#"alice@gmail.com"#;',
      "}",
      'const PROD_LEAK: &str = "alice@gmail.com";',
    ].join("\n"),
  });
  assert.deepEqual(
    prodAfterRawStringCfgTest.map((f) => [f.line, f.category]),
    [[5, "non_example_email"]],
  );

  // B1: checkTestWorkersDev catches non-example workers.dev subdomains inside #[cfg(test)] blocks while allowing example subdomains.
  const workerTestLeak = scanPublicContent({
    relPath: "crates/mmmux/src/synthetic_worker_check.rs",
    content: [
      "#[cfg(test)]",
      "mod tests {",
      `  const U1: &str = "https://${["mmmux-edge-host", "herdr-1234abcd", "workers.dev"].join(".")}";`,
      '  const U2: &str = "https://mmmux-edge-dev.example.workers.dev";',
      "}",
    ].join("\n"),
    checkTestWorkersDev: true,
  });
  assert.deepEqual(
    workerTestLeak.map((f) => [f.line, f.category]),
    [[3, "non_example_workers_dev"]],
  );

  // G8: Non-Rust test files (tests/**/*.mjs) scan workers.dev by default without needing checkTestWorkersDev: true.
  const jsTestWorkerLeak = scanPublicContent({
    relPath: "tests/synthetic-worker-leak.test.mjs",
    content: [
      `const bad = "https://${["private-edge", "deadbeef1234", "workers.dev"].join(".")}/mcp";`,
      'const ok = "https://my-worker.example.workers.dev/mcp";',
    ].join("\n"),
  });
  assert.deepEqual(
    jsTestWorkerLeak.map((f) => [f.line, f.category]),
    [[1, "non_example_workers_dev"]],
  );

  // Production code placed AFTER a closed #[cfg(test)] block must be scanned as production.
  const prodAfterClosedCfgTest = scanPublicContent({
    relPath: "crates/mmmux/src/synthetic_prod_check.rs",
    content: [
      "#[cfg(test)]",
      "mod tests { fn ok() {} }",
      `const PROD_LEAK: &str = "${["prod_person", "private-corp.invalid"].join("@")}";`,
    ].join("\n"),
  });
  assert.deepEqual(prodAfterClosedCfgTest.map((f) => f.category), ["non_example_email"]);

  const syntheticFindings = scanPublicContent({
    relPath: "docs/i18n/en/synthetic-fixture.md",
    content: [
      `mac=${["", "Users", "synthetic_owner", "work"].join("/")}`,
      `linux=${["", "home", "synthetic_linux_owner", "repo"].join("/")}`,
      `mail=${["synthetic_owner", "private-corp.invalid"].join("@")}`,
      `secret1=${["STRIPE", "SECRET"].join("_")}=1`,
      `secret2=${["MMMUX", "ADMIN", "SECRET"].join("_")}=1`,
      "custom=synthetic-private-token",
    ].join("\n"),
    extraDenylist: ["synthetic-private-token"],
  });
  assert.deepEqual(
    syntheticFindings.map((f) => f.category),
    [
      "personal_home_path",
      "personal_home_path",
      "non_example_email",
      "closed_source_env_secret",
      "closed_source_env_secret",
      "env_denylist_match",
    ],
  );
});

test("user packages a deterministic Chrome Web Store archive | Given the live extension directory | When packExtension runs twice and ZIP entries are parsed | Then both archives share SHA-256 and expose valid manifest and dual-engine files with verified CRC-32", async () => {
  const brand = parseSimpleTomlTables(await read("brand.toml"));
  const brandVersion = brand.brand.version;
  const outDirA = await mkdtemp(path.join(tmpdir(), "mmmux-rc1-store-pack-a-"));
  const outDirB = await mkdtemp(path.join(tmpdir(), "mmmux-rc1-store-pack-b-"));
  try {
    const first = await packExtension({ root: ROOT, outDir: outDirA, channel: "store" });
    const second = await packExtension({ root: ROOT, outDir: outDirB, channel: "store" });
    assert.notEqual(first.zipPath, second.zipPath);
    assert.equal(first.version, brandVersion);
    assert.equal(second.version, brandVersion);
    assert.equal(first.sha256, second.sha256);

    const bytesA = await readFile(first.zipPath);
    const bytesB = await readFile(second.zipPath);
    assert.equal(Buffer.compare(bytesA, bytesB), 0);
    assert.equal(createHash("sha256").update(bytesA).digest("hex"), first.sha256);

    const entriesA = readZipEntriesStrict(bytesA);
    const entriesB = readZipEntriesStrict(bytesB);
    assert.deepEqual([...entriesA.keys()].sort(), [...entriesB.keys()].sort());

    const packedManifest = JSON.parse(entriesA.get("manifest.json").toString("utf8"));
    assert.equal(packedManifest.version, brandVersion);
    assert.equal(packedManifest.short_name, "mmmux");
    assert.ok(entriesA.get("background.js").toString("utf8").includes(`const H2W_SCRIPT_VERSION = "${brandVersion}";`));
    assert.ok(entriesA.get("content/wake.js").toString("utf8").includes(`const H2W_CONTENT_VERSION = "${brandVersion}";`));
    assert.match(entriesA.get("mmmux-dual-engine.js").toString("utf8"), /MMMUX_MANAGED_CLOUD_MCP_URL/);
    assert.match(entriesA.get("control-center.js").toString("utf8"), /transitionHotUnlockState/);

    // Negative ZIP corruption self-checks: CRC mismatch, CD overflow, EOCD tail mismatch.
    const badCrc = Buffer.from(bytesA);
    const firstCrc = badCrc.readUInt32LE(14);
    badCrc.writeUInt32LE((firstCrc ^ 0xffffffff) >>> 0, 14);
    assert.throws(() => readZipEntriesStrict(badCrc), /CRC-32 mismatch/);

    const badEocdTail = Buffer.from(bytesA);
    const eocdPos = badEocdTail.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
    badEocdTail.writeUInt16LE(7, eocdPos + 20);
    assert.throws(() => readZipEntriesStrict(badEocdTail), /EOCD comment length/);

    const badCdOverflow = Buffer.from(bytesA);
    const cdOff = badCdOverflow.readUInt32LE(eocdPos + 16);
    badCdOverflow.writeUInt16LE(65000, cdOff + 32);
    assert.throws(() => readZipEntriesStrict(badCdOverflow), /overflow EOCD boundary/);
  } finally {
    await rm(outDirA, { recursive: true, force: true });
    await rm(outDirB, { recursive: true, force: true });
  }
});
