#!/usr/bin/env node
/**
 * Deterministic Design Token synchronizer & drift checker (`DESIGN.md` -> 3 surfaces + shared contract).
 *
 * Usage:
 *   node scripts/sync-design-tokens.mjs --write [--cloud-dir <path>]
 *   node scripts/sync-design-tokens.mjs --check [--cloud-dir <path>]
 *
 * Zero external dependencies. Enforces:
 * - DESIGN.md version === "2.2.0-neutral"
 * - All status `*-soft` rgba tints have alpha <= 0.10 (10%)
 * - Zero legacy green-tinted surface hexes in generated outputs or cloud components.css
 * - Byte-for-byte parity across desktop/mmmux-tray/ui/tokens.ts, extension/theme/tokens.css,
 *   mmmux-cloud/web-console/theme/tokens.css, DESIGN.md, and contracts/mmmux-v2-shared-contract.json.
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, "..");
const EXPECTED_VERSION = "2.2.0-neutral";

const FORBIDDEN_GREEN_SURFACE_HEXES = [
  "#f4f7f5",
  "#eaf1ee",
  "#dfeae5",
  "#cbd6d1",
  "#10201b",
  "#5f716a",
  "#7a8b84",
  "#0a1512",
  "#0e1d18",
  "#162a24",
  "#1d362e",
  "#284239",
  "#edf5f1",
  "#9db4aa",
  "#7e968b",
  "#eff3f1",
  "#f7f9f8",
  "#08110e",
  "#0c1814",
  "#12231e",
  "#0e1c18",
  "#e3f4ee",
  "#e5f6eb",
  "#122d24",
  "#122f22",
];

function parseArgs(argv) {
  let mode = null;
  let cloudDir = process.env.MMMUX_CLOUD_DIR || null;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--write") {
      if (mode && mode !== "write") throw new Error("cannot combine --write and --check");
      mode = "write";
    } else if (arg === "--check") {
      if (mode && mode !== "check") throw new Error("cannot combine --write and --check");
      mode = "check";
    } else if (arg === "--cloud-dir") {
      cloudDir = argv[i + 1] || null;
      i += 1;
    } else if (arg.startsWith("--cloud-dir=")) {
      cloudDir = arg.slice("--cloud-dir=".length) || null;
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  if (!mode) mode = "check";
  return { mode, cloudDir };
}

function resolveCloudDir(explicit) {
  if (explicit) {
    const resolved = path.resolve(explicit);
    if (!existsSync(resolved)) {
      throw new Error(`--cloud-dir does not exist: ${resolved}`);
    }
    return resolved;
  }
  const candidates = [];
  if (path.basename(REPO_ROOT) === "wt-m1a-mmmux") {
    candidates.push(path.resolve(REPO_ROOT, "../wt-m1a-cloud"));
  }
  candidates.push(path.resolve(REPO_ROOT, "../mmmux-cloud"));
  for (const cand of candidates) {
    if (existsSync(path.join(cand, "web-console", "theme"))) {
      return cand;
    }
  }
  return null;
}

function parseScalar(raw) {
  const s = raw.trim();
  if (s === "true") return true;
  if (s === "false") return false;
  if (s === "null") return null;
  if (/^-?\d+(?:\.\d+)?$/.test(s)) return Number(s);
  if ((s.startsWith('"') && s.endsWith('"')) || (s.startsWith("'") && s.endsWith("'"))) {
    return s.slice(1, -1);
  }
  if (s.startsWith("[") && s.endsWith("]")) {
    const inner = s.slice(1, -1).trim();
    if (!inner) return [];
    const items = [];
    let cur = "";
    let quote = null;
    for (let i = 0; i < inner.length; i += 1) {
      const ch = inner[i];
      if (quote) {
        if (ch === quote) quote = null;
        else cur += ch;
      } else if (ch === '"' || ch === "'") {
        quote = ch;
      } else if (ch === ",") {
        items.push(parseScalar(cur));
        cur = "";
      } else {
        cur += ch;
      }
    }
    if (cur.trim()) items.push(parseScalar(cur));
    return items;
  }
  return s;
}

function parseFrontmatterYaml(md) {
  const m = md.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
  if (!m) throw new Error("DESIGN.md is missing YAML frontmatter");
  const lines = m[1].split(/\r?\n/);
  const root = {};
  const stack = [{ indent: -1, obj: root }];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (!line.trim() || line.trim().startsWith("#")) continue;
    const indent = line.match(/^ */)[0].length;
    if (indent % 2 !== 0) {
      throw new Error(`DESIGN.md frontmatter line ${i + 2} has odd indentation`);
    }
    const colonIdx = line.indexOf(":");
    if (colonIdx < 0) {
      throw new Error(`DESIGN.md frontmatter line ${i + 2} missing ':'`);
    }
    const key = line.slice(indent, colonIdx).trim();
    const rest = line.slice(colonIdx + 1).trim();

    while (stack.length > 1 && stack[stack.length - 1].indent >= indent) {
      stack.pop();
    }
    const parent = stack[stack.length - 1].obj;
    if (!rest) {
      const child = {};
      parent[key] = child;
      stack.push({ indent, obj: child });
    } else {
      parent[key] = parseScalar(rest);
    }
  }
  return root;
}

