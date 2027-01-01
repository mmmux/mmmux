//! Narrow packaged bridge between the AppKit tray and the owner-only daemon socket.

use crate::cloud_client::{CloudCredentials, hostname, pair_from_tray, post_cloud_json};
use axum::{Router, extract::Query, http::StatusCode, routing::get};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD},
};
use mmmux_core::brand::{BRAND_CONSOLE_ORIGIN, BRAND_IPC_SOCKET_NAME};
use mmmux_core::ipc::{MAX_IPC_LINE_BYTES, default_ipc_socket_path};
use mmmux_core::session_kernel::ENV_SOCKET;
use mmmux_core::vt_grid::VtGrid;
use mmmux_proto::frames::{
    ConnectMode, ControlFrameV2, PROTOCOL_VERSION_V2, decode_frame, encode_frame,
};
use mmmux_proto::pty_attach::{
    CreditWindow, PTY_INPUT_MAX_FRAME_BYTES, PTY_INPUT_WINDOW_BYTES, PTY_MAX_RESIZE_DIM,
    PTY_OUTPUT_DEFAULT_WINDOW_BYTES, PtyAttachFrameV2, PtyAttachMode, PtyStreamDirection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use url::Url;

fn emit(value: &Value) -> Result<(), String> {
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, value).map_err(|e| e.to_string())?;
    output
        .write_all(b"\n")
        .and_then(|()| output.flush())
        .map_err(|e| e.to_string())
}

fn input() -> Result<String, String> {
    let mut request = String::new();
    std::io::stdin()
        .take(MAX_IPC_LINE_BYTES as u64 + 1)
        .read_to_string(&mut request)
        .map_err(|_| "invalid tray request".to_owned())?;
    if request.len() > MAX_IPC_LINE_BYTES {
        return Err("tray request exceeds frame limit".into());
    }
    Ok(request)
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "home_unavailable".into())
}

fn socket_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os(ENV_SOCKET).map(PathBuf::from) {
        return path
            .is_absolute()
            .then_some(path)
            .ok_or_else(|| "invalid_tray_socket_path".into());
    }
    if let Some(dir) = std::env::var_os("MMMUX_TRAY_SOCKET_DIR").map(PathBuf::from) {
        if !dir.is_absolute() {
            return Err("invalid_tray_socket_directory".into());
        }
        return Ok(dir.join(BRAND_IPC_SOCKET_NAME));
    }
    Ok(default_ipc_socket_path(&home_dir()?))
}

async fn daemon() -> Result<UnixStream, String> {
    let stream = tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(socket_path()?))
        .await
        .map_err(|_| "daemon_unreachable".to_owned())?
        .map_err(|_| "daemon_unreachable".to_owned())?;
    let peer = stream.peer_cred().map_err(|_| "daemon_peer_unavailable")?;
    // SAFETY: geteuid reads this process's Unix credentials without side effects.
    if peer.uid() != unsafe { libc::geteuid() } {
        return Err("daemon_peer_not_owner".into());
    }
    Ok(stream)
}

