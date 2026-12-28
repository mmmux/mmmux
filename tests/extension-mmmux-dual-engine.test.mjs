import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  createInitialHotUnlockState,
  decodeEntitlementEnvelopePayload,
  diagnoseEndpointPreset,
  extractUpgradeNoticeScope,
  extractUpgradeRequiredNotice,
  extractUpgradeRequiredNoticeWithScope,
  MMMUX_ENDPOINT_MODES,
  MMMUX_MANAGED_CLOUD_MCP_URL,
  MMMUX_PLAN_TIERS,
  MMMUX_UNLOCK_BILLING_URL,
  MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
  normalizeDiyMcpUrl,
  normalizeMcpEndpointConfig,
  parseEntitlementUpdate,
  sanitizeUpgradeBillingUrl,
  shouldAcceptControlStateUpdate,
  shouldAcceptEntitlementUpdate,
  transitionHotUnlockState,
} from "../extension/mmmux-dual-engine.js";
import { packExtension } from "../scripts/pack-extension.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const EXT = path.join(ROOT, "extension");

test(
  "user selects managed cloud or personal DIY endpoint preset | Given Dual-Engine settings | When normalizing managed cloud and Cloudflare DIY URLs | Then https://app.mmmux.com/mcp is the default and invalid DIY URLs are rejected",
  () => {
    const defaultConfig = normalizeMcpEndpointConfig({});
    assert.equal(defaultConfig.ok, true);
    assert.equal(defaultConfig.mcpEndpointMode, MMMUX_ENDPOINT_MODES.MANAGED_CLOUD);
    assert.equal(defaultConfig.activeEndpointUrl, MMMUX_MANAGED_CLOUD_MCP_URL);
    assert.equal(MMMUX_MANAGED_CLOUD_MCP_URL, "https://app.mmmux.com/mcp");

    const validDiy = normalizeMcpEndpointConfig(
      {
        mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE,
        diyMcpEndpointUrl: "https://my-mmmux.example.workers.dev/mcp/",
      },
      { requireDiyUrl: true },
    );
    assert.equal(validDiy.ok, true);
    assert.equal(validDiy.diyMcpEndpointUrl, "https://my-mmmux.example.workers.dev/mcp");
    assert.equal(validDiy.activeEndpointUrl, "https://my-mmmux.example.workers.dev/mcp");

    const missingDiy = normalizeMcpEndpointConfig(
      { mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE, diyMcpEndpointUrl: "   " },
      { requireDiyUrl: true },
    );
    assert.equal(missingDiy.ok, false);
    assert.equal(missingDiy.error, "invalid_diy_mcp_url");

    assert.equal(normalizeDiyMcpUrl("http://example.workers.dev/mcp").ok, false);
    assert.equal(normalizeDiyMcpUrl("not-a-url").ok, false);
  },
);

test(
  "user sees read-only shield and hot-unlock CTA on paywall response | Given upgrade_required_for_write_and_exec responses in direct or MCP envelopes | When extractUpgradeRequiredNotice parses them | Then billing URL is sanitized and retry_same_session_supported is preserved",
  () => {
    const direct = extractUpgradeRequiredNotice({
      ok: false,
      error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
      human_message: "Enable Personal to unlock file edits.",
      upgrade_url: "https://app.mmmux.com/billing?intent=unlock_write",
      retry_same_session_supported: true,
    }, "write_file");
    assert.deepEqual(direct, {
      error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
      human_message: "Enable Personal to unlock file edits.",
      ai_instruction: "",
      upgrade_url: MMMUX_UNLOCK_BILLING_URL,
      retry_same_session_supported: true,
      tool_name: "write_file",
    });

    const nestedMcp = extractUpgradeRequiredNotice({
      ok: true,
      result: {
        content: [
          {
            type: "text",
            text: JSON.stringify({
              ok: false,
              error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
              human_message: "Read-only mode active.",
              upgrade_url: "https://evil.example/phish",
              retry_same_session_supported: true,
            }),
          },
        ],
      },
    }, "run_command");
    assert.equal(nestedMcp?.error_code, MMMUX_UPGRADE_REQUIRED_ERROR_CODE);
    assert.equal(nestedMcp?.upgrade_url, MMMUX_UNLOCK_BILLING_URL);
    assert.equal(nestedMcp?.retry_same_session_supported, true);
    assert.equal(nestedMcp?.tool_name, "run_command");

    assert.equal(sanitizeUpgradeBillingUrl("javascript:alert(1)"), MMMUX_UNLOCK_BILLING_URL);
    assert.equal(extractUpgradeRequiredNotice({ ok: true, outcome: "submitted" }), null);
  },
);