function requirePath(obj, dotPath) {
  let cur = obj;
  for (const part of dotPath.split(".")) {
    if (cur == null || typeof cur !== "object" || !(part in cur)) {
      throw new Error(`DESIGN.md missing required token: ${dotPath}`);
    }
    cur = cur[part];
  }
  return cur;
}

function assertAlphaCap(label, value) {
  const m = /^rgba\(\s*\d+\s*,\s*\d+\s*,\s*\d+\s*,\s*([0-9]*\.?[0-9]+)\s*\)$/.exec(value);
  if (!m) {
    throw new Error(`${label} must be an rgba(...) color with alpha <= 0.10, got: ${value}`);
  }
  const alpha = Number(m[1]);
  if (!Number.isFinite(alpha) || alpha > 0.1 + 1e-9 || alpha <= 0) {
    throw new Error(`${label} alpha ${alpha} violates <= 0.10 guardrail`);
  }
}

function validateTokens(fm) {
  if (fm.version !== EXPECTED_VERSION) {
    throw new Error(`DESIGN.md version must be "${EXPECTED_VERSION}", got "${fm.version}"`);
  }
  const required = [
    "colors.light.canvas",
    "colors.light.chrome",
    "colors.light.surface",
    "colors.light.raised",
    "colors.light.raised-hover",
    "colors.light.border-subtle",
    "colors.light.border-strong",
    "colors.light.input-edge",
    "colors.light.text-primary",
    "colors.light.text-secondary",
    "colors.light.text-muted",
    "colors.light.brand-primary",
    "colors.light.brand-primary-hover",
    "colors.light.brand-on-primary",
    "colors.light.accent",
    "colors.light.accent-soft",
    "colors.light.logo",
    "colors.dark.canvas",
    "colors.dark.chrome",
    "colors.dark.surface",
    "colors.dark.raised",
    "colors.dark.raised-hover",
    "colors.dark.border-subtle",
    "colors.dark.border-strong",
    "colors.dark.input-edge",
    "colors.dark.text-primary",
    "colors.dark.text-secondary",
    "colors.dark.text-muted",
    "colors.dark.brand-primary",
    "colors.dark.brand-primary-hover",
    "colors.dark.brand-on-primary",
    "colors.dark.accent",
    "colors.dark.accent-soft",
    "colors.dark.logo",
    "colors.status.light.working",
    "colors.status.light.working-soft",
    "colors.status.light.done",
    "colors.status.light.done-soft",
    "colors.status.light.blocked",
    "colors.status.light.blocked-amber",
    "colors.status.light.blocked-soft",
    "colors.status.light.alert",
    "colors.status.light.alert-soft",
    "colors.status.dark.working",
    "colors.status.dark.working-soft",
    "colors.status.dark.done",
    "colors.status.dark.done-soft",
    "colors.status.dark.blocked",
    "colors.status.dark.blocked-amber",
    "colors.status.dark.blocked-soft",
    "colors.status.dark.alert",
    "colors.status.dark.alert-soft",
    "rounded.sm",
    "rounded.md",
    "rounded.lg",
    "rounded.full",
    "motion.hover.duration",
    "motion.hover.timingFunction",
    "motion.reveal.duration",
    "motion.reveal.timingFunction",
    "motion.approval-enter.duration",
    "motion.approval-enter.timingFunction",
    "motion.queue-shift.duration",
    "motion.queue-shift.timingFunction",
    "motion.status-color.duration",
    "motion.status-color.timingFunction",
    "motion.status-color.colorSpace",
  ];
  for (const key of required) requirePath(fm, key);

  for (const mode of ["light", "dark"]) {
    for (const status of ["working-soft", "done-soft", "blocked-soft", "alert-soft"]) {
      assertAlphaCap(`colors.status.${mode}.${status}`, fm.colors.status[mode][status]);
    }
  }
}

function assertNoForbiddenHexes(label, content) {
  const lower = content.toLowerCase();
  const hits = FORBIDDEN_GREEN_SURFACE_HEXES.filter((hex) => lower.includes(hex));
  if (hits.length > 0) {
    throw new Error(`${label} contains forbidden green-tinted color(s): ${hits.join(", ")}`);
  }
}

function parseEasingArray(timingFunction) {
  const m = /cubic-bezier\(([^)]+)\)/.exec(timingFunction);
  if (!m) throw new Error(`expected cubic-bezier(...), got: ${timingFunction}`);
  return m[1].split(",").map((n) => Number(n.trim()));
}

function parseMs(duration) {
  const m = /^(\d+)ms$/.exec(String(duration));
  if (!m) throw new Error(`expected <N>ms duration, got: ${duration}`);
  return Number(m[1]);
}

