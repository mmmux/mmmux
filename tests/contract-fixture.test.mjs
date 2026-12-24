import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const root = new URL("../", import.meta.url);

test("user keeps mmmux v2 protocol framing aligned | Given retired Deno/Supabase relay entrypoints | When v2 protocol constants are checked | Then PROTOCOL_VERSION_V2 and 1 MiB MAX_FRAME_BYTES are pinned and legacy relays are absent", async () => {
  const framesRs = await readFile(new URL("crates/mmmux-proto/src/frames.rs", root), "utf8");
  assert.match(framesRs, /pub const PROTOCOL_VERSION_V2:\s*u16\s*=\s*2;/);
  assert.match(framesRs, /pub const MAX_FRAME_BYTES:\s*usize\s*=\s*1024\s*\*\s*1024;/);
  await assert.rejects(() => readFile(new URL("relay/deno/server.ts", root), "utf8"));
  await assert.rejects(() => readFile(new URL("relay/supabase/functions/mmmux-relay/index.ts", root), "utf8"));

  const orchRs = await readFile(new URL("crates/mmmux-proto/src/orchestration.rs", root), "utf8");
  assert.match(orchRs, /enum BackendAdapterKind/);
  assert.match(orchRs, /enum RunLifecycleState/);
  assert.match(orchRs, /struct WorkerDispatchContract/);
});

test("user keeps Edge runtime identity aligned | Given epoch-2 through epoch-7 descriptors | When Edge compatibility identities are read | Then current and rollback identities match", async () => {
  const source = await readFile(
    new URL("edge/cloudflare/src/contracts/runtime.ts", root),
    "utf8",
  );
  assert.match(
    source,
    /COMPATIBLE_RUNTIME_CONTRACTS = \[\s*RUNTIME_EXECUTION_CONTRACT,\s*PREVIOUS_RUNTIME_EXECUTION_CONTRACT,\s*EPOCH5_RUNTIME_EXECUTION_CONTRACT,\s*EPOCH4_RUNTIME_EXECUTION_CONTRACT,\s*EPOCH2_CONTRACT,\s*\]/,
  );
  assert.match(source, /contract_epoch: 7,/);
  assert.match(
    source,
    /contract_hash: "sha256:6fa3ce18830cacf928fd9b5a22bcbead949510dea33c3d2e799e2c9cbad075e1"/,
  );
  assert.match(source, /contract_epoch: 4,/);
  assert.match(
    source,
    /PREVIOUS_RUNTIME_EXECUTION_CONTRACT = \{\s*contract_epoch: 6,\s*contract_hash: "sha256:9221eb8c46009ed68f447b00fd3581ad7c9bd02d69053bd799f541937047ba6e",\s*tool_count: 18,\s*\}/,
  );
  assert.match(
    source,
    /EPOCH5_RUNTIME_EXECUTION_CONTRACT = \{\s*contract_epoch: 5,\s*contract_hash: "sha256:fb1925844e873f12b609232890788c6297474433ac4bc7f003d73b1a3a60f030",\s*tool_count: 18,\s*\}/,
  );
  assert.match(
    source,
    /EPOCH4_RUNTIME_EXECUTION_CONTRACT = \{\s*contract_epoch: 4,\s*contract_hash: "sha256:1f4d272cedb3334b3e17e08080793f6ed81a03dccffba2f6434f149b10e2e135",\s*tool_count: 18,\s*\}/,
  );
});
