---
version: alpha
name: mmmux
description: Multi-Model × Multi-Machine Multiplexer. Dark terminal-grade surfaces, one working blue, status colors only for state. Confirmed 2026-12-25 against live mmmux.com and app.mmmux.com dark tokens (Phase 2 aligns legacy site/style.css and console 12px radius).
colors:
  primary: "#5b9bff"
  on-primary: "#0b0c0e"
  dark:
    surface: "#0b0c0e"
    chrome: "#101216"
    panel: "#14161b"
    raised: "#1a1d24"
    on-surface: "#f0f2f5"
    muted: "#969ba5"
    dim: "#666b75"
    border: "rgba(255, 255, 255, 0.085)"
    border-strong: "rgba(255, 255, 255, 0.16)"
  status:
    working: "#5b9bff"
    done: "#3ecf8e"
    blocked: "#f2a33c"
    alert: "#ef5350"
typography:
  display:
    fontFamily: Inter
    fontSize: 48px
    fontWeight: 650
    lineHeight: 1.08
    letterSpacing: -0.02em
  headline:
    fontFamily: Inter
    fontSize: 28px
    fontWeight: 600
    lineHeight: 1.2
    letterSpacing: -0.01em
  body:
    fontFamily: Inter
    fontSize: 16px
    fontWeight: 400
    lineHeight: 1.6
  label:
    fontFamily: Inter
    fontSize: 13px
    fontWeight: 500
    lineHeight: 1.4
  mono:
    fontFamily: JetBrains Mono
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
    backgroundColor: "{colors.dark.panel}"
    textColor: "{colors.dark.on-surface}"
    rounded: "{rounded.md}"
---

# mmmux DESIGN.md

## Overview

mmmux is "Not a terminal. Beyond terminal, beyond multiplexer." The visual
language is terminal-grade but consumer-friendly: near-black surfaces, one
working blue, monospace only where a machine is speaking (commands, device
names, tool calls, prices of compute). Two audiences share one system:
non-technical creators see plain language and one obvious next step; engineers
see exact names, ports and primitives one layer down. Never make the first
audience decode the second audience's vocabulary to finish onboarding.

## Colors

- **Primary / Working (#5b9bff):** the only brand accent. Primary actions,
  links, live/working state. If everything is blue, nothing is working.
- **Surface scale (#0b0c0e → #101216 → #14161b → #1a1d24):** page, chrome,
  panel, raised. Depth comes from this scale plus hairline borders, not shadows.
- **Text (#f0f2f5 / #969ba5 / #666b75):** primary, muted, dim. Dim is for
  metadata only, never body copy (contrast).
- **Status (done #3ecf8e, blocked #f2a33c, alert #ef5350):** state only.
  Never decorative, never for pricing emphasis. Blocked amber is the approval
  color: an approval prompt must be findable at a glance.

Light theme tokens are not yet defined; do not invent a light palette per-page.
Add `colors.light` here first when a light surface ships.

## Typography

Inter for UI and marketing, JetBrains Mono for machine speech. Two families
maximum. Nothing above the fold under 13px. Chinese falls back to PingFang SC /
Hiragino Sans; do not ship a separate CJK display face. Headlines tight
(-0.02em), body 16/1.6. Numbers that users compare (price, latency, quota)
use tabular figures.

## Layout

Max content width 1200px. Section rhythm 96px desktop, 64px mobile.
Onboarding is a single column with one primary action per screen and a visible
progress indicator; the three-step promise (install → pick folder → allow)
must be literally three screens or fewer. Pricing compares in one table, free
read-only first, no card required stated before any price.

## Elevation & Depth

Hairline borders (white 8.5%, strong 16%) over the surface scale. Glass /
atmospheric blur is allowed only for overlays (approval card, command palette),
never as page background decoration. Kill Switch and approval surfaces sit one
elevation above everything else.

## Shapes

Radius 12px default, 6px for chips/inputs, 16px for hero panels, full for
status pills. Status pills always pair color with a text label.

## Motion & Micro-interaction

Motion explains state change, it does not decorate: 120ms hover, 320ms reveal,
view transitions between onboarding steps. Respect prefers-reduced-motion.
No scroll-jacking, no parallax on pricing or onboarding.

Approval cards enter with a quick, slight settle. Use queue-shift only
when queue membership changes. Interpolate status color in Oklab and keep
it on the paint track. Countdown text follows the daemon deadline in whole
seconds. Respect Reduce Motion. Approval buttons submit immediately and never
wait for an animation or its completion callback.

## Voice & Content Strategy

Plain first, exact second: "允许 AI 访问的文件夹" before "managed roots",
"只读免费，不用绑卡" before tool names. Never claim checkout works until
verified end to end. Approval copy always answers: which computer, where to
click, how long is left.

## Components

Primary button blue on near-black text; secondary is panel surface with strong
border. Cards panel surface, hairline border, 12px radius. Code/terminal blocks
mono 13px on chrome surface with copy button. Approval card: blocked-amber
edge, computer name in mono, Allow Once / Trust Folder / Deny, countdown
visible. Pricing card: free tier visually equal weight, paid unlock is an
upgrade action inside the session, not a restart.

## Do's and Don'ts

- Do keep one accent; status colors mean state.
- Do test contrast (WCAG AA), 48px touch targets, keyboard focus visible.
- Don't use purple/neon gradients, beige "AI" palettes, or stock glassmorphism.
- Don't hide the free tier, the no-card promise, or the approval location.
- Don't introduce a third font, a light theme, or new status colors without
  updating this file first.