function renderTrayTokensTs(fm) {
  const l = fm.colors.light;
  const d = fm.colors.dark;
  const sl = fm.colors.status.light;
  const sd = fm.colors.status.dark;
  const ae = fm.motion["approval-enter"];
  const qs = fm.motion["queue-shift"];
  const sc = fm.motion["status-color"];

  return `// AUTO-GENERATED by scripts/sync-design-tokens.mjs from DESIGN.md (${fm.version}).
// Do not edit directly. Run \`node scripts/sync-design-tokens.mjs --write\`.

export const DESIGN_TOKEN_VERSION = ${JSON.stringify(fm.version)} as const;

export const neutralTokens = {
  version: ${JSON.stringify(fm.version)},
  light: {
    canvas: ${JSON.stringify(l.canvas)},
    chrome: ${JSON.stringify(l.chrome)},
    surface: ${JSON.stringify(l.surface)},
    raised: ${JSON.stringify(l.raised)},
    raisedHover: ${JSON.stringify(l["raised-hover"])},
    borderSubtle: ${JSON.stringify(l["border-subtle"])},
    borderStrong: ${JSON.stringify(l["border-strong"])},
    inputEdge: ${JSON.stringify(l["input-edge"])},
    textPrimary: ${JSON.stringify(l["text-primary"])},
    textSecondary: ${JSON.stringify(l["text-secondary"])},
    textMuted: ${JSON.stringify(l["text-muted"])},
    brandPrimary: ${JSON.stringify(l["brand-primary"])},
    brandPrimaryHover: ${JSON.stringify(l["brand-primary-hover"])},
    brandOnPrimary: ${JSON.stringify(l["brand-on-primary"])},
    accent: ${JSON.stringify(l.accent)},
    accentSoft: ${JSON.stringify(l["accent-soft"])},
    logo: ${JSON.stringify(l.logo)},
    status: {
      working: ${JSON.stringify(sl.working)},
      workingSoft: ${JSON.stringify(sl["working-soft"])},
      done: ${JSON.stringify(sl.done)},
      doneSoft: ${JSON.stringify(sl["done-soft"])},
      blocked: ${JSON.stringify(sl.blocked)},
      blockedAmber: ${JSON.stringify(sl["blocked-amber"])},
      blockedSoft: ${JSON.stringify(sl["blocked-soft"])},
      alert: ${JSON.stringify(sl.alert)},
      alertSoft: ${JSON.stringify(sl["alert-soft"])},
    },
  },
  dark: {
    canvas: ${JSON.stringify(d.canvas)},
    chrome: ${JSON.stringify(d.chrome)},
    surface: ${JSON.stringify(d.surface)},
    raised: ${JSON.stringify(d.raised)},
    raisedHover: ${JSON.stringify(d["raised-hover"])},
    borderSubtle: ${JSON.stringify(d["border-subtle"])},
    borderStrong: ${JSON.stringify(d["border-strong"])},
    inputEdge: ${JSON.stringify(d["input-edge"])},
    textPrimary: ${JSON.stringify(d["text-primary"])},
    textSecondary: ${JSON.stringify(d["text-secondary"])},
    textMuted: ${JSON.stringify(d["text-muted"])},
    brandPrimary: ${JSON.stringify(d["brand-primary"])},
    brandPrimaryHover: ${JSON.stringify(d["brand-primary-hover"])},
    brandOnPrimary: ${JSON.stringify(d["brand-on-primary"])},
    accent: ${JSON.stringify(d.accent)},
    accentSoft: ${JSON.stringify(d["accent-soft"])},
    logo: ${JSON.stringify(d.logo)},
    status: {
      working: ${JSON.stringify(sd.working)},
      workingSoft: ${JSON.stringify(sd["working-soft"])},
      done: ${JSON.stringify(sd.done)},
      doneSoft: ${JSON.stringify(sd["done-soft"])},
      blocked: ${JSON.stringify(sd.blocked)},
      blockedAmber: ${JSON.stringify(sd["blocked-amber"])},
      blockedSoft: ${JSON.stringify(sd["blocked-soft"])},
      alert: ${JSON.stringify(sd.alert)},
      alertSoft: ${JSON.stringify(sd["alert-soft"])},
    },
  },
  rounded: {
    sm: ${JSON.stringify(fm.rounded.sm)},
    md: ${JSON.stringify(fm.rounded.md)},
    lg: ${JSON.stringify(fm.rounded.lg)},
    full: ${JSON.stringify(fm.rounded.full)},
  },
  spacing: {
    xs: ${JSON.stringify(fm.spacing.xs)},
    sm: ${JSON.stringify(fm.spacing.sm)},
    md: ${JSON.stringify(fm.spacing.md)},
    lg: ${JSON.stringify(fm.spacing.lg)},
    xl: ${JSON.stringify(fm.spacing.xl)},
    section: ${JSON.stringify(fm.spacing.section)},
  },
} as const;

export const porcelainTheme = {
  light: {
    surface: neutralTokens.light.canvas,
    chrome: neutralTokens.light.chrome,
    panel: neutralTokens.light.surface,
    raised: neutralTokens.light.raised,
    raisedHover: neutralTokens.light.raisedHover,
    border: neutralTokens.light.inputEdge,
    onSurface: neutralTokens.light.textPrimary,
    secondary: neutralTokens.light.textSecondary,
    muted: neutralTokens.light.textMuted,
    primary: neutralTokens.light.brandPrimary,
    primaryHover: neutralTokens.light.brandPrimaryHover,
    onPrimary: neutralTokens.light.brandOnPrimary,
    done: neutralTokens.light.status.done,
    warn: neutralTokens.light.status.blocked,
    blockedAmber: neutralTokens.light.status.blockedAmber,
    alert: neutralTokens.light.status.alert,
  },
  dark: {
    surface: neutralTokens.dark.canvas,
    chrome: neutralTokens.dark.chrome,
    panel: neutralTokens.dark.surface,
    raised: neutralTokens.dark.raised,
    raisedHover: neutralTokens.dark.raisedHover,
    border: neutralTokens.dark.inputEdge,
    onSurface: neutralTokens.dark.textPrimary,
    secondary: neutralTokens.dark.textSecondary,
    muted: neutralTokens.dark.textMuted,
    primary: neutralTokens.dark.brandPrimary,
    primaryHover: neutralTokens.dark.brandPrimaryHover,
    onPrimary: neutralTokens.dark.brandOnPrimary,
    done: neutralTokens.dark.status.done,
    warn: neutralTokens.dark.status.blocked,
    blockedAmber: neutralTokens.dark.status.blockedAmber,
    alert: neutralTokens.dark.status.alert,
  },
} as const;

export type ThemeMode = keyof typeof porcelainTheme;
export type Palette = (typeof porcelainTheme)[ThemeMode];

export const approvalAmber = neutralTokens.dark.status.blockedAmber;

export const motionTokens = {
  "approval-enter": { duration_ms: ${parseMs(ae.duration)}, easing: [${parseEasingArray(ae.timingFunction).join(", ")}], paint_only: true },
  "queue-shift": { duration_ms: ${parseMs(qs.duration)}, easing: [${parseEasingArray(qs.timingFunction).join(", ")}], paint_only: false },
  "status-color": { duration_ms: ${parseMs(sc.duration)}, easing: [${parseEasingArray(sc.timingFunction).join(", ")}], color_space: ${JSON.stringify(sc.colorSpace)}, paint_only: true },
} as const;
`;
}

