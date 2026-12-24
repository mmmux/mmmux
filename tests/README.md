# tests/

## Default suite (`npm run test:built`)

Runs the built-runtime regression lane (`tests/*.test.mjs`) plus `tests/manual/background_bind_test.mjs`. CI/release gates call `npm run test:built` directly.

| Area | Representative files |
|---|---|
| Orchestration skill + manifest | `mmmux-skill.test.mjs` |
| v2.0 surface & brand story | `v20-open-core-surface.test.mjs`, `v20-brand-story-and-doc-links.test.mjs`, `release-surface.test.mjs` |
| macOS app bundle & tray IPC | `mmmux-macos-app-bundle.test.mjs`, `mmmux-tray-ipc-socket.test.mjs` |
| Browser extension contracts | `browser-*`, `extension-*`, `page-assist-*`, `wake-hidden-timer-suspend.test.mjs` |
| WebChat adapters | `chatgpt-*`, `claude-adapter.test.mjs`, `gemini-adapter.test.mjs`, `grok-adapter.test.mjs` |
| Edge / protocol surface | `contract-fixture.test.mjs`, `site-build.test.mjs` |
| Gates | `lint-findings.test.mjs`, `test-policy-lint.test.mjs`, `ci-test-selection.test.mjs` |

## Manual / integration (`tests/manual/`)

| File | When |
|---|---|
| `extension_smoke.mjs` | Extension static + pure logic |
| `background_bind_test.mjs` | Binding state machine with chrome mocks |

Prefer adding regressions to `*.test.mjs` so CI catches them.