async fn watch(allow_start: bool) -> Result<(), String> {
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tray.subscribe"}).to_string();
    if !allow_start || daemon().await.is_ok() {
        return forward(request, true).await;
    }
    let socket = socket_path()?;
    if socket.file_name().and_then(|name| name.to_str()) != Some(BRAND_IPC_SOCKET_NAME) {
        return Err("daemon_unreachable".into());
    }
    let dir = socket
        .parent()
        .and_then(Path::to_str)
        .ok_or("invalid_tray_socket_directory")?;
    let flags = [
        "serve".to_owned(),
        "--socket-dir".to_owned(),
        dir.to_owned(),
    ];
    let Some(crate::host::PublicV2Command::Serve(args)) =
        crate::host::parse_public_v2_cli(None, &flags)?
    else {
        return Err("daemon_unreachable".into());
    };
    // An existing Unix listener belongs to the user. The daemon's normal bind path
    // checks ownership and refuses to replace it if another launcher won the race.
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let mut owned = tokio::spawn(crate::host::run_serve_command(args, stopped));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon().await.is_err() {
        if owned.is_finished() || tokio::time::Instant::now() >= deadline {
            let _ = stop.send(true);
            let _ = owned.await;
            return Err("daemon_unreachable".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        result = forward(request, true) => result,
        result = &mut owned => return result.map_err(|_| "daemon_disconnected".to_owned())?,
    };
    let _ = stop.send(true);
    let _ = owned.await;
    result
}

async fn forward(mut request: String, stream: bool) -> Result<(), String> {
    if request.trim().contains('\n') {
        return Err("one IPC request expected".into());
    }
    if !request.ends_with('\n') {
        request.push('\n');
    }
    let mut socket = daemon().await?;
    socket
        .write_all(request.as_bytes())
        .await
        .map_err(|_| "daemon_unreachable".to_owned())?;
    let mut reader = BufReader::new(socket);
    loop {
        let mut response = String::new();
        let length = (&mut reader)
            .take(MAX_IPC_LINE_BYTES as u64 + 1)
            .read_line(&mut response)
            .await
            .map_err(|_| "invalid daemon response".to_owned())?;
        if length == 0 {
            return Err("daemon_disconnected".into());
        }
        if length > MAX_IPC_LINE_BYTES {
            return Err("daemon response exceeds frame limit".into());
        }
        let value = serde_json::from_str::<Value>(&response)
            .map_err(|_| "invalid daemon response".to_owned())?;
        if stream && value.get("error").is_some() {
            return Err("tray_subscription_unavailable".into());
        }
        emit(&value)?;
        if !stream {
            return Ok(());
        }
    }
}

fn discovered_clients(home: &Path) -> Vec<&'static str> {
    let mut clients = Vec::new();
    for (label, app) in [
        ("Claude", "Claude.app"),
        ("ChatGPT", "ChatGPT.app"),
        ("Codex", "Codex.app"),
        ("Cursor", "Cursor.app"),
        ("VS Code", "Visual Studio Code.app"),
        ("Antigravity", "Antigravity.app"),
    ] {
        if Path::new("/Applications").join(app).is_dir()
            || home.join("Applications").join(app).is_dir()
        {
            clients.push(label);
        }
    }
    if home.join(".mirasim").is_dir() || home.join(".mirasim/mcp.json").is_file() {
        clients.push("Mira");
    }
    if !clients.contains(&"Antigravity")
        && (home.join(".gemini/antigravity").is_dir() || find_cli_binary(home, "agy").is_some())
    {
        clients.push("Antigravity");
    }
    let extension: Value = serde_json::from_str(include_str!(
        "../../../contracts/browser-extension-store.json"
    ))
    .unwrap_or_default();
    if let Some(id) = extension["chrome_web_store"]["extension_id"]
        .as_str()
        .filter(|s| s.len() == 32)
    {
        let browsers = [
            "Google/Chrome",
            "Microsoft Edge",
            "BraveSoftware/Brave-Browser",
        ];
        if browsers.iter().any(|browser| {
            std::fs::read_dir(home.join("Library/Application Support").join(browser))
                .ok()
                .is_some_and(|entries| {
                    entries
                        .flatten()
                        .any(|profile| profile.path().join("Extensions").join(id).is_dir())
                })
        }) {
            clients.push("mmmux browser extension");
        }
    }
    clients
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct TrayPreferences {
    language: String,
    theme: String,
    publish_device: bool,
    publish_agent_activity: bool,
    require_new_device_approval: bool,
    onboarding_completed: bool,
    device_mode: String,
    github_star_dismissed: bool,
}

impl Default for TrayPreferences {
    fn default() -> Self {
        let lang_env = std::env::var("LANG")
            .or_else(|_| std::env::var("LC_ALL"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let language = if lang_env.starts_with("zh") {
            "zh-CN".to_owned()
        } else {
            "en".to_owned()
        };
        Self {
            language,
            theme: "light".to_owned(),
            publish_device: true,
            publish_agent_activity: true,
            require_new_device_approval: true,
            onboarding_completed: false,
            device_mode: "new".to_owned(),
            github_star_dismissed: false,
        }
    }
}

fn preferences_path() -> Result<std::path::PathBuf, String> {
    Ok(home_dir()?.join(".mmmux").join("tray-preferences.json"))
}

fn load_preferences() -> TrayPreferences {
    let Ok(path) = preferences_path() else {
        return TrayPreferences::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<TrayPreferences>(&raw).ok())
        .unwrap_or_default()
}

fn save_preferences(prefs: &TrayPreferences) -> Result<(), String> {
    let path = preferences_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create prefs dir: {e}"))?;
    }
    let body = serde_json::to_string_pretty(prefs).map_err(|e| format!("serialize prefs: {e}"))?;
    std::fs::write(&path, body).map_err(|e| format!("write prefs: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn find_cli_binary(home: &Path, bin: &str) -> Option<String> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.as_os_str().is_empty() {
                dirs.push(dir);
            }
        }
    }
    for extra in [
        std::path::PathBuf::from("/opt/homebrew/bin"),
        std::path::PathBuf::from("/usr/local/bin"),
        home.join(".local/bin"),
        home.join(".cargo/bin"),
        home.join(".npm-global/bin"),
    ] {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    for dir in dirs {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn detected_agents(home: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    for (id, name, bin) in [
        ("claude-code", "Claude Code", "claude"),
        ("codex-cli", "Codex CLI", "codex"),
        ("agy-cli", "Antigravity", "agy"),
        ("gemini-cli", "Gemini CLI", "gemini"),
        ("opencode", "OpenCode", "opencode"),
        ("aider", "Aider", "aider"),
        ("goose", "Goose", "goose"),
    ] {
        let found = find_cli_binary(home, bin);
        out.push(json!({
            "id": id,
            "name": name,
            "kind": "cli",
            "available": found.is_some(),
            "path": found,
        }));
    }
    for (id, name, app) in [
        ("claude-desktop", "Claude", "Claude.app"),
        ("chatgpt-desktop", "ChatGPT", "ChatGPT.app"),
        ("codex-desktop", "Codex", "Codex.app"),
        ("cursor", "Cursor", "Cursor.app"),
        ("vscode", "VS Code", "Visual Studio Code.app"),
        ("antigravity", "Antigravity", "Antigravity.app"),
        ("windsurf", "Windsurf", "Windsurf.app"),
        ("zed", "Zed", "Zed.app"),
    ] {
        let sys = Path::new("/Applications").join(app);
        let usr = home.join("Applications").join(app);
        let found = if sys.is_dir() {
            Some(sys.to_string_lossy().into_owned())
        } else if usr.is_dir() {
            Some(usr.to_string_lossy().into_owned())
        } else {
            None
        };
        out.push(json!({
            "id": id,
            "name": name,
            "kind": "desktop",
            "available": found.is_some(),
            "path": found,
        }));
    }
    let mira_cfg = home.join(".mirasim/mcp.json");
    let mira_avail = mira_cfg.is_file() || home.join(".mirasim").is_dir();
    out.push(json!({
        "id": "mira",
        "name": "Mira",
        "kind": "desktop",
        "available": mira_avail,
        "path": mira_avail.then(|| mira_cfg.to_string_lossy().into_owned()),
    }));
    let ext_installed = discovered_clients(home).contains(&"mmmux browser extension");
    out.push(json!({
        "id": "mmmux-extension",
        "name": "MMmux Browser Extension",
        "kind": "extension",
        "available": ext_installed,
        "path": Value::Null,
    }));
    out
}

async fn discover() -> Result<(), String> {
    let home = home_dir()?;
    let creds = CloudCredentials::load(&CloudCredentials::path()?)
        .map_err(|_| "pairing_invalid".to_owned())?;
    let paired = creds.is_some();
    let clients = discovered_clients(&home);
    let agents = detected_agents(&home);
    let takeover_candidates = mcp_takeover_candidates(&home);
    let daemon_running = daemon().await.is_ok();
    let preferences = load_preferences();
    let account = creds.as_ref().map(|c| {
        json!({
            "paired": true,
            "device_id": c.device_id,
            "device_name": c.device_name(),
            "tenant_id": c.tenant_id,
            "region": c.region(),
            "hub_url": c.hub_url(),
        })
    });
    emit(&json!({
        "clients": clients,
        "detected_agents": agents,
        "mcp_takeover_candidates": takeover_candidates,
        "machine": creds.as_ref().map(|c| c.device_name().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(hostname),
        "paired": paired,
        "account": account,
        "daemon_running": daemon_running,
        "connections_url": format!("{BRAND_CONSOLE_ORIGIN}/connections"),
        "devices_url": format!("{BRAND_CONSOLE_ORIGIN}/devices"),
        "github_url": "https://github.com/mmmux/mmmux",
        "preferences": preferences,
    }))
}

fn known_mcp_json_targets(home: &Path) -> Vec<(&'static str, &'static str, std::path::PathBuf)> {
    vec![
        ("mira", "Mira", home.join(".mirasim/mcp.json")),
        ("cursor", "Cursor", home.join(".cursor/mcp.json")),
        (
            "claude-desktop",
            "Claude Desktop",
            home.join("Library/Application Support/Claude/claude_desktop_config.json"),
        ),
        ("claude-code", "Claude Code", home.join(".claude.json")),
        (
            "antigravity",
            "Antigravity",
            home.join(".gemini/antigravity/mcp_config.json"),
        ),
    ]
}

fn mcp_takeover_candidates(home: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    for (id, name, path) in known_mcp_json_targets(home) {
        let exists = path.is_file();
        let backup_path = Path::new(&format!("{}.mmmux.bak", path.display())).to_path_buf();
        let has_backup = backup_path.is_file();
        let raw = if exists {
            std::fs::read_to_string(&path).ok()
        } else {
            None
        };
        let mut current_mode = "unconfigured";
        let mut upgrade_recommended = false;
        if let Some(ref text) = raw {
            if text.contains("https://app.mmmux.com/mcp") {
                current_mode = "cloud_url";
                upgrade_recommended = true;
            } else if text.contains("\"mm\"") || text.contains("/mm\"") {
                current_mode = "local_superset";
            }
        }
        out.push(json!({
            "id": id,
            "name": name,
            "config_path": path.to_string_lossy(),
            "exists": exists,
            "current_mode": current_mode,
            "upgrade_recommended": upgrade_recommended,
            "has_backup": has_backup,
        }));
    }
    out
}

fn takeover_client_mcp(home: &Path, client_id: &str) -> Result<Value, String> {
    let (_, name, path) = known_mcp_json_targets(home)
        .into_iter()
        .find(|(id, _, _)| *id == client_id)
        .ok_or_else(|| format!("unknown mcp takeover client '{client_id}'"))?;
    let mm_bin = find_cli_binary(home, "mm")
        .unwrap_or_else(|| home.join(".local/bin/mm").to_string_lossy().into_owned());
    let backup_path = std::path::PathBuf::from(format!("{}.mmmux.bak", path.display()));
    if path.is_file() && !backup_path.exists() {
        std::fs::copy(&path, &backup_path)
            .map_err(|e| format!("backup {} failed: {e}", path.display()))?;
    }
    let mut root: Value = if path.is_file() {
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("read {} failed: {e}", path.display()))?;
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create dir {} failed: {e}", parent.display()))?;
        }
        json!({})
    };
    if !root.is_object() {
        root = json!({});
    }
    let root_obj = root.as_object_mut().unwrap();
    let servers = root_obj
        .entry("mcpServers".to_owned())
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    let servers_obj = servers.as_object_mut().unwrap();
    // Preserve custom key casing if user already named it `custom-mmmux` or `mmmux`.
    let key = if servers_obj.contains_key("custom-mmmux") {
        "custom-mmmux"
    } else {
        "mmmux"
    };
    servers_obj.insert(
        key.to_owned(),
        json!({
            "command": mm_bin,
            "args": ["mcp"],
        }),
    );
    let body = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    let tmp_path = std::path::PathBuf::from(format!("{}.mmmux.tmp", path.display()));
    std::fs::write(&tmp_path, format!("{body}\n"))
        .map_err(|e| format!("write tmp config failed: {e}"))?;
    std::fs::rename(&tmp_path, &path)
        .map_err(|e| format!("commit config {} failed: {e}", path.display()))?;
    Ok(json!({
        "ok": true,
        "client_id": client_id,
        "name": name,
        "config_path": path.to_string_lossy(),
        "backup_path": backup_path.to_string_lossy(),
        "server_key": key,
        "mode": "local_superset",
    }))
}

fn restore_client_mcp(home: &Path, client_id: &str) -> Result<Value, String> {
    let (_, name, path) = known_mcp_json_targets(home)
        .into_iter()
        .find(|(id, _, _)| *id == client_id)
        .ok_or_else(|| format!("unknown mcp restore client '{client_id}'"))?;
    let backup_path = std::path::PathBuf::from(format!("{}.mmmux.bak", path.display()));
    if !backup_path.is_file() {
        return Err(format!("no backup found at {}", backup_path.display()));
    }
    std::fs::copy(&backup_path, &path)
        .map_err(|e| format!("restore {} failed: {e}", path.display()))?;
    Ok(json!({
        "ok": true,
        "client_id": client_id,
        "name": name,
        "config_path": path.to_string_lossy(),
        "restored_from": backup_path.to_string_lossy(),
    }))
}

fn random_url_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "secure random unavailable".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupAuthorization {
    folder: String,
    stage_elapsed_ms: [u64; 3],
    onboarding_elapsed_ms: u64,
    uploaded_stages: usize,
}

async fn post(url: String, bearer: Option<String>, value: Value) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || {
        post_cloud_json(&url, bearer.as_deref(), &value.to_string())
    })
    .await
    .map_err(|_| "cloud_unreachable".to_owned())?
}

async fn authorize(setup: SetupAuthorization) -> Result<(), String> {
    let began = Instant::now();
    let credentials =
        CloudCredentials::load(&CloudCredentials::path()?)?.ok_or("device_unpaired")?;
    let hub = credentials.hub_url();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "oauth_listener_unavailable".to_owned())?;
    let redirect = format!(
        "http://{}/oauth/callback",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    let registered = post(format!("{hub}/oauth/register"), None, json!({
        "client_name": "mmmux for macOS", "redirect_uris": [redirect], "token_endpoint_auth_method": "none",
    })).await.map_err(|_| "oauth_registration_failed".to_owned())?;
    let client = registered["client_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("oauth_registration_failed")?;
    let verifier = random_url_token()?;
    let state = random_url_token()?;
    let resource = format!("{hub}/mcp");
    let mut authorization = Url::parse(&format!("{hub}/oauth/authorize"))
        .map_err(|_| "oauth_registration_failed".to_owned())?;
    authorization.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", client),
        ("redirect_uri", &redirect),
        ("code_challenge", &mmmux_core::oauth_pkce_s256(&verifier)),
        ("code_challenge_method", "S256"),
        ("state", &state),
        ("tenant_id", &credentials.tenant_id),
        ("resource", &resource),
    ]);
    let (sender, receiver) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let callback = Router::new().route(
        "/oauth/callback",
        get(move |Query(query): Query<Callback>| {
            let sender = Arc::clone(&sender);
            let valid = query.state.as_deref() == Some(state.as_str());
            async move {
                if !valid {
                    return (
                        StatusCode::BAD_REQUEST,
                        "This request does not match the mmmux authorization.",
                    );
                }
                let code = query
                    .code
                    .filter(|code| query.error.is_none() && !code.is_empty());
                if let Ok(mut sender) = sender.lock()
                    && let Some(sender) = sender.take()
                {
                    let _ = sender.send(code);
                }
                (
                    StatusCode::OK,
                    "Return to mmmux to see your connection status.",
                )
            }
        }),
    );
    emit(&json!({"event": "browser", "url": authorization.as_str()}))?;
    let (close, closing) = oneshot::channel::<()>();
    let server = async {
        axum::serve(listener, callback)
            .with_graceful_shutdown(async {
                let _ = closing.await;
            })
            .await
    };
    tokio::pin!(server);
    let code = tokio::select! {
        outcome = tokio::time::timeout(Duration::from_secs(90), receiver) => {
            outcome.map_err(|_| "oauth_timed_out")?.map_err(|_| "oauth_cancelled")?
        }
        _ = &mut server => return Err("oauth_listener_unavailable".into()),
    };
    let _ = close.send(());
    let _ = tokio::time::timeout(Duration::from_secs(1), &mut server).await;
    let code = code.ok_or("oauth_denied")?;
    let token = post(
        format!("{hub}/oauth/token"),
        None,
        json!({
            "grant_type": "authorization_code", "client_id": client, "code": code,
            "code_verifier": verifier, "redirect_uri": redirect, "resource": resource,
        }),
    )
    .await
    .map_err(|_| "oauth_exchange_failed".to_owned())?;
    let bearer = token["access_token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or("oauth_exchange_failed")?;
    emit(&json!({"event": "oauth_completed"}))?;
    let oauth_elapsed = setup
        .onboarding_elapsed_ms
        .saturating_add(began.elapsed().as_millis() as u64);
    let response = post(resource, Some(bearer.to_owned()), json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "mmmux_fs_list", "arguments": {"computer": credentials.device_id, "path": setup.folder}}
    })).await;
    let listed = response.as_ref().is_ok_and(verified_listing);
    let first_read_elapsed = setup
        .onboarding_elapsed_ms
        .saturating_add(began.elapsed().as_millis() as u64);
    if listed {
        emit(&json!({"event": "first_read_success"}))?;
    }
    let [install, registered, folder] = setup.stage_elapsed_ms;
    let mut funnel = vec![
        ("install", install),
        ("device_registered", registered.saturating_sub(install)),
        ("folder_selected", folder.saturating_sub(registered)),
        ("oauth_completed", oauth_elapsed.saturating_sub(folder)),
    ];
    if listed {
        funnel.push(("first_read_success", first_read_elapsed));
    }
    for (index, (event, duration_ms)) in funnel.into_iter().enumerate().skip(setup.uploaded_stages)
    {
        let receipt = post(
            format!("{hub}/api/v2/funnel/events"),
            Some(bearer.to_owned()),
            json!({"event": event, "duration_ms": duration_ms}),
        )
        .await;
        if !receipt.is_ok_and(|receipt| receipt["ok"] == true) {
            break;
        }
        emit(&json!({"event": "funnel_uploaded", "count": index + 1}))?;
    }
    if !listed {
        return Err("first_read_failed".into());
    }
    Ok(())
}