function extensionThemeBlock(mode, palette, status, shadow) {
  return `  color-scheme: ${mode};

  /* Canonical Neutral-First Semantic Tokens (${EXPECTED_VERSION}) */
  --mm-bg-canvas: ${palette.canvas};
  --mm-bg-chrome: ${palette.chrome};
  --mm-bg-surface: ${palette.surface};
  --mm-bg-raised: ${palette.raised};
  --mm-bg-raised-hover: ${palette["raised-hover"]};
  --mm-border-subtle: ${palette["border-subtle"]};
  --mm-border-strong: ${palette["border-strong"]};
  --mm-text-primary: ${palette["text-primary"]};
  --mm-text-secondary: ${palette["text-secondary"]};
  --mm-text-muted: ${palette["text-muted"]};
  --mm-brand-primary: ${palette["brand-primary"]};
  --mm-brand-primary-hover: ${palette["brand-primary-hover"]};
  --mm-brand-on-primary: ${palette["brand-on-primary"]};
  --mm-status-working: ${status.working};
  --mm-status-working-soft: ${status["working-soft"]};
  --mm-status-done: ${status.done};
  --mm-status-done-soft: ${status["done-soft"]};
  --mm-status-blocked: ${status.blocked};
  --mm-status-blocked-soft: ${status["blocked-soft"]};
  --mm-status-alert: ${status.alert};
  --mm-status-alert-soft: ${status["alert-soft"]};

  /* Extension Compatibility Aliases */
  --bg: var(--mm-bg-canvas);
  --chrome: var(--mm-bg-chrome);
  --panel: var(--mm-bg-surface);
  --surface: var(--mm-bg-surface);
  --surface-soft: var(--mm-bg-canvas);
  --raised: var(--mm-bg-raised);
  --raised-hover: var(--mm-bg-raised-hover);
  --panel-2: var(--mm-bg-raised);
  --border: ${palette["input-edge"]};
  --line: var(--border);
  --text: var(--mm-text-primary);
  --ink: var(--mm-text-primary);
  --muted: var(--mm-text-secondary);
  --dim: var(--mm-text-muted);
  --primary: var(--mm-brand-primary);
  --primary-hover: var(--mm-brand-primary-hover);
  --primary-soft: var(--mm-status-working-soft);
  --on-primary: var(--mm-brand-on-primary);
  --accent: ${palette.accent};
  --accent-soft: ${palette["accent-soft"]};
  --working: var(--mm-status-working);
  --working-soft: var(--mm-status-working-soft);
  --done: var(--mm-status-done);
  --done-soft: var(--mm-status-done-soft);
  --blocked: var(--mm-status-blocked);
  --blocked-soft: var(--mm-status-blocked-soft);
  --danger: var(--mm-status-alert);
  --danger-soft: var(--mm-status-alert-soft);
  --err: var(--mm-status-alert);
  --err-soft: var(--mm-status-alert-soft);
  --ok: var(--mm-status-done);
  --ok-soft: var(--mm-status-done-soft);
  --work: var(--mm-status-blocked);
  --stale: var(--mm-text-muted);
  --logo-1: ${palette.logo[0]};
  --logo-2: ${palette.logo[1]};
  --logo-3: ${palette.logo[2]};
  --logo-4: ${palette.logo[3]};
  --float-shadow: ${shadow};`;
}

