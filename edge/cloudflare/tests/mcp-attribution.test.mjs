import test from "node:test";
import assert from "node:assert/strict";
import { McpMinuteAttribution, classifyMcpAttributionOperation } from "../dist/mcp-attribution.js";

function call(name, args = {}) {
  return { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } };
}

test("mcp attribution classifies only bounded operation names", () => {
  assert.equal(classifyMcpAttributionOperation(call("mmmux_inspect")), "tool:mmmux_inspect");
  assert.equal(classifyMcpAttributionOperation(call("mmmux_call", { method: "continuity.resume" })), "call:continuity");
  assert.equal(classifyMcpAttributionOperation(call("mmmux_call", { method: "mmmux.skill.load" })), "call:mmmux.skill");
  assert.equal(classifyMcpAttributionOperation(call("mmmux_call", { method: "mmmux.not-a-real-method.user-secret" })), "call:mmmux.other");
  assert.equal(classifyMcpAttributionOperation(call("definitely-not-public", { message: "do not log me" })), "tool:unknown");
  assert.equal(classifyMcpAttributionOperation({ method: "totally-user-controlled" }), "rpc:other");
});

test("mcp attribution emits one compact aggregate when the minute rolls over", () => {
  const events = [];
  const logger = {
    info(event, fields) { events.push({ event, fields }); },
    warn() {},
    error() {},
  };
  const attribution = new McpMinuteAttribution(logger);
  attribution.record(call("mmmux_inspect"), 60_001);
  attribution.record(call("mmmux_inspect"), 60_100);
  attribution.record(call("mmmux_git"), 60_200);
  assert.equal(events.length, 0, "current minute stays in memory instead of logging every request");

  attribution.record(call("mmmux_call", { method: "workspace.list" }), 120_001);
  assert.equal(events.length, 1);
  assert.equal(events[0].event, "mcp.minute_attribution");
  assert.deepEqual(events[0].fields, {
    minute_start_ms: 60_000,
    total: 3,
    operations: "tool:mmmux_inspect=2,tool:mmmux_git=1",
  });

  attribution.flush();
  assert.equal(events.length, 2);
  assert.deepEqual(events[1].fields, {
    minute_start_ms: 120_000,
    total: 1,
    operations: "call:workspace=1",
  });
});

test("mcp attribution separates OpenAI-visible operations from workstation forward hops", () => {
  const events = [];
  const logger = {
    info(event, fields) { events.push({ event, fields }); },
    warn() {},
    error() {},
  };
  const attribution = new McpMinuteAttribution(logger);

  const inspect = attribution.record(call("mmmux_inspect"), 60_001);
  assert.equal(inspect, "tool:mmmux_inspect");
  attribution.recordWorkstationForward(inspect, 1, 60_002);

  const skillLoad = attribution.record(call("mmmux_call", { method: "mmmux.skill.load" }), 60_100);
  assert.equal(skillLoad, "call:mmmux.skill");
  // One OpenAI-visible call may forward more than once on a bounded retry.
  attribution.recordWorkstationForward(skillLoad, 2, 60_101);

  // Edge-local tool: no workstation forward, and a zero count must be a no-op.
  attribution.record(call("mmmux_devices"), 60_200);
  attribution.recordWorkstationForward("tool:mmmux_devices", 0, 60_201);

  attribution.record(call("mmmux_inspect"), 120_001);
  assert.equal(events.length, 1);
  assert.equal(events[0].event, "mcp.minute_attribution");
  assert.equal(events[0].fields.minute_start_ms, 60_000);
  assert.equal(events[0].fields.total, 3);
  // Metric is deliberately named for the narrow forward boundary, not total DO fetches.
  assert.equal(events[0].fields.workstation_forward_count, 3);
  assert.equal(events[0].fields.workstation_forwards, "call:mmmux.skill=2,tool:mmmux_inspect=1");
});

test("mcp attribution omits forward fields for a minute with no workstation forwards", () => {
  const events = [];
  const logger = {
    info(event, fields) { events.push({ event, fields }); },
    warn() {},
    error() {},
  };
  const attribution = new McpMinuteAttribution(logger);
  attribution.record(call("mmmux_devices"), 60_001);
  attribution.flush();
  assert.equal(events.length, 1);
  assert.deepEqual(events[0].fields, {
    minute_start_ms: 60_000,
    total: 1,
    operations: "tool:mmmux_devices=1",
  });
});
