# mmmux

Multi-Model × Multi-Machine Multiplexer (`MM MUX`).

## Scope and Audience

These rules are layered:

- **Universal Rules** apply to every contributor and coding agent working in this repository (including forks).
- **Maintainer Workflow** applies only when the acting GitHub account is listed in `.github/MAINTAINERS` and has write access to `mmmux/mmmux`.
- If `AGENTS.local.md` exists (gitignored), read it too for maintainer workstation-local build and environment rules.

## Architecture and Open-Core Boundaries

- **`brand.toml` is the single source of truth** for product slugs, CLI binary names (`mm`, `mmmux`, `mmmuxd`), bundle IDs (`com.mmmux.app`, `dev.mmmux.mmmuxd`), and default endpoints.
- **Wire protocol compatibility (`crates/mmmux-proto`, `crates/mmmux-relay`)**: Keep existing wire tags, capability names, and codecs backward-compatible. Extend by appending new variants or negotiating new versions; never mutate frozen fields in place.
- **Non-negotiable local security invariants**:
  - Workspace filesystem tools (`fs_list`, `fs_grep`, `fs_read`, `fs_write`, `fs_edit`) must use root-to-leaf `openat(O_DIRECTORY | O_NOFOLLOW)` with parent `(dev, ino)` mutation locks.
  - Subprocess execution must clear inherited secrets (`env_clear()`), create isolated `0700` per-run temp directories, isolate process groups (`process_group(0)`), and enforce platform sandbox containment.
  - Cross-transport mutation deduplication (`InFlight` / `UnknownPostSend`) must fail closed and never blindly replay uncertain writes.
  - Tray Kill Switch state (`desktop/mmmux-tray`) must enforce monotonic `(daemon_instance_id, kill_switch_epoch)` and `reqSeq` ordering.
  - **Default Sandboxed vs. Consented Full Access Mode**: Default execution enforces `openat`, `sandbox-exec`, `env_clear()`, and Tier 3 holds; Full Access Mode (`Capability::FullHostAccess` / `--full-access --i-accept-full-access-risk`) requires explicit human risk consent (`Attackers may attempt to steal your data or trick the model into taking unintended actions, including destroying data.`) and is immediately revoked by Kill Switch or Trust Revocation.
- **Platform isolation**: Isolate OS-specific behavior in dedicated platform modules instead of scattering `#[cfg(...)]` across shared logic.
- **Open-core boundary**: This public repository must never contain closed-source cloud services (`mmmux-hub`, `mmmux-relayd`, `mmmux-cloud`), billing secrets, or private workstation identifiers.

## Testing and Verification Policy

- **Observable behavior, zero mock frameworks**: Every new or renamed JS `test(...)` in `tests/` or `edge/cloudflare/tests/` must follow `user <outcome> | Given <context> | When <action> | Then <observable result>` (enforced by `node scripts/lint-test-policy.mjs`). Use real implementations or narrow boundary fakes backed by contract tests.
- **Authoritative validation by surface**:
  - **Rust** (`crates/**`): `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace`.
  - **Node / Docs / Extension** (`tests/**`, `extension/**`, `docs/**`, `site/**`): `npm run build:site`, `npm run test:built`, `node tests/manual/extension_smoke.mjs`.
  - **Cloudflare DIY Edge** (`edge/cloudflare/**`): `npm run test:edge`.
  - **Native Tray** (`desktop/mmmux-tray/**`): `nsh check && nsh test`.
  - **Unified local gate**: `node scripts/check.mjs` (or `just check`).

## Public Surface and Sanitization Gate

- Never commit personal usernames, home paths (`/Users/<real-user>`), personal domains, real device IDs (`dev_...`), or non-example `*.workers.dev` subdomains.
- Keep public documentation English-first (`README.md`, `docs/i18n/en/`) with synchronized Simplified Chinese translations (`README.zh-CN.md`, `docs/i18n/zh-CN/`) verified by `scripts/i18n-doc-parity.mjs`.
- Keep public docs focused on free local and self-hosted usage; do not embed cloud pricing or paywall copy in public documentation.
- Run `tests/v20-open-core-surface.test.mjs` and `tests/v20-brand-story-and-doc-links.test.mjs` before any push.

## Build-in-Public PR, Commit, and Release Discipline

- **Stabilize before opening a PR**: Develop and iterate on feature branches; open a PR only after local checks pass. Keep one focused problem per PR and use **Squash and merge** into `main`.
- **Commit format**: Lowercase conventional commit titles (`feat:`, `fix:`, `docs:`, `ci:`, `chore:`, `test:`), single-line subject, zero AI co-author trailers (enforced by `.githooks/commit-msg`).
- **Release notes & Changelog**: Update `CHANGELOG.md` only at release time (`v*` tags). Never claim an unexercised upgrade path in release notes.
- **Lessons loop**: Record recurring review lessons in `FINDINGS.md` and promote `Seen 3×` entries to `RULES.md` (`node scripts/lint-findings.mjs`).
- **Postmortems before sensitive edits**: Read `docs/postmortems/README.md` before changing OAuth lifecycles, onboarding funnel stages, WSS entitlement refresh, approval receipts, Gemini/WebChat `@`-mention MCP dispatch, `launchd`/`tmux` locale handling, or multi-worktree parallel wiring into shared entrypoints like `host.rs`.
