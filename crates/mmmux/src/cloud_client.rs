//! Enrollment and device credentials for Managed Cloud pairing.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
#[cfg(target_os = "macos")]
use ed25519_dalek::Signer as _;
use ed25519_dalek::SigningKey;
use mmmux_core::brand::BRAND_CONSOLE_ORIGIN;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::host::{default_mmmux_config_dir, validate_managed_cloud_ws_url};

pub const LOGIN_USAGE: &str = "mm login [--token <PAT>] [--hub-url <url>] [--relay-url <url>] [--device-name <name>] [--device-id <id>]";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct CloudCredentials {
    pub(crate) device_id: String,
    signing_key_b64u: String,
    pubkey_ed25519_b64u: String,
    hub_url: String,
    pub(crate) relay_ws_url: String,
    pub(crate) tenant_id: String,
    region: String,
    device_name: String,
}

impl CloudCredentials {
    pub(crate) fn hub_url(&self) -> &str {
        &self.hub_url
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn device_name(&self) -> &str {
        &self.device_name
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn region(&self) -> &str {
        &self.region
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn signed_hub_json(
        &self,
        method: &str,
        path: &str,
    ) -> Result<serde_json::Value, String> {
        let base = self.hub_url.trim_end_matches('/');
        let endpoint = format!("{base}{path}");
        validate_hub_url(&endpoint)?;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "system clock unavailable".to_owned())?
            .as_secs();
        let signing_key = self.signing_key()?;
        let msg = format!("{method}\n{path}\n{}\n{ts}", self.device_id);
        let sig = signing_key.sign(msg.as_bytes());
        let sig_b64u = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        let mut child = Command::new("/usr/bin/curl")
            .args([
                "--disable",
                "--silent",
                "--max-time",
                "12",
                "--max-filesize",
                "262144",
                "--proto",
                "=https,http",
                "--globoff",
                "--request",
                method,
                "--write-out",
                "\n%{http_code}",
                "--config",
                "-",
                "--url",
                &endpoint,
            ])
            .env_clear()
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("start signed hub request: {e}"))?;
        let cfg = format!(
            "header = \"X-MMmux-Device-Id: {}\"\nheader = \"X-MMmux-Timestamp: {ts}\"\nheader = \"X-MMmux-Signature: {sig_b64u}\"\nheader = \"Accept: application/json\"\n",
            self.device_id
        );
        let write_res = child
            .stdin
            .take()
            .expect("curl stdin is piped")
            .write_all(cfg.as_bytes());
        let mut output = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("curl stdout is piped")
            .take(262_144 + 8)
            .read_to_end(&mut output);
        if read.is_err() || output.len() > 262_144 + 4 {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cloud snapshot response exceeded limit".into());
        }
        let exit_status = child
            .wait()
            .map_err(|e| format!("wait signed hub request: {e}"))?;
        if !exit_status.success() {
            return Err(format!("cloud request failed ({exit_status})"));
        }
        write_res.map_err(|e| format!("write curl headers: {e}"))?;
        let split = output
            .iter()
            .rposition(|&b| b == b'\n')
            .ok_or("missing cloud HTTP status")?;
        let (body, status) = output.split_at(split);
        let status = std::str::from_utf8(&status[1..])
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or("invalid cloud HTTP status")?;
        if !(200..300).contains(&status) {
            return Err(format!("cloud rejected request with HTTP {status}"));
        }
        serde_json::from_slice(body).map_err(|_| "invalid cloud JSON response".into())
    }

    pub(crate) fn path() -> Result<PathBuf, String> {
        Ok(default_mmmux_config_dir()?.join("cloud.json"))
    }

    pub(crate) fn load(path: &Path) -> Result<Option<Self>, String> {
        fn read(path: &Path) -> Result<Option<CloudCredentials>, String> {
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
            {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            let meta = file.metadata().map_err(|e| e.to_string())?;
            if !meta.is_file()
                || meta.uid() != rustix::process::geteuid().as_raw()
                || meta.permissions().mode() & 0o777 != 0o600
            {
                return Err(
                    "expected a regular file owned by the current user with mode 0600".into(),
                );
            }
            let mut bytes = Vec::new();
            file.take(MAX_CONFIG_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() as u64 > MAX_CONFIG_BYTES {
                return Err("credential file exceeds 64 KiB".into());
            }
            let credentials: CloudCredentials = serde_json::from_slice(&bytes)
                .map_err(|_| "invalid cloud credential JSON".to_owned())?;
            credentials.validate()?;
            Ok(Some(credentials))
        }
        read(path).map_err(|e| format!("read {}: {e}", path.display()))
    }

    pub(crate) fn signing_key(&self) -> Result<SigningKey, String> {
        let bytes = URL_SAFE_NO_PAD
            .decode(&self.signing_key_b64u)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .ok_or("invalid device signing key")?;
        let key = SigningKey::from_bytes(&bytes);
        if URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes()) != self.pubkey_ed25519_b64u {
            return Err("device signing key does not match its public key".into());
        }
        Ok(key)
    }

    fn validate(&self) -> Result<(), String> {
        validate_device_id(&self.device_id)?;
        self.signing_key()?;
        validate_hub_url(&self.hub_url)?;
        validate_relay_url(&self.relay_ws_url)?;
        if self.tenant_id.trim().is_empty() || self.region.trim().is_empty() {
            return Err("cloud enrollment requires a tenant_id and region".into());
        }
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let temp = path.with_file_name(format!(".cloud.{}.tmp", random_hex()?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| format!("create cloud credential file: {e}"))?;
        let saved = (|| -> io::Result<()> {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temp, path)
        })();
        if let Err(e) = saved {
            let _ = fs::remove_file(&temp);
            return Err(format!("save {}: {e}", path.display()));
        }
        Ok(())
    }
}

#[derive(Default)]
struct LoginOptions {
    token: Option<String>,
    hub_url: Option<String>,
    relay_url: Option<String>,
    device_id: Option<String>,
    device_name: Option<String>,
}

impl LoginOptions {
    fn parse(args: &[String]) -> Result<Option<Self>, String> {
        if matches!(args, [arg] if arg == "-h" || arg == "--help") {
            return Ok(None);
        }
        let mut opts = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
            let field = match flag {
                "--token" => &mut opts.token,
                "--hub-url" => &mut opts.hub_url,
                "--relay-url" => &mut opts.relay_url,
                "--device-id" => &mut opts.device_id,
                "--device-name" => &mut opts.device_name,
                _ => return Err(format!("unexpected login argument\nUsage: {LOGIN_USAGE}")),
            };
            let value = inline
                .or_else(|| args.next().map(String::as_str))
                .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))?;
            *field = Some(value.to_owned());
        }
        Ok(Some(opts))
    }
}

