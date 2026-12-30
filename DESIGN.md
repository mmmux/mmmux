---
version: 2.2.0-neutral
name: mmmux
description: Multi-Model × Multi-Machine Multiplexer (MM MUX). Neutral-First Semantic Design System — pure grayscale Light + Dark surfaces, restrained brand green for Primary CTA and key active states only, status soft tints <= 10% strictly inside Badge pills, and Geist / Geist Mono typography.
colors:
  primary: "#087f5b"
  on-primary: "#ffffff"
  accent: "#2563eb"
  light:
    canvas: "#f5f6f7"
    chrome: "#eef0f2"
    surface: "#ffffff"
    raised: "#f0f2f4"
    raised-hover: "#e6e9ec"
    border-subtle: "rgba(17, 24, 39, 0.08)"
    border-strong: "rgba(17, 24, 39, 0.16)"
    input-edge: "#d1d5db"
    text-primary: "#111315"
    text-secondary: "#525860"
    text-muted: "#7a828c"
    brand-primary: "#087f5b"
    brand-primary-hover: "#066a4c"
    brand-on-primary: "#ffffff"
    accent: "#2563eb"
    accent-soft: "rgba(37, 99, 235, 0.08)"
    logo: ["#2563eb", "#0891b2", "#0d9488", "#16a34a"]
  dark:
    canvas: "#0e1012"
    chrome: "#14171a"
    surface: "#181b1f"
    raised: "#20242a"
    raised-hover: "#282d35"
    border-subtle: "rgba(255, 255, 255, 0.08)"
    border-strong: "rgba(255, 255, 255, 0.16)"
    input-edge: "#2f353f"
    text-primary: "#f3f4f6"
    text-secondary: "#9ca3af"
    text-muted: "#6b7280"
    brand-primary: "#2fbf8f"
    brand-primary-hover: "#3ad19f"
    brand-on-primary: "#0b1210"
    accent: "#6ea8ff"
    accent-soft: "rgba(110, 168, 255, 0.10)"
    logo: ["#6ea8ff", "#38bdf8", "#2dd4bf", "#3ecf8e"]
  status:
    light:
      working: "#087f5b"
      working-soft: "rgba(8, 127, 91, 0.08)"
      done: "#16a34a"
      done-soft: "rgba(22, 163, 74, 0.08)"
      blocked: "#b45309"
      blocked-amber: "#f2a33c"
      blocked-soft: "rgba(180, 83, 9, 0.09)"
      alert: "#dc2626"
      alert-soft: "rgba(220, 38, 38, 0.08)"
    dark:
      working: "#2fbf8f"
      working-soft: "rgba(47, 191, 143, 0.10)"
      done: "#3ecf8e"
      done-soft: "rgba(62, 207, 142, 0.10)"
      blocked: "#f2a33c"
      blocked-amber: "#f2a33c"
      blocked-soft: "rgba(242, 163, 60, 0.10)"
      alert: "#ff6b6b"
      alert-soft: "rgba(255, 107, 107, 0.10)"
typography:
  display:
    fontFamily: Geist
    fontSize: 48px
    fontWeight: 650
    lineHeight: 1.08
    letterSpacing: -0.02em
  headline:
    fontFamily: Geist
    fontSize: 28px
    fontWeight: 600
    lineHeight: 1.2
    letterSpacing: -0.01em
  body:
    fontFamily: Geist
    fontSize: 16px
    fontWeight: 400
    lineHeight: 1.6
  label:
    fontFamily: Geist
    fontSize: 13px
    fontWeight: 500
    lineHeight: 1.4
  mono:
    fontFamily: Geist Mono
    fontSize: 13px
    fontWeight: 400
    lineHeight: 1.55
rounded:
  sm: 6px
  md: 12px
  lg: 16px
  full: 999px
spacing:
  xs: 4px
  sm: 8px
  md: 16px
  lg: 24px
  xl: 40px
  section: 96px
motion:
  hover:
    duration: 120ms
    timingFunction: ease-out
  reveal:
    duration: 320ms
    timingFunction: cubic-bezier(0.2, 0.7, 0.2, 1)
  approval-enter:
    duration: 220ms
    timingFunction: cubic-bezier(0.2, 0.9, 0.3, 1.04)
    feel: snappy
    bouncy: false
  queue-shift:
    duration: 200ms
    timingFunction: cubic-bezier(0.2, 0.8, 0.2, 1)
    layoutExplicit: true
  status-color:
    duration: 180ms
    timingFunction: cubic-bezier(0.2, 0.7, 0.2, 1)
    colorSpace: oklab
    paintOnly: true
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.on-primary}"
    rounded: "{rounded.md}"
  card:
    backgroundColor: "{colors.light.surface}"
    textColor: "{colors.light.text-primary}"
    rounded: "{rounded.md}"
---

# mmmux DESIGN.md — Neutral-First Semantic Design System

## 1. Overview

