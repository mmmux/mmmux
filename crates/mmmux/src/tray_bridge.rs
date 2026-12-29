//! Narrow packaged bridge between the AppKit tray and the owner-only daemon socket.

use crate::cloud_client::{CloudCredentials, hostname, pair_from_tray, post_cloud_json};
use axum::{Router, extract::Query, http::StatusCode, routing::get};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use mmmux_core::brand::BRAND_CONSOLE_ORIGIN;
use mmmux_core::ipc::{MAX_IPC_LINE_BYTES, default_ipc_socket_path};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, UnixStream};
use tokio::sync::oneshot;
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
    if let Some(dir) = std::env::var_os("MMMUX_TRAY_SOCKET_DIR").map(PathBuf::from) {
        if !dir.is_absolute() {
            return Err("invalid_tray_socket_directory".into());
        }
        return Ok(dir.join(mmmux_core::brand::BRAND_IPC_SOCKET_NAME));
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
    ] {
        if Path::new("/Applications").join(app).is_dir()
            || home.join("Applications").join(app).is_dir()
        {
            clients.push(label);
        }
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
