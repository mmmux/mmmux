import { expect, open, test } from "nsh/test";
import { approvalCountdown, createNoticeRouter, locateApproval, motionTokens, queueGroups } from "./approval-panel";
import { createOnboarding, funnelStages, type OnboardingPort, type OAuthProgress } from "./onboarding";
import { createInMemoryDaemonIpcTransport, createTrayStore, type PendingApproval } from "./state";

const discovery = { clients: ["Claude"], machine: "Fixture Mac", paired: true, daemon_running: true, connections_url: "https://app.mmmux.com/connections" };

function harness() {
  let time = 1000;
  let facts = { ...discovery };
  let pick: string | null = "/fixture/project";
  let oauth: ((stage: OAuthProgress) => void) | undefined;
  let finish: ((error: Error | null) => void) | undefined;
  let cancellations = 0;
  const authorized: string[] = [];
  const sessionGrants: boolean[] = [];
  const links: string[] = [];
  const port: OnboardingPort = {
    discover: async () => facts,
    pair: async token => {
      if (token !== "fixture-token") throw new Error("pairing_failed");
      facts = { ...facts, paired: true };
    },
    pick: async () => pick,
    add: async (path, trust) => { authorized.push(path); sessionGrants.push(trust); },
    openBrowser: async url => { links.push(url); },
    startService: async () => { facts = { ...facts, daemon_running: true }; },
    beginOAuth: (_folder, progress, end) => {
      oauth = progress;
      finish = end;
      return () => { cancellations++; };
    },
  };
  return { flow: createOnboarding(port, () => time), authorized, links, sessionGrants,
    now: (value: number) => { time = value; }, setFacts: (values: Partial<typeof discovery>) => { facts = { ...facts, ...values }; },
    setPick: (path: string | null) => { pick = path; }, progress: (stage: OAuthProgress) => oauth?.(stage),
    end: (error: Error | null) => finish?.(error), cancellations: () => cancellations,
  };
}

test("user finishes setup through verified stages | Given installed clients and a ready daemon | When a folder is selected and browser authorization returns | Then the five events are ordered and contain only elapsed time", async () => {
  const h = harness();
  expect(h.flow.step()).toBe(1);
  h.now(1400);
  await h.flow.discover();
  expect(h.flow.step()).toBe(2);
  expect(h.flow.readAllowed()).toBe(true);
  expect(h.flow.sessionTrust()).toBe(true);
  h.now(2500);
  await h.flow.chooseFolder();
  expect(h.authorized).toEqual(["/fixture/project"]);
  expect(h.sessionGrants).toEqual([true]);
  expect(h.flow.step()).toBe(3);
  h.flow.authorize();
  expect(h.flow.completed()).toBe(false);
  h.now(4800);
  h.progress("oauth_completed");
  expect(h.flow.completed()).toBe(false);
  h.now(6200);
  h.progress("first_read_success");
  h.end(null);
  expect(h.flow.completed()).toBe(true);
  expect(h.flow.events().map(item => item.event)).toEqual([...funnelStages]);
  expect(h.flow.events()[4].duration_ms).toBe(5200);
  expect(JSON.stringify(h.flow.events()).includes("/fixture")).toBe(false);
});

test("user recovers setup without stale success | Given pairing and launch failures | When recovery is selected and an OAuth attempt is cancelled | Then settings are preserved and late results cannot finish setup", async () => {
  const h = harness();
  h.setFacts({ paired: false, daemon_running: false });
  await h.flow.discover();
  expect(h.flow.failure()).toBe("device_unpaired");
  await h.flow.recover();
  expect(h.links).toEqual([discovery.connections_url]);
  await h.flow.pair("invalid-token");
  expect(h.flow.failure()).toBe("pairing_failed");
  await h.flow.pair("fixture-token");
  expect(h.flow.failure()).toBe("daemon_unreachable");
  await h.flow.recover();
  expect(h.flow.step()).toBe(2);
  h.setPick(null);
  await h.flow.chooseFolder();
  expect(h.flow.step()).toBe(2);
  expect(h.authorized).toEqual([]);
  h.setPick("/fixture/project");
  h.flow.sessionTrust.set(false);
  await h.flow.chooseFolder();
  expect(h.authorized).toEqual(["/fixture/project"]);
  expect(h.sessionGrants).toEqual([false]);
  h.flow.authorize();
  h.end(new Error("oauth_timed_out"));
  expect(h.flow.failure()).toBe("oauth_timed_out");
  await h.flow.recover();
  h.flow.cancel();
  h.progress("oauth_completed");
  h.progress("first_read_success");
  expect(h.flow.completed()).toBe(false);
  expect(h.cancellations()).toBe(1);
});