`mmmux` (`MM MUX` — *"Not a terminal. Beyond terminal, beyond multiplexer."*) unifies every product surface — desktop workbench & menu-bar tray (`mmmux.app` / `desktop/mmmux-tray`), cloud supervisor console (`app.mmmux.com` / `web-console/`), browser extension (`extension/`), and companion surfaces — onto the **Neutral-First Semantic Design System (`2.2.0-neutral`)**.

Two audiences share one interface: non-technical users see calm neutral surfaces, plain language, and one obvious next step; engineers see exact machine names, paths, and primitives one layer down in monospace. Never make the first audience decode the second audience's vocabulary to finish onboarding.

This file is the **single source of truth** for cross-surface color, typography, radius, spacing, and motion tokens. Running `node scripts/sync-design-tokens.mjs --write` generates and synchronizes:
- `desktop/mmmux-tray/ui/tokens.ts` (NSH desktop tray & workbench)
- `extension/theme/tokens.css` (Browser extension control center, options, side panel, and HUD)
- `mmmux-cloud/web-console/theme/tokens.css` (Web console)
- `contracts/mmmux-v2-shared-contract.json` (`design_tokens` mirror across both repositories)

CI enforces zero drift via `node scripts/sync-design-tokens.mjs --check`.

## 2. Colors

All large surfaces are **pure neutral grayscale** with zero green tinting. Depth comes from clean tonal contrast between canvas, chrome, surface, and raised layers plus hairline borders.

| Semantic Token | Light Mode | Dark Mode | Usage Rule |
| --- | --- | --- | --- |
| `--mm-bg-canvas` | `#f5f6f7` | `#0e1012` | App shell / page background |
| `--mm-bg-chrome` | `#eef0f2` | `#14171a` | Sidebar / toolbar / rail |
| `--mm-bg-surface` | `#ffffff` | `#181b1f` | Cards, panels, modals |
| `--mm-bg-raised` | `#f0f2f4` | `#20242a` | Secondary buttons, raised chips |
| `--mm-bg-raised-hover` | `#e6e9ec` | `#282d35` | Raised hover state |
| `--mm-border-subtle` | `rgba(17, 24, 39, 0.08)` | `rgba(255, 255, 255, 0.08)` | Hairline dividers & card borders |
| `--mm-border-strong` | `rgba(17, 24, 39, 0.16)` | `rgba(255, 255, 255, 0.16)` | Inputs, focused borders |
| `--mm-text-primary` | `#111315` | `#f3f4f6` | Primary headings & body copy |
| `--mm-text-secondary` | `#525860` | `#9ca3af` | Secondary labels & metadata |
| `--mm-text-muted` | `#7a828c` | `#6b7280` | Timestamps & placeholders |
| `--mm-brand-primary` | `#087f5b` | `#2fbf8f` | Restrained: Primary CTA fill & key active indicator ONLY |
| `--mm-brand-primary-hover` | `#066a4c` | `#3ad19f` | Primary CTA hover |
| `--mm-brand-on-primary` | `#ffffff` | `#0b1210` | Text/icon on Primary CTA |
| `--mm-accent` | `#2563eb` | `#6ea8ff` | Informational links & category highlights |
| `--mm-status-working` | `#087f5b` | `#2fbf8f` | Active working dot / badge text ONLY |
| `--mm-status-done` | `#16a34a` | `#3ecf8e` | Completed state dot / badge text ONLY |
| `--mm-status-blocked` | `#b45309` | `#f2a33c` | `Needs input` / approval amber dot / badge text ONLY |
| `--mm-status-alert` | `#dc2626` | `#ff6b6b` | Error / Kill Switch red dot / badge text ONLY |

- **Brand green restraint**: `#087f5b` (Light) and `#2fbf8f` (Dark) are reserved strictly for Primary CTA fills and key active state indicators. Never tint shells, sidebars, cards, or table chrome with green.
- **Status soft tints (`<= 10%` opacity, Badge-only)**: Status soft tints (`working-soft`, `done-soft`, `blocked-soft`, `alert-soft`) MUST stay at `<= 10%` alpha and appear strictly inside compact `Badge` pills — never across full card backgrounds, full row fills, or thick decorative borders.
- **Blocked amber canonical edge**: `#f2a33c` remains the canonical `needs_input_border_color` in `contracts/mmmux-v2-shared-contract.json` for pin-top pending approvals.
- **Brand mark**: 4-arch gradient mark (`#2563eb → #0891b2 → #0d9488 → #16a34a` in Light; `#6ea8ff → #38bdf8 → #2dd4bf → #3ecf8e` in Dark).

## 3. Typography

`Geist` for display, UI, and prose (falling back to `-apple-system`, `PingFang SC`, `Hiragino Sans GB`, `Noto Sans SC`); `Geist Mono` (falling back to `SF Mono`, `JetBrains Mono`, `Menlo`) strictly where a machine is speaking (CLI commands, device names, paths, tool calls, latencies). Two font families maximum. Nothing above the fold under `13px`. Comparable numbers (latency, countdowns, quotas) always use `tabular-nums`.