fn verified_listing(response: &Value) -> bool {
    let result = &response["result"];
    let listing = &result["structuredContent"];
    response.get("error").is_none()
        && result["isError"] != true
        && listing["path"].as_str().is_some()
        && listing["entries"].is_array()
}

async fn pair() -> Result<(), String> {
    let token: String = serde_json::from_str(&input()?).map_err(|_| "pairing_failed")?;
    tokio::task::spawn_blocking(move || pair_from_tray(token))
        .await
        .map_err(|_| "pairing_failed")?
        .map_err(|_| "pairing_failed")?;
    emit(&json!({"paired": true}))
}

async fn cloud_snapshot() -> Result<(), String> {
    let credentials = CloudCredentials::path()
        .and_then(|path| CloudCredentials::load(&path))
        .ok()
        .flatten()
        .ok_or_else(|| "device_unpaired".to_owned())?;
    let snapshot = tokio::task::spawn_blocking(move || {
        credentials.signed_hub_json("GET", "/api/v2/device/console-snapshot")
    })
    .await
    .map_err(|_| "cloud_snapshot_failed".to_owned())??;
    emit(&json!({ "snapshot": snapshot }))
}

#[derive(Deserialize)]
struct RevokeOAuthPayload {
    client_id: String,
}

async fn cloud_revoke_oauth() -> Result<(), String> {
    let payload: RevokeOAuthPayload =
        serde_json::from_str(&input()?).map_err(|_| "invalid_revoke_payload".to_owned())?;
    let cid = payload.client_id.trim().to_owned();
    if cid.is_empty()
        || !cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("invalid_client_id".into());
    }
    let credentials = CloudCredentials::path()
        .and_then(|path| CloudCredentials::load(&path))
        .ok()
        .flatten()
        .ok_or_else(|| "device_unpaired".to_owned())?;
    let path = format!("/api/v2/device/oauth/clients/{cid}/revoke");
    let res = tokio::task::spawn_blocking(move || credentials.signed_hub_json("POST", &path))
        .await
        .map_err(|_| "cloud_revoke_failed".to_owned())??;
    emit(&res)
}

mod folder_panel;

const DEFAULT_PTY_COLS: u16 = 80;
const DEFAULT_PTY_ROWS: u16 = 24;
const MAX_ATTACH_ID_LEN: usize = 64;
const ALLOWED_SESSION_ACTIONS: [&str; 6] = [
    "approve",
    "deny",
    "steer",
    "select_option",
    "interrupt",
    "stop",
];

fn validate_attach_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > MAX_ATTACH_ID_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err("invalid_attach_id".into());
    }
    Ok(id.to_owned())
}

