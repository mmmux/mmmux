import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { registerHooks } from "node:module";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";

const ROOT = path.resolve(import.meta.dirname, "..");

// Provide minimal nsh runtime primitives (`signal`, `host`) so Node executes the real `desktop/mmmux-tray/state.ts`.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "nsh") {
      return { shortCircuit: true, url: "nsh:shim" };
    }
    if (specifier === "./native" && context.parentURL?.endsWith("/desktop/mmmux-tray/state.ts")) {
      return { shortCircuit: true, url: "native:shim" };
    }
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (url === "native:shim") {
      return {
        shortCircuit: true,
        format: "module",
        source: `
          export async function callBridge() {
            throw new Error("mmmuxd.sock native bridge not attached");
          }
        `,
      };
    }
    if (url === "nsh:shim") {
      return {
        shortCircuit: true,
        format: "module",
        source: `
          export function signal(initial) {
            let value = initial;
            const fn = () => value;
            fn.set = (next) => { value = next; };
            fn.update = (updater) => { value = updater(value); };
            return fn;
          }
          export const host = {
            async call() {
              throw new Error("mmmuxd.sock bridge not attached");
            },
          };
        `,
      };
    }
    return nextLoad(url, context);
  },
});

function createUnixSocketTransport(sockPath) {
  return {
    sendLine(ndjsonLine) {
      return new Promise((resolve, reject) => {
        const client = net.createConnection(sockPath);
        let buf = "";
        let settled = false;
        const done = (err, val) => {
          if (settled) return;
          settled = true;
          client.destroy();
          if (err) reject(err);
          else resolve(val);
        };
        client.on("error", (err) => done(err));
        client.on("connect", () => {
          client.write(ndjsonLine.endsWith("\n") ? ndjsonLine : `${ndjsonLine}\n`);
        });
        client.on("data", (chunk) => {
          buf += chunk.toString("utf8");
          const nl = buf.indexOf("\n");
          if (nl >= 0) {
            done(null, buf.slice(0, nl + 1));
          }
        });
      });
    },
  };
}

test("user confirms TrustFolderSession via real tray createTrayStore over Unix socket and rejects widened/mismatched/unconfirmed receipts | Given real desktop/mmmux-tray/state.ts store and a real node:net NDJSON server on mmmuxd.sock | When syncFromDaemon and submitDecisionViaIpc run for cwd, explicit target_folder mismatch, and missing trusted_folder | Then cwd never widens to parent, canonical trusted_folder updates store, and mismatched or unconfirmed receipts fail closed", async () => {
  const { createTrayStore } = await import(path.join(ROOT, "desktop/mmmux-tray/state.ts"));

  const tmpDir = mkdtempSync(path.join(os.tmpdir(), "mmmux-tray-sock-"));
  const sockPath = path.join(tmpDir, "mmmuxd.sock");
  let mode = "cwd_ok";
  const receivedTrustPaths = [];

  const server = net.createServer((conn) => {
    let buf = "";
    conn.on("data", (chunk) => {
      buf += chunk.toString("utf8");
      let nl;
      while ((nl = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line) continue;
        const req = JSON.parse(line);
        let result = {};
        if (req.method === "daemon.status") {
          result = {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_sock_1",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "1",
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 1,
            authorized_workspaces_count: 0,
          };
        } else if (req.method === "computers.list") {
          result = { computers: [] };
        } else if (req.method === "guard.list_pending") {
          const pendingItem = mode === "cwd_ok"
            ? {
                approval_id: "apr_sock_cwd",
                caller_principal: "claude-web",
                device_id: "dev_1",
                tool: "exec_cmd",
                target: "/tmp/proj",
                hold_seconds: 20,
                expires_at_unix: 999999,
                status: "pending",
              }
            : {
                approval_id: "apr_sock_explicit",
                caller_principal: "claude-web",
                device_id: "dev_1",
                tool: "write_file",
                target: "/tmp/proj-a/live.md",
                target_folder: "/tmp/proj-a",
                hold_seconds: 20,
                expires_at_unix: 999999,
                status: "pending",
              };
          result = { pending: [pendingItem] };
        } else if (req.method === "entitlement.status") {
          result = {
            jti: "e1",
            tenant_id: "t1",
            tier: "personal",
            max_devices: 2,
            device_rank: 1,
            capabilities: [],
          };
        } else if (req.method === "guard.submit_decision") {
          receivedTrustPaths.push(req.params?.trust_folder_path ?? null);
          if (mode === "cwd_ok") {
            result = {
              approval_id: req.params.approval_id,
              decision: req.params.decision,
              accepted: true,
              trusted_folder: "/tmp/proj",
              folder_trusted: true,
            };
          } else if (mode === "explicit_mismatch") {
            result = {
              approval_id: req.params.approval_id,
              decision: req.params.decision,
              accepted: true,
              trusted_folder: "/tmp/proj-b",
              folder_trusted: true,
            };
          } else {
            result = {
              approval_id: req.params.approval_id,
              decision: req.params.decision,
              accepted: true,
            };
          }
        }
        conn.write(`${JSON.stringify({ jsonrpc: "2.0", id: req.id, result })}\n`);
      }
    });
  });

  await new Promise((resolve) => server.listen(sockPath, resolve));
  try {
    const store = createTrayStore(createUnixSocketTransport(sockPath));

    // 1. cwd target without target_folder must NOT widen to "/tmp", omits trust_folder_path, consumes daemon canonical "/tmp/proj"
    await store.syncFromDaemon();
    assert.equal(store.pendingApproval()?.targetFolder, null);
    const ok = await store.submitDecisionViaIpc("TrustFolderSession");
    assert.equal(ok, true);
    assert.equal(store.pendingApproval()?.status, "trusted_folder");
    assert.equal(store.pendingApproval()?.targetFolder, "/tmp/proj");
    assert.ok(store.authorizedFolders().includes("/tmp/proj"));
    assert.deepEqual(receivedTrustPaths, [null]);

    // 2. Explicit target_folder mismatch fails closed
    mode = "explicit_mismatch";
    await store.syncFromDaemon();
    assert.equal(store.pendingApproval()?.targetFolder, "/tmp/proj-a");
    const mismatchOk = await store.submitDecisionViaIpc("TrustFolderSession");
    assert.equal(mismatchOk, false);
    assert.equal(store.pendingApproval()?.status, "pending");
    assert.equal(store.ipcSyncState(), "error");
    assert.match(store.ipcErrorMessage() ?? "", /mismatch/);

    // 3. Unconfirmed receipt without trusted_folder fails closed
    mode = "missing_trusted";
    await store.syncFromDaemon();
    const unconfirmedOk = await store.submitDecisionViaIpc("TrustFolderSession");
    assert.equal(unconfirmedOk, false);
    assert.equal(store.pendingApproval()?.status, "pending");
    assert.equal(store.ipcSyncState(), "error");
    assert.match(store.ipcErrorMessage() ?? "", /trusted_folder/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(tmpDir, { recursive: true, force: true });
  }
});
