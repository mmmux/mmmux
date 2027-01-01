//! `mmmux` (`MM MUX`) — Standalone v2.0 multi-call binary (`mm` / `mmmux` / `mmmuxd`).

use mmmux::host::{
    BinaryDispatch, parse_public_v2_cli, resolve_binary_dispatch, run_public_v2_command,
};
use mmmux::mcp_stdio;
use mmmux_core::brand::BRAND_VERSION;
use std::env;
use std::io::IsTerminal as _;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let mut raw_args = env::args_os();
    let argv0 = raw_args.next();
    let args: Vec<String> = raw_args.map(|a| a.to_string_lossy().into_owned()).collect();

    if args.is_empty() && !std::io::stdin().is_terminal() {
        return match mcp_stdio::run_stdio(mcp_stdio::StdioMcpOptions::default()).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("mmmux mcp: {err}");
                ExitCode::FAILURE
            }
        };
    }

    if let Some(first) = args.first().map(String::as_str) {
        #[cfg(target_os = "macos")]
        if first == "__tray-bridge" {
            return mmmux::tray_bridge::run(&args[1..]).await;
        }
        if first == "--version" || first == "-V" || first == "version" {
            println!("mmmux {BRAND_VERSION}");
            return ExitCode::SUCCESS;
        }
        if first == "--help" || first == "-h" || first == "help" {
            if let Some(sub) = args.get(1).map(String::as_str)
                && let Some(text) = render_subcommand_help(sub)
            {
                print!("{text}");
            } else {
                print!("{}", render_main_help());
            }
            return ExitCode::SUCCESS;
        }
        if args.get(1).is_some_and(|a| a == "--help" || a == "-h")
            && let Some(text) = render_subcommand_help(first)
        {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        if mmmux::cli_fallback::is_fallback_subcommand(first) {
            return match mmmux::cli_fallback::run_fallback_cli(&args).await {
                Ok(out) => {
                    if !out.is_empty() {
                        println!("{out}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("mm {first}: {err}");
                    ExitCode::from(err.exit_code)
                }
            };
        }
        #[cfg(unix)]
        if first == "login" {
            return match mmmux::cloud_client::run_login(&args[1..]) {
                Ok(output) => {
                    println!("{output}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("mm login: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        if first == "native-host" {
            return match mmmux::native_host_install::run_native_host_cli(&args[1..]) {
                Ok(output) => {
                    println!("{output}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("mm native-host: {err}");
                    ExitCode::from(2)
                }
            };
        }
        if first == "extension-host" {
            return match mmmux::native_host::run_extension_host(&args[1..]).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("mm extension-host: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        if first == "mcp" || first == "mcp-stdio" {
            let opts = match mcp_stdio::parse_stdio_args(&args[1..]) {
                Ok(o) => o,
                Err(err) => {
                    eprintln!("mmmux mcp: {err}");
                    return ExitCode::from(2);
                }
            };
            return match mcp_stdio::run_stdio(opts).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("mmmux mcp: {err}");
                    ExitCode::FAILURE
                }
            };
        }
    }

    let resolved = resolve_binary_dispatch(argv0.as_deref(), &args);
    let BinaryDispatch::Public(public_args) = resolved.dispatch;
    if public_args.is_empty() {
        print!("{}", render_main_help());
        return ExitCode::SUCCESS;
    }

    match parse_public_v2_cli(argv0.as_deref(), &public_args) {
        Ok(Some(cmd)) => match run_public_v2_command(cmd).await {
            Ok(out) => {
                if !out.is_empty() {
                    println!("{out}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("mmmux: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(None) => {
            eprintln!("mmmux: unrecognized command '{}'", public_args[0]);
            print!("{}", render_main_help());
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("mmmux: {err}");
            ExitCode::from(2)
        }
    }
}

fn render_main_help() -> String {
    #[cfg(unix)]
    let login = format!("  {}\n", mmmux::cloud_client::LOGIN_USAGE);
    #[cfg(not(unix))]
    let login = "";
    format!(
        "mmmux {BRAND_VERSION} — Not a terminal. Beyond terminal, beyond multiplexer.\n\
         \n\
         Core commands:\n\
         \tmm mcp [--workspace <path>] [--profile consumer|pro] [--print-config]\n\
         {login}\tmm status [--json]\n\
         \tmm computers [--json]\n\
         \tmm attach <terminal_id> [--device <id>] [--write|--read-only]\n\
         \tmm pause | mm resume | mm guard <list|approve|deny> [--json]\n\
         \tmm native-host <install|status|uninstall> [--json]\n\
         \tmmmuxd serve [--local-only] [--socket-dir <dir>] [--workspace <path>]\n\
         \tmmmuxd serve --cloud [--socket-dir <dir>] [--workspace <path>] [--allow-exec]\n\
         \n\
         Fallback CLI (works with zero external multiplexers):\n\
         \tmm doctor [--json] [--fix]\n\
         \tmm runtime <check|install|upgrade|adopt> ...\n\
         \tmm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]\n\
         \tmm command <start|list|read|kill> ...\n\
         \tmm skill <list|load|install|sync> ...\n\
         \tmm ls | mm spawn | mm send | mm tell | mm watch | mm wait | mm stop | mm graph [--format tree|json|dot]\n\
         \n\
         AI self-check & onboarding:\n\
         \tmm status --json && mm computers --json && mm native-host status --json\n\
         \tmm mcp --print-config    # Claude Code, Codex, Cursor, Mira & remote OAuth templates\n\
         \tmm help <subcommand>     # Flags & examples (mcp, status, computers, attach, guard, native-host, serve)\n\
         \n\
         Minimal-step MCP orchestration:\n\
         \t- Start complex/multi-machine runs with mmmux_skill(action=\"load\").\n\
         \t- Use composite mmmux_inspect(targets, status_filter, local_only, include_tail_lines, include_git).\n\
         \t- Batch file reads with mmmux_fs_read(reads=[...]) (up to 32 slices per call).\n\
         \t- Async flow: mmmux_prompt/mmmux_exec_start -> task_wait(timeout_ms<=45000) -> mmmux_exec_read/task_events.\n\
         \t- Never shell sleep-poll; yield to [mmmux wake] and resume approval_pending with approval_id.\n"
    )
}

fn render_subcommand_help(cmd: &str) -> Option<String> {
    let text = match cmd {
        "mcp" | "mcp-stdio" => "mmmux mcp — Native offline stdio MCP server (Pro 21 tools by default)\n\
             \n\
             Usage:\n\
             \tmm mcp [--workspace <path>]... [--profile pro|consumer] [--config-dir <dir>] [--offline]\n\
             \tmm mcp --print-config\n\
             \n\
             Flags:\n\
             \t--workspace, -w <path>   Authorize a workspace root (repeatable).\n\
             \t--profile pro|consumer   Expose full 21 Pro tools (default) or 8 Consumer tools.\n\
             \t--print-config           Emit JSON templates (Claude Code, Codex, Cursor, Mira, remote OAuth).\n\
             \t--config-dir <dir>       Override config directory containing local-device-id.\n\
             \t--offline                Explicit offline mode (no Cloud/Edge required).\n\
             \n\
             Tips:\n\
             \tCall mmmux_skill(action=\"load\") first for orchestration rules.\n\
             \tDistinguish direct_enrolled (`computer`) vs hc_remote (`target=\"<machine>/<pane>\"`).\n"
            .to_owned(),
        "status" => "mmmux status — Show daemon health, guard mode, kill switch, and Cloud link\n\
             \n\
             Usage:\n\
             \tmm status [--json] [--socket <path>]\n\
             \n\
             Example:\n\
             \tmm status --json\n"
            .to_owned(),
        "computers" => "mmmux computers — List online/offline computers and route modes\n\
             \n\
             Usage:\n\
             \tmm computers [--json] [--socket <path>]\n\
             \n\
             Tip: When >1 device is online, pass `computer` explicitly on MCP calls.\n"
            .to_owned(),
        "attach" => "mmmux attach — Attach interactively to a local or remote terminal\n\
             \n\
             Usage:\n\
             \tmm attach <terminal_id> [--device <id>] [--write|--read-only] [--socket <path>]\n"
            .to_owned(),
        "guard" => "mmmux guard — Inspect and resolve pending Tier 3 approval tickets\n\
             \n\
             Usage:\n\
             \tmm guard list [--json] [--socket <path>]\n\
             \tmm guard approve <approval_id> [--trust-folder <path>] [--json]\n\
             \tmm guard deny <approval_id> [--json]\n\
             \n\
             Note: After approval, resume the paused MCP tool call in-place with `approval_id`.\n"
            .to_owned(),
        "native-host" => "mmmux native-host — Manage browser extension Native Messaging host\n\
             \n\
             Usage:\n\
             \tmm native-host <install|status|uninstall> [--json]\n\
             \n\
             Tip: Run `mm native-host status --json` to confirm Wake Router bridge health.\n"
            .to_owned(),
        "serve" => "mmmuxd serve — Run the mmmux daemon (local IPC + optional Cloud WSS/P2P)\n\
             \n\
             Usage:\n\
             \tmmmuxd serve [--local-only | --cloud] [--socket-dir <dir>] [--workspace <path>]... [--allow-exec]\n\
             \n\
             Note: --allow-exec enables unattended mmmux_exec in explicit workspaces with Cloud entitlement.\n"
            .to_owned(),
        #[cfg(unix)]
        "login" => format!(
            "mmmux login — Authenticate this machine with Cloud Hub\n\
             \n\
             Usage:\n\
             \t{}\n",
            mmmux::cloud_client::LOGIN_USAGE
        ),
        other => return mmmux::cli_fallback::render_fallback_help(other),
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_help_surfaces_diagnostics_print_config_and_no_personal_paths() {
        let main_help = render_main_help();
        for token in [
            "mm status --json",
            "mm computers --json",
            "mm native-host status --json",
            "mm mcp --print-config",
            "mmmux_skill(action=\"load\")",
            "mmmux_inspect",
            "task_wait",
            "[mmmux wake]",
        ] {
            assert!(main_help.contains(token), "main help missing {token}");
        }
        assert!(!main_help.contains("/Users/"));
        assert!(!main_help.contains("/home/"));

        for sub in [
            "mcp",
            "status",
            "computers",
            "attach",
            "guard",
            "native-host",
            "serve",
        ] {
            let sub_help = render_subcommand_help(sub)
                .unwrap_or_else(|| panic!("missing help for subcommand {sub}"));
            assert!(!sub_help.contains("/Users/"));
            assert!(!sub_help.contains("/home/"));
        }
        assert!(
            render_subcommand_help("mcp")
                .unwrap()
                .contains("--print-config")
        );
        assert!(
            render_subcommand_help("guard")
                .unwrap()
                .contains("approval_id")
        );
        assert!(render_subcommand_help("nonexistent").is_none());
    }
}
