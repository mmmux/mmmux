# Contributing to mmmux

Thanks for your interest in `mmmux`!

## How to Help

### Report a Reproducible Bug

Use the bug report issue template and search existing issues first. Include only:

- Current behavior vs. expected behavior
- Shortest exact reproduction steps
- `mm status` / version, OS, and relevant log excerpt (redacting any tokens or personal paths)

### Report a Security Vulnerability

**Do not** disclose security vulnerabilities in public issues or pull requests. Follow [`SECURITY.md`](SECURITY.md) and submit a private report via GitHub Private Vulnerability Reporting.

### Start a Discussion

Use GitHub Discussions for feature requests, design proposals, and questions before writing code.

## Pull Request Policy

1. External implementation PRs are accepted from contributors listed in `.github/APPROVED_CONTRIBUTORS`. Unsolicited PRs from unlisted accounts are closed automatically by `.github/workflows/pr-gate.yml` unless reopened by a maintainer.
2. Read [`AGENTS.md`](AGENTS.md) before making changes.
3. Install local hooks once:

```bash
git config core.hooksPath .githooks
```

4. Keep each PR focused on a single problem, use lowercase conventional commit titles (`feat:`, `fix:`, `docs:`, `ci:`, `chore:`, `test:`), and ensure `node scripts/check.mjs` and Rust checks pass before requesting review.

Run `node scripts/check-windows-imports.mjs` for a quick check of module-level Unix imports before pushing Rust changes. The Windows Candidate workflow runs the full Windows Clippy check.