test(
  "user gets synced mmmux v2.0 branding, endpoint preset, and upgrade banner | Given shipped extension files and locales | When inspecting manifest, background, wake, Control Center, Options, and locales | Then versions match and all Dual-Engine UI surfaces are wired",
  async () => {
    const manifest = JSON.parse(await readFile(path.join(EXT, "manifest.json"), "utf8"));
    const background = await readFile(path.join(EXT, "background.js"), "utf8");
    const wake = await readFile(path.join(EXT, "content", "wake.js"), "utf8");
    const ccHtml = await readFile(path.join(EXT, "control-center.html"), "utf8");
    const ccJs = await readFile(path.join(EXT, "control-center.js"), "utf8");
    const optionsHtml = await readFile(path.join(EXT, "options.html"), "utf8");
    const optionsJs = await readFile(path.join(EXT, "options.js"), "utf8");

    const brandToml = await readFile(path.join(ROOT, "brand.toml"), "utf8");
    const brandVersion = /^version = "([^"]+)"/m.exec(brandToml)?.[1];
    assert.ok(brandVersion, "brand.toml missing version");
    assert.equal(manifest.version, brandVersion);
    assert.ok(background.includes(`const H2W_SCRIPT_VERSION = "${brandVersion}";`));
    assert.ok(wake.includes(`const H2W_CONTENT_VERSION = "${brandVersion}";`));

    assert.match(ccHtml, /id="brandTagline"[^>]*>MM MUX — Dual-Engine AI Connector</);
    assert.match(ccHtml, /id="readOnlyUpgradeBanner"/);
    assert.match(ccHtml, /https:\/\/app\.mmmux\.com\/billing\?intent=unlock_write/);
    assert.match(ccJs, /extractUpgradeRequiredNotice/);
    assert.match(ccJs, /mmmux_control_upgrade_required/);

    assert.match(optionsHtml, /id="mcpEndpointMode"/);
    assert.match(optionsHtml, /https:\/\/app\.mmmux\.com\/mcp/);
    assert.match(optionsHtml, /id="diyMcpEndpointUrl"/);
    assert.match(optionsJs, /normalizeMcpEndpointConfig/);

    for (const locale of ["en", "zh", "ja"]) {
      const catalog = JSON.parse(await readFile(path.join(EXT, "locales", `${locale}.json`), "utf8"));
      assert.equal(catalog.cc_brand, "mmmux", `${locale}.cc_brand`);
      assert.ok(catalog.cc_unlock_write_exec_cta.length > 0);
      assert.doesNotMatch(catalog.cc_unlock_write_exec_cta, /\$\d/);
      assert.ok(catalog.cc_upgrade_retry_same_session_hint.length > 0);
      assert.match(catalog.endpoint_mode_managed_cloud, /https:\/\/app\.mmmux\.com\/mcp/);
    }
  },
);

test(
  "user sees live hot-unlock transition after upgrading | Given a FreeStarter Read-Only Shield paywall in Control Center | When an entitlement_push_v2 envelope with Personal or Pro arrives | Then the state transitions to unlocked_confirmation and dismisses cleanly",
  () => {
    const initial = createInitialHotUnlockState();
    assert.equal(initial.bannerMode, "hidden");

    const paywalled = transitionHotUnlockState(initial, {
      type: "upgrade_required",
      toolName: "write_file",
      payload: {
        ok: false,
        error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
        human_message: "Enable Personal to unlock file edits.",
        upgrade_url: MMMUX_UNLOCK_BILLING_URL,
        retry_same_session_supported: true,
      },
    });
    assert.equal(paywalled.tier, MMMUX_PLAN_TIERS.FREE_STARTER);
    assert.equal(paywalled.bannerMode, "readonly_paywall");
    assert.equal(paywalled.unlockedFromPaywall, false);

    const payloadJson = JSON.stringify({
      v: 1,
      kid: "ed25519:prod_kid_2026_01",
      jti: "ent_hot_unlock_1",
      iss: "https://app.mmmux.com",
      tenant_id: "ten_1",
      tier: "personal",
      max_devices: 2,
      device_rank: 1,
      capabilities: ["read_fs", "read_git", "inspect_devices", "write_fs", "exec_cmd"],
      iat: 1797849600,
      exp: 1797853200,
      offline_grace_until: 1797936000,
    });
    const b64url = Buffer.from(payloadJson, "utf8").toString("base64url");
    const envelope = `${b64url}.c2lnbmF0dXJl`;

    const decoded = decodeEntitlementEnvelopePayload(envelope);
    assert.equal(decoded?.tier, "personal");

    const parsed = parseEntitlementUpdate({
      type: "entitlement_push_v2",
      entitlement_envelope: envelope,
    });
    assert.equal(parsed?.tier, MMMUX_PLAN_TIERS.PERSONAL);
    assert.equal(parsed?.write_unlocked, true);

    const unlocked = transitionHotUnlockState(paywalled, {
      type: "entitlement_update",
      payload: { type: "entitlement_push_v2", entitlement_envelope: envelope },
    }, 123456);
    assert.equal(unlocked.tier, MMMUX_PLAN_TIERS.PERSONAL);
    assert.equal(unlocked.bannerMode, "unlocked_confirmation");
    assert.equal(unlocked.upgradeNotice, null);
    assert.equal(unlocked.unlockedFromPaywall, true);
    assert.equal(unlocked.unlockedAtMs, 123456);

    const dismissed = transitionHotUnlockState(unlocked, { type: "dismiss" });
    assert.equal(dismissed.bannerMode, "hidden");
    assert.equal(dismissed.tier, MMMUX_PLAN_TIERS.PERSONAL);

    // Read-only action succeeding while paywalled must NOT falsely report Personal unlock
    const stillPaywalled = transitionHotUnlockState(paywalled, { type: "action_succeeded" });
    assert.equal(stillPaywalled.tier, MMMUX_PLAN_TIERS.FREE_STARTER);
    assert.equal(stillPaywalled.bannerMode, "readonly_paywall");

    // Newer Free downgrade must NOT be overwritten by a delayed older Pro event
    const downgraded = transitionHotUnlockState(unlocked, {
      type: "entitlement_update",
      payload: {
        tenant_id: "ten_1",
        tier: "free_starter",
        capabilities: ["read_fs"],
        issued_at_unix: 1797859900,
      },
    });
    assert.equal(downgraded.tier, MMMUX_PLAN_TIERS.FREE_STARTER);
    assert.equal(downgraded.bannerMode, "hidden");

    const stalePro = transitionHotUnlockState(downgraded, {
      type: "entitlement_update",
      payload: {
        tenant_id: "ten_1",
        tier: "pro",
        capabilities: ["read_fs", "write_fs", "exec_cmd", "p2p_mesh"],
        issued_at_unix: 1797850000,
      },
    });
    assert.equal(stalePro.tier, MMMUX_PLAN_TIERS.FREE_STARTER);
    assert.equal(stalePro.bannerMode, "hidden");

    // Session/endpoint reset clears cached entitlement state
    const reset = transitionHotUnlockState(unlocked, { type: "reset_session" });
    assert.equal(reset.tier, null);
    assert.equal(reset.bannerMode, "hidden");
  },
);

