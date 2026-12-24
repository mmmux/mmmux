import test from "node:test";
import assert from "node:assert/strict";

import { validateReleaseNotes } from "../scripts/validate-release-notes.mjs";

const TAG = "v2.0.0";

const SAMPLE_EN_NOTES = `# mmmux ${TAG}

## Upgrade from v1.7.1

Run \`mm update apply\` to upgrade from \`v1.7.1\` to \`v2.0.0\`, then verify with \`mm version\` and \`mm status\`.

## Main changes

- Add tun-less user-space P2P transport (https://github.com/mmmux/mmmux/pull/228)

## Known issues

- None known.

## Compatibility

- Compatible with Chrome MV3 extension 0.2.5.
`;

const SAMPLE_ZH_NOTES = `# mmmux ${TAG}

## 从 v1.7.1 升级

运行 \`mm update apply\` 从 \`v1.7.1\` 升级至 \`v2.0.0\`，并使用 \`mm version\` 与 \`mm status\` 验证。

## 主要变更

- 新增无网卡用户态 P2P 传输（https://github.com/mmmux/mmmux/pull/228）

## 已知问题

- 暂无。

## 兼容性

- 兼容 Chrome MV3 扩展 0.2.5。
`;

test("user validates authored English release notes | Given compliant EN release notes | When validateReleaseNotes runs | Then zero errors are returned", () => {
  assert.deepEqual(validateReleaseNotes(TAG, SAMPLE_EN_NOTES), []);
});

test("user validates localized Chinese release notes | Given compliant ZH-CN release notes | When validateReleaseNotes runs | Then zero errors are returned", () => {
  assert.deepEqual(validateReleaseNotes(TAG, SAMPLE_ZH_NOTES), []);
});

test("user rejects release notes without PR links | Given Main changes bullets lacking PR URLs | When validateReleaseNotes runs | Then an error is reported", () => {
  const broken = SAMPLE_EN_NOTES.replace(
    "https://github.com/mmmux/mmmux/pull/228",
    "PR-228",
  );
  const errors = validateReleaseNotes(TAG, broken);
  assert.ok(errors.some((error) => error.includes("each Main changes bullet")));
});

test("user rejects release notes missing required sections | Given notes missing Upgrade, Known issues, and Compatibility headings | When validateReleaseNotes runs | Then all three missing sections are reported", () => {
  const broken = SAMPLE_EN_NOTES
    .replace("## Upgrade from v1.7.1", "## Migration")
    .replace("## Known issues", "## Follow-up")
    .replace("## Compatibility", "## Support");
  const errors = validateReleaseNotes(TAG, broken);
  assert.ok(errors.some((error) => error.includes("Upgrade")));
  assert.ok(errors.some((error) => error.includes("Known issue")));
  assert.ok(errors.some((error) => error.includes("Compatibility")));
});
