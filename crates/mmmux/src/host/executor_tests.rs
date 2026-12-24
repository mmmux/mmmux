use super::*;
use std::fs;

struct Fixture {
    dir: PathBuf,
    workspace: PathBuf,
    runtime: HostV2Runtime,
}

impl Fixture {
    fn new() -> Self {
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let dir = temp.join(format!("mmmux-tools-{}", random_hex_16().unwrap()));
        let workspace = dir.join("primary");
        fs::create_dir_all(&workspace).unwrap();
        let runtime = HostV2Runtime::new(
            Arc::new(RwLock::new(None)),
            Some("dev_executor_test".into()),
        );
        runtime.authorize_workspace(&workspace).unwrap();
        let mut ticket = runtime.entitlement.read().unwrap().clone();
        ticket.tenant_id = "ten_executor_test".into();
        ticket.tier = PlanTier::Pro;
        ticket.capabilities = EntitlementTicket::pro_capabilities();
        runtime.update_ticket(ticket);
        Self {
            dir,
            workspace,
            runtime,
        }
    }

    async fn call(&self, name: &str, args: Value) -> Value {
        self.call_as("caller_test", 1, name, args).await
    }

    async fn call_as(&self, caller: &str, epoch: u64, name: &str, args: Value) -> Value {
        self.runtime
            .execute_admitted_tool_call(
                &IngressAuthority::HostedCloudRelay {
                    tenant_id: "ten_executor_test".into(),
                    session_epoch: epoch,
                },
                json!(1),
                name,
                &args,
                Some(ToolProfile::Pro18),
                caller,
                "dev_executor_test",
                Some(("ten_executor_test", epoch)),
                Duration::from_millis(100),
            )
            .await
    }