#[derive(Deserialize)]
struct EnrollResponse {
    device_id: Option<String>,
    tenant_id: String,
    region: String,
    relay_ws_url: String,
}

pub fn run_login(args: &[String]) -> Result<String, String> {
    let Some(options) = LoginOptions::parse(args)? else {
        return Ok(format!("Usage: {LOGIN_USAGE}"));
    };
    let out = login(options, &CloudCredentials::path()?)?;
    crate::native_host_install::auto_refresh_if_browsers_present();
    Ok(out)
}

#[cfg(target_os = "macos")]
pub(crate) fn pair_from_tray(token: String) -> Result<(), String> {
    login(
        LoginOptions {
            token: Some(token),
            ..LoginOptions::default()
        },
        &CloudCredentials::path()?,
    )
    .map(|_| ())
}

fn login(options: LoginOptions, path: &Path) -> Result<String, String> {
    let token = match options.token.or_else(|| {
        std::env::var("MMMUX_TOKEN")
            .ok()
            .filter(|token| !token.trim().is_empty())
    }) {
        Some(token) => token,
        None => prompt_token()?,
    };
    let token = token.trim();
    if token.len() > 4096
        || !["mm_pat_", "mmx_pat_"].iter().any(|prefix| {
            token.strip_prefix(prefix).is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        })
    {
        return Err("enter a valid PAT from the console Connections page".into());
    }
    let config_dir = path
        .parent()
        .ok_or("cloud credentials require a config directory")?;
    fs::create_dir_all(config_dir).map_err(|e| format!("create cloud config directory: {e}"))?;
    // Hold the lock across enrollment so concurrent invocations reuse one device identity.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config_dir.join(".cloud.lock"))
        .map_err(|e| format!("open cloud login lock: {e}"))?;
    lock.try_lock()
        .map_err(|e| format!("lock cloud login: {e}"))?;

    let existing = CloudCredentials::load(path)?;
    let (device_id, key) = match &existing {
        Some(previous) => {
            if options
                .device_id
                .as_ref()
                .is_some_and(|id| id != &previous.device_id)
            {
                return Err("--device-id does not match the existing paired identity".into());
            }
            (previous.device_id.clone(), previous.signing_key()?)
        }
        None => {
            let device_id = match options.device_id {
                Some(id) => id,
                None => format!("dev_{}", random_hex()?),
            };
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).map_err(|e| format!("generate device key: {e}"))?;
            (device_id, SigningKey::from_bytes(&bytes))
        }
    };
    validate_device_id(&device_id)?;
    let hub_url = options
        .hub_url
        .as_deref()
        .or_else(|| existing.as_ref().map(|c| c.hub_url.as_str()))
        .unwrap_or(BRAND_CONSOLE_ORIGIN);
    let hub_url = validate_hub_url(hub_url)?;
    let hub_url = hub_url.as_str().trim_end_matches('/');
    if let Some(url) = &options.relay_url {
        validate_relay_url(url)?;
    }
    let device_name = options
        .device_name
        .or_else(|| existing.map(|c| c.device_name))
        .unwrap_or_else(hostname);
    if device_name.trim().is_empty() || device_name.trim().len() > 128 {
        return Err("device name must contain 1 to 128 bytes".into());
    }
    let device_name = device_name.trim();
    let pubkey = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let body = serde_json::json!({
        "device_id": device_id,
        "pubkey_ed25519_b64u": pubkey,
        "os_platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "device_name": device_name,
    });
    let response = enroll(hub_url, token, &body.to_string())?;
    if response
        .device_id
        .as_ref()
        .is_some_and(|id| id != &device_id)
    {
        return Err("cloud enrollment returned a different device ID".into());
    }
    let credentials = CloudCredentials {
        device_id,
        signing_key_b64u: URL_SAFE_NO_PAD.encode(key.to_bytes()),
        pubkey_ed25519_b64u: pubkey,
        hub_url: hub_url.to_owned(),
        relay_ws_url: options.relay_url.unwrap_or(response.relay_ws_url),
        tenant_id: response.tenant_id,
        region: response.region,
        device_name: device_name.to_owned(),
    };
    credentials.validate()?;
    credentials.save(path)?;
    Ok(format!(
        "Paired {} with mmmux Cloud.\nStart the daemon with: mmmuxd serve --cloud",
        credentials.device_id,
    ))
}