test(
  "user gets accurate DIY Cloudflare preset diagnostics | Given Managed Cloud or Personal DIY endpoint settings | When diagnoseEndpointPreset inspects the configuration | Then single-tenant limits, missing /mcp warnings, and invalid URLs are surfaced",
  () => {
    const managed = diagnoseEndpointPreset({ mcpEndpointMode: MMMUX_ENDPOINT_MODES.MANAGED_CLOUD });
    assert.equal(managed.ok, true);
    assert.equal(managed.code, "managed_cloud_ready");
    assert.equal(managed.singleTenantOnly, false);

    const validDiy = diagnoseEndpointPreset({
      mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE,
      diyMcpEndpointUrl: "https://my-node.example.workers.dev/mcp/",
    });
    assert.equal(validDiy.ok, true);
    assert.equal(validDiy.code, "diy_ready");
    assert.equal(validDiy.isWorkersDev, true);
    assert.equal(validDiy.hasMcpPath, true);
    assert.equal(validDiy.singleTenantOnly, true);

    const missingPath = diagnoseEndpointPreset({
      mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE,
      diyMcpEndpointUrl: "https://my-node.example.workers.dev/",
    });
    assert.equal(missingPath.ok, true);
    assert.equal(missingPath.code, "diy_ready_with_warnings");
    assert.deepEqual(missingPath.warnings, ["diy_missing_mcp_path"]);

    const managedHostInDiy = diagnoseEndpointPreset({
      mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE,
      diyMcpEndpointUrl: "https://app.mmmux.com/mcp",
    });
    assert.equal(managedHostInDiy.ok, true);
    assert.deepEqual(managedHostInDiy.warnings, ["diy_points_to_managed_host"]);

    const missingUrl = diagnoseEndpointPreset({
      mcpEndpointMode: MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE,
      diyMcpEndpointUrl: "",
    });
    assert.equal(missingUrl.ok, false);
    assert.equal(missingUrl.code, "diy_url_missing");
  },
);

test(
  "user builds a store-ready zip archive | Given the updated mmmux extension tree | When packExtension runs for the store channel | Then the deterministic zip includes manifest matching brand.toml and dual-engine assets",
  async () => {
    const brandToml = await readFile(path.join(ROOT, "brand.toml"), "utf8");
    const brandVersion = /^version = "([^"]+)"/m.exec(brandToml)?.[1];
    const outDir = await mkdtemp(path.join(tmpdir(), "mmmux-p3-w3-pack-"));
    try {
      const result = await packExtension({ root: ROOT, outDir, channel: "store" });
      assert.equal(result.version, brandVersion);
      assert.match(result.sha256, /^[a-f0-9]{64}$/);
      assert.ok(result.fileCount > 10);
      const zipBytes = await readFile(result.zipPath);
      assert.ok(zipBytes.includes(Buffer.from("mmmux-dual-engine.js", "utf8")));
      assert.ok(zipBytes.includes(Buffer.from("control-center.html", "utf8")));
    } finally {
      await rm(outDir, { recursive: true, force: true });
    }
  },
);

