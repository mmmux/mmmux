---
version: 2.1.0-porcelain
name: mmmux
description: Multi-Model × Multi-Machine Multiplexer (MM MUX). Full-product-line convergence onto the Porcelain Dual-Theme Design System — flat, minimal-stroke Light + Dark surfaces, emerald working primary, status colors strictly for state, and Geist / Geist Mono typography.
colors:
  primary: "#087f5b"
  on-primary: "#ffffff"
  accent: "#2563eb"
  light:
    surface: "#f4f7f5"
    chrome: "#eaf1ee"
    panel: "#ffffff"
    raised: "#eaf1ee"
    raised-hover: "#dfeae5"
    on-surface: "#10201b"
    muted: "#5f716a"
    dim: "#7a8b84"
    input-edge: "#cbd6d1"
    primary: "#087f5b"
    primary-hover: "#066a4c"
    on-primary: "#ffffff"
    accent: "#2563eb"
    accent-soft: "#e8f0fe"
    logo: ["#2563eb", "#0891b2", "#0d9488", "#16a34a"]
  dark:
    surface: "#0a1512"
    chrome: "#0e1d18"
    panel: "#10201b"
    raised: "#162a24"
    raised-hover: "#1d362e"
    on-surface: "#edf5f1"
    muted: "#9db4aa"
    dim: "#7e968b"
    input-edge: "#284239"
    primary: "#2fbf8f"
    primary-hover: "#3ad19f"
    on-primary: "#0a1512"
    accent: "#6ea8ff"
    accent-soft: "#13253e"
    logo: ["#6ea8ff", "#38bdf8", "#2dd4bf", "#3ecf8e"]
  status:
    light:
      working: "#087f5b"
      working-soft: "#e3f4ee"
      done: "#16a34a"
      done-soft: "#e5f6eb"
      blocked: "#b45309"
      blocked-soft: "#fef3e2"
      alert: "#dc2626"
      alert-soft: "#fdeaea"
    dark:
      working: "#2fbf8f"
      working-soft: "#122d24"
      done: "#3ecf8e"
      done-soft: "#122f22"
      blocked: "#f2a33c"
      blocked-soft: "#2e2212"
      alert: "#ff6b6b"
      alert-soft: "#311717"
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
    backgroundColor: "{colors.light.panel}"
    textColor: "{colors.light.on-surface}"
    rounded: "{rounded.md}"
---

# mmmux DESIGN.md — Porcelain Dual-Theme Design System

## Overview & Full-Line Convergence

`mmmux` (`MM MUX` — *"Not a terminal. Beyond terminal, beyond multiplexer."*) unifies every product surface — marketing & documentation site (`mmmux.com`), account & supervisor console (`app.mmmux.com`), desktop menu-bar tray & approval cards (`mmmux.app`), browser extension (`extension/`), and future native companions — onto the **Porcelain Dual-Theme Design System** (Flat, Minimal-Strokes, Light + Dark).

Two audiences share one interface: non-technical users see calm porcelain surfaces, plain language, and one obvious next step; engineers see exact machine names, paths, and primitives one layer down in monospace. Never make the first audience decode the second audience's vocabulary to finish onboarding.

### Surface Rollout & Convergence Schedule

- **Marketing, Download, Docs & Privacy (`mmmux.com`)**: Live on Porcelain Light (`:root` default) + Porcelain Dark (`[data-theme="dark"]`) with instant theme toggle and 4-arch gradient mark (`#2563eb → #0891b2 → #0d9488 → #16a34a` in Light; `#6ea8ff → #38bdf8 → #2dd4bf → #3ecf8e` in Dark).
- **Web Console (`app.mmmux.com`) & Desktop Tray (`mmmux.app`)**: Currently shipping `v2.1.0` with semantic CSS custom properties (`--mm-*`), 12px/6px/16px radii, 48px AA controls, Oklab motion tokens, and `#f2a33c` blocked-amber `Needs input` grouping over transitional Terminal Dark tokens (`#0b0c0e`..`#1a1d24`, `#5b9bff`); scheduled in Phase 4 (`v2.1.x`) to swap token values directly to Porcelain Light + Dark (`[data-theme="light"|"dark"]`) with zero structural DOM rewrite.

## Colors (Porcelain Light & Dark)

- **Surface Scale (Flat, Tonal Hierarchy, Minimal Strokes)**:
  - **Light (`:root`)**: `--surface: #f4f7f5` → `--chrome: #eaf1ee` → `--panel: #ffffff` → `--raised: #eaf1ee` (`--raised-hover: #dfeae5`), `--input-edge: #cbd6d1`.
  - **Dark (`[data-theme="dark"]`)**: `--surface: #0a1512` → `--chrome: #0e1d18` → `--panel: #10201b` → `--raised: #162a24` (`--raised-hover: #1d362e`), `--input-edge: #284239`.
  - Depth comes from tonal surface contrast and crisp 1px input/focus edges rather than heavy drop shadows or decorative borders.