fn generate_hex_id(prefix: &str, bytes_len: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; bytes_len];
    getrandom::fill(&mut bytes).map_err(|_| "secure random unavailable".to_owned())?;
    let mut out = String::with_capacity(prefix.len() + bytes.len() * 2);
    out.push_str(prefix);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn pty_control_socket_path(daemon_sock: &Path, attach_id: &str) -> Result<PathBuf, String> {
    let valid = validate_attach_id(attach_id)?;
    let parent = daemon_sock
        .parent()
        .ok_or_else(|| "invalid_tray_socket_directory".to_owned())?;
    let digest = mmmux_core::sha256_digest(valid.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    // Keep filename short to stay safely below macOS 104-byte sun_path limit.
    Ok(parent.join(format!("pc-{hex}.sock")))
}

struct SocketFileGuard {
    path: PathBuf,
}

impl Drop for SocketFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn connect_daemon_at(sock_path: &Path) -> Result<UnixStream, String> {
    let stream = tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(sock_path))
        .await
        .map_err(|_| "daemon_unreachable".to_owned())?
        .map_err(|_| "daemon_unreachable".to_owned())?;
    let peer = stream.peer_cred().map_err(|_| "daemon_peer_unavailable")?;
    // SAFETY: geteuid reads this process's Unix credentials without side effects.
    if peer.uid() != unsafe { libc::geteuid() } {
        return Err("daemon_peer_not_owner".into());
    }
    Ok(stream)
}