test(
  "user rejects stale stream, cross-tenant, and untimed entitlement pushes | Given a verified Personal entitlement on tenant A and sessionEpoch 1 | When stale sessionEpoch, missing issued_at_unix, or cross-tenant entitlement_push_v2 arrives without session reset | Then the existing verified entitlement snapshot remains untouched",
  () => {
    const reset = transitionHotUnlockState(createInitialHotUnlockState(), {
      type: "reset_session",
      sessionEpoch: 1,
    });
    const verified = transitionHotUnlockState(reset, {
      type: "entitlement_update",
      sessionEpoch: 1,
      payload: {
        tenant_id: "ten_alpha",
        tier: "personal",
        capabilities: ["read_fs", "write_fs", "exec_cmd"],
        issued_at_unix: 1797855000,
      },
    });
    assert.equal(verified.tier, MMMUX_PLAN_TIERS.PERSONAL);
    assert.equal(verified.tenantId, "ten_alpha");

    // Stale stream epoch from before endpoint switch is rejected
    const staleStreamCheck = shouldAcceptEntitlementUpdate(
      verified,
      parseEntitlementUpdate({ tenant_id: "ten_alpha", tier: "free_starter", capabilities: ["read_fs"], issued_at_unix: 1797860000 }),
      { activeSessionEpoch: 1, eventSessionEpoch: 0 },
    );
    assert.deepEqual(staleStreamCheck, { ok: false, reason: "stale_stream_generation" });

    // Missing issued_at_unix cannot overwrite a timestamped verified snapshot
    const untimed = transitionHotUnlockState(verified, {
      type: "entitlement_update",
      sessionEpoch: 1,
      payload: {
        tenant_id: "ten_alpha",
        tier: "free_starter",
        capabilities: ["read_fs"],
      },
    });
    assert.equal(untimed.tier, MMMUX_PLAN_TIERS.PERSONAL);

    // Cross-tenant event without session reset cannot hijack active tenant
    const crossTenant = transitionHotUnlockState(verified, {
      type: "entitlement_update",
      sessionEpoch: 1,
      payload: {
        tenant_id: "ten_beta",
        tier: "pro",
        capabilities: ["read_fs", "write_fs", "p2p_mesh"],
        issued_at_unix: 1797860000,
      },
    });
    assert.equal(crossTenant.tenantId, "ten_alpha");
    assert.equal(crossTenant.tier, MMMUX_PLAN_TIERS.PERSONAL);

    // First-arrival snapshot without tenant_id or issued_at_unix is rejected even from empty state
    const fresh = createInitialHotUnlockState();
    const firstMissingTenant = transitionHotUnlockState(fresh, {
      type: "entitlement_update",
      payload: { tier: "personal", capabilities: ["read_fs", "write_fs"], issued_at_unix: 1797855000 },
    });
    assert.equal(firstMissingTenant.tier, null);
    const firstMissingTimestamp = transitionHotUnlockState(fresh, {
      type: "entitlement_update",
      payload: { tenant_id: "ten_alpha", tier: "personal", capabilities: ["read_fs", "write_fs"] },
    });
    assert.equal(firstMissingTimestamp.tier, null);

    // Equal-timestamp conflicting tier/jti is rejected, while identical replay is accepted
    const equalConflict = shouldAcceptEntitlementUpdate(
      verified,
      parseEntitlementUpdate({
        tenant_id: "ten_alpha",
        tier: "free_starter",
        jti: "ent_conflict",
        capabilities: ["read_fs"],
        issued_at_unix: 1797855000,
      }),
      { activeSessionEpoch: 1, eventSessionEpoch: 1 },
    );
    assert.deepEqual(equalConflict, { ok: false, reason: "conflicting_equal_timestamp" });

    // Reopened side panel syncs authoritative non-zero sessionEpoch and ignores stale paywall notices
    const reopenedPanel = transitionHotUnlockState(createInitialHotUnlockState(), {
      type: "sync_session",
      sessionEpoch: 3,
      entitlement: {
        tenant_id: "ten_alpha",
        tier: "personal",
        jti: "ent_epoch3",
        capabilities: ["read_fs", "write_fs", "exec_cmd"],
        issued_at_unix: 1797870000,
        session_epoch: 3,
      },
    });
    assert.equal(reopenedPanel.sessionEpoch, 3);
    assert.equal(reopenedPanel.tier, MMMUX_PLAN_TIERS.PERSONAL);

    const lateUpgradeFromOldEpoch = transitionHotUnlockState(reopenedPanel, {
      type: "upgrade_required",
      sessionEpoch: 2,
      payload: {
        error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
        human_message: "Stale paywall",
        upgrade_url: MMMUX_UNLOCK_BILLING_URL,
      },
    });
    assert.equal(lateUpgradeFromOldEpoch.tier, MMMUX_PLAN_TIERS.PERSONAL);
    assert.equal(lateUpgradeFromOldEpoch.bannerMode, "hidden");
  },
);

