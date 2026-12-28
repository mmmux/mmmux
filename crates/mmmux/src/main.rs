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
            print_help();
            return ExitCode::SUCCESS;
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
        print_help();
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
            print_help();
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("mmmux: {err}");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    #[cfg(unix)]
    let login = format!("\t{}\n", mmmux::cloud_client::LOGIN_USAGE);
    #[cfg(not(unix))]
    let login = "";
    println!(
        "mmmux {BRAND_VERSION} — Not a terminal. Beyond terminal, beyond multiplexer.\n\
         \n\
         Usage:\n\
         \tmm mcp [--workspace <path>] [--profile consumer|pro] [--print-config]\n\
         {login}\tmm status [--json]\n\
         \tmm computers [--json]\n\
         \tmm attach <terminal_id> [--device <id>] [--write|--read-only]\n\
         \tmm pause | mm resume | mm guard <list|approve|deny>\n\
         \tmm native-host <install|status|uninstall> [--json]\n\
         \tmmmuxd serve [--local-only] [--socket-dir <dir>] [--workspace <path>]\n\
         \tmmmuxd serve --cloud [--socket-dir <dir>] [--workspace <path>] [--allow-exec]\n\
         \t--allow-exec enables unattended mmmux_exec in explicit workspaces with Cloud automation entitlement.\n"
    );
}