    async fn call_after_approval(&self, tool: &str, mut args: Value) -> Value {
        let result = self.call(tool, args.clone()).await;
        if let Some(id) = result["structuredContent"]["approval_id"].as_str() {
            self.runtime
                .guard
                .submit_decision_with_trust_folder(
                    id,
                    ApprovalDecision::AllowOnce,
                    None,
                    unix_now(),
                )
                .unwrap();
            args["approval_id"] = json!(id);
            return self.call(tool, args).await;
        }
        result
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn hosted_approval_funnel_fast_passes_reads_and_invalidates_pending_on_pause() {
    let fixture = Fixture::new();
    let file = fixture.workspace.join("notes.txt");
    fs::write(&file, "private fixture\n").unwrap();
    for (tool, args) in [
        ("mmmux_fs_list", json!({"path": fixture.workspace})),
        ("mmmux_fs_read", json!({"path": file})),
        (
            "mmmux_fs_grep",
            json!({"path": fixture.workspace, "pattern": "fixture"}),
        ),
    ] {
        let result = fixture.call(tool, args).await;
        assert!(result.get("isError").is_none(), "{result}");
    }
    assert!(
        fixture
            .runtime
            .guard
            .tier3
            .list_pending(unix_now())
            .unwrap()
            .is_empty()
    );

    for (tool, args) in [
        (
            "mmmux_fs_edit",
            json!({"path": file, "old_text": "private", "new_text": "edited"}),
        ),
        (
            "mmmux_fs_patch",
            json!({"patch": "--- notes.txt\n+++ notes.txt\n@@ -1 +1 @@\n-private fixture\n+patched\n"}),
        ),
        (
            "mmmux_exec",
            json!({"cwd": fixture.workspace, "command": "printf private-command"}),
        ),
        (
            "dispatch_agent",
            json!({"action": "start", "workspace_path": fixture.workspace, "instruction": "private task"}),
        ),
    ] {
        let result = fixture.call(tool, args).await;
        assert_eq!(
            result["structuredContent"]["code"], "approval_pending",
            "{result}"
        );
        assert!(!result.to_string().contains("private"), "{result}");
    }

    let mut write = json!({"path": file, "content": "changed", "overwrite": true});
    let pending = fixture.call("mmmux_fs_write", write.clone()).await;
    let approval = pending["structuredContent"]["approval_id"]
        .as_str()
        .unwrap();
    fixture.runtime.guard.kill_switch.engage();
    assert!(
        fixture
            .runtime
            .guard
            .list_pending_approvals(unix_now())
            .unwrap()
            .is_empty()
    );
    let result = fixture.call("mmmux_fs_read", json!({"path":file})).await;
    assert_eq!(result["structuredContent"]["code"], "kill_switch_engaged");
    assert!(
        fixture
            .runtime
            .guard
            .submit_decision_with_trust_folder(
                approval,
                ApprovalDecision::AllowOnce,
                None,
                unix_now()
            )
            .is_err()
    );
    fixture.runtime.guard.kill_switch.resume();
    write["approval_id"] = json!(approval);
    let stale = fixture.call("mmmux_fs_write", write).await;
    assert_eq!(
        stale["structuredContent"]["code"], "invalid_approval",
        "{stale}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "private fixture\n");
}

#[tokio::test(start_paused = true)]
async fn hosted_folder_trust_and_resume_are_bound_to_the_original_caller_and_session() {
    let fixture = Fixture::new();
    let folder = fixture.dir.join("project-docs");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("notes.txt");
    fs::write(&file, "trusted fixture\n").unwrap();
    let args = json!({"path": file});
    let pending = fixture.call("mmmux_fs_read", args.clone()).await;
    let details = &pending["structuredContent"];
    let id = details["approval_id"].as_str().unwrap();
    assert_eq!(details["code"], "approval_pending");
    assert_eq!(details["target_folder"], "…/project-docs");
    assert!(
        pending["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Open Guard on dev_executor_test")
    );
    assert!(!pending.to_string().contains(fixture.dir.to_str().unwrap()));
    let mut resume = args.clone();
    resume["approval_id"] = json!(id);
    let still_pending = fixture.call("mmmux_fs_read", resume.clone()).await;
    assert_eq!(still_pending["structuredContent"]["approval_id"], id);

    let trusted = fixture
        .runtime
        .guard
        .submit_decision_with_trust_folder(
            id,
            ApprovalDecision::TrustFolderSession,
            None,
            unix_now(),
        )
        .unwrap();
    assert_eq!(trusted.as_deref(), Some(folder.as_path()));
    for (caller, epoch, args) in [
        ("other_caller", 1, resume.clone()),
        ("caller_test", 2, resume.clone()),
        (
            "caller_test",
            1,
            json!({"approval_id": id, "path": file, "start_line": 2}),
        ),
    ] {
        let result = fixture.call_as(caller, epoch, "mmmux_fs_read", args).await;
        assert_eq!(
            result["structuredContent"]["code"], "invalid_approval",
            "{result}"
        );
    }
    let result = fixture.call("mmmux_fs_read", resume.clone()).await;
    assert_eq!(
        result["structuredContent"]["files"][0]["content"], "trusted fixture",
        "{result}"
    );
    let replay = fixture.call("mmmux_fs_read", resume).await;
    assert_eq!(replay["structuredContent"]["code"], "invalid_approval");
    let trusted_read = fixture.call("mmmux_fs_read", args.clone()).await;
    assert_eq!(
        trusted_read["structuredContent"]["files"][0]["content"],
        "trusted fixture"
    );
    let other = fixture
        .call_as("other_caller", 1, "mmmux_fs_read", args.clone())
        .await;
    assert_eq!(other["structuredContent"]["code"], "approval_pending");
    fixture
        .runtime
        .guard
        .clear_hosted_approvals("ten_executor_test", 1);
    let reconnect = fixture
        .call_as("caller_test", 2, "mmmux_fs_read", args.clone())
        .await;
    assert_eq!(reconnect["structuredContent"]["code"], "approval_pending");
    let once = reconnect["structuredContent"]["approval_id"]
        .as_str()
        .unwrap();
    fixture
        .runtime
        .guard
        .submit_decision_with_trust_folder(once, ApprovalDecision::AllowOnce, None, unix_now())
        .unwrap();
    let mut pending_resume = args.clone();
    pending_resume["approval_id"] = json!(once);
    let allowed_once = fixture
        .call_as("caller_test", 2, "mmmux_fs_read", pending_resume)
        .await;
    assert_eq!(
        allowed_once["structuredContent"]["files"][0]["content"], "trusted fixture",
        "{allowed_once}"
    );
    let next_read = fixture
        .call_as("caller_test", 2, "mmmux_fs_read", args)
        .await;
    assert_eq!(next_read["structuredContent"]["code"], "approval_pending");
}

#[tokio::test]
async fn hosted_grep_accepts_path_and_gives_root_precedence() {
    let fixture = Fixture::new();
    fs::write(fixture.workspace.join("notes.txt"), "grep fixture\n").unwrap();
    for arguments in [
        json!({"path": fixture.workspace, "pattern": "fixture"}),
        json!({"root": fixture.workspace, "path": fixture.dir, "pattern": "fixture"}),
    ] {
        let result = fixture.call("mmmux_fs_grep", arguments).await;
        assert_eq!(
            result["structuredContent"]["matches"][0]["text"], "grep fixture",
            "{result}"
        );
    }
    let denied = fixture
        .call(
            "mmmux_fs_grep",
            json!({
                "root": fixture.dir, "path": fixture.workspace, "pattern": "fixture",
            }),
        )
        .await;
    assert_eq!(
        denied["structuredContent"]["code"], "approval_pending",
        "{denied}"
    );
}

#[tokio::test]
async fn serve_allow_exec_preserves_default_approval_and_workspace_fences() {
    let fixture = Fixture::new();
    let parse = |flags: &[&str], workspace: bool| {
        let mut args = vec![
            "serve".into(),
            "--socket-dir".into(),
            fixture.dir.to_string_lossy().into_owned(),
        ];
        args.extend(flags.iter().map(|&flag| flag.to_owned()));
        if workspace {
            args.extend([
                "--workspace".into(),
                fixture.workspace.to_string_lossy().into_owned(),
            ]);
        }
        parse_public_v2_cli(None, &args)
    };
    assert!(parse(&["--allow-exec"], true).is_err());
    assert!(parse(&["--cloud", "--allow-exec"], false).is_err());
    let PublicV2Command::Serve(default) = parse(&["--cloud"], true).unwrap().unwrap() else {
        panic!("expected serve command");
    };
    assert!(!default.allow_exec);
    configure_serve_workspaces(&fixture.runtime, &default).unwrap();
    let pending = fixture
        .call("mmmux_exec", json!({"command": "printf unapproved"}))
        .await;
    assert_eq!(
        pending["structuredContent"]["code"], "approval_pending",
        "{pending}"
    );

    let PublicV2Command::Serve(enabled) =
        parse(&["--cloud", "--allow-exec"], true).unwrap().unwrap()
    else {
        panic!("expected serve command");
    };
    configure_serve_workspaces(&fixture.runtime, &enabled).unwrap();
    let outside = fixture
        .call(
            "mmmux_exec",
            json!({"command": "printf outside", "cwd": fixture.dir}),
        )
        .await;
    assert_eq!(
        outside["structuredContent"]["code"], "path_denied",
        "{outside}"
    );
    let privileged = fixture
        .call("mmmux_exec", json!({"command": "sudo true"}))
        .await;
    assert_eq!(
        privileged["structuredContent"]["code"], "approval_pending",
        "{privileged}"
    );

    let added_later = fixture.dir.join("added-later");
    fs::create_dir(&added_later).unwrap();
    fixture.runtime.authorize_workspace(&added_later).unwrap();
    let pending = fixture
        .call(
            "mmmux_exec",
            json!({"command": "printf outside", "cwd": added_later}),
        )
        .await;
    assert_eq!(
        pending["structuredContent"]["code"], "approval_pending",
        "{pending}"
    );

    #[cfg(target_os = "macos")]
    {
        let outside_file = fixture.dir.join("outside.txt");
        fs::write(&outside_file, "private fixture").unwrap();
        let escaped = fixture
            .call(
                "mmmux_exec",
                json!({
                    "command": format!("cat '{}'", outside_file.display()),
                }),
            )
            .await;
        assert_eq!(escaped["structuredContent"]["exit_code"], 1, "{escaped}");
        assert_eq!(escaped["structuredContent"]["stdout"], "", "{escaped}");
        assert!(
            escaped["structuredContent"]["stderr"]
                .as_str()
                .unwrap()
                .contains("Operation not permitted"),
            "{escaped}"
        );
    }
}

#[tokio::test]
async fn hosted_file_tools_accept_both_parameter_shapes_and_apply_unified_diffs() {
    let fixture = Fixture::new();
    let notes = fixture.workspace.join("notes.txt");
    let obsolete = fixture.workspace.join("obsolete.txt");
    let added = fixture.workspace.join("new file.txt");
    fs::write(&notes, "alpha\nbeta\ngamma\n").unwrap();
    fs::write(&obsolete, "obsolete").unwrap();
    let single = fixture
        .call(
            "mmmux_fs_read",
            json!({"path": notes, "start_line": 2, "end_line": 2}),
        )
        .await;
    assert_eq!(
        single["structuredContent"]["files"][0]["content"], "beta",
        "{single}"
    );
    let batch = fixture
        .call(
            "mmmux_fs_read",
            json!({"reads": [{"path": notes, "start_line": 3}, {"path": obsolete}]}),
        )
        .await;
    assert_eq!(
        batch["structuredContent"]["files"][0]["content"], "gamma",
        "{batch}"
    );
    assert_eq!(
        batch["structuredContent"]["files"][1]["content"],
        "obsolete"
    );

    for args in [
        json!({"path": notes, "old_text": "alpha", "new_text": "first"}),
        json!({"path": notes, "old_string": "beta", "new_string": "second"}),
    ] {
        let result = fixture.call_after_approval("mmmux_fs_edit", args).await;
        assert_eq!(result["structuredContent"]["ok"], true, "{result}");
    }
    let valid = concat!(
        "--- a/notes.txt\n+++ b/notes.txt\n@@ -1,3 +1,3 @@\n first\n second\n-gamma\n+third\n",
        "diff --git a/new file.txt b/new file.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new file.txt\t\n@@ -0,0 +1 @@\n+new file\n",
        "diff --git a/obsolete.txt b/obsolete.txt\ndeleted file mode 100644\n--- a/obsolete.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-obsolete\n\\ No newline at end of file\n",
    );
    let applied = fixture
        .call_after_approval("mmmux_fs_patch", json!({"patch": valid}))
        .await;
    assert_eq!(
        applied["structuredContent"]["files"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "{applied}"
    );
    assert_eq!(
        fs::read_to_string(&notes).unwrap(),
        "first\nsecond\nthird\n"
    );
    assert_eq!(fs::read_to_string(&added).unwrap(), "new file\n");
    assert!(!obsolete.exists());

    let inspect = fixture.call("mmmux_inspect", json!({})).await;
    let status = &inspect["structuredContent"];
    assert_eq!(status["device_id"], "dev_executor_test");
    assert!(!status["hostname"].as_str().unwrap().is_empty());
    assert_eq!(
        status["os_arch"],
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    );
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["authorized_workspaces"], json!([fixture.workspace]));
    assert_eq!(status["running_tasks"], 0);
}

#[tokio::test]
async fn hosted_patch_rejects_bad_hunks_and_paths_before_writing_any_file() {
    let fixture = Fixture::new();
    let notes = fixture.workspace.join("notes.txt");
    let other = fixture.workspace.join("other.txt");
    let outside = fixture.dir.join("outside.txt");
    fs::write(&notes, "original\n").unwrap();
    fs::write(&other, "untouched\n").unwrap();
    fs::write(&outside, "outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, fixture.workspace.join("link.txt")).unwrap();
    let first = "--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1 @@\n-original\n+changed\n";
    let mismatch = "--- a/other.txt\n+++ b/other.txt\n@@ -1 +1 @@\n-not matched\n+changed\n";
    let symlink = "--- a/link.txt\n+++ b/link.txt\n@@ -1 +1 @@\n-outside\n+changed\n";
    let traversal = "--- a/../outside.txt\n+++ b/../outside.txt\n@@ -1 +1 @@\n-outside\n+changed\n";
    for (second, path) in [
        (mismatch, "other.txt"),
        (symlink, "link.txt"),
        (traversal, "outside.txt"),
    ] {
        let response = fixture
            .call_after_approval(
                "mmmux_fs_patch",
                json!({"patch": format!("{first}{second}")}),
            )
            .await;
        assert_eq!(response["isError"], true, "{response}");
        assert!(
            response["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(path),
            "{response}"
        );
        assert_eq!(fs::read_to_string(&notes).unwrap(), "original\n");
        assert_eq!(fs::read_to_string(&other).unwrap(), "untouched\n");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside\n");
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn hosted_git_and_exec_run_bounded_commands_in_the_authorized_workspace() {
    let fixture = Fixture::new();
    let secondary = fixture.dir.join("another");
    fs::create_dir(&secondary).unwrap();
    fixture.runtime.authorize_workspace(&secondary).unwrap();
    fixture.runtime.guard.automation_rules.lock().unwrap().push(
        mmmux_core::guard::ScopedAutomationRule {
            rule_id: "allow-test-commands".into(),
            path_prefix: fixture.workspace.clone(),
            allowed_tools: vec!["mmmux_exec".into()],
            command_prefixes: vec!["printf".into(), "awk".into(), "sleep".into()],
            expires_at_unix: unix_now() + 60,
            remaining_uses: 5,
        },
    );
    let result = fixture
        .call(
            "mmmux_exec",
            json!({"command": "printf output; printf warning >&2; exit 7"}),
        )
        .await;
    let result = &result["structuredContent"];
    assert_eq!(result["exit_code"], 7, "{result}");
    assert_eq!(result["stdout"], "output");
    assert_eq!(result["stderr"], "warning");
    assert_eq!(result["cwd"], json!(fixture.workspace));

    let truncated = fixture
        .call(
            "mmmux_exec",
            json!({"command": "awk 'BEGIN { for(i=0;i<40000;i++) printf \"x\" }'"}),
        )
        .await;
    assert_eq!(
        truncated["structuredContent"]["stdout_truncated"], true,
        "{truncated}"
    );
    assert_eq!(
        truncated["structuredContent"]["stdout"]
            .as_str()
            .unwrap()
            .len(),
        32 * 1024
    );
    let timed_out = fixture
        .call(
            "mmmux_exec",
            json!({"command": "sleep 5", "timeout_ms": 80}),
        )
        .await;
    assert_eq!(
        timed_out["structuredContent"]["status"], "timed_out",
        "{timed_out}"
    );
    let outside = fixture
        .call(
            "mmmux_exec",
            json!({"command": "printf escaped", "cwd": fixture.dir}),
        )
        .await;
    assert_eq!(
        outside["structuredContent"]["code"], "path_denied",
        "{outside}"
    );
    let without_proof = execute_local_sandboxed_mcp_tool(
        json!({"id": 1, "params": {
            "name": "mmmux_exec", "arguments": {"command": "printf unapproved"}
        }}),
        &fixture.runtime,
        watch::channel(false).1,
    )
    .await;
    assert_eq!(
        without_proof["result"]["structuredContent"]["code"],
        "exec_approval_required"
    );

    let git = |args: &[&str]| {
        let output = std::process::Command::new("/usr/bin/git")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .current_dir(&fixture.workspace)
            .env_clear()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    let file = fixture.workspace.join("hello.txt");
    fs::write(&file, "initial\n").unwrap();
    git(&["add", "hello.txt"]);
    git(&["commit", "-qm", "initial fixture"]);
    git(&["commit", "--allow-empty", "-qm", "latest fixture"]);
    fs::write(&file, "staged\n").unwrap();
    git(&["add", "hello.txt"]);
    fs::write(&file, "unstaged\n").unwrap();
    let index = fixture.workspace.join(".git/index");
    let original_index = fs::read(&index).unwrap();
    let original_index_mtime = fs::metadata(&index).unwrap().modified().unwrap();
    for (arguments, expected) in [
        (json!({"action": "status"}), "MM hello.txt"),
        (json!({"action": "diff", "path": "hello.txt"}), "+unstaged"),
        (json!({"action": "diff", "staged": true}), "+staged"),
        (json!({"action": "log", "max_count": 1}), "latest fixture"),
    ] {
        let response = fixture.call("mmmux_git", arguments).await;
        let result = &response["structuredContent"];
        assert_eq!(result["exit_code"], 0, "{response}");
        let stdout = result["stdout"].as_str().unwrap();
        assert!(stdout.contains(expected), "{response}");
        if result["action"] == "log" {
            assert_eq!(stdout.lines().count(), 1);
        }
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "unstaged\n");
    assert_eq!(fs::read(&index).unwrap(), original_index);
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        original_index_mtime
    );
    for arguments in [
        json!({"action": "checkout"}),
        json!({"action": "diff", "path": "../other"}),
    ] {
        let denied = fixture.call("mmmux_git", arguments).await;
        assert_eq!(
            denied["structuredContent"]["code"], "invalid_params",
            "{denied}"
        );
    }
}