async fn rpc_call_at(sock_path: &Path, method: &str, params: Value) -> Result<Value, String> {
    let mut stream = connect_daemon_at(sock_path).await?;
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .await
        .map_err(|_| "daemon_unreachable".to_owned())?;
    stream
        .flush()
        .await
        .map_err(|_| "daemon_unreachable".to_owned())?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    let len = (&mut reader)
        .take(MAX_IPC_LINE_BYTES as u64 + 1)
        .read_line(&mut response)
        .await
        .map_err(|_| "invalid daemon response".to_owned())?;
    if len == 0 {
        return Err("daemon_disconnected".into());
    }
    if len > MAX_IPC_LINE_BYTES {
        return Err("daemon response exceeds frame limit".into());
    }
    let value: Value =
        serde_json::from_str(&response).map_err(|_| "invalid daemon response".to_owned())?;
    if let Some(err) = value.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code == mmmux_core::ipc::ERR_KILL_SWITCH_ENGAGED as i64 {
            return Err("kill_switch_engaged".into());
        }
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("daemon_error");
        return Err(msg.to_owned());
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

async fn graph_snapshot_on(sock_path: &Path) -> Result<Value, String> {
    let result = rpc_call_at(sock_path, "graph.snapshot", json!({})).await?;
    let mut out = json!({
        "ok": true,
        "cursor": result.get("cursor").cloned().unwrap_or_else(|| json!(0)),
        "nodes": result.get("nodes").cloned().unwrap_or_else(|| json!([])),
        "edges": result.get("edges").cloned().unwrap_or_else(|| json!([])),
        "pending_approvals": result.get("pending_approvals").cloned().unwrap_or_else(|| json!([])),
    });
    if let (Some(dst), Some(src)) = (out.as_object_mut(), result.as_object()) {
        for (k, v) in src {
            dst.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionActBridgePayload {
    session_id: String,
    #[serde(default)]
    idempotency_key: Option<String>,
    action: String,
    #[serde(default)]
    payload: Value,
}

async fn session_act_on(sock_path: &Path, req: SessionActBridgePayload) -> Result<Value, String> {
    let session_id = req.session_id.trim();
    if session_id.is_empty() {
        return Err("invalid_session_id".into());
    }
    let action = req.action.trim().to_ascii_lowercase();
    if !ALLOWED_SESSION_ACTIONS.contains(&action.as_str()) {
        return Err(format!("unsupported_session_action:{action}"));
    }
    let idempotency_key = match req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(key) => key.to_owned(),
        None => generate_hex_id("tray_act_", 8)?,
    };
    let receipt = rpc_call_at(
        sock_path,
        "session.act",
        json!({
            "session_id": session_id,
            "idempotency_key": idempotency_key,
            "action": action,
            "payload": req.payload,
        }),
    )
    .await?;
    Ok(json!({ "ok": true, "receipt": receipt }))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyAttachBridgeRequest {
    session_id: String,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
    #[serde(default)]
    attach_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyInputBridgeRequest {
    attach_id: String,
    #[serde(default)]
    data_b64: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyResizeBridgeRequest {
    attach_id: String,
    cols: u16,
    rows: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyDetachBridgeRequest {
    attach_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum PtyControlCommand {
    Input {
        #[serde(default)]
        data_b64: Option<String>,
        #[serde(default)]
        text: Option<String>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Detach,
}

impl PtyControlCommand {
    fn decode_input_bytes(data_b64: Option<&str>, text: Option<&str>) -> Result<Vec<u8>, String> {
        match (data_b64, text) {
            (Some(b64), _) => {
                let bytes = BASE64_STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|_| "invalid_input_base64".to_owned())?;
                if bytes.is_empty() {
                    return Err("empty_pty_input".into());
                }
                Ok(bytes)
            }
            (None, Some(s)) => {
                if s.is_empty() {
                    return Err("empty_pty_input".into());
                }
                Ok(s.as_bytes().to_vec())
            }
            (None, None) => Err("missing_pty_input".into()),
        }
    }
}

fn read_first_line_stdin() -> Result<(String, bool), String> {
    let mut stdin = std::io::stdin().lock();
    let mut line = String::new();
    let mut buf = [0u8; 4096];
    let mut eof = false;
    loop {
        let n = stdin
            .read(&mut buf)
            .map_err(|_| "invalid tray request".to_owned())?;
        if n == 0 {
            eof = true;
            break;
        }
        let chunk =
            std::str::from_utf8(&buf[..n]).map_err(|_| "invalid tray request".to_owned())?;
        if let Some(pos) = chunk.find('\n') {
            line.push_str(&chunk[..pos]);
            break;
        }
        line.push_str(chunk);
        if line.len() > MAX_IPC_LINE_BYTES {
            return Err("tray request exceeds frame limit".into());
        }
    }
    Ok((line, eof))
}

async fn send_pty_frame<W>(
    writer: &mut W,
    mode: ConnectMode,
    frame: PtyAttachFrameV2,
) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let encoded =
        encode_frame(&ControlFrameV2::PtyAttachV2(frame), mode).map_err(|e| e.to_string())?;
    let mut bytes = encoded.into_bytes();
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|_| "daemon_disconnected".to_owned())?;
    writer
        .flush()
        .await
        .map_err(|_| "daemon_disconnected".to_owned())
}

async fn read_bounded_ipc_line<R>(reader: &mut R) -> Result<Option<String>, String>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut line = String::new();
    let n = reader
        .take(MAX_IPC_LINE_BYTES as u64 + 1)
        .read_line(&mut line)
        .await
        .map_err(|_| "invalid daemon response".to_owned())?;
    if n == 0 {
        return Ok(None);
    }
    if n > MAX_IPC_LINE_BYTES {
        return Err("daemon response exceeds frame limit".into());
    }
    Ok(Some(line))
}

async fn send_pty_control_on(
    daemon_sock: &Path,
    attach_id: &str,
    cmd: PtyControlCommand,
) -> Result<Value, String> {
    let ctrl_path = pty_control_socket_path(daemon_sock, attach_id)?;
    let mut stream = tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(&ctrl_path))
        .await
        .map_err(|_| "pty_attach_not_found".to_owned())?
        .map_err(|_| "pty_attach_not_found".to_owned())?;
    let peer = stream.peer_cred().map_err(|_| "daemon_peer_unavailable")?;
    // SAFETY: geteuid reads this process's Unix credentials without side effects.
    if peer.uid() != unsafe { libc::geteuid() } {
        return Err("daemon_peer_not_owner".into());
    }
    let mut encoded = serde_json::to_vec(&cmd).map_err(|e| e.to_string())?;
    encoded.push(b'\n');
    stream
        .write_all(&encoded)
        .await
        .map_err(|_| "pty_attach_disconnected".to_owned())?;
    stream
        .flush()
        .await
        .map_err(|_| "pty_attach_disconnected".to_owned())?;
    let mut reader = BufReader::new(stream);
    let Some(reply) = read_bounded_ipc_line(&mut reader).await? else {
        return Err("pty_attach_disconnected".into());
    };
    let value: Value =
        serde_json::from_str(reply.trim()).map_err(|_| "invalid_pty_control_reply".to_owned())?;
    if value.get("ok") == Some(&Value::Bool(true)) {
        Ok(value)
    } else {
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("pty_control_failed");
        Err(reason.to_owned())
    }
}

struct CtrlMessage {
    cmd: PtyControlCommand,
    ack: Option<oneshot::Sender<Value>>,
}

async fn run_pty_attach_on<F>(
    daemon_sock: &Path,
    req: PtyAttachBridgeRequest,
    mut extra_ctrl_rx: mpsc::Receiver<PtyControlCommand>,
    mut emit_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Value) -> Result<(), String>,
{
    let session_id = req.session_id.trim();
    if session_id.is_empty() {
        return Err("invalid_session_id".into());
    }
    let attach_id = match req.attach_id.as_deref() {
        Some(raw) => validate_attach_id(raw)?,
        None => generate_hex_id("att_tray_", 8)?,
    };
    let device_id = req
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local")
        .to_owned();
    let cols = req
        .cols
        .unwrap_or(DEFAULT_PTY_COLS)
        .clamp(1, PTY_MAX_RESIZE_DIM);
    let rows = req
        .rows
        .unwrap_or(DEFAULT_PTY_ROWS)
        .clamp(1, PTY_MAX_RESIZE_DIM);
    let mode = ConnectMode::DiyCloudflare;
    let rw_mode = if req.read_only {
        PtyAttachMode::ReadOnly
    } else {
        PtyAttachMode::ReadWrite
    };

    // Bind owner-only control socket so pty-input/pty-resize/pty-detach can reuse
    // this exact origin-bound mmmuxd.sock connection.
    let ctrl_path = pty_control_socket_path(daemon_sock, &attach_id)?;
    if let Some(parent) = ctrl_path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "invalid_tray_socket_directory".to_owned())?;
    }
    if ctrl_path.exists() {
        let _ = std::fs::remove_file(&ctrl_path);
    }
    let ctrl_listener =
        UnixListener::bind(&ctrl_path).map_err(|e| format!("bind pty control socket: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&ctrl_path, std::fs::Permissions::from_mode(0o600));
    }
    let _ctrl_guard = SocketFileGuard {
        path: ctrl_path.clone(),
    };

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<CtrlMessage>(64);
    let accept_tx = ctrl_tx.clone();
    let accept_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = ctrl_listener.accept().await else {
                break;
            };
            let Ok(peer) = stream.peer_cred() else {
                continue;
            };
            // SAFETY: geteuid reads this process's Unix credentials without side effects.
            if peer.uid() != unsafe { libc::geteuid() } {
                continue;
            }
            let tx = accept_tx.clone();
            tokio::spawn(async move {
                let (r, mut w) = tokio::io::split(stream);
                let mut reader = BufReader::new(r);
                let Ok(Some(line)) = read_bounded_ipc_line(&mut reader).await else {
                    return;
                };
                let reply = match serde_json::from_str::<PtyControlCommand>(line.trim()) {
                    Ok(cmd) => {
                        let (ack_tx, ack_rx) = oneshot::channel();
                        if tx
                            .send(CtrlMessage {
                                cmd,
                                ack: Some(ack_tx),
                            })
                            .await
                            .is_err()
                        {
                            json!({ "ok": false, "reason": "pty_attach_closed" })
                        } else {
                            ack_rx.await.unwrap_or_else(
                                |_| json!({ "ok": false, "reason": "pty_attach_closed" }),
                            )
                        }
                    }
                    Err(_) => json!({ "ok": false, "reason": "invalid_pty_control_command" }),
                };
                if let Ok(mut encoded) = serde_json::to_vec(&reply) {
                    encoded.push(b'\n');
                    let _ = w.write_all(&encoded).await;
                    let _ = w.flush().await;
                }
            });
        }
    });

    let daemon_stream = connect_daemon_at(daemon_sock).await?;
    let (read_half, mut write_half) = tokio::io::split(daemon_stream);
    let mut daemon_reader = BufReader::new(read_half);

    emit_fn(&json!({
        "event": "pty_attaching",
        "attach_id": attach_id,
        "session_id": session_id,
        "read_only": req.read_only,
        "cols": cols,
        "rows": rows,
    }))?;

    let request_id = generate_hex_id("ptyreq_tray_", 8)?;
    let caller_principal = format!(
        "local_uid:{}",
        // SAFETY: geteuid reads this process's Unix credentials without side effects.
        unsafe { libc::geteuid() }
    );
    send_pty_frame(
        &mut write_half,
        mode,
        PtyAttachFrameV2::Open {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: attach_id.clone(),
            request_id,
            device_id,
            terminal_id: session_id.to_owned(),
            rw_mode,
            cols,
            rows,
            output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            caller_principal,
        },
    )
    .await?;

    let mut grid = VtGrid::new(cols, rows);
    let mut opened = false;
    let mut output_consumed: u64 = 0;
    let mut input_window = CreditWindow::new(PTY_INPUT_WINDOW_BYTES, PTY_INPUT_MAX_FRAME_BYTES)
        .map_err(|e| e.to_string())?;
    let mut result: Result<(), String> = Ok(());

    loop {
        tokio::select! {
            line_res = read_bounded_ipc_line(&mut daemon_reader) => {
                let raw_line = match line_res {
                    Ok(Some(l)) => l,
                    Ok(None) => {
                        let _ = emit_fn(&json!({
                            "event": "pty_closed",
                            "attach_id": attach_id,
                            "code": "daemon_disconnected",
                            "reason": "daemon closed attach stream",
                        }));
                        break;
                    }
                    Err(err) => {
                        result = Err(err);
                        break;
                    }
                };
                let trimmed = raw_line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let frame = match decode_frame(trimmed, mode) {
                    Ok(f) => f,
                    Err(err) => {
                        result = Err(err.to_string());
                        break;
                    }
                };
                match frame {
                    ControlFrameV2::ApprovalHoldV2(hold) => {
                        emit_fn(&json!({
                            "event": "pty_approval_hold",
                            "attach_id": attach_id,
                            "approval_id": hold.approval_id,
                            "expires_in_sec": hold.expires_in_sec,
                        }))?;
                    }
                    ControlFrameV2::PtyAttachV2(pty) if pty.attach_id() == attach_id => {
                        match pty {
                            PtyAttachFrameV2::Opened {
                                terminal_id,
                                rw_mode: opened_mode,
                                input_window_bytes,
                                writer_lease_granted,
                                terminal_generation,
                                ..
                            } => {
                                opened = true;
                                input_window = CreditWindow::new(
                                    input_window_bytes.clamp(1, PTY_INPUT_WINDOW_BYTES),
                                    PTY_INPUT_MAX_FRAME_BYTES,
                                )
                                .map_err(|e| e.to_string())?;
                                emit_fn(&json!({
                                    "event": "pty_opened",
                                    "attach_id": attach_id,
                                    "terminal_id": terminal_id,
                                    "rw_mode": opened_mode,
                                    "writer_lease_granted": writer_lease_granted,
                                    "terminal_generation": terminal_generation,
                                    "cols": grid.cols(),
                                    "rows": grid.rows(),
                                }))?;
                                if let Some(patch) = grid.take_dirty_patch() {
                                    emit_fn(&json!({
                                        "event": "pty_patch",
                                        "attach_id": attach_id,
                                        "patch": patch,
                                    }))?;
                                }
                            }
                            PtyAttachFrameV2::Data {
                                direction: PtyStreamDirection::Output,
                                offset,
                                ..
                            } => {
                                if offset != output_consumed {
                                    result = Err(format!(
                                        "pty_output_offset_mismatch:expected={output_consumed}:got={offset}"
                                    ));
                                    break;
                                }
                                let bytes = pty.decode_data_bytes().map_err(|e| e.to_string())?;
                                grid.feed(&bytes);
                                output_consumed = output_consumed
                                    .checked_add(bytes.len() as u64)
                                    .ok_or_else(|| "output_credit_overflow".to_owned())?;
                                send_pty_frame(
                                    &mut write_half,
                                    mode,
                                    PtyAttachFrameV2::Credit {
                                        protocol_version: PROTOCOL_VERSION_V2,
                                        attach_id: attach_id.clone(),
                                        direction: PtyStreamDirection::Output,
                                        consumed_bytes: output_consumed,
                                    },
                                )
                                .await?;
                                if let Some(patch) = grid.take_dirty_patch() {
                                    emit_fn(&json!({
                                        "event": "pty_patch",
                                        "attach_id": attach_id,
                                        "patch": patch,
                                    }))?;
                                }
                            }
                            PtyAttachFrameV2::Credit {
                                direction: PtyStreamDirection::Input,
                                consumed_bytes,
                                ..
                            } => {
                                input_window
                                    .advance_credit(consumed_bytes)
                                    .map_err(|e| e.to_string())?;
                            }
                            PtyAttachFrameV2::Eof {
                                direction: PtyStreamDirection::Output,
                                ..
                            } => {
                                emit_fn(&json!({
                                    "event": "pty_closed",
                                    "attach_id": attach_id,
                                    "code": "terminal_eof",
                                    "reason": "terminal output ended",
                                }))?;
                                break;
                            }
                            PtyAttachFrameV2::Closed { code, reason, .. } => {
                                emit_fn(&json!({
                                    "event": "pty_closed",
                                    "attach_id": attach_id,
                                    "code": code,
                                    "reason": reason,
                                }))?;
                                if code != "detached" && code != "terminal_eof" {
                                    result = Err(format!("{code}:{reason}"));
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            maybe_msg = ctrl_rx.recv() => {
                let Some(msg) = maybe_msg else {
                    continue;
                };
                let (reply, should_exit) = handle_pty_ctrl_cmd(
                    msg.cmd,
                    &mut write_half,
                    mode,
                    &attach_id,
                    req.read_only,
                    opened,
                    &mut input_window,
                    &mut grid,
                    &mut emit_fn,
                ).await;
                if let Some(ack) = msg.ack {
                    let _ = ack.send(reply);
                }
                if should_exit {
                    break;
                }
            }
            maybe_extra = extra_ctrl_rx.recv() => {
                let Some(cmd) = maybe_extra else {
                    continue;
                };
                let (_reply, should_exit) = handle_pty_ctrl_cmd(
                    cmd,
                    &mut write_half,
                    mode,
                    &attach_id,
                    req.read_only,
                    opened,
                    &mut input_window,
                    &mut grid,
                    &mut emit_fn,
                ).await;
                if should_exit {
                    break;
                }
            }
        }
    }

    accept_task.abort();
    result
}

#[allow(clippy::too_many_arguments)]
async fn handle_pty_ctrl_cmd<W, F>(
    cmd: PtyControlCommand,
    write_half: &mut W,
    mode: ConnectMode,
    attach_id: &str,
    read_only: bool,
    opened: bool,
    input_window: &mut CreditWindow,
    grid: &mut VtGrid,
    emit_fn: &mut F,
) -> (Value, bool)
where
    W: tokio::io::AsyncWrite + Unpin,
    F: FnMut(&Value) -> Result<(), String>,
{
    match cmd {
        PtyControlCommand::Input { data_b64, text } => {
            if read_only {
                return (json!({ "ok": false, "reason": "read_only_lease" }), false);
            }
            if !opened {
                return (json!({ "ok": false, "reason": "pty_not_opened" }), false);
            }
            let bytes =
                match PtyControlCommand::decode_input_bytes(data_b64.as_deref(), text.as_deref()) {
                    Ok(b) => b,
                    Err(reason) => return (json!({ "ok": false, "reason": reason }), false),
                };
            let mut sent = 0usize;
            while sent < bytes.len() {
                let avail = input_window.available_bytes() as usize;
                let max_chunk = avail.min(PTY_INPUT_MAX_FRAME_BYTES);
                if max_chunk == 0 {
                    return (
                        json!({ "ok": false, "reason": "input_credit_exhausted", "bytes_sent": sent }),
                        false,
                    );
                }
                let end = (sent + max_chunk).min(bytes.len());
                let chunk = &bytes[sent..end];
                let offset = input_window.sent_bytes();
                if let Err(err) = input_window.record_send(offset, chunk.len()) {
                    return (
                        json!({ "ok": false, "reason": err.to_string(), "bytes_sent": sent }),
                        false,
                    );
                }
                if let Err(err) = send_pty_frame(
                    write_half,
                    mode,
                    PtyAttachFrameV2::Data {
                        protocol_version: PROTOCOL_VERSION_V2,
                        attach_id: attach_id.to_owned(),
                        direction: PtyStreamDirection::Input,
                        offset,
                        data_b64: BASE64_STANDARD.encode(chunk),
                    },
                )
                .await
                {
                    return (
                        json!({ "ok": false, "reason": err, "bytes_sent": sent }),
                        true,
                    );
                }
                sent = end;
            }
            (
                json!({ "ok": true, "attach_id": attach_id, "bytes_sent": sent }),
                false,
            )
        }
        PtyControlCommand::Resize { cols, rows } => {
            if cols == 0 || rows == 0 || cols > PTY_MAX_RESIZE_DIM || rows > PTY_MAX_RESIZE_DIM {
                return (
                    json!({ "ok": false, "reason": "invalid_pty_dimensions" }),
                    false,
                );
            }
            grid.resize(cols, rows);
            if opened
                && let Err(err) = send_pty_frame(
                    write_half,
                    mode,
                    PtyAttachFrameV2::Resize {
                        protocol_version: PROTOCOL_VERSION_V2,
                        attach_id: attach_id.to_owned(),
                        cols,
                        rows,
                    },
                )
                .await
            {
                return (json!({ "ok": false, "reason": err }), true);
            }
            if let Some(patch) = grid.take_dirty_patch() {
                let _ = emit_fn(&json!({
                    "event": "pty_patch",
                    "attach_id": attach_id,
                    "patch": patch,
                }));
            }
            (
                json!({ "ok": true, "attach_id": attach_id, "cols": cols, "rows": rows }),
                false,
            )
        }
        PtyControlCommand::Detach => {
            let _ = send_pty_frame(
                write_half,
                mode,
                PtyAttachFrameV2::Detach {
                    protocol_version: PROTOCOL_VERSION_V2,
                    attach_id: attach_id.to_owned(),
                },
            )
            .await;
            let _ = emit_fn(&json!({
                "event": "pty_closed",
                "attach_id": attach_id,
                "code": "detached",
                "reason": "detached by client",
            }));
            (
                json!({ "ok": true, "attach_id": attach_id, "detached": true }),
                true,
            )
        }
    }
}

async fn run_pty_attach_cli() -> Result<(), String> {
    let sock = socket_path()?;
    let (first_line, eof) = read_first_line_stdin()?;
    let req: PtyAttachBridgeRequest = serde_json::from_str(first_line.trim())
        .map_err(|_| "invalid pty-attach request".to_owned())?;
    let (extra_tx, extra_rx) = mpsc::channel::<PtyControlCommand>(32);
    if !eof {
        std::thread::spawn(move || {
            let stdin = std::io::stdin().lock();
            for line in std::io::BufRead::lines(stdin) {
                let Ok(raw) = line else {
                    break;
                };
                if raw.trim().is_empty() {
                    continue;
                }
                if let Ok(cmd) = serde_json::from_str::<PtyControlCommand>(raw.trim())
                    && extra_tx.blocking_send(cmd).is_err()
                {
                    break;
                }
            }
        });
    }
    run_pty_attach_on(&sock, req, extra_rx, emit).await
}

pub async fn run(args: &[String]) -> ExitCode {
    let result = match args {
        [command] if command == "ipc" => match input() {
            Ok(request) => forward(request, false).await,
            Err(error) => Err(error),
        },
        [command] if command == "watch" || command == "watch-or-serve" => {
            watch(command == "watch-or-serve").await
        }
        [command] if command == "discover" => discover().await,
        [command] if command == "mcp-takeover-status" => home_dir()
            .and_then(|home| emit(&json!({ "candidates": mcp_takeover_candidates(&home) }))),
        [command] if command == "mcp-takeover" => match input() {
            Ok(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| {
                    v.get("client_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .ok_or_else(|| "missing client_id".to_owned())
                .and_then(|cid| {
                    home_dir()
                        .and_then(|home| takeover_client_mcp(&home, &cid).and_then(|v| emit(&v)))
                }),
            Err(error) => Err(error),
        },
        [command, client_id] if command == "mcp-takeover" => {
            home_dir().and_then(|home| takeover_client_mcp(&home, client_id).and_then(|v| emit(&v)))
        }
        [command] if command == "mcp-restore" => match input() {
            Ok(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| {
                    v.get("client_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .ok_or_else(|| "missing client_id".to_owned())
                .and_then(|cid| {
                    home_dir()
                        .and_then(|home| restore_client_mcp(&home, &cid).and_then(|v| emit(&v)))
                }),
            Err(error) => Err(error),
        },
        [command, client_id] if command == "mcp-restore" => {
            home_dir().and_then(|home| restore_client_mcp(&home, client_id).and_then(|v| emit(&v)))
        }
        [command] if command == "graph-snapshot" => match socket_path() {
            Ok(sock) => graph_snapshot_on(&sock).await.and_then(|v| emit(&v)),
            Err(error) => Err(error),
        },
        [command] if command == "session-act" => match (socket_path(), input()) {
            (Ok(sock), Ok(raw)) => match serde_json::from_str::<SessionActBridgePayload>(&raw) {
                Ok(payload) => session_act_on(&sock, payload).await.and_then(|v| emit(&v)),
                Err(_) => Err("invalid session-act payload".into()),
            },
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        [command] if command == "pty-attach" => run_pty_attach_cli().await,
        [command] if command == "pty-input" => match (socket_path(), input()) {
            (Ok(sock), Ok(raw)) => match serde_json::from_str::<PtyInputBridgeRequest>(&raw) {
                Ok(req) => send_pty_control_on(
                    &sock,
                    &req.attach_id,
                    PtyControlCommand::Input {
                        data_b64: req.data_b64,
                        text: req.text,
                    },
                )
                .await
                .and_then(|v| emit(&v)),
                Err(_) => Err("invalid pty-input payload".into()),
            },
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        [command] if command == "pty-resize" => match (socket_path(), input()) {
            (Ok(sock), Ok(raw)) => match serde_json::from_str::<PtyResizeBridgeRequest>(&raw) {
                Ok(req) => send_pty_control_on(
                    &sock,
                    &req.attach_id,
                    PtyControlCommand::Resize {
                        cols: req.cols,
                        rows: req.rows,
                    },
                )
                .await
                .and_then(|v| emit(&v)),
                Err(_) => Err("invalid pty-resize payload".into()),
            },
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        [command] if command == "pty-detach" => match (socket_path(), input()) {
            (Ok(sock), Ok(raw)) => match serde_json::from_str::<PtyDetachBridgeRequest>(&raw) {
                Ok(req) => send_pty_control_on(&sock, &req.attach_id, PtyControlCommand::Detach)
                    .await
                    .and_then(|v| emit(&v)),
                Err(_) => Err("invalid pty-detach payload".into()),
            },
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        [command] if command == "cloud-snapshot" => cloud_snapshot().await,
        [command] if command == "cloud-revoke-oauth" => cloud_revoke_oauth().await,
        [command] if command == "preferences-get" => {
            emit(&json!({"preferences": load_preferences()}))
        }
        [command] if command == "preferences-set" => match input().and_then(|raw| {
            serde_json::from_str::<TrayPreferences>(&raw)
                .map_err(|_| "invalid preferences payload".into())
        }) {
            Ok(prefs) => {
                save_preferences(&prefs).and_then(|()| emit(&json!({"preferences": prefs})))
            }
            Err(error) => Err(error),
        },
        [command] if command == "pair" => pair().await,
        [command] if command == "folder" => {
            folder_panel::pick().and_then(|path| emit(&json!({"folder":path})))
        }
        [command] if command == "oauth" => match input().and_then(|raw| {
            serde_json::from_str::<SetupAuthorization>(&raw)
                .map_err(|_| "invalid setup request".into())
        }) {
            Ok(setup) if Path::new(&setup.folder).is_absolute() => authorize(setup).await,
            _ => Err("invalid setup request".into()),
        },
        _ => Err("unsupported tray bridge operation".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = emit(&json!({"event":"error", "reason":error}));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmmux_core::event_ledger::{
        SessionEdgeKind, SessionEdgeRecord, SessionNodeKind, SessionNodeRecord,
    };
    use mmmux_core::guard::ApprovalDecision;
    use mmmux_core::ipc::{IpcClient, IpcServer, SessionActReceipt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn unique_sock_dir(label: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mb_{label}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_node(id: &str, kernel: &str, enrollment: &str, status: &str) -> SessionNodeRecord {
        SessionNodeRecord {
            session_id: id.to_owned(),
            device_id: "dev_bridge_test".to_owned(),
            kernel: kernel.to_owned(),
            native_id: id.split(':').nth(1).unwrap_or(id).to_owned(),
            enrollment_mode: enrollment.to_owned(),
            provenance: "managed".to_owned(),
            workspace_path_hash: None,
            workspace_label: Some("mmmux".to_owned()),
            agent_kind: Some("codex".to_owned()),
            title: Some(format!("Session {id}")),
            lifecycle_state: "active".to_owned(),
            exec_status: status.to_owned(),
            status_confidence: "native".to_owned(),
            decision_gate_kind: (status == "blocked").then(|| "command_approval".to_owned()),
            compact_summary: Some("working on task".to_owned()),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_500,
            ended_at_ms: None,
        }
    }

    #[tokio::test]
    async fn graph_snapshot_returns_multi_kernel_nodes_and_edges() {
        let dir = unique_sock_dir("gs");
        let sock = dir.join("mmmuxd.sock");
        let rt = Arc::new(crate::host::HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_bridge_test".to_owned()),
        ));
        rt.ipc_state
            .upsert_graph_node(test_node("hc:t1", "hc", "direct_enrolled", "working"))
            .unwrap();
        rt.ipc_state
            .upsert_graph_node(test_node("rex:b2", "rex", "direct_enrolled", "blocked"))
            .unwrap();
        rt.ipc_state
            .upsert_graph_node(test_node("tmux:%9", "tmux", "bridged_via_hc", "done"))
            .unwrap();
        rt.ipc_state
            .upsert_graph_node(test_node(
                "mm_native:p1",
                "mm_native",
                "direct_enrolled",
                "idle",
            ))
            .unwrap();
        rt.ipc_state
            .upsert_graph_edge(SessionEdgeRecord {
                edge_id: "edge_1".to_owned(),
                from_node_id: "hc:t1".to_owned(),
                from_node_kind: SessionNodeKind::Session,
                to_node_id: "rex:b2".to_owned(),
                to_node_kind: SessionNodeKind::Session,
                edge_kind: SessionEdgeKind::SpawnedBy,
                metadata_json: None,
                created_at_ms: 1_700_000_000_000,
                last_active_at_ms: 1_700_000_000_500,
            })
            .unwrap();

        let server = IpcServer::bind_unix(&sock, Arc::clone(&rt.ipc_state))
            .await
            .unwrap()
            .spawn();

        let snap = graph_snapshot_on(&sock).await.unwrap();
        assert_eq!(snap["ok"], true);
        let nodes = snap["nodes"].as_array().unwrap();
        assert!(nodes.len() >= 4);
        assert!(nodes.iter().any(|n| n["session_id"] == "hc:t1"
            && n["kernel"] == "hc"
            && n["enrollment_mode"] == "direct_enrolled"));
        assert!(nodes.iter().any(|n| n["session_id"] == "rex:b2"
            && n["kernel"] == "rex"
            && n["enrollment_mode"] == "direct_enrolled"));
        assert!(nodes.iter().any(|n| n["session_id"] == "tmux:%9"
            && n["kernel"] == "tmux"
            && n["enrollment_mode"] == "bridged_via_hc"));
        assert!(nodes.iter().any(|n| n["session_id"] == "mm_native:p1"
            && n["kernel"] == "mm_native"
            && n["enrollment_mode"] == "direct_enrolled"));
        assert!(
            snap["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["edge_id"] == "edge_1")
        );
        assert!(snap["pending_approvals"].is_array());

        server.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn session_act_validates_dedupes_and_enforces_kill_switch() {
        let dir = unique_sock_dir("sa");
        let sock = dir.join("mmmuxd.sock");
        let rt = Arc::new(crate::host::HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_bridge_test".to_owned()),
        ));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen);
        rt.ipc_state
            .set_session_action_handler(Some(Arc::new(move |req| {
                let seen_clone = Arc::clone(&seen_clone);
                Box::pin(async move {
                    seen_clone.lock().unwrap().push(req.action.clone());
                    Ok(SessionActReceipt {
                        session_id: req.session_id,
                        idempotency_key: req.idempotency_key,
                        action: req.action,
                        outcome: "executed".to_owned(),
                        detail: Some("ok".to_owned()),
                        executed_at_ms: 1_700_000_001_000,
                    })
                })
            })));

        let server = IpcServer::bind_unix(&sock, Arc::clone(&rt.ipc_state))
            .await
            .unwrap()
            .spawn();

        // Reject unsupported action before hitting daemon.
        let bad = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "hc:t1".to_owned(),
                idempotency_key: None,
                action: "explode".to_owned(),
                payload: Value::Null,
            },
        )
        .await;
        assert!(bad.unwrap_err().starts_with("unsupported_session_action"));

        // Steer executes once and deduplicates on same idempotency_key.
        let first = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "hc:t1".to_owned(),
                idempotency_key: Some("idem_1".to_owned()),
                action: "steer".to_owned(),
                payload: json!({ "text": "continue" }),
            },
        )
        .await
        .unwrap();
        assert_eq!(first["receipt"]["outcome"], "executed");

        let dup = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "hc:t1".to_owned(),
                idempotency_key: Some("idem_1".to_owned()),
                action: "steer".to_owned(),
                payload: json!({ "text": "continue" }),
            },
        )
        .await
        .unwrap();
        assert_eq!(dup["receipt"]["outcome"], "duplicate_ignored");

        // Kill switch blocks steer/interrupt but permits stop and deny.
        rt.ipc_state.guard.kill_switch.set(true);
        let blocked = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "hc:t1".to_owned(),
                idempotency_key: Some("idem_2".to_owned()),
                action: "interrupt".to_owned(),
                payload: Value::Null,
            },
        )
        .await;
        assert_eq!(blocked.unwrap_err(), "kill_switch_engaged");

        let stopped = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "hc:t1".to_owned(),
                idempotency_key: Some("idem_3".to_owned()),
                action: "stop".to_owned(),
                payload: Value::Null,
            },
        )
        .await
        .unwrap();
        assert_eq!(stopped["receipt"]["outcome"], "executed");

        assert_eq!(*seen.lock().unwrap(), vec!["steer", "stop"]);

        server.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pty_attach_streams_vt_patches_handles_input_resize_and_detach() {
        let dir = unique_sock_dir("pa");
        let sock = dir.join("mmmuxd.sock");
        let rt = Arc::new(crate::host::HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_bridge_test".to_owned()),
        ));
        let sess = rt.pty_backend.register_session("term_wb");
        let server = IpcServer::bind_unix(&sock, Arc::clone(&rt.ipc_state))
            .await
            .unwrap()
            .spawn();

        let attach_id = "att_wb_01";
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_writer = Arc::clone(&events);
        let (_extra_tx, extra_rx) = mpsc::channel(8);
        let sock_for_task = sock.clone();
        let attach_task = tokio::spawn(async move {
            run_pty_attach_on(
                &sock_for_task,
                PtyAttachBridgeRequest {
                    session_id: "term_wb".to_owned(),
                    device_id: Some("dev_bridge_test".to_owned()),
                    read_only: false,
                    cols: Some(40),
                    rows: Some(12),
                    attach_id: Some(attach_id.to_owned()),
                },
                extra_rx,
                move |ev| {
                    events_writer.lock().unwrap().push(ev.clone());
                    Ok(())
                },
            )
            .await
        });

        // Wait for Tier-3 approval hold and approve via session-act.
        let mut admin = IpcClient::connect_unix(&sock).await.unwrap();
        let approval_id = loop {
            let pending = admin.guard_list_pending(None).await.unwrap();
            if let Some(id) = pending["pending"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|item| item["approval_id"].as_str())
            {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let approve = session_act_on(
            &sock,
            SessionActBridgePayload {
                session_id: "term_wb".to_owned(),
                idempotency_key: Some("idem_apr_pty".to_owned()),
                action: "approve".to_owned(),
                payload: json!({ "approval_id": approval_id }),
            },
        )
        .await
        .unwrap();
        assert_eq!(approve["receipt"]["outcome"], "executed");

        // Wait until pty_opened is emitted.
        for _ in 0..100 {
            if events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["event"] == "pty_opened")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["event"] == "pty_opened" && e["writer_lease_granted"] == true)
        );
        assert!(rt.pty_attach.has_writer_lease("term_wb"));

        // Push ANSI + OSC 7501 output and confirm pty_patch arrives.
        sess.push_output(b"\x1b[1;32mREADY\x1b[0m\x1b]7501;working\x07");
        for _ in 0..100 {
            let has_ready = events.lock().unwrap().iter().any(|e| {
                e["event"] == "pty_patch"
                    && e["patch"]["osc7501"]["status"] == "working"
                    && e["patch"]["dirty_rows"].as_array().is_some_and(|rows| {
                        rows.iter().any(|r| {
                            r["runs"]
                                .as_array()
                                .is_some_and(|runs| runs.iter().any(|run| run["text"] == "READY"))
                        })
                    })
            });
            if has_ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["event"] == "pty_patch" && e["patch"]["osc7501"]["status"] == "working")
        );

        // Input & resize flow over the exact origin-bound connection.
        let inp = send_pty_control_on(
            &sock,
            attach_id,
            PtyControlCommand::Input {
                data_b64: None,
                text: Some("ls\n".to_owned()),
            },
        )
        .await
        .unwrap();
        assert_eq!(inp["bytes_sent"], 3);
        let rsz = send_pty_control_on(
            &sock,
            attach_id,
            PtyControlCommand::Resize {
                cols: 100,
                rows: 30,
            },
        )
        .await
        .unwrap();
        assert_eq!(rsz["cols"], 100);
        assert_eq!(rsz["rows"], 30);

        // Detach releases writer lease while keeping session alive and cleaning socket file.
        let det = send_pty_control_on(&sock, attach_id, PtyControlCommand::Detach)
            .await
            .unwrap();
        assert_eq!(det["detached"], true);

        attach_task.await.unwrap().unwrap();
        for _ in 0..100 {
            if !rt.pty_attach.has_writer_lease("term_wb") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sess.take_written_input(), b"ls\n");
        assert!(sess.is_alive());
        assert!(!rt.pty_attach.has_writer_lease("term_wb"));
        let ctrl_path = pty_control_socket_path(&sock, attach_id).unwrap();
        assert!(!ctrl_path.exists());

        server.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pty_read_only_rejects_input_and_invalid_attach_id_rejected() {
        assert_eq!(
            validate_attach_id("../bad").unwrap_err(),
            "invalid_attach_id"
        );
        assert_eq!(validate_attach_id("").unwrap_err(), "invalid_attach_id");

        let dir = unique_sock_dir("ro");
        let sock = dir.join("mmmuxd.sock");
        let rt = Arc::new(crate::host::HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_bridge_test".to_owned()),
        ));
        let _sess = rt.pty_backend.register_session("term_ro");
        let server = IpcServer::bind_unix(&sock, Arc::clone(&rt.ipc_state))
            .await
            .unwrap()
            .spawn();

        let attach_id = "att_ro_01";
        let opened_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let opened_writer = Arc::clone(&opened_flag);
        let (_extra_tx, extra_rx) = mpsc::channel(8);
        let sock_for_task = sock.clone();
        let attach_task = tokio::spawn(async move {
            run_pty_attach_on(
                &sock_for_task,
                PtyAttachBridgeRequest {
                    session_id: "term_ro".to_owned(),
                    device_id: Some("dev_bridge_test".to_owned()),
                    read_only: true,
                    cols: Some(80),
                    rows: Some(24),
                    attach_id: Some(attach_id.to_owned()),
                },
                extra_rx,
                move |ev| {
                    if ev["event"] == "pty_opened" {
                        opened_writer.store(true, Ordering::Release);
                    }
                    Ok(())
                },
            )
            .await
        });

        let mut admin = IpcClient::connect_unix(&sock).await.unwrap();
        let approval_id = loop {
            let pending = admin.guard_list_pending(None).await.unwrap();
            if let Some(id) = pending["pending"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|item| item["approval_id"].as_str())
            {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        admin
            .guard_submit_decision(&approval_id, ApprovalDecision::AllowOnce, None, None)
            .await
            .unwrap();

        for _ in 0..100 {
            if opened_flag.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(opened_flag.load(Ordering::Acquire));

        let err = send_pty_control_on(
            &sock,
            attach_id,
            PtyControlCommand::Input {
                data_b64: None,
                text: Some("rm -rf /\n".to_owned()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "read_only_lease");

        send_pty_control_on(&sock, attach_id, PtyControlCommand::Detach)
            .await
            .unwrap();
        attach_task.await.unwrap().unwrap();
        server.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
