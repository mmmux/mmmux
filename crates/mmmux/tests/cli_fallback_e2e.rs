//! Integration tests for all six `mm` CLI fallback subcommand trees (Spec §3)
//! running offline with zero external multiplexers (`hc`, `rex`, `tmux`) installed.

use mmmux::cli_fallback::{CliContext, run_fallback_cli_with_ctx};
use mmmux_core::event_ledger::SqliteEventLedger;
use mmmux_proto::orchestration::TaskChannelKind;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempFixture {
    root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    workspace: PathBuf,
    socket: PathBuf,
}

impl TempFixture {
    fn new(label: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), label)
    }

    fn new_in(tmp: &std::path::Path, label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = tmp.join(format!("mmmux-cli-fb-{label}-{}-{seq}", std::process::id()));
        let home = root.join("home");
        let config = home.join(".config").join("mmmux");
        let workspace = root.join("workspace");
        let socket = config.join("mmmuxd.sock");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        Self {
            root,
            home,
            config,
            workspace,
            socket,
        }
    }

    fn ctx_no_ext_mux(&self) -> CliContext {
        // Provide only /bin and /usr/bin (no brew/hc/rex/tmux) so fallback paths are exercised.
        CliContext {
            home_dir: self.home.clone(),
            config_dir: self.config.clone(),
            socket_path: self.socket.clone(),
            path_dirs: Vec::new(),
            os: "macos".to_owned(),
            is_tty: false,
            confirm_fn: None,
        }
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[tokio::test]
async fn doctor_and_runtime_work_without_external_multiplexers() {
    let fx = TempFixture::new("doctor");
    let ctx = fx.ctx_no_ext_mux();

    // 1. mm doctor --json --fix creates private config dir & selects mm_native.
    let out = run_fallback_cli_with_ctx(&argv(&["doctor", "--json", "--fix"]), &ctx)
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["recommended_kernel"], "mm_native");
    assert_eq!(v["daemon"]["running"], false);
    assert_eq!(v["sandbox"]["openat_nofollow"], cfg!(unix));
    assert!(fx.config.is_dir());

    // 2. mm runtime check --json reports mm_native available.
    let rt_out = run_fallback_cli_with_ctx(&argv(&["runtime", "check", "--json"]), &ctx)
        .await
        .unwrap();
    let rt: Value = serde_json::from_str(&rt_out).unwrap();
    assert_eq!(rt["recommended_kernel"], "mm_native");

    // 3. mm runtime install tmux with fake brew in PATH WITHOUT --yes MUST NOT execute.
    let fake_bin = fx.root.join("fake-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let marker = fx.root.join("brew-ran");
    let brew_path = fake_bin.join("brew");
    #[cfg(not(unix))]
    let _ = &brew_path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(
            &brew_path,
            format!("#!/bin/sh\necho ran > {}\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&brew_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ctx_with_brew = CliContext {
        home_dir: fx.home.clone(),
        config_dir: fx.config.clone(),
        socket_path: fx.socket.clone(),
        path_dirs: vec![fake_bin],
        os: "macos".to_owned(),
        is_tty: false,
        confirm_fn: None,
    };
    let inst_out = run_fallback_cli_with_ctx(
        &argv(&["runtime", "install", "tmux", "--json"]),
        &ctx_with_brew,
    )
    .await
    .unwrap();
    let inst: Value = serde_json::from_str(&inst_out).unwrap();
    assert_eq!(inst["remote_script_execution"], "refused");
    assert_eq!(inst["results"][0]["executed"], false);
    assert_eq!(inst["results"][0]["confirmed"], false);
    assert_eq!(inst["results"][0]["status"], "confirmation_required");
    assert!(
        !marker.exists(),
        "must never silently run package manager without --yes"
    );

    // 4. mm runtime adopt guides bridged_via_hc -> direct_enrolled.
    let adopt_out =
        run_fallback_cli_with_ctx(&argv(&["runtime", "adopt", "macmini", "--json"]), &ctx)
            .await
            .unwrap();
    let adopt: Value = serde_json::from_str(&adopt_out).unwrap();
    assert_eq!(adopt["from_enrollment_mode"], "bridged_via_hc");
    assert_eq!(adopt["target_enrollment_mode"], "direct_enrolled");
}

#[tokio::test]
async fn exec_and_command_lifecycle_write_sqlite_exec_ledger() {
    let fx = TempFixture::new("exec");
    let ctx = fx.ctx_no_ext_mux();
    let ws = fx.workspace.to_string_lossy().into_owned();

    // 1. Synchronous mm exec succeeds.
    let exec_out = run_fallback_cli_with_ctx(
        &argv(&[
            "exec",
            "--workspace",
            &ws,
            "--json",
            "--",
            "/bin/echo",
            "hello-m1c",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let ex: Value = serde_json::from_str(&exec_out).unwrap();
    assert_eq!(ex["ok"], true);
    assert_eq!(ex["stdout"].as_str().unwrap().trim(), "hello-m1c");

    // 2. Sensitive path rejected.
    let bad_ws = fx.home.join(".ssh");
    fs::create_dir_all(&bad_ws).unwrap();
    let bad_err = run_fallback_cli_with_ctx(
        &argv(&[
            "exec",
            "--workspace",
            &bad_ws.to_string_lossy(),
            "--",
            "/bin/echo",
            "nope",
        ]),
        &ctx,
    )
    .await
    .unwrap_err();
    assert!(bad_err.message.contains("sensitive_path_guard"));

    // 3. Timeout kills hung process cleanly.
    let to_out = run_fallback_cli_with_ctx(
        &argv(&["exec", "--timeout", "1", "--json", "--", "/bin/sleep", "10"]),
        &ctx,
    )
    .await
    .unwrap();
    let to: Value = serde_json::from_str(&to_out).unwrap();
    assert_eq!(to["timed_out"], true);
    assert_eq!(to["ok"], false);

    // 4. mm command start -> list -> read -> kill.
    let start_out = run_fallback_cli_with_ctx(
        &argv(&[
            "command",
            "start",
            "--workspace",
            &ws,
            "--name",
            "bg-sleeper",
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "echo bg_ready; sleep 30",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let started: Value = serde_json::from_str(&start_out).unwrap();
    let exec_id = started["exec_id"].as_str().unwrap().to_owned();
    assert_eq!(started["channel"], "exec");

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let list_out =
        run_fallback_cli_with_ctx(&argv(&["command", "list", "--active", "--json"]), &ctx)
            .await
            .unwrap();
    let list: Value = serde_json::from_str(&list_out).unwrap();
    assert!(
        list["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["exec_id"] == exec_id)
    );

    let read_out = run_fallback_cli_with_ctx(&argv(&["command", "read", &exec_id, "--json"]), &ctx)
        .await
        .unwrap();
    let read: Value = serde_json::from_str(&read_out).unwrap();
    assert!(read["output"].as_str().unwrap().contains("bg_ready"));

    let kill_out = run_fallback_cli_with_ctx(
        &argv(&["command", "kill", &exec_id, "--signal", "KILL", "--json"]),
        &ctx,
    )
    .await
    .unwrap();
    let killed: Value = serde_json::from_str(&kill_out).unwrap();
    assert_eq!(killed["ok"], true);
    assert_eq!(killed["status"], "killed");

    // Verify SQLite EventLedger recorded TaskChannelKind::Exec events.
    let ledger = SqliteEventLedger::open(&fx.config.join("events.sqlite3")).unwrap();
    let events = ledger.query_since(0, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.channel == TaskChannelKind::Exec && e.task_id == exec_id)
    );
}

#[tokio::test]
async fn skill_list_load_install_sha256_and_sync_to_agent_homes() {
    let fx = TempFixture::new("skill");
    let ctx = fx.ctx_no_ext_mux();

    // 1. Built-in list & load.
    let list_out = run_fallback_cli_with_ctx(&argv(&["skill", "list", "--json"]), &ctx)
        .await
        .unwrap();
    let list: Value = serde_json::from_str(&list_out).unwrap();
    assert!(
        list["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "mmmux" && s["source"] == "builtin")
    );

    let loaded = run_fallback_cli_with_ctx(&argv(&["skill", "load", "mmmux", "--raw"]), &ctx)
        .await
        .unwrap();
    assert!(loaded.contains("mmmux"));

    // 2. Install local user skill with valid SHA-256 and reject bad SHA-256.
    let src_dir = fx.root.join("my-custom-skill");
    fs::create_dir_all(&src_dir).unwrap();
    let skill_body = "# Custom Skill\nUse deterministic verification.\n";
    fs::write(src_dir.join("SKILL.md"), skill_body).unwrap();
    let bad_err = run_fallback_cli_with_ctx(
        &argv(&[
            "skill",
            "install",
            &src_dir.to_string_lossy(),
            "--sha256",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ]),
        &ctx,
    )
    .await
    .unwrap_err();
    assert!(bad_err.message.contains("sha256 mismatch"));

    let digest = mmmux_core::sha256_digest(skill_body.as_bytes());
    let mut sha_hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(sha_hex, "{b:02x}");
    }
    let inst_out = run_fallback_cli_with_ctx(
        &argv(&[
            "skill",
            "install",
            &src_dir.to_string_lossy(),
            "--sha256",
            &sha_hex,
            "--json",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let inst: Value = serde_json::from_str(&inst_out).unwrap();
    assert_eq!(inst["ok"], true);
    assert_eq!(inst["name"], "my-custom-skill");

    // 3. Sync to all agent directories under isolated HOME.
    let sync_out =
        run_fallback_cli_with_ctx(&argv(&["skill", "sync", "--target", "all", "--json"]), &ctx)
            .await
            .unwrap();
    let sync: Value = serde_json::from_str(&sync_out).unwrap();
    assert_eq!(sync["ok"], true);
    assert_eq!(sync["synced"].as_array().unwrap().len(), 6);
    assert!(fx.home.join(".codex/skills/mmmux/SKILL.md").is_file());
    assert!(
        fx.home
            .join(".codex/skills/my-custom-skill/SKILL.md")
            .is_file()
    );
    assert!(fx.home.join(".claude/skills/mmmux/SKILL.md").is_file());
    assert!(
        fx.home
            .join(".gemini/antigravity/skills/mmmux/SKILL.md")
            .is_file()
    );
    assert!(
        fx.home
            .join(".config/opencode/skills/mmmux/SKILL.md")
            .is_file()
    );
    assert!(fx.home.join(".pi/agent/skills/mmmux/SKILL.md").is_file());
    assert!(fx.home.join(".agents/skills/mmmux/SKILL.md").is_file());
}

#[tokio::test]
async fn zero_mux_session_orchestration_ls_spawn_send_wait_graph_stop() {
    let fx = TempFixture::new("orch");
    let ctx = fx.ctx_no_ext_mux();

    // 1. Spawn root interactive session (cat) on mm_native.
    let root_out = run_fallback_cli_with_ctx(
        &argv(&[
            "spawn",
            "--kernel",
            "auto",
            "--name",
            "root-agent",
            "--json",
            "--",
            "/bin/cat",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let root: Value = serde_json::from_str(&root_out).unwrap();
    let root_id = root["session_id"].as_str().unwrap().to_owned();
    assert!(root_id.starts_with("mm_native:pty_"));

    // 2. Spawn child session with --parent <root_id>.
    let child_out = run_fallback_cli_with_ctx(
        &argv(&[
            "spawn",
            "--parent",
            &root_id,
            "--name",
            "child-worker",
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "echo child_ok:$MMMUX_PARENT_SESSION_ID",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let child: Value = serde_json::from_str(&child_out).unwrap();
    let child_id = child["session_id"].as_str().unwrap().to_owned();
    assert_eq!(child["parent_session_id"], root_id);

    // 3. Send with idempotency dedupe.
    let send1_out = run_fallback_cli_with_ctx(
        &argv(&[
            "send",
            &root_id,
            "ping",
            "--idempotency-key",
            "k-dup-1",
            "--json",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let send1: Value = serde_json::from_str(&send1_out).unwrap();
    assert_eq!(send1["duplicate_ignored"], false);

    let send2_out = run_fallback_cli_with_ctx(
        &argv(&[
            "send",
            &root_id,
            "ping",
            "--idempotency-key",
            "k-dup-1",
            "--json",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let send2: Value = serde_json::from_str(&send2_out).unwrap();
    assert_eq!(send2["duplicate_ignored"], true);

    // 4. Wait for child to complete.
    let wait_out = run_fallback_cli_with_ctx(
        &argv(&[
            "wait",
            &child_id,
            "--until",
            "done",
            "--timeout",
            "5",
            "--json",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let wait_res: Value = serde_json::from_str(&wait_out).unwrap();
    assert_eq!(wait_res["timed_out"], false, "wait={wait_res}");
    assert_eq!(wait_res["state"], "done");

    // 5. Verify child actually received MMMUX_PARENT_SESSION_ID env var.
    let child_native = child_id.strip_prefix("mm_native:").unwrap();
    let child_log = fs::read_to_string(
        fx.config
            .join("native-sessions")
            .join(child_native)
            .join("output.log"),
    )
    .unwrap();
    assert!(child_log.contains(&format!("child_ok:{root_id}")));

    // 6. Verify graph tree & json.
    let tree = run_fallback_cli_with_ctx(&argv(&["graph", "--format", "tree"]), &ctx)
        .await
        .unwrap();
    assert!(tree.contains(&root_id));
    assert!(tree.contains(&child_id));

    let gjson_out = run_fallback_cli_with_ctx(&argv(&["graph", "--format", "json"]), &ctx)
        .await
        .unwrap();
    let gjson: Value = serde_json::from_str(&gjson_out).unwrap();
    assert!(
        gjson["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| { e["from"] == root_id && e["to"] == child_id && e["kind"] == "spawned_by" })
    );

    // 7. Stop root cleanly; default ls hides ended child, --all includes it.
    let ls_active_out =
        run_fallback_cli_with_ctx(&argv(&["ls", "--kernel", "mm_native", "--json"]), &ctx)
            .await
            .unwrap();
    let ls_active: Value = serde_json::from_str(&ls_active_out).unwrap();
    assert_eq!(ls_active["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(ls_active["sessions"][0]["session_id"], root_id);

    let ls_out = run_fallback_cli_with_ctx(
        &argv(&["ls", "--kernel", "mm_native", "--all", "--json"]),
        &ctx,
    )
    .await
    .unwrap();
    let ls: Value = serde_json::from_str(&ls_out).unwrap();
    assert_eq!(ls["sessions"].as_array().unwrap().len(), 2);

    let stop_out = run_fallback_cli_with_ctx(&argv(&["stop", &root_id, "--force", "--json"]), &ctx)
        .await
        .unwrap();
    let stop: Value = serde_json::from_str(&stop_out).unwrap();
    assert_eq!(stop["ok"], true);
    assert_eq!(stop["state"], "killed");
}

#[cfg(unix)]
#[tokio::test]
async fn m2c_offline_cli_discovers_and_spawns_tmux_and_rex_sessions() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = TempFixture::new("m2c_offline_kernels");
    let bin_dir = fx.root.join("mock-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let mk_bin = |name: &str, body: &str| {
        let p = bin_dir.join(name);
        fs::write(&p, body).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
    };
    mk_bin(
        "tmux",
        r#"#!/bin/sh
case "$1" in
  -V) echo "tmux 3.6b" ;;
  set-option) exit 0 ;;
  set-environment) exit 0 ;;
  list-panes) printf "%%3\tdev\t0\t/tmp\tsh\t0\ttmux-off\n" ;;
  new-session) echo "%12" ;;
  *) exit 0 ;;
esac
"#,
    );
    mk_bin(
        "rex",
        r#"#!/bin/sh
case "$1" in
  --version) echo "rex 1.0" ;;
  ls) echo '[{"id":"rx_5","title":"rex-off","status":"idle"}]' ;;
  spawn) echo '{"id":"rx_9","title":"rex-new","status":"working"}' ;;
  *) exit 0 ;;
esac
"#,
    );
    let ctx = CliContext {
        home_dir: fx.home.clone(),
        config_dir: fx.config.clone(),
        socket_path: fx.socket.clone(),
        path_dirs: vec![bin_dir],
        os: std::env::consts::OS.to_owned(),
        is_tty: false,
        confirm_fn: None,
    };

    let ls_out = run_fallback_cli_with_ctx(&argv(&["ls", "--json"]), &ctx)
        .await
        .unwrap();
    let ls: Value = serde_json::from_str(&ls_out).unwrap();
    let sids: Vec<&str> = ls["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(sids.contains(&"tmux:%3"), "sids={sids:?}");
    assert!(sids.contains(&"rex:rx_5"), "sids={sids:?}");

    let tmux_spawn = run_fallback_cli_with_ctx(
        &argv(&[
            "spawn", "--kernel", "tmux", "--name", "t-new", "--json", "--", "/bin/sh",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let ts: Value = serde_json::from_str(&tmux_spawn).unwrap();
    assert_eq!(ts["session_id"], "tmux:%12");
    assert_eq!(ts["kernel"], "tmux");

    let rex_spawn = run_fallback_cli_with_ctx(
        &argv(&[
            "spawn", "--kernel", "rex", "--name", "r-new", "--json", "--", "/bin/sh",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let rs: Value = serde_json::from_str(&rex_spawn).unwrap();
    assert_eq!(rs["session_id"], "rex:rx_9");
    assert_eq!(rs["kernel"], "rex");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tell_delivers_over_the_daemon_socket_and_watch_resumes_from_its_cursor() {
    use mmmux::host::HostV2Runtime;
    use mmmux_core::ipc::{IpcClient, IpcServer};
    use serde_json::json;
    use std::process::{Command, Stdio};
    use std::sync::Arc;

    let fx = TempFixture::new_in(std::path::Path::new("/tmp"), "tell-watch");
    let daemon = Arc::new(HostV2Runtime::new(Default::default(), None));
    fs::create_dir_all(&fx.config).unwrap();
    daemon
        .ipc_state
        .set_event_ledger_path(&fx.config.join("events.db"))
        .unwrap();
    daemon
        .kernel_registry
        .mm_native()
        .set_tmp_root(fx.config.join("pty"));
    daemon.guard.set_local_full_access(true);
    daemon.install_local_mcp_handler();
    let server = IpcServer::bind_unix(&fx.socket, daemon.ipc_state.clone())
        .await
        .unwrap()
        .spawn();
    let mut ipc = IpcClient::connect_unix(&fx.socket).await.unwrap();
    let captured = fx.workspace.join("received.txt");
    let spawn = ipc.sessions_spawn(json!({
        "kernel": "mm_native",
        "command": ["/bin/sh", "-c", "for i in 1 2 3 4 5 6; do IFS= read -r line; printf '%s\\n' \"$line\"; done > \"$1\"", "sh", captured],
    })).await.unwrap();
    let target = spawn["session_id"].as_str().unwrap();
    let since = ipc.graph_snapshot().await.unwrap()["watch_cursor"].to_string();
    let from = "rex:source";
    let reply_to = "hc:reply";
    let private_text = "m8a plaintext Ω canary";
    let mm = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mmmux"));
        cmd.env("HOME", &fx.home)
            .env("MMMUX_SOCKET", &fx.socket)
            .env("MMMUX_SESSION_ID", from)
            .env("PATH", "/usr/bin:/bin");
        cmd
    };
    let watch = mm()
        .args([
            "watch",
            "--since",
            &since,
            "--session",
            from,
            "--kernel",
            "mm_native",
            "--timeout",
            "2",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let first = mm()
        .args([
            "tell",
            target,
            private_text,
            "--reply-to",
            reply_to,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&first.stdout).unwrap()["graph_recorded"],
        true
    );

    let methods = ipc.call("mcp.jsonrpc", json!({ "request": {
        "id": 2, "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "mmmux_methods" }
    }})).await.unwrap();
    assert!(methods.to_string().contains("mmmux.sessions.tell"));
    let second = ipc.call("mcp.jsonrpc", json!({ "request": {
        "id": 3, "jsonrpc": "2.0", "method": "tools/call", "params": {
            "name": "mmmux_call", "arguments": { "method": "mmmux.sessions.tell", "params": {
                "target": target, "message": "second message", "from_session_id": from, "wait_ms": 1500
            }}
        }
    }})).await.unwrap();
    assert!(
        second.to_string().contains("\"timed_out\":false"),
        "{second}"
    );
    let expected = format!(
        "<mmmux from=\"{from}\" reply_to=\"{reply_to}\">\n{private_text}\n</mmmux>\n<mmmux from=\"{from}\">\nsecond message\n</mmmux>\n"
    );
    assert_eq!(fs::read_to_string(&captured).unwrap(), expected);

    let watched = tokio::task::spawn_blocking(|| watch.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        watched.status.success(),
        "{}",
        String::from_utf8_lossy(&watched.stderr)
    );
    let lines = String::from_utf8(watched.stdout).unwrap();
    assert!(!lines.contains(private_text));
    let watched: Vec<Value> = lines
        .lines()
        .map(|line| {
            assert!(line.len() < 280);
            serde_json::from_str(line).unwrap()
        })
        .collect();
    assert_eq!(watched.len(), 2, "{watched:?}");
    assert_eq!(watched[0]["event"], "communicates_with");
    assert_eq!(
        watched[0]["payload"]["char_len"],
        private_text.chars().count()
    );
    assert_eq!(watched[1]["payload"]["msg_count"], 2);
    let first_cursor = watched[0]["cursor"].as_u64().unwrap();
    assert!(watched[1]["cursor"].as_u64().unwrap() > first_cursor);

    let replay = mm()
        .args([
            "watch",
            "--since",
            &first_cursor.to_string(),
            "--session",
            from,
            "--once",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(replay.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&replay.stdout).unwrap(),
        watched[1]
    );
    let list = ipc
        .call(
            "events.list",
            json!({ "stream": "graph", "since_seq": first_cursor }),
        )
        .await
        .unwrap();
    assert!(
        list["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event == &watched[1])
    );
    assert!(
        list["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "session.ended")
    );

    let snap = ipc.graph_snapshot().await.unwrap();
    let edge = snap["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["edge_kind"] == "communicates_with")
        .unwrap();
    assert_eq!(edge["from_node_id"], from);
    assert_eq!(edge["to_node_id"], target);
    let metadata: Value = serde_json::from_str(edge["metadata_json"].as_str().unwrap()).unwrap();
    assert_eq!(metadata["msg_count"], 2);
    assert_eq!(metadata.as_object().unwrap().len(), 3);
    for format in ["tree", "json", "dot"] {
        let output = mm().args(["graph", "--format", format]).output().unwrap();
        assert!(output.status.success());
        let rendered = String::from_utf8(output.stdout).unwrap();
        assert!(
            rendered.contains("communicates_with")
                && rendered.contains(from)
                && rendered.contains(target)
        );
        assert!(!rendered.contains(private_text));
    }

    let before_wake = ipc.graph_snapshot().await.unwrap()["watch_cursor"].to_string();
    ipc.call("wake.publish", json!({
        "event_id": "wake_test", "run_id": "run", "task_id": "task", "dispatch_id": "dispatch",
        "pane_id": target, "device_id": "local", "outcome": "accepted", "created_at_ms": 1,
        "compact_summary": format!("ready token=ghp_SecretTokenVerify1234567890 {}", "长".repeat(180)),
    })).await.unwrap();
    let wake = mm()
        .args([
            "watch",
            "--since",
            &before_wake,
            "--session",
            target,
            "--once",
        ])
        .output()
        .unwrap();
    assert!(wake.status.success());
    assert!(wake.stdout.len() <= 280);
    let line = String::from_utf8(wake.stdout).unwrap();
    assert!(line.contains("wakeup.summary") && line.contains("[REDACTED]"));
    assert!(!line.contains("SecretTokenVerify") && !line.contains('\x1b'));

    // A connected daemon rejection must never be replayed by the CLI fallback.
    daemon.guard.kill_switch.engage();
    let denied = mm()
        .args(["tell", target, "should stay unsent"])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("kill switch"));

    drop(ipc);
    server.shutdown().await;
    // Replay the committed events after a new daemon opens the same ledger.
    let daemon = HostV2Runtime::new(Default::default(), None);
    daemon
        .ipc_state
        .set_event_ledger_path(&fx.config.join("events.db"))
        .unwrap();
    let server = IpcServer::bind_unix(&fx.socket, daemon.ipc_state.clone())
        .await
        .unwrap()
        .spawn();
    let replay = mm()
        .args([
            "watch",
            "--since",
            &first_cursor.to_string(),
            "--session",
            from,
            "--once",
        ])
        .output()
        .unwrap();
    assert!(replay.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&replay.stdout).unwrap(),
        watched[1]
    );
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn tell_falls_back_to_offline_native_without_logging_the_message() {
    let fx = TempFixture::new("tell-offline");
    let ctx = fx.ctx_no_ext_mux();
    let captured = fx.workspace.join("received.txt");
    let spawn = run_fallback_cli_with_ctx(
        &argv(&[
            "spawn",
            "--kernel",
            "mm_native",
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "for i in 1 2 3; do IFS= read -r line; printf '%s\n' \"$line\"; done > \"$1\"",
            "sh",
            captured.to_str().unwrap(),
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let session: Value = serde_json::from_str(&spawn).unwrap();
    let target = session["session_id"].as_str().unwrap();
    let result = run_fallback_cli_with_ctx(
        &argv(&[
            "tell",
            target,
            "offline plaintext canary",
            "--from",
            "cli",
            "--wait",
            "--timeout",
            "3",
            "--json",
        ]),
        &ctx,
    )
    .await
    .unwrap();
    let receipt: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(receipt["graph_recorded"], true);
    assert_eq!(receipt["wait"]["state"], "done");
    assert_eq!(
        fs::read_to_string(captured).unwrap(),
        "<mmmux from=\"cli\">\noffline plaintext canary\n</mmmux>\n"
    );
    let graph = run_fallback_cli_with_ctx(&argv(&["graph", "--json"]), &ctx)
        .await
        .unwrap();
    let graph: Value = serde_json::from_str(&graph).unwrap();
    assert_eq!(graph["edges"][0]["kind"], "communicates_with");
    assert_eq!(graph["edges"][0]["metadata"]["msg_count"], 1);
    assert!(!graph.to_string().contains("offline plaintext canary"));
}