test("user finds approvals first and can still see muted critical requests | Given task events and muted updates | When a hold advances and a notification is routed | Then grouping, badge, deep link and seconds follow the actual queue", () => {
  const row: PendingApproval = { approvalId: "apr_12", tool: "mmmux_exec", target: "", deviceId: "mac", holdSeconds: 20,
    expiresAtUnix: 1320, holdUntilUnix: 1020, status: "pending" };
  const tasks = [{ task_id: "a", local_seq: 1, status: "working", device_id: "mac" },
    { task_id: "a", local_seq: 2, status: "done", device_id: "mac" },
    { task_id: "b", local_seq: 3, status: "blocked" }, { task_id: "c", local_seq: 4, status: "working" }];
  const sent: string[] = [], closed: string[] = [], badges: number[] = [];
  const router = createNoticeRouter({ show: id => sent.push(id), close: id => closed.push(id), badge: value => badges.push(value) });
  router.muteMachine("mac");
  router.update([row], queueGroups(tasks).done, () => "Fixture Mac");
  router.update([row], queueGroups(tasks).done, () => "Fixture Mac");
  expect(sent).toEqual(["apr_12"]);
  expect(badges).toEqual([1]);
  router.update([], [], () => "Fixture Mac");
  expect(closed).toEqual(["apr_12"]);
  expect(badges).toEqual([1, 0]);
  expect(queueGroups(tasks).waiting[0].task_id).toBe("b");
  expect(queueGroups(tasks).working[0].task_id).toBe("c");
  expect(approvalCountdown(row, 1019)).toEqual({ live: true, seconds: 1 });
  expect(approvalCountdown(row, 1020)).toEqual({ live: false, seconds: 300 });
  expect(approvalCountdown(row, 1320).seconds).toBe(0);
  expect(locateApproval("mmmux://guard?approval_id=apr_12")).toBe("apr_12");
  expect(locateApproval("mmmux://guard?approval_id=apr_12&action=allow")).toBeNull();
});

test("user can approve while motion is in flight | Given a ready queue and independent motion tokens | When approving and pausing access | Then IPC decisions settle without animation completion", async () => {
  const store = createTrayStore(createInMemoryDaemonIpcTransport());
  await store.syncFromDaemon();
  expect(motionTokens["approval-enter"].paint_only).toBe(true);
  expect(await store.submitDecisionViaIpc("AllowOnce", "apr_101")).toBe(true);
  expect(store.approvalQueue()).toEqual([]);
  expect(store.recentApprovals()[0].status).toBe("allowed_once");
  expect(await store.setKillSwitchViaIpc(true)).toBe(true);
  expect(store.killSwitchState()).toBe("engaged");
});

test("user can open Guard while setup is checking | Given the native tray entry and no packaged executable | When switching from setup to Guard | Then the tray keeps access unconfirmed and displays the approval queue", async () => {
  const app = await open("./Tray.tsx");
  expect(app.texts()).toContain("Find your AI and local service");
  expect(app.texts()).toContain("Access unconfirmed");
  await app.press("Guard");
  expect(app.texts()).toContain("Needs input");
  expect(app.texts()).toContain("Working");
  expect(app.texts()).toContain("Done");
  expect(app.texts()).toContain("No approvals waiting");
});