function renderExtensionTokensCss(fm) {
  const lightBlock = extensionThemeBlock("light", fm.colors.light, fm.colors.status.light, "0 2px 8px rgba(17, 24, 39, 0.08)");
  const darkBlock = extensionThemeBlock("dark", fm.colors.dark, fm.colors.status.dark, "0 4px 16px rgba(0, 0, 0, 0.34)");
  const indentedDark = darkBlock
    .split("\n")
    .map((line) => (line ? `  ${line}` : ""))
    .join("\n");

  return `/* AUTO-GENERATED by scripts/sync-design-tokens.mjs from DESIGN.md (${fm.version}).
 * Do not edit directly. Run \`node scripts/sync-design-tokens.mjs --write\`.
 */

:root {
  color-scheme: light dark;
  --mm-motion-hover: ${fm.motion.hover.duration} ${fm.motion.hover.timingFunction};
  --mm-motion-reveal: ${fm.motion.reveal.duration} ${fm.motion.reveal.timingFunction};
  --mm-motion-approval-enter: ${fm.motion["approval-enter"].duration} ${fm.motion["approval-enter"].timingFunction};
  --mm-motion-queue-shift: ${fm.motion["queue-shift"].duration} ${fm.motion["queue-shift"].timingFunction};
  --mm-motion-status-color: ${fm.motion["status-color"].duration} ${fm.motion["status-color"].timingFunction};
  --r-sm: ${fm.rounded.sm};
  --r-md: ${fm.rounded.md};
  --r-lg: ${fm.rounded.lg};
  --r-full: ${fm.rounded.full};
${lightBlock}
}

:root[data-theme="light"] {
  color-scheme: light;
}

:root[data-theme="dark"] {
${darkBlock}
}

@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
${indentedDark}
  }
}
`;
}

