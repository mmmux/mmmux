---
version: "alpha"
name: "mmmux"
description: "Dark terminal-grade visual system for mmmux.com, app.mmmux.com, and the mmmux desktop companion."
colors:
  bg: "#0b0c0e"
  chrome: "#101216"
  panel: "#14161b"
  raised: "#1a1d24"
  text: "#f0f2f5"
  text-secondary: "#c2c7d0"
  muted: "#969ba5"
  inverse: "#0b0c0e"
  primary: "#5b9bff"
  working: "#5b9bff"
  done: "#3ecf8e"
  blocked: "#f2a33c"
  alert: "#ef5350"
  border: "rgba(255, 255, 255, 0.085)"
  border-strong: "rgba(255, 255, 255, 0.16)"
typography:
  h1:
    fontFamily: "Inter"
    fontSize: "2.75rem"
    fontWeight: "700"
    lineHeight: "1.08"
    letterSpacing: "-0.03em"
  h2:
    fontFamily: "Inter"
    fontSize: "1.5rem"
    fontWeight: "600"
    lineHeight: "1.25"
    letterSpacing: "-0.02em"
  body-md:
    fontFamily: "Inter"
    fontSize: "1rem"
    fontWeight: "400"
    lineHeight: "1.6"
  body-sm:
    fontFamily: "Inter"
    fontSize: "0.875rem"
    fontWeight: "400"
    lineHeight: "1.5"
  code:
    fontFamily: "JetBrains Mono"
    fontSize: "0.875rem"
    fontWeight: "500"
    lineHeight: "1.5"
rounded:
  sm: "6px"
  md: "12px"
  lg: "16px"
  pill: "9999px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
  xl: "24px"
  2xl: "32px"
motion:
  fast:
    duration: "140ms"
    timingFunction: "cubic-bezier(0.22, 1, 0.36, 1)"
  base:
    duration: "220ms"
    timingFunction: "cubic-bezier(0.22, 1, 0.36, 1)"
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.inverse}"
    rounded: "{rounded.md}"
    padding: "12px"
    height: "48px"
  button-approve:
    backgroundColor: "{colors.blocked}"
    textColor: "{colors.inverse}"
    rounded: "{rounded.md}"
    padding: "12px"
    height: "48px"
  card-panel:
    backgroundColor: "{colors.panel}"
    textColor: "{colors.text}"
    rounded: "{rounded.md}"
    padding: "16px"
  approval-card:
    backgroundColor: "{colors.panel}"
    textColor: "{colors.text}"
    rounded: "{rounded.md}"
    padding: "16px"
---

## Overview

`mmmux` uses a calm, high-contrast dark terminal aesthetic designed for both everyday AI users and power developers. Every surface prioritizes clarity, safety visibility, and sub-60-second onboarding over decorative chrome.

## Colors

- **Canvas (`#0b0c0e`) & Chrome (`#101216`)**: Deep matte obsidian foundation.
- **Panel (`#14161b`) & Raised (`#1a1d24`)**: Layered surfaces separated by crisp 1px hairlines (`rgba(255, 255, 255, 0.085)`), never glassmorphism or heavy drop shadows.
- **Primary / Working (`#5b9bff`)**: Interactive focus, active sessions, and primary actions.
- **Semantic Status Palette**:
  - **Done / Online (`#3ecf8e`)**: Connected devices, completed tasks, approved actions.
  - **Blocked / Approval Pending (`#f2a33c`)**: Human-in-the-loop approval cards, amber border emphasis, countdown state.
  - **Alert / Error (`#ef5350`)**: Denied actions, connection failures, destructive warnings.
- **Strict Contrast Discipline**: Solid `#5b9bff` and `#f2a33c` buttons MUST use dark ink `#0b0c0e` text (exceeding WCAG AA 4.5:1). Avoid `#666b75` for readable body or metadata copy on `#14161b` surfaces; use `#969ba5` or brighter.

## Typography

- **Primary UI Sans**: `Inter` with system fallbacks (`-apple-system`, `BlinkMacSystemFont`, `PingFang SC`, `Hiragino Sans`, `Microsoft YaHei`, `sans-serif`).
- **Monospace**: `JetBrains Mono` strictly for commands, file paths, device IDs, and countdown timers (`font-variant-numeric: tabular-nums`).
- Keep body copy to 3 clear scale steps (`h2`, `body-md`, `body-sm`), sentence-case labels, and body line length `<= 65ch`.

## Layout

- Maximum content width `1200px` on marketing pages; clean single-line navigation header (`56px–60px`).
- All interactive controls on touch and mobile viewports MUST maintain a minimum `48px` hit target.
- Mobile and narrow viewports collapse cleanly to single-column cards with zero horizontal overflow.

## Elevation & Depth

- Express hierarchy through surface luminance steps (`#0b0c0e` -> `#101216` -> `#14161b` -> `#1a1d24`) and 1px borders (`--border` / `--border-strong`).
- Avoid nested card-in-card cages and avoid translucent frosted glass backdrops.

## Shapes

- Standard card, panel, and button corner radius is **`12px`** (`--r: 12px`).
- Small inputs/badges use `6px`; status pills use `9999px`.
- Unify `web-console/theme/tokens.css` (`--mm-radius-md`) and `site/style.css` to adopt the canonical `12px` radius and dark token set.

## Motion & Micro-interaction

- Keep transitions brisk (`140ms–220ms`, `cubic-bezier(0.22, 1, 0.36, 1)`) and animate only explicit properties (`transform`, `opacity`, `border-color`) — never `transition: all`.
- Always honor `@media (prefers-reduced-motion: reduce)`.

## Voice & Content Strategy

- **Beginner-First Copy**: Lead with plain user benefits before internal engineering terms:
  - Say **"Folders AI can access" / 「允许 AI 访问的文件夹」** before `managed roots`.
  - Say **"Read-only free, no card required" / 「只读免费，不用绑卡」** before raw MCP tool names.
  - Keep self-hosting and relay architecture details in a dedicated developer/advanced section.
- **Pricing Honesty**: Give the Free tier equal visual weight alongside paid tiers. Never claim instant self-serve checkout is live until the billing pipeline is verified end-to-end.

## Components

- **Device Card**: Friendly machine name as primary heading, `device_id` as muted monospace subtitle, single semantic status pill. Global layout keeps exactly one `Sign Out` control.
- **Approval Card (`approval_pending`)**: Must feature an amber border (`#f2a33c`), explicit target machine name, plain-language action summary, live monospace countdown (`20s` inline hold -> `5m` single-use ticket), and clear keyboard-accessible Approve / Deny controls (`Enter` / `Esc`) with `aria-live` announcements.
- **Onboarding 3-Step Strip**: Shared mental model across homepage, console, and desktop app: (1) Install & auto-register device -> (2) Pick folder AI can access (read-only allowed by default) -> (3) One-click OAuth connect in AI client.

## Do's and Don'ts

- **Do** reserve semantic colors (`#5b9bff`, `#3ecf8e`, `#f2a33c`, `#ef5350`) strictly for live state and interaction — never for decorative flourishes.
- **Do** verify every page for WCAG AA contrast (`>= 4.5:1`), visible keyboard focus rings (`:focus-visible`), and `48px` minimum touch targets.
- **Don't** use frosted glass / atmospheric blur themes, decorative eyebrow kickers, fake `LIVE` dots, or nested bordered card cages.
- **Don't** drift tokens between `mmmux.com`, `app.mmmux.com`, and `site/style.css` — update `DESIGN.md` first and mirror to both repositories.
