import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const read = path => readFileSync(new URL("../" + path, import.meta.url), "utf8");
const contract = JSON.parse(read("contracts/mmmux-v2-shared-contract.json"));

test("user keeps native approvals and onboarding interoperable | Given the shared Cloud contract | When receipts, tool arguments, funnel events and motion tokens are compared with runtime sources | Then local surfaces match the shared values", () => {
  const host = read("crates/mmmux/src/host.rs");
  const guard = read("crates/mmmux-core/src/guard.rs");
  const ipc = read("crates/mmmux-core/src/ipc.rs");
  const tools = [host, read("crates/mmmux/src/host/patch.rs"), read("crates/mmmux-core/src/consumer_facade.rs"),
    read("crates/mmmux-proto/src/authz.rs")].join("\n");
  const view = read("desktop/mmmux-tray/approval-panel.tsx");
  const onboarding = read("desktop/mmmux-tray/onboarding.ts");
  const design = read("DESIGN.md");
  const approval = contract.approval_pending_receipt;
  const receipt = host.match(/"code": "approval_pending",([\s\S]*?)"operation_summary": operation_summary/)[0];
  for (const field of approval.required_fields) assert.ok(receipt.includes('"' + field + '"'), field);
  assert.ok(host.includes(approval.text_prefix));
  assert.ok(host.includes(approval.deep_link_template));
  assert.ok(guard.includes('args.get("' + approval.resume_argument_key + '")'));
  assert.match(guard, new RegExp('DEFAULT_APPROVAL_HOLD_TIMEOUT: Duration = Duration::from_secs\\(' + approval.hold_window_seconds + '\\)'));
  assert.match(guard, new RegExp('SINGLE_USE_GRANT_TTL_SEC: u64 = ' + approval.ticket_ttl_seconds + ';'));
  const route = view.match(/return \/(.*)\/\.exec\(url\)/);
  assert.ok(new RegExp(route[1]).test(approval.deep_link_template.replace("{approval_id}", "apr_1")));
  for (const code of [approval.code, "kill_switch_engaged", "unknown_tool"]) {
    assert.ok(contract.error_codes.includes(code) && host.includes('"' + code + '"'), code);
  }
  const workstationTools = contract.mcp_core_tools.pro18.filter(({ name }) =>
    name.startsWith("mmmux_fs_") || ["mmmux_inspect", "mmmux_git", "mmmux_exec", "mmmux_skill", "mmmux_methods", "mmmux_since", "mmmux_prompt", "mmmux_tell", "mmmux_call"].includes(name));
  for (const tool of workstationTools) {
    assert.ok(tools.includes('"' + tool.name + '"'), tool.name);
    for (const argument of tool.required_args) assert.ok(tools.includes('"' + argument + '"'), tool.name + " " + argument);
  }
  const stdio = read("crates/mmmux/src/mcp_stdio.rs");
  assert.ok(stdio.includes("Support") || stdio.includes("pro18") || stdio.includes("ToolProfile"), "mcp_stdio must bind canonical ToolProfile");
  const stages = contract.funnel.onboarding_stages;
  const declaredStages = onboarding.match(/funnelStages = (\[[^\n]+\])/);
  assert.deepEqual(JSON.parse(declaredStages[1]), stages.map(stage => stage.name));
  assert.equal(stages.reduce((total, stage) => total + stage.budget_ms, 0), contract.funnel.total_budget_ms);
  assert.match(onboarding, /signal<Array<\{ event: FunnelStage; duration_ms: number \}>>/);
  assert.ok(ipc.includes('"tray.subscribe"'));
  const tokens = read("desktop/mmmux-tray/ui/tokens.ts");
  assert.ok((view + "\n" + tokens).includes(contract.status_groups.needs_input_border_color));
  for (const [token, properties] of Object.entries(contract.motion_tokens.tokens)) {
    const implementation = (view + "\n" + tokens).match(new RegExp('"' + token + '": \\{ ([^}]+) \\}'))[1];
    const designToken = design.match(new RegExp('  ' + token + ':\\n((?:    [^\\n]+\\n)+)'))[1];
    assert.ok(implementation.includes('duration_ms: ' + properties.duration_ms), token);
    const controls = properties.timing_function.match(/\((.*)\)/)[1];
    assert.ok(implementation.includes('easing: [' + controls + ']'), token);
    assert.ok(designToken.includes('duration: ' + properties.duration_ms + 'ms'), token);
    assert.ok(designToken.includes('timingFunction: ' + properties.timing_function), token);
    if (properties.color_space) {
      assert.ok(implementation.includes('color_space: "' + properties.color_space + '"'));
      assert.ok(designToken.includes('colorSpace: ' + properties.color_space));
    }
  }
});
