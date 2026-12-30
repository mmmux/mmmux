# PM-009: Multi-Worktree Parallel Isolation of `host.rs` Leaving Helper Modules Un-Wired

- **Date:** 2026-12-30
- **Surface:** Multi-agent / multi-worktree parallel development touching shared host orchestration (`host.rs` and runtime/relay entrypoints)
- **Severity:** Medium–High (features compiled and passed isolated unit tests on every branch, yet were dead code in the merged binary)

## Symptom

Multiple parallel worktrees were split to avoid merge conflicts in `host.rs`. Each track implemented its new feature in a dedicated helper module with thorough unit tests, and every branch passed `cargo clippy` and `cargo test` cleanly. After merging all tracks, live end-to-end testing revealed that the new behaviors never executed at runtime because the real dispatch path in `host.rs` still bypassed the helper modules.

## Root Cause

1. **Over-isolated ownership boundaries:** To prevent rebase churn, parallel workers were instructed not to touch `host.rs`, deferring the integration wiring to a final merge step.
2. **Dead-code masking by unit tests:** Because `#[cfg(test)]` unit tests called the new helper functions directly, the compiler did not emit `dead_code` warnings for un-wired production call sites (or `#[allow(dead_code)]` suppressed them during scaffolding).
3. **Missing post-merge live-path assertion:** Integration verification checked that the workspace compiled and unit tests passed, rather than asserting that the public entrypoint (`host.rs` / daemon loop / RPC handler) actually invoked each merged helper.

## Resolution & Permanent Invariants

Before declaring any multi-worktree integration complete, run the **Post-Merge Real-Wiring Checklist**:

1. **Call-site audit:** For every new module or public helper introduced by a parallel track, `grep` for its non-test call sites inside the live entrypoint (`host.rs`, `main.rs`, router, or daemon loop). Zero non-test call sites = **incomplete merge**.
2. **Zero scaffolding `#[allow(dead_code)]`:** Remove temporary `#[allow(dead_code)]` attributes before merge so `cargo clippy --all-targets -- -D warnings` flags un-wired production code immediately.
3. **Entrypoint-driven integration test:** Add at least one integration test per merged capability that drives the real public entrypoint (not just the helper function directly) and asserts the observable side effect.
4. **Explicit integration owner:** Assign one integration commit/owner responsible for wiring `host.rs` after parallel tracks land, and require that commit's verification summary to list every newly wired call site.