- **Primary & Working Accent (`#087f5b` Light / `#2fbf8f` Dark)**: Primary CTAs and active/working machine state, paired with `--accent` (`#2563eb` Light / `#6ea8ff` Dark) strictly for informational links and category badges.
- **Text (`#10201b / #5f716a / #7a8b84` Light · `#edf5f1 / #9db4aa / #7e968b` Dark)**: Primary (`--on-surface`), muted (`--muted`), dim (`--dim`). Dim is for secondary metadata only, never body copy (WCAG AA).
- **Status Colors (State Only — Never Decorative or for Tier Upsells)**:
  - `working`: `#087f5b` (Light) / `#2fbf8f` (Dark)
  - `done`: `#16a34a` (Light) / `#3ecf8e` (Dark)
  - `blocked` (`Needs input` / Approval): `#b45309` on `#fef3e2` (Light) / `#f2a33c` on `#2e2212` (Dark). Blocked amber (`#f2a33c` canonical dark/overlay border in `contracts/mmmux-v2-shared-contract.json`) makes every pending approval findable at a glance.
  - `alert` (Error / Kill Switch): `#dc2626` (Light) / `#ff6b6b` (Dark)

## Typography

`Geist` for display, UI, and prose (falling back to `-apple-system`, `PingFang SC`, `Hiragino Sans GB`, `Noto Sans SC`); `Geist Mono` (falling back to `SF Mono`, `JetBrains Mono`, `Menlo`) strictly where a machine is speaking (CLI commands, device names, paths, tool calls, latencies). Two font families maximum. Nothing above the fold under 13px. Comparable numbers (latency, countdowns, quotas) always use `tabular-nums`.

## Layout, Elevation & Shapes

Max content width `1200px`; section rhythm `96px` desktop, `64px` mobile. Onboarding is a single column with one primary action per screen and a visible progress indicator; the three-step promise (`install → pick folder → allow`) stays three screens or fewer. Free read-only mode is presented with equal visual weight and "no card required" stated upfront.

Radii: `12px` (`--r-md`) default for cards and buttons, `6px` (`--r-sm`) for chips and inputs, `16px` (`--r-lg`) for stage/hero panels, `999px` (`--r-full`) for status pills. Status pills always pair color with a text label. Elevated overlays (approval cards, command palette, floating menus) use subtle tonal elevation (`--float-shadow`) one layer above page panels; never apply decorative background glassmorphism.

## Motion & Micro-interaction

Motion explains state change, it does not decorate: `120ms` hover, `320ms` reveal, plus three canonical tokens synced with `contracts/mmmux-v2-shared-contract.json`:
- `approval-enter` (`220ms cubic-bezier(0.2, 0.9, 0.3, 1.04)`): Snappy slight settle for incoming approval cards (never Bouncy), decoupled from the approval state machine so Allow/Deny clicks are never blocked.
- `queue-shift` (`200ms cubic-bezier(0.2, 0.8, 0.2, 1)`): Explicit opt-in layout shift when approval queues or device rows reorder/remove.
- `status-color` (`180ms cubic-bezier(0.2, 0.7, 0.2, 1)`): Paint-only Oklab color interpolation (`background-color`, `border-color`, `color`) for `working` -> `done` -> `blocked` transitions.

Paint-only transitions are the default; layout animations require explicit opt-in. Countdown text follows the daemon deadline linearly in whole seconds. Respect `prefers-reduced-motion`. No scroll-jacking, no parallax on onboarding, and no full-screen stagger/fireworks on initial load.

## Status Grouping & Trust Controls

Device and supervisor views group items by `Needs input` (pinned top with blocked-amber `#f2a33c` edge) → `Working` → `Done`, using keyed incremental DOM updates (`data-mm-key`) to avoid full-table re-renders. Authorization scope, validity/TTL (`20s` hold → `5 min` ticket; OAuth `24h` / `90d`), "Revoke All Trust", and Kill Switch remain co-located on the same surface.

## Explicit Non-Goals

Do not build an embedded agent harness, model aggregator, local memory store, embedded wrapper browser, custom GPU UI engine, or five-platform native apps simultaneously.

## Voice, Components & Guardrails

- **Plain first, exact second**: *"允许 AI 访问的文件夹"* before *"managed roots"*, *"只读免费，不用绑卡"* before tool names. Never claim an upgrade or checkout flow works until verified end to end. Approval copy always answers: **which computer** (`device_name`), **where to click** (`guard_panel_hint`), and **how long is left** (`expires_in_seconds`).
- **Accessibility & Touch Targets**: Enforce WCAG AA contrast across both Porcelain Light and Porcelain Dark, `48px` minimum interactive targets, and visible `:focus-visible` keyboard rings.
- **Anti-Patterns**: Never introduce neon/purple AI gradients, heavy card-wall borders, stock glassmorphism, or a third font family without updating `DESIGN.md` and `contracts/mmmux-v2-shared-contract.json` first.