## 4. Layout

Max content width `1200px`; section rhythm `96px` desktop, `64px` mobile. Onboarding is a single column with one primary action per screen and a visible progress indicator; the three-step promise (`install → pick folder → allow`) stays three screens or fewer. Free read-only mode is presented with equal visual weight and "no card required" stated upfront.

Device and supervisor views group items by `Needs input` (pinned top with `#f2a33c` accent edge) → `Working` → `Done`, using keyed incremental DOM updates (`data-mm-key`) to avoid full-table re-renders.

## 5. Elevation & Depth

Hierarchy is driven by neutral surface steps (`canvas` → `chrome` → `surface` → `raised`) and crisp `1px` hairline borders (`--mm-border-subtle` / `--mm-border-strong`). Elevated overlays (approval cards, command palette, floating menus) use subtle neutral shadows (`rgba(17, 24, 39, ...)` in Light; deep black alpha in Dark) rather than decorative glassmorphism or colored glows.

## 6. Shapes

Radii: `12px` (`--r-md`) default for cards and buttons, `6px` (`--r-sm`) for chips and inputs, `16px` (`--r-lg`) for stage/hero panels, `999px` (`--r-full`) for status pills. Status pills always pair color with a text label.

## 7. Motion & Micro-interaction

Motion explains state change, it does not decorate: `120ms` hover, `320ms` reveal, plus three canonical tokens synced with `contracts/mmmux-v2-shared-contract.json`:
- `approval-enter` (`220ms cubic-bezier(0.2, 0.9, 0.3, 1.04)`): Snappy slight settle for incoming approval cards (never bouncy), decoupled from the approval state machine so Allow/Deny clicks are never blocked.
- `queue-shift` (`200ms cubic-bezier(0.2, 0.8, 0.2, 1)`): Explicit opt-in layout shift when approval queues or device rows reorder or remove.
- `status-color` (`180ms cubic-bezier(0.2, 0.7, 0.2, 1)`): Paint-only Oklab color interpolation (`background-color`, `border-color`, `color`) for `working` → `done` → `blocked` transitions.

Paint-only transitions are the default; layout animations require explicit opt-in. Countdown text follows the daemon deadline linearly in whole seconds. Respect `prefers-reduced-motion`. No scroll-jacking, no parallax on onboarding, and no full-screen stagger/fireworks on initial load.

## 8. Voice & Content Strategy

- **Plain first, exact second**: *"允许 AI 访问的文件夹"* before *"managed roots"*, *"只读免费，不用绑卡"* before tool names. Never claim an upgrade or checkout flow works until verified end to end.
- **Approval clarity**: Approval copy always answers **which computer** (`device_name`), **where to click** (`guard_panel_hint`), and **how long is left** (`expires_in_seconds`).
- **Trust co-location**: Authorization scope, validity/TTL (`20s` hold → `5 min` ticket; OAuth `24h` / `90d`), "Revoke All Trust", and Kill Switch remain co-located on the same surface.

## 9. Components

Six standard base components share one semantic prop contract across NSH (`desktop/mmmux-tray`), Web Console (`web-console/`), and Extension (`extension/`):
- **`Button`**: `primary` (brand green), `secondary` (neutral), `ghost`, `danger` (alert); brand green appears ONLY on `variant="primary"`.
- **`Switch`**: `checked`, `disabled`, `tone="brand"|"danger"`.
- **`Card`**: Neutral surface with hairline `--mm-border-subtle`; zero colored borders or tinted backgrounds.
- **`Badge`**: `tone="neutral"|"working"|"done"|"blocked"|"alert"`, `dot`; the ONLY container allowed to carry `<= 10%` status soft tints.
- **`ApprovalCard`**: Unified Decision Gate and Tier-3 approval card with `deviceName`, `riskLevel`, `expiresInSec`, `onApprove`, `onDeny`, and `onSelectOption`.
- **`SessionRow`**: Unified list/tree row for Left Radar, `SessionGraph`, Web Console `/supervisor`, and Extension sidebar.

## 10. Do's and Don'ts

- **Do** run `node scripts/sync-design-tokens.mjs --write` after editing `DESIGN.md`, and verify `--check` passes across both repositories.
- **Do** enforce WCAG AA contrast across both Light and Dark modes, `48px` minimum interactive targets on native approval actions, and visible `:focus-visible` keyboard rings.
- **Do** keep `DESIGN.md` and `contracts/mmmux-v2-shared-contract.json` byte-for-byte identical between `mmmux` and `mmmux-cloud`.
- **Don't** introduce green-tinted large surfaces, neon/purple AI gradients, heavy card-wall borders, stock glassmorphism (`backdrop-filter`), or a third font family.
- **Don't** flood cards or full list rows with opaque status tint fills; keep status soft tints `<= 10%` opacity and inside `Badge` pills.
- **Don't** build an embedded agent harness, model aggregator, local memory store, embedded wrapper browser, custom GPU UI engine, or five-platform native apps simultaneously.
