# PM-008: macOS `launchd` Default `C` Locale Corrupting Non-ASCII `tmux` Format Delimiters

- **Date:** 2026-12-30
- **Surface:** Local daemon (`mmmuxd`) running under macOS `launchd`, `tmux` runtime/pane discovery
- **Severity:** High (`tmux` pane listing silently failed to split columns when run under `launchd`, while passing locally in interactive shells)

## Symptom

Running `mmmuxd` from an interactive terminal (`zsh` with `LANG=en_US.UTF-8`) discovered and parsed `tmux list-panes` / `list-sessions` output accurately. Once installed and launched as a macOS `launchd` LaunchAgent, `tmux` pane discovery returned malformed or empty records even though `tmux` was running and reachable.

## Root Cause

1. **Minimal `launchd` environment:** macOS `launchd` spawns LaunchAgents with the default `C` / `POSIX` locale (`LANG` and `LC_ALL` unset).
2. **`tmux` locale sanitization:** Under the `C` locale, `tmux -F <format>` treats non-ASCII UTF-8 bytes in the format string (such as `§`, `│`, or `⌘`) as non-printable and replaces them with `_` (or octal escapes). Any parser splitting `tmux` output on a non-ASCII delimiter broke completely under `launchd`, while passing every test run from a developer's UTF-8 shell.

## Resolution & Permanent Invariants

1. **Strict 7-bit ASCII control-character delimiters:** All `tmux -F` format strings must use ASCII Unit Separator (`\x1f`) / Record Separator (`\x1e`) or `\t` — never multi-byte UTF-8 glyphs.
2. **Explicit UTF-8 defaults for managed services:** LaunchAgent / systemd unit templates and daemon subprocess environments must default `LANG=en_US.UTF-8` and `LC_CTYPE=en_US.UTF-8` when unset so child tools do not silently degrade to `C` locale.
3. **Regression test under `LC_ALL=C`:** Any parser for external CLI output (`tmux`, `git`, etc.) must be tested with `LC_ALL=C` in the subprocess environment so locale-dependent delimiter corruption fails deterministically in CI.