test(
  "user isolates restarted service worker tenants and blocks A->B->late-A or conflicting notice epochs | Given a Control Center bound to worker A on tenant A | When worker restarts with null snapshot, late worker A messages arrive, or nested notice epoch conflicts | Then stale tenant A is wiped, late A cannot rebase B, and conflicting notices are dropped",
  () => {
    // 1. Handshake binds worker_a with Tenant A Pro at sessionEpoch=0, syncSeq=2
    let state = transitionHotUnlockState(createInitialHotUnlockState(), {
      type: "port_handshake",
      portGen: 0,
      workerInstanceId: "worker_a",
      sessionEpoch: 0,
      syncSeq: 2,
      entitlement: {
        tenant_id: "ten_a",
        tier: "pro",
        capabilities: ["read_fs", "write_fs", "exec_cmd", "p2p_mesh"],
        issued_at_unix: 1797870000,
        session_epoch: 0,
      },
    });
    assert.equal(state.workerInstanceId, "worker_a");
    assert.equal(state.tenantId, "ten_a");
    assert.equal(state.tier, MMMUX_PLAN_TIERS.PRO);

    // 2. Port disconnects -> clears Tenant A immediately and advances portGen
    state = transitionHotUnlockState(state, { type: "port_disconnected", portGen: 2 });
    assert.equal(state.workerInstanceId, null);
    assert.equal(state.tenantId, null);
    assert.equal(state.tier, null);

    // 3. Restarted worker B sends same-epoch (0 === 0) empty handshake -> Tenant A stays wiped
    state = transitionHotUnlockState(state, {
      type: "port_handshake",
      portGen: 2,
      workerInstanceId: "worker_b",
      sessionEpoch: 0,
      syncSeq: 0,
      entitlement: null,
      upgradeNotice: null,
    });
    assert.equal(state.workerInstanceId, "worker_b");
    assert.equal(state.tenantId, null);
    assert.equal(state.tier, null);

    // 4. Late message from worker A (A -> B -> late A) is rejected even with higher epoch/syncSeq
    const afterLateA = transitionHotUnlockState(state, {
      type: "subscribe_sync",
      portGen: 2,
      requestNonce: "n1",
      expectedNonce: "n1",
      workerInstanceId: "worker_a",
      sessionEpoch: 5,
      syncSeq: 99,
      entitlement: {
        tenant_id: "ten_a",
        tier: "pro",
        capabilities: ["read_fs", "write_fs"],
        issued_at_unix: 1797899999,
        session_epoch: 5,
      },
    });
    assert.equal(afterLateA.workerInstanceId, "worker_b");
    assert.equal(afterLateA.tenantId, null);

    // 5. Same-worker monotonic ordering: epoch 2 -> late 1 rejected; equal epoch syncSeq <= lastSyncSeq rejected
    state = transitionHotUnlockState(state, {
      type: "subscribe_sync",
      portGen: 2,
      requestNonce: "n2",
      expectedNonce: "n2",
      workerInstanceId: "worker_b",
      sessionEpoch: 2,
      syncSeq: 4,
      entitlement: {
        tenant_id: "ten_b",
        tier: "free_starter",
        capabilities: ["read_fs"],
        issued_at_unix: 1797880000,
        session_epoch: 2,
      },
    });
    assert.equal(state.sessionEpoch, 2);
    assert.equal(state.lastSyncSeq, 4);
    assert.equal(state.tenantId, "ten_b");

    const lateEpoch1 = transitionHotUnlockState(state, {
      type: "subscribe_sync",
      portGen: 2,
      workerInstanceId: "worker_b",
      sessionEpoch: 1,
      syncSeq: 99,
      entitlement: { tenant_id: "ten_b", tier: "pro", capabilities: ["write_fs"], issued_at_unix: 1797890000, session_epoch: 1 },
    });
    assert.equal(lateEpoch1.sessionEpoch, 2);
    assert.equal(lateEpoch1.tier, MMMUX_PLAN_TIERS.FREE_STARTER);

    const staleSeqSameEpoch = transitionHotUnlockState(state, {
      type: "entitlement_update",
      workerInstanceId: "worker_b",
      sessionEpoch: 2,
      syncSeq: 3,
      payload: { tenant_id: "ten_b", tier: "pro", capabilities: ["write_fs"], issued_at_unix: 1797890000, session_epoch: 2 },
    });
    assert.equal(staleSeqSameEpoch.tier, MMMUX_PLAN_TIERS.FREE_STARTER);

    // 6. Conflicting nested notice session_epoch is rejected (never overwritten)
    const conflictingNotice = transitionHotUnlockState(state, {
      type: "upgrade_required",
      workerInstanceId: "worker_b",
      sessionEpoch: 2,
      syncSeq: 5,
      payload: {
        error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
        human_message: "Conflicting notice",
        upgrade_url: MMMUX_UNLOCK_BILLING_URL,
        session_epoch: 1,
      },
    });
    assert.equal(conflictingNotice.bannerMode, "hidden");
    assert.equal(conflictingNotice.upgradeNotice, null);
  },
);

