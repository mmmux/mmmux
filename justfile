set shell := ["bash", "-euo", "pipefail", "-c"]

lint:
    cargo fmt --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    node scripts/lint-findings.mjs

test:
    cargo test --workspace
    npm run build:site
    npm run test:built
    npm run test:edge
    node tests/manual/extension_smoke.mjs

check: lint
    node scripts/check.mjs

install-hooks:
    git config core.hooksPath .githooks
    chmod +x .githooks/pre-commit .githooks/commit-msg