function renderWebConsoleTokensCss(fm) {
  const l = fm.colors.light;
  const d = fm.colors.dark;
  const sl = fm.colors.status.light;
  const sd = fm.colors.status.dark;

  return `/* AUTO-GENERATED by scripts/sync-design-tokens.mjs from DESIGN.md (${fm.version}).
 * Do not edit directly. Run \`node scripts/sync-design-tokens.mjs --write\`.
 * MM MUX (\`mmmux\`) Cloud Console — Neutral-First Dual-Theme Design Tokens
 * Zero external CDNs. Aligned with DESIGN.md (${fm.version}) & contracts/mmmux-v2-shared-contract.json.
 */

:root {
  color-scheme: light dark;

  /* Typography */
  --mm-font-sans: "Geist", "Helvetica Neue", Helvetica, -apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Noto Sans SC", sans-serif;
  --mm-font-mono: "Geist Mono", Menlo, "SF Mono", ui-monospace, Monaco, Consolas, monospace;

  /* Spacing & Layout */
  --mm-space-1: ${fm.spacing.xs};
  --mm-space-2: ${fm.spacing.sm};
  --mm-space-3: 12px;
  --mm-space-4: ${fm.spacing.md};
  --mm-space-5: 20px;
  --mm-space-6: ${fm.spacing.lg};
  --mm-space-8: 32px;
  --mm-sidebar-w: 248px;
  --mm-topbar-h: 56px;
  --mm-drawer-w: 440px;

  /* Radii (aligned with DESIGN.md: 12px default, 6px chips/inputs, 16px hero/overlays) */
  --mm-radius-sm: ${fm.rounded.sm};
  --mm-radius-md: ${fm.rounded.md};
  --mm-radius-lg: ${fm.rounded.lg};
  --mm-radius-xl: ${fm.rounded.lg};
  --mm-radius-pill: ${fm.rounded.full};

  /* Elevation & Motion */
  --mm-transition-fast: ${fm.motion.hover.duration} ${fm.motion.hover.timingFunction};
  --mm-transition-base: ${fm.motion.reveal.duration} ${fm.motion.reveal.timingFunction};
  --mm-motion-approval-enter: ${fm.motion["approval-enter"].duration} ${fm.motion["approval-enter"].timingFunction};
  --mm-motion-queue-shift: ${fm.motion["queue-shift"].duration} ${fm.motion["queue-shift"].timingFunction};
  --mm-motion-status-color: ${fm.motion["status-color"].duration} ${fm.motion["status-color"].timingFunction};

  /* Z-index Scale */
  --mm-z-base: 1;
  --mm-z-sticky: 20;
  --mm-z-drawer: 40;
  --mm-z-modal: 60;
  --mm-z-palette: 80;
  --mm-z-toast: 100;
}

/* Light Theme (Neutral Gray + Pure White) */
:root,
[data-theme="light"] {
  color-scheme: light;

  /* Canonical Neutral-First Semantic Tokens (${fm.version}) */
  --mm-bg-canvas: ${l.canvas};
  --mm-bg-chrome: ${l.chrome};
  --mm-bg-surface: ${l.surface};
  --mm-bg-raised: ${l.raised};
  --mm-bg-raised-hover: ${l["raised-hover"]};
  --mm-border-subtle: ${l["border-subtle"]};
  --mm-border-strong: ${l["border-strong"]};
  --mm-text-primary: ${l["text-primary"]};
  --mm-text-secondary: ${l["text-secondary"]};
  --mm-text-muted: ${l["text-muted"]};
  --mm-brand-primary: ${l["brand-primary"]};
  --mm-brand-primary-hover: ${l["brand-primary-hover"]};
  --mm-brand-on-primary: ${l["brand-on-primary"]};
  --mm-status-working: ${sl.working};
  --mm-status-working-soft: ${sl["working-soft"]};
  --mm-status-done: ${sl.done};
  --mm-status-done-soft: ${sl["done-soft"]};
  --mm-status-blocked: ${sl.blocked};
  --mm-status-blocked-soft: ${sl["blocked-soft"]};
  --mm-status-alert: ${sl.alert};
  --mm-status-alert-soft: ${sl["alert-soft"]};

  /* Legacy alias vars kept mapped to Neutral-First tokens */
  --surface: var(--mm-bg-canvas);
  --chrome: var(--mm-bg-chrome);
  --panel: var(--mm-bg-surface);
  --raised: var(--mm-bg-raised);
  --raised-hover: var(--mm-bg-raised-hover);
  --on-surface: var(--mm-text-primary);
  --muted: var(--mm-text-secondary);
  --dim: var(--mm-text-muted);
  --primary: var(--mm-brand-primary);
  --primary-hover: var(--mm-brand-primary-hover);
  --on-primary: var(--mm-brand-on-primary);
  --accent: ${l.accent};
  --working: var(--mm-status-working);
  --done: var(--mm-status-done);
  --blocked: var(--mm-status-blocked);
  --blocked-amber: ${sl["blocked-amber"]};
  --alert: var(--mm-status-alert);
  --input-edge: ${l["input-edge"]};
  --logo-1: ${l.logo[0]};
  --logo-2: ${l.logo[1]};
  --logo-3: ${l.logo[2]};
  --logo-4: ${l.logo[3]};
  --border: var(--mm-border-subtle);

  --bg: var(--mm-bg-canvas);
  --text: var(--mm-text-primary);

  --mm-bg-subtle: var(--mm-bg-chrome);
  --mm-bg-island: var(--mm-bg-surface);
  --mm-bg-elevated: var(--mm-bg-raised);
  --mm-bg-muted: var(--mm-bg-raised);
  --mm-bg-overlay: rgba(17, 24, 39, 0.34);

  --mm-border: var(--input-edge);
  --mm-border-island: var(--mm-border-subtle);

  --mm-text-dim: var(--mm-text-muted);
  --mm-text-inverse: var(--mm-brand-on-primary);

  --mm-accent: var(--mm-brand-primary);
  --mm-accent-hover: var(--mm-brand-primary-hover);
  --mm-accent-soft: color-mix(in oklab, var(--mm-brand-primary) 8%, transparent);
  --mm-accent-border: color-mix(in oklab, var(--mm-brand-primary) 26%, transparent);
  --mm-accent-fg: var(--mm-brand-primary);

  --mm-ok: var(--mm-status-done);
  --mm-ok-bg: color-mix(in oklab, var(--mm-status-done) 8%, transparent);
  --mm-ok-border: color-mix(in oklab, var(--mm-status-done) 26%, transparent);

  --mm-warn: var(--mm-status-blocked);
  --mm-warn-bg: color-mix(in oklab, var(--mm-status-blocked) 9%, transparent);
  --mm-warn-border: color-mix(in oklab, var(--mm-status-blocked) 28%, transparent);

  --mm-danger: var(--mm-status-alert);
  --mm-danger-bg: color-mix(in oklab, var(--mm-status-alert) 8%, transparent);
  --mm-danger-border: color-mix(in oklab, var(--mm-status-alert) 26%, transparent);

  --mm-info: var(--accent);
  --mm-info-bg: color-mix(in oklab, var(--accent) 8%, transparent);
  --mm-info-border: color-mix(in oklab, var(--accent) 26%, transparent);

  --mm-shadow-xs: 0 1px 2px rgba(17, 24, 39, 0.04);
  --mm-shadow-sm: 0 2px 8px rgba(17, 24, 39, 0.06);
  --mm-shadow-md: 0 12px 32px rgba(17, 24, 39, 0.09);
  --mm-shadow-lg: 0 24px 48px rgba(17, 24, 39, 0.14);
  --mm-focus-ring: 0 0 0 3px color-mix(in oklab, var(--accent) 28%, transparent);
}

/* Dark Theme (Neutral Dark Gray + Near-Black) */
[data-theme="dark"] {
  color-scheme: dark;

  /* Canonical Neutral-First Semantic Tokens (${fm.version}) */
  --mm-bg-canvas: ${d.canvas};
  --mm-bg-chrome: ${d.chrome};
  --mm-bg-surface: ${d.surface};
  --mm-bg-raised: ${d.raised};
  --mm-bg-raised-hover: ${d["raised-hover"]};
  --mm-border-subtle: ${d["border-subtle"]};
  --mm-border-strong: ${d["border-strong"]};
  --mm-text-primary: ${d["text-primary"]};
  --mm-text-secondary: ${d["text-secondary"]};
  --mm-text-muted: ${d["text-muted"]};
  --mm-brand-primary: ${d["brand-primary"]};
  --mm-brand-primary-hover: ${d["brand-primary-hover"]};
  --mm-brand-on-primary: ${d["brand-on-primary"]};
  --mm-status-working: ${sd.working};
  --mm-status-working-soft: ${sd["working-soft"]};
  --mm-status-done: ${sd.done};
  --mm-status-done-soft: ${sd["done-soft"]};
  --mm-status-blocked: ${sd.blocked};
  --mm-status-blocked-soft: ${sd["blocked-soft"]};
  --mm-status-alert: ${sd.alert};
  --mm-status-alert-soft: ${sd["alert-soft"]};

  /* Legacy alias vars kept mapped to Neutral-First tokens */
  --surface: var(--mm-bg-canvas);
  --chrome: var(--mm-bg-chrome);
  --panel: var(--mm-bg-surface);
  --raised: var(--mm-bg-raised);
  --raised-hover: var(--mm-bg-raised-hover);
  --on-surface: var(--mm-text-primary);
  --muted: var(--mm-text-secondary);
  --dim: var(--mm-text-muted);
  --primary: var(--mm-brand-primary);
  --primary-hover: var(--mm-brand-primary-hover);
  --on-primary: var(--mm-brand-on-primary);
  --accent: ${d.accent};
  --working: var(--mm-status-working);
  --done: var(--mm-status-done);
  --blocked: var(--mm-status-blocked);
  --blocked-amber: ${sd["blocked-amber"]};
  --alert: var(--mm-status-alert);
  --input-edge: ${d["input-edge"]};
  --logo-1: ${d.logo[0]};
  --logo-2: ${d.logo[1]};
  --logo-3: ${d.logo[2]};
  --logo-4: ${d.logo[3]};
  --border: var(--mm-border-subtle);

  --bg: var(--mm-bg-canvas);
  --text: var(--mm-text-primary);

  --mm-bg-subtle: var(--mm-bg-chrome);
  --mm-bg-island: var(--mm-bg-surface);
  --mm-bg-elevated: var(--mm-bg-raised);
  --mm-bg-muted: var(--mm-bg-raised);
  --mm-bg-overlay: rgba(0, 0, 0, 0.72);

  --mm-border: var(--input-edge);
  --mm-border-island: var(--mm-border-subtle);

  --mm-text-dim: var(--mm-text-muted);
  --mm-text-inverse: var(--mm-brand-on-primary);

  --mm-accent: var(--mm-brand-primary);
  --mm-accent-hover: var(--mm-brand-primary-hover);
  --mm-accent-soft: color-mix(in oklab, var(--mm-brand-primary) 10%, transparent);
  --mm-accent-border: color-mix(in oklab, var(--mm-brand-primary) 30%, transparent);
  --mm-accent-fg: var(--mm-brand-primary);

  --mm-ok: var(--mm-status-done);
  --mm-ok-bg: color-mix(in oklab, var(--mm-status-done) 10%, transparent);
  --mm-ok-border: color-mix(in oklab, var(--mm-status-done) 28%, transparent);

  --mm-warn: var(--mm-status-blocked);
  --mm-warn-bg: color-mix(in oklab, var(--mm-status-blocked) 10%, transparent);
  --mm-warn-border: color-mix(in oklab, var(--mm-status-blocked) 30%, transparent);

  --mm-danger: var(--mm-status-alert);
  --mm-danger-bg: color-mix(in oklab, var(--mm-status-alert) 10%, transparent);
  --mm-danger-border: color-mix(in oklab, var(--mm-status-alert) 30%, transparent);

  --mm-info: var(--accent);
  --mm-info-bg: color-mix(in oklab, var(--accent) 10%, transparent);
  --mm-info-border: color-mix(in oklab, var(--accent) 30%, transparent);

  --mm-shadow-xs: 0 1px 2px rgba(0, 0, 0, 0.28);
  --mm-shadow-sm: 0 2px 8px rgba(0, 0, 0, 0.36);
  --mm-shadow-md: 0 12px 32px rgba(0, 0, 0, 0.45);
  --mm-shadow-lg: 0 24px 56px rgba(0, 0, 0, 0.64);
  --mm-focus-ring: 0 0 0 3px color-mix(in oklab, var(--accent) 32%, transparent);
}

@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after {
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 0.01ms !important;
    scroll-behavior: auto !important;
  }
}
`;
}