fn validate_device_id(id: &str) -> Result<(), String> {
    if (4..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Ok(())
    } else {
        Err("device ID must contain 4 to 64 ASCII letters, digits, underscores or hyphens".into())
    }
}

fn parse_endpoint(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "invalid cloud endpoint URL")?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "cloud endpoint must have a host and omit credentials, query and fragment".into(),
        );
    }
    Ok(url)
}

fn validate_hub_url(raw: &str) -> Result<Url, String> {
    let url = parse_endpoint(raw)?;
    if url.scheme() == "https"
        || url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    {
        Ok(url)
    } else {
        Err("use HTTPS for the hub URL; HTTP is supported on loopback".into())
    }
}

fn validate_relay_url(raw: &str) -> Result<(), String> {
    parse_endpoint(raw)?;
    validate_managed_cloud_ws_url(raw)
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|e| format!("generate random identifier: {e}"))?;
    Ok(format!("{:016x}", u64::from_be_bytes(bytes)))
}

pub(crate) fn hostname() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is writable for the supplied length.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0 {
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        if end != 0 {
            return String::from_utf8_lossy(&name[..end]).into_owned();
        }
    }
    "workstation".to_owned()
}

fn prompt_token() -> Result<String, String> {
    let mut tty = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "provide --token or set MMMUX_TOKEN with a PAT from Connections")?;
    let mut terminal = crate::raw_tty::RawTtyGuard::enter(tty.as_raw_fd())?
        .ok_or("could not open an interactive terminal for the PAT")?;
    let result = (|| -> io::Result<String> {
        tty.write_all(b"Paste the PAT from the mmmux Cloud Connections page: ")?;
        let mut token = Vec::new();
        loop {
            let mut byte = [0];
            tty.read_exact(&mut byte)?;
            match byte[0] {
                b'\r' | b'\n' => return Ok(String::from_utf8_lossy(&token).into_owned()),
                3 | 4 => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "login cancelled",
                    ));
                }
                8 | 127 => {
                    token.pop();
                }
                b if token.len() < 4096 => token.push(b),
                _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "PAT too long")),
            }
        }
    })();
    terminal.restore_with_result()?;
    let _ = tty.write_all(b"\n");
    result.map_err(|e| e.to_string())
}

// The existing Rust TLS transport is WebSocket-only. Use system curl for this
// one HTTPS request. Supply both the PAT and JSON over stdin and disable curlrc.
fn enroll(hub_url: &str, token: &str, body: &str) -> Result<EnrollResponse, String> {
    let response = post_cloud_json(
        &format!("{hub_url}/api/v2/devices/enroll"),
        Some(token),
        body,
    )?;
    serde_json::from_value(response).map_err(|_| "invalid cloud enrollment response".into())
}