test(
  "user rejects non-increasing reset_session, stale mmmux_control_state, and deep notice ancestry conflicts | Given bound worker state at epoch 3 and syncSeq 5 | When reset_session with epoch 3 arrives, mmmux_control_state is stale, or structuredContent conflicts with outer tenant/epoch | Then state stays at epoch 3, stale full-state is rejected, and conflicting notice scope returns conflict=true",
  async () => {
    let state = transitionHotUnlockState(createInitialHotUnlockState(), {
      type: "port_handshake",
      portGen: 0,
      workerInstanceId: "worker_main",
      sessionEpoch: 3,
      syncSeq: 5,
      entitlement: {
        tenant_id: "ten_a",
        tier: "pro",
        capabilities: ["read_fs", "write_fs"],
        issued_at_unix: 1797890000,
        session_epoch: 3,
      },
    });
    assert.equal(state.sessionEpoch, 3);
    assert.equal(state.lastSyncSeq, 5);

    // Non-increasing reset_session (3 <= 3) must NOT bump epoch to 4
    const staleReset = transitionHotUnlockState(state, {
      type: "reset_session",
      workerInstanceId: "worker_main",
      sessionEpoch: 3,
      syncSeq: 0,
    });
    assert.equal(staleReset.sessionEpoch, 3);
    assert.equal(staleReset.tier, MMMUX_PLAN_TIERS.PRO);

    // Full-state gate rejects foreign worker, missing epoch, older epoch, and older sync_seq
    assert.equal(shouldAcceptControlStateUpdate(state, { worker_instance_id: "worker_other", session_epoch: 9, sync_seq: 99 }), false);
    assert.equal(shouldAcceptControlStateUpdate(state, { worker_instance_id: "worker_main" }), false);
    assert.equal(shouldAcceptControlStateUpdate(state, { worker_instance_id: "worker_main", session_epoch: 2, sync_seq: 99 }), false);
    assert.equal(shouldAcceptControlStateUpdate(state, { worker_instance_id: "worker_main", session_epoch: 3, sync_seq: 4 }), false);
    assert.equal(shouldAcceptControlStateUpdate(state, { worker_instance_id: "worker_main", session_epoch: 3, sync_seq: 5 }), true);

    // Deep ancestry scope conflict: outer tenant_a/epoch 3 vs result.structuredContent tenant_b/epoch 2
    const deepConflict = extractUpgradeRequiredNoticeWithScope({
      tenant_id: "ten_a",
      session_epoch: 3,
      result: {
        structuredContent: {
          tenant_id: "ten_b",
          session_epoch: 2,
          error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
          human_message: "Upgrade",
          upgrade_url: MMMUX_UNLOCK_BILLING_URL,
        },
      },
    });
    assert.equal(deepConflict.conflict, true);
    assert.equal(deepConflict.notice, null);
    assert.equal(extractUpgradeRequiredNotice({
      tenant_id: "ten_a",
      session_epoch: 3,
      result: {
        structuredContent: {
          tenant_id: "ten_b",
          session_epoch: 2,
          error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
          human_message: "Upgrade",
        },
      },
    }), null);
    assert.equal(extractUpgradeNoticeScope({
      tenant_id: "ten_a",
      session_epoch: 3,
      result: { structuredContent: { tenant_id: "ten_b", session_epoch: 2 } },
    }).conflict, true);

    // 扩 4: Outer upgrade_required candidate MUST NOT mask a conflicting inner (session_epoch, tenant_id) scope
    const outerMaskedConflict = extractUpgradeRequiredNoticeWithScope({
      error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
      human_message: "Outer upgrade",
      tenant_id: "ten_a",
      session_epoch: 3,
      detail: {
        tenant_id: "ten_b",
        session_epoch: 2,
      },
    });
    assert.equal(outerMaskedConflict.conflict, true);
    assert.equal(outerMaskedConflict.notice, null);

    // A9 P2: Exceeding traversal object budget (>32 nodes) or content array cap (>8 items) fails closed
    let deepChain = { tenant_id: "ten_b", session_epoch: 2 };
    for (let depth = 0; depth < 34; depth += 1) {
      deepChain = { detail: deepChain };
    }
    const overBudget = extractUpgradeRequiredNoticeWithScope({
      error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
      human_message: "Outer upgrade",
      tenant_id: "ten_a",
      session_epoch: 3,
      ...deepChain,
    });
    assert.equal(overBudget.conflict, true);
    assert.equal(overBudget.budgetExhausted, true);
    assert.equal(overBudget.notice, null);

    // 扩 3: stateFetchInFlightByKey isolates in-flight fetches by (endpointKey, sessionEpoch)
    const bgSource = await readFile(path.join(ROOT, "extension", "background.js"), "utf8");
    const fetchIdx = bgSource.indexOf("function currentStateFetchKey()");
    const fetchEnd = bgSource.indexOf("\nasync function extensionOwnerAllowsControl()", fetchIdx);
    assert.ok(fetchIdx >= 0 && fetchEnd > fetchIdx);
    const fetchSlice = bgSource.slice(fetchIdx, fetchEnd);
    let currentUrl = "http://127.0.0.1:4001";
    let epoch = 0;
    let releaseEndpointA;
    const endpointAGate = new Promise((resolve) => { releaseEndpointA = resolve; });
    const cachedCatalogs = [];
    const harness = new Function(
      "CFG",
      "STATE_FETCH_MS",
      "stateFetchInFlightByKey",
      "controlCenterSessionEpoch",
      "captureControlRequestFence",
      "isControlRequestFenceCurrent",
      "localHerdrFetch",
      "noteLocalRuntimeReachability",
      "cachePushWorkspaceCatalog",
      `${fetchSlice}\nreturn { fetchState, setEpoch: (e) => { controlCenterSessionEpoch = e; } };`,
    )(
      { get herdrMcpUrl() { return currentUrl; }, mcpEndpointMode: "managed_cloud", diyMcpEndpointUrl: "" },
      5000,
      new Map(),
      epoch,
      () => ({ sessionEpoch: epoch }),
      (f) => f.sessionEpoch === epoch,
      async (url) => {
        if (url.startsWith("http://127.0.0.1:4001")) {
          await endpointAGate;
          return { ok: true, json: async () => ({ workspaces: [{ id: "ws_A" }] }) };
        }
        return { ok: true, json: async () => ({ workspaces: [{ id: "ws_B" }] }) };
      },
      () => {},
      (ws) => cachedCatalogs.push(ws),
    );
    const pA = harness.fetchState();
    currentUrl = "http://127.0.0.1:4002";
    epoch = 1;
    harness.setEpoch(1);
    const pB = harness.fetchState();
    const resB = await pB;
    assert.equal(resB.ok, true);
    assert.deepEqual(resB.workspaces, [{ id: "ws_B" }]);
    releaseEndpointA();
    const resA = await pA;
    assert.equal(resA.ok, false);
    assert.equal(resA.stale, true);
    assert.deepEqual(cachedCatalogs, [[{ id: "ws_B" }]]);
  },
);

