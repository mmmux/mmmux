# PM-007: Gemini Same-Name Notebook (`MMmux`) vs Custom MCP (`@Mmmux`) Tool-Injection Conflict

- **Date:** 2026-12-30
- **Surface:** Gemini WebChat Custom MCP integration, Chrome MV3 extension (`at-mentions-v2` DOM disambiguation)
- **Severity:** High (silent tool-call failure — model answered without invoking workstation MCP tools)

## Symptom

When a user typed `@Mmmux` in Gemini WebChat (or when the extension auto-dispatched a wake prompt targeting the `@Mmmux` Custom MCP connector), Gemini accepted the mention chip and generated a normal text response, but zero MCP requests arrived at `mmmux`. The model behaved as if it only had document-retrieval context rather than executable workstation tools.

## Root Cause

1. **Server-side name collision:** The user's Gemini account had both a NotebookLM/Gemini Notebook named `MMmux` and a Custom MCP connector named `Mmmux`. On Gemini's server-side tool router, case-insensitive name matching between a Notebook source and a Custom MCP server caused the Notebook context to shadow or suppress Custom MCP tool injection.
2. **Ambiguous `@`-mention DOM selection:** In Gemini's `at-mentions-v2` popup menu, matching only by visible label text (`MMmux` / `Mmmux`) could select the Notebook row instead of the Custom MCP extension row because both items rendered nearly identical primary text.

## Resolution & Permanent Invariants

1. **`at-mentions-v2` DOM disambiguation:** Extension automation that selects an `@`-mention target must inspect item metadata/section (Custom MCP / Extension category, icon/subtitle, or item role attributes) rather than matching display text alone, and fail closed if the target row cannot be confirmed as an MCP connector.
2. **Distinct naming guidance:** Document that Custom MCP connector names must not collide (even case-insensitively) with existing Gemini Notebooks or Gems.
3. **End-to-end delivery check:** Never treat "mention chip inserted and prompt sent" as proof of MCP tool binding; verify that the tool-call audit stream records an inbound MCP request when validating WebChat integrations.