pub(crate) fn post_cloud_json(
    endpoint: &str,
    token: Option<&str>,
    body: &str,
) -> Result<serde_json::Value, String> {
    validate_hub_url(endpoint)?;
    if token.is_some_and(|token| {
        token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }) {
        return Err("invalid cloud bearer token".into());
    }
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "--disable",
            "--silent",
            "--max-time",
            "20",
            "--max-filesize",
            "65536",
            "--proto",
            "=https,http",
            "--globoff",
            "--request",
            "POST",
            "--write-out",
            "\n%{http_code}",
            "--config",
            "-",
            "--url",
            endpoint,
        ])
        .env_clear()
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start HTTPS request with curl: {e}"))?;
    let config_body = body.replace('\\', "\\\\").replace('"', "\\\"");
    let authorization = token
        .map(|token| format!("header = \"Authorization: Bearer {token}\"\n"))
        .unwrap_or_default();
    let write_result = child.stdin.take().expect("curl stdin is piped").write_all(format!(
        "{authorization}header = \"Content-Type: application/json\"\ndata-binary = \"{config_body}\"\n"
    ).as_bytes());
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()
        .expect("curl stdout is piped")
        .take(MAX_CONFIG_BYTES + 5)
        .read_to_end(&mut output);
    if read.is_err() || output.len() as u64 > MAX_CONFIG_BYTES + 4 {
        let _ = child.kill();
        let _ = child.wait();
        return Err("could not read cloud enrollment response within 64 KiB".into());
    }
    let exit_status = child
        .wait()
        .map_err(|e| format!("wait for cloud enrollment: {e}"))?;
    if !exit_status.success() {
        return Err(format!("cloud request failed ({exit_status})"));
    }
    write_result.map_err(|e| format!("send cloud enrollment request: {e}"))?;
    let split = output
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or("missing cloud enrollment HTTP status")?;
    let (body, status) = output.split_at(split);
    let status = std::str::from_utf8(&status[1..])
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("invalid cloud enrollment HTTP status")?;
    if !(200..300).contains(&status) {
        return Err(format!("cloud rejected request with HTTP {status}"));
    }
    serde_json::from_slice(body).map_err(|_| "invalid cloud enrollment response".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};

    #[tokio::test(flavor = "multi_thread")]
    async fn login_reuses_device_credentials_and_preserves_them_on_enrollment_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route("/api/v2/devices/enroll", post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let requests = requests.clone();
            async move {
                assert_eq!(headers["content-type"], "application/json");
                if headers["authorization"] == "Bearer mmx_pat_rejected" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid token"})));
                }
                assert_eq!(headers["authorization"], "Bearer mm_pat_fixture");
                let response = json!({
                    "device_id": body["device_id"], "tenant_id": "ten_fixture", "region": "fixture",
                    "relay_ws_url": "wss://example.com/v2/ws",
                });
                requests.send(body).unwrap();
                (StatusCode::OK, Json(response))
            }
        }));
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = std::env::temp_dir().join(format!("mmmux-enroll-{}", random_hex().unwrap()));
        let path = dir.join("cloud.json");
        let token = "mm_pat_fixture";
        let device_name = "Dev \"Desk\" \\ 你好";
        let output = login(
            LoginOptions {
                token: Some(token.into()),
                hub_url: Some(hub_url),
                device_name: Some(device_name.into()),
                ..LoginOptions::default()
            },
            &path,
        )
        .unwrap();
        assert!(output.contains("mmmuxd serve --cloud"));
        let first = received.recv().await.unwrap();
        assert_eq!(first["device_name"], device_name);
        assert_eq!(
            first["os_platform"],
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        );
        let id = first["device_id"]
            .as_str()
            .unwrap()
            .strip_prefix("dev_")
            .unwrap();
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let credentials = CloudCredentials::load(&path).unwrap().unwrap();
        assert_eq!(credentials.relay_ws_url, "wss://example.com/v2/ws");
        assert_eq!(credentials.tenant_id, "ten_fixture");
        assert_eq!(credentials.region, "fixture");
        assert_eq!(
            credentials.pubkey_ed25519_b64u,
            first["pubkey_ed25519_b64u"]
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let relay_override = "wss://relay.example.com/v2/ws";
        login(
            LoginOptions {
                token: Some(token.into()),
                relay_url: Some(relay_override.into()),
                ..LoginOptions::default()
            },
            &path,
        )
        .unwrap();
        assert_eq!(received.recv().await.unwrap(), first);
        let updated = CloudCredentials::load(&path).unwrap().unwrap();
        assert_eq!(updated.signing_key_b64u, credentials.signing_key_b64u);
        assert_eq!(updated.relay_ws_url, relay_override);
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(token));
        let rejected = login(
            LoginOptions {
                token: Some("mmx_pat_rejected".into()),
                ..LoginOptions::default()
            },
            &path,
        )
        .unwrap_err();
        assert!(rejected.contains("HTTP 401"));
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        hub.abort();
        fs::remove_dir_all(dir).unwrap();
    }
}