function buildDesignTokensContractSlice(fm) {
  return {
    version: fm.version,
    status_soft_max_opacity: 0.1,
    brand_green_usage: "primary_cta_and_active_indicator_only",
    light: { ...fm.colors.light },
    dark: { ...fm.colors.dark },
    status: {
      light: { ...fm.colors.status.light },
      dark: { ...fm.colors.status.dark },
    },
  };
}

function syncOrCheckFile(mode, filePath, expectedContent, label, driftList) {
  if (mode === "write") {
    mkdirSync(path.dirname(filePath), { recursive: true });
    writeFileSync(filePath, expectedContent, "utf8");
    return;
  }
  if (!existsSync(filePath)) {
    driftList.push(`missing: ${label} (${filePath})`);
    return;
  }
  const actual = readFileSync(filePath, "utf8");
  if (actual !== expectedContent) {
    driftList.push(`drift: ${label} (${filePath})`);
  }
}

function main() {
  const { mode, cloudDir: explicitCloudDir } = parseArgs(process.argv.slice(2));
  const designPath = path.join(REPO_ROOT, "DESIGN.md");
  const designContent = readFileSync(designPath, "utf8");
  const fm = parseFrontmatterYaml(designContent);
  validateTokens(fm);

  const cloudDir = resolveCloudDir(explicitCloudDir);
  const trayTokensContent = renderTrayTokensTs(fm);
  const extTokensContent = renderExtensionTokensCss(fm);
  const webTokensContent = renderWebConsoleTokensCss(fm);

  assertNoForbiddenHexes("desktop/mmmux-tray/ui/tokens.ts", trayTokensContent);
  assertNoForbiddenHexes("extension/theme/tokens.css", extTokensContent);
  assertNoForbiddenHexes("web-console/theme/tokens.css", webTokensContent);

  const localContractPath = path.join(REPO_ROOT, "contracts", "mmmux-v2-shared-contract.json");
  const localContract = JSON.parse(readFileSync(localContractPath, "utf8"));
  localContract.design_tokens = buildDesignTokensContractSlice(fm);
  const contractContent = `${JSON.stringify(localContract, null, 2)}\n`;

  const drift = [];
  syncOrCheckFile(
    mode,
    path.join(REPO_ROOT, "desktop", "mmmux-tray", "ui", "tokens.ts"),
    trayTokensContent,
    "desktop/mmmux-tray/ui/tokens.ts",
    drift,
  );
  syncOrCheckFile(
    mode,
    path.join(REPO_ROOT, "extension", "theme", "tokens.css"),
    extTokensContent,
    "extension/theme/tokens.css",
    drift,
  );
  syncOrCheckFile(
    mode,
    localContractPath,
    contractContent,
    "contracts/mmmux-v2-shared-contract.json",
    drift,
  );

  if (cloudDir) {
    syncOrCheckFile(
      mode,
      path.join(cloudDir, "DESIGN.md"),
      designContent,
      "mmmux-cloud/DESIGN.md",
      drift,
    );
    syncOrCheckFile(
      mode,
      path.join(cloudDir, "web-console", "theme", "tokens.css"),
      webTokensContent,
      "mmmux-cloud/web-console/theme/tokens.css",
      drift,
    );
    syncOrCheckFile(
      mode,
      path.join(cloudDir, "contracts", "mmmux-v2-shared-contract.json"),
      contractContent,
      "mmmux-cloud/contracts/mmmux-v2-shared-contract.json",
      drift,
    );

    const cloudComponentsPath = path.join(cloudDir, "web-console", "theme", "components.css");
    if (existsSync(cloudComponentsPath)) {
      const componentsCss = readFileSync(cloudComponentsPath, "utf8");
      assertNoForbiddenHexes("mmmux-cloud/web-console/theme/components.css", componentsCss);
    }
  }

  if (mode === "check") {
    if (drift.length > 0) {
      console.error("Design token drift detected:");
      for (const item of drift) console.error(`  - ${item}`);
      process.exit(1);
    }
    const surfaceSummary = cloudDir
      ? "desktop/mmmux-tray, extension, mmmux-cloud/web-console, DESIGN.md, shared-contract"
      : "desktop/mmmux-tray, extension, shared-contract (mmmux-cloud not present)";
    console.log(`design-tokens check OK (${fm.version}): ${surfaceSummary}`);
    return;
  }

  console.log(
    `design-tokens synced (${fm.version})${cloudDir ? ` including cloud at ${cloudDir}` : " (local only)"}`,
  );
}

main();