test(
  "user never gets stale workspace reconciliation committed across endpoint switch | Given reconcileBindingsWithLiveWorkspaces and removeBindingsForWorkspace in background.js | When endpoint/sessionEpoch fence turns stale before or during saveBindings | Then zero timers are cleared, zero storage writes occur, and zero binding_changed broadcasts leave",
  async () => {
    const background = await readFile(path.join(ROOT, "extension/background.js"), "utf8");
    const recStart = background.indexOf("async function reconcileBindingsWithLiveWorkspaces(");
    const recEnd = background.indexOf("\nasync function removeBindingsForWorkspace(", recStart);
    assert.ok(recStart >= 0 && recEnd > recStart);
    const fnSlice = background.slice(recStart, recEnd);
    assert.match(fnSlice, /isCurrent/, "G5: reconcileBindingsWithLiveWorkspaces must support an isCurrent fence");
    assert.match(background, /globalBindingCommitTail/, "G5 residual: background.js must serialize herdrWakeBindings commits globally across all endpoints");
    assert.match(background, /saveBindingsStrict/, "G5 residual: background.js must use saveBindingsStrict to propagate storage errors");

    const queueStart = background.indexOf("let globalBindingCommitTail");
    const queueEnd = background.indexOf("\nasync function reconcileBindingsWithLiveWorkspaces(", queueStart);
    assert.ok(queueStart >= 0 && queueEnd > queueStart);
    const queueSlice = background.slice(queueStart, queueEnd);

    const clearedTimers = [];
    let persistedStorage = { initial: { workspace_id: "ws_0" } };
    const broadcasts = [];
    let currentEpoch = 1;
    let pauseFirstSet = true;
    let releaseFirstSet;
    let throwOnSet = false;
    const chrome = {
      storage: {
        local: {
          async get(key) {
            if (key === "herdrWakeBindings") return { herdrWakeBindings: structuredClone(persistedStorage) };
            return {};
          },
          async set(patch) {
            if (throwOnSet) throw new Error("storage_quota_exceeded");
            if (pauseFirstSet) {
              pauseFirstSet = false;
              await new Promise((r) => { releaseFirstSet = r; });
            }
            if (patch?.herdrWakeBindings) persistedStorage = structuredClone(patch.herdrWakeBindings);
          },
        },
      },
    };
    const fn = new Function(
      "chrome",
      "migrateBindingsMap",
      "pruneExpired",
      "reconcileWorkspaceCatalogBindings",
      "loadBindings",
      "clearProgressTimer",
      "callLog",
      "broadcastControlMessage",
      "currentStateFetchKey",
      `${queueSlice}\n${fnSlice}\nreturn reconcileBindingsWithLiveWorkspaces;`,
    )(
      chrome,
      (raw) => ({ map: raw || {}, migrated: false }),
      (map) => ({ kept: map || {}, prunedKeys: [] }),
      (_bindings, workspaces) => ({
        changed: true,
        prunedKeys: ["k1"],
        inheritedKeys: [],
        kept: { [workspaces[0].id]: { workspace_id: workspaces[0].id } },
      }),
      async () => ({ ...persistedStorage }),
      (k) => clearedTimers.push(k),
      () => {},
      (msg) => broadcasts.push(msg),
      () => `ep_${currentEpoch}`,
    );

    // Case 1: already stale before commit -> zero timers cleared, zero saves, zero broadcasts
    currentEpoch = 2;
    await fn({}, [{ id: "ws_stale" }], "workspace_upsert", { isCurrent: () => currentEpoch === 1, endpointKey: "ep_1" });
    assert.deepEqual(clearedTimers, []);
    assert.deepEqual(persistedStorage, { initial: { workspace_id: "ws_0" } });
    assert.deepEqual(broadcasts, []);

    // Case 2: ep_1 starts save and pauses, ep_2 runs -> global queue orders ep_2 strictly AFTER ep_1 so ep_2 wins final storage state!
    currentEpoch = 1;
    const p1 = fn({}, [{ id: "ws_ep1" }], "workspace_upsert", { isCurrent: () => currentEpoch === 1, endpointKey: "ep_1" });
    await new Promise((r) => setTimeout(r, 15));
    currentEpoch = 2;
    const p2 = fn({}, [{ id: "ws_ep2" }], "workspace_upsert", { isCurrent: () => currentEpoch === 2, endpointKey: "ep_2" });
    releaseFirstSet();
    await Promise.all([p1, p2]);
    assert.deepEqual(persistedStorage, { ws_ep2: { workspace_id: "ws_ep2" } });
    assert.equal(broadcasts.length, 1, "only ep_2 (still current after save) broadcasts binding_changed");

    // Case 3: storage error propagates cleanly with zero timer clear and zero broadcast
    const timersBeforeErr = clearedTimers.length;
    const broadcastsBeforeErr = broadcasts.length;
    throwOnSet = true;
    await assert.rejects(
      () => fn({}, [{ id: "ws_err" }], "workspace_upsert", { isCurrent: () => currentEpoch === 2, endpointKey: "ep_2" }),
      /storage_quota_exceeded/,
    );
    assert.equal(clearedTimers.length, timersBeforeErr);
    assert.equal(broadcasts.length, broadcastsBeforeErr);
  },
);

test(
  "user never resurrects deleted bindings or clears timers on failed storage cleanup via unified serialized queue | Given background.js mutateBindingsSerialized, loadBindings, onPushWorking, onPushHello, and onPushSettled | When migration cleanup or working-state updates race with removeBindingsForWorkspace or storage set throws | Then deleted bindings stay deleted and timers/badges only update after persistence succeeds",
  async () => {
    const background = await readFile(path.join(ROOT, "extension/background.js"), "utf8");
    assert.match(background, /async function mutateBindingsSerialized\(/, "G5: background.js must define mutateBindingsSerialized");
    const modStart = background.indexOf("let globalBindingCommitTail");
    const modEnd = background.indexOf("\nlet queuedInsertMutationTail", modStart);
    assert.ok(modStart >= 0 && modEnd > modStart);
    const pushStart = background.indexOf("async function onPushHello(");
    const pushEnd = background.indexOf("\n// ---- Auto watcher", pushStart);
    assert.ok(pushStart >= 0 && pushEnd > pushStart);

    const store = {
      herdrWakeBindings: {
        "c1::ws_1": { convKey: "c1", workspace_id: "ws_1", status: "idle" },
        expired_k: { convKey: "c2", workspace_id: "ws_exp", expired: true },
      },
    };
    const cleared = [];
    const armed = [];
    const badges = [];
    let failSet = false;
    const chrome = {
      storage: {
        local: {
          async get(key) {
            return { [key]: structuredClone(store[key]) };
          },
          async set(patch) {
            if (failSet) throw new Error("storage_write_failed");
            Object.assign(store, structuredClone(patch));
          },
        },
      },
    };

    const h = new Function(
      "chrome",
      "migrateBindingsMap",
      "pruneExpired",
      "clearProgressTimer",
      "callLog",
      "broadcastControlMessage",
      "currentStateFetchKey",
      "reconcileWorkspaceCatalogBindings",
      "normalizeWorkspaceId",
      "bindingsForConv",
      "evaluateBindingAccountOwnership",
      "agentsInWorkspace",
      "workingPaneMap",
      "decideWorkspaceWake",
      "automationEnabledForBinding",
      "armProgressTimer",
      "routeAgentTaskInboxWake",
      "routeWake",
      "CFG",
      "defaultWakeTemplate",
      "setActionBadge",
      "syntheticWorkingAgents",
      `${background.slice(modStart, modEnd)}\n${background.slice(pushStart, pushEnd)}\nreturn { loadBindings, removeBindingsForWorkspace, onPushWorking, onPushSettled };`,
    )(
      chrome,
      (raw) => ({ map: raw || {}, migrated: false }),
      (map) => {
        const kept = {};
        const prunedKeys = [];
        for (const [k, v] of Object.entries(map || {})) {
          if (v?.expired) prunedKeys.push(k);
          else kept[k] = v;
        }
        return { kept, prunedKeys };
      },
      (k) => cleared.push(k),
      () => {},
      () => {},
      () => "ep_1",
      () => ({ changed: false, prunedKeys: [], inheritedKeys: [], kept: {} }),
      (b) => b?.workspace_id || "",
      () => [],
      () => ({ allowed: true }),
      () => [],
      (b) => { if (!b.workingPanes) b.workingPanes = {}; return b.workingPanes; },
      () => ({ status: "working", lastSettle: 0, wake: false, working_count: 1 }),
      () => true,
      (k) => armed.push(k),
      async () => ({ matched: false }),
      async () => {},
      {},
      () => "",
      (text) => badges.push(text),
      () => [],
    );

    // 1. Failed storage set during loadBindings expired cleanup must NOT clear timers
    failSet = true;
    await assert.rejects(() => h.loadBindings(), /storage_write_failed/);
    assert.deepEqual(cleared, [], "G5: failed cleanup persistence must not clear timers");

    // 2. Successful loadBindings cleanup clears expired_k once and persists
    failSet = false;
    const loaded = await h.loadBindings();
    assert.deepEqual(Object.keys(loaded), ["c1::ws_1"]);
    assert.deepEqual(cleared, ["expired_k"]);

    // 3. removeBindingsForWorkspace deletes ws_1, then onPushWorking sees missing binding and does NOT resurrect or arm timers
    await h.removeBindingsForWorkspace({}, "ws_1");
    assert.deepEqual(store.herdrWakeBindings, {});
    await h.onPushWorking("c1::ws_1", { workspace: "ws_1", pane: "p1", agent: "a1" });
    assert.deepEqual(store.herdrWakeBindings, {}, "G5: onPushWorking must never resurrect deleted binding");
    assert.deepEqual(armed, []);
    assert.deepEqual(badges, []);
  },
);
