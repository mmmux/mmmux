//! `mm native-host install|status|uninstall` — Multi-browser Native Messaging
//! host installer for `dev.mmmux.mmmuxd` (macOS + Linux, including `Citro Labs/ego lite`).

use mmmux_core::brand::BRAND_CONFIG_DIR_NAME;
use mmmux_core::sha256_digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

pub const NATIVE_HOST_NAME: &str = "dev.mmmux.mmmuxd";
pub const NATIVE_HOST_DESCRIPTION: &str = "mmmux Dual-Engine AI Connector local IPC bridge";
pub const NATIVE_HOST_USAGE: &str = "mm native-host <install|status|uninstall> [--extension-id <id>] [--origin <chrome-extension://id/>] [--extension-path <dir>] [--user-data-dir <dir>] [--replace-origins] [--json]";

#[derive(Debug, Clone, Default)]
pub struct NativeHostInstallOptions {
    pub extension_ids: Vec<String>,
    pub origins: Vec<String>,
    pub extension_paths: Vec<PathBuf>,
    pub user_data_dirs: Vec<PathBuf>,
    pub replace_origins: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeOriginsRecord {
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeHostInstallReport {
    pub ok: bool,
    pub host_name: String,
    pub wrapper_path: String,
    pub origins_path: String,
    pub allowed_origins: Vec<String>,
    pub installed_manifests: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeHostStatusReport {
    pub ok: bool,
    pub host_name: String,
    pub wrapper_exists: bool,
    pub wrapper_path: String,
    pub origins_exists: bool,
    pub allowed_origins: Vec<String>,
    pub browsers: Vec<BrowserHostStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserHostStatus {
    pub browser_dir: String,
    pub manifest_path: String,
    pub installed: bool,
}

pub fn is_valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

pub fn normalize_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_valid_extension_id(trimmed) {
        return Some(format!("chrome-extension://{trimmed}/"));
    }
    let rest = trimmed.strip_prefix("chrome-extension://")?;
    let id = rest.trim_end_matches('/');
    if is_valid_extension_id(id) {
        Some(format!("chrome-extension://{id}/"))
    } else {
        None
    }
}

/// Compute Chromium's exact unpacked extension ID from a canonical filesystem path:
/// `sha256(canonical_utf8_bytes)[0..16]` mapped nibble-by-nibble (`0..15` -> `'a'..'p'`).
pub fn chromium_unpacked_extension_id(extension_path: &Path) -> Result<String, String> {
    let canonical = fs::canonicalize(extension_path).map_err(|e| {
        format!(
            "canonicalize extension path {}: {e}",
            extension_path.display()
        )
    })?;
    let path_str = canonical.to_string_lossy();
    let digest = sha256_digest(path_str.as_bytes());
    let mut id = String::with_capacity(32);
    for byte in &digest[..16] {
        id.push((b'a' + (byte >> 4)) as char);
        id.push((b'a' + (byte & 0x0f)) as char);
    }
    Ok(id)
}

pub fn default_home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_owned())
}

pub fn default_config_dir(home: &Path) -> PathBuf {
    std::env::var_os("MMMUX_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config").join(BRAND_CONFIG_DIR_NAME))
}

fn known_browser_relative_dirs() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "Citro Labs/ego lite",
            "Google/Chrome",
            "Google/Chrome Canary",
            "Chromium",
            "BraveSoftware/Brave-Browser",
            "Microsoft Edge",
            "Vivaldi",
            "Arc/User Data",
        ]
    }
    #[cfg(target_os = "linux")]
    {
        &[
            "google-chrome",
            "google-chrome-beta",
            "chromium",
            "BraveSoftware/Brave-Browser",
            "microsoft-edge",
            "vivaldi",
            "ego-lite",
            "citro-labs/ego-lite",
        ]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &[]
    }
}

fn browser_app_support_root(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library").join("Application Support")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".config")
    }
}

/// Discover existing Chromium-family browser user-data directories on disk,
/// appending any explicit `--user-data-dir` targets.
pub fn discover_browser_base_dirs(home: &Path, extra_user_data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let root = browser_app_support_root(home);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for rel in known_browser_relative_dirs() {
        let candidate = root.join(rel);
        if candidate.is_dir() && seen.insert(candidate.clone()) {
            out.push(candidate);
        }
    }
    for extra in extra_user_data_dirs {
        if seen.insert(extra.clone()) {
            out.push(extra.clone());
        }
    }
    out
}

fn manifest_looks_like_mmmux(ext_dir: &Path) -> bool {
    let manifest_path = ext_dir.join("manifest.json");
    let Ok(raw) = fs::read_to_string(&manifest_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let short_name = val
        .get("short_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    !name.contains("herdr") && (short_name == "mmmux" || name.starts_with("mmmux"))
}

fn scan_preferences_file(pref_path: &Path, origins: &mut BTreeSet<String>) {
    let Ok(raw) = fs::read_to_string(pref_path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(settings) = val
        .pointer("/extensions/settings")
        .and_then(Value::as_object)
    else {
        return;
    };
    for (id, info) in settings {
        if !is_valid_extension_id(id) {
            continue;
        }
        let path_str = info
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let manifest_name = info
            .pointer("/manifest/name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let manifest_short = info
            .pointer("/manifest/short_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();

        // CRITICAL: exclude 1.x herdr-mcp extensions unconditionally.
        if path_str.contains("herdr-mcp")
            || manifest_name.contains("herdr")
            || manifest_short.contains("herdr")
        {
            continue;
        }
        if path_str.contains("mmmux")
            || manifest_name.contains("mmmux")
            || manifest_short.contains("mmmux")
        {
            origins.insert(format!("chrome-extension://{id}/"));
        }
    }
}

/// Scan `Default` and `Profile *` directories inside `browser_base_dir` for both
/// `Secure Preferences` and `Preferences` containing mmmux extensions.
pub fn scan_browser_preferences_for_mmmux_origins(browser_base_dir: &Path) -> Vec<String> {
    let mut origins = BTreeSet::new();
    let Ok(entries) = fs::read_dir(browser_base_dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let profile_dir = entry.path();
        if !profile_dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != "Default" && !name.starts_with("Profile ") {
            continue;
        }
        scan_preferences_file(&profile_dir.join("Secure Preferences"), &mut origins);
        scan_preferences_file(&profile_dir.join("Preferences"), &mut origins);
    }
    origins.into_iter().collect()
}

pub fn load_recorded_origins(origins_path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(origins_path) else {
        return Vec::new();
    };
    let Ok(rec) = serde_json::from_str::<NativeOriginsRecord>(&raw) else {
        return Vec::new();
    };
    rec.allowed_origins
        .into_iter()
        .filter_map(|o| normalize_origin(&o))
        .collect()
}

fn resolve_mm_binary_path(home: &Path) -> PathBuf {
    let local_mm = home.join(".local").join("bin").join("mm");
    if local_mm.is_file() {
        return local_mm;
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mm"))
}

fn set_mode_if_unix(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {} to {mode:o}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

pub fn install_with_paths(
    home: &Path,
    config_dir: &Path,
    opts: &NativeHostInstallOptions,
) -> Result<NativeHostInstallReport, String> {
    let browsers = discover_browser_base_dirs(home, &opts.user_data_dirs);
    let mut origins = BTreeSet::new();

    for raw_id in &opts.extension_ids {
        let origin = normalize_origin(raw_id)
            .ok_or_else(|| format!("invalid Chromium extension id '{raw_id}'"))?;
        origins.insert(origin);
    }
    for raw_origin in &opts.origins {
        let origin = normalize_origin(raw_origin)
            .ok_or_else(|| format!("invalid Chrome extension origin '{raw_origin}'"))?;
        origins.insert(origin);
    }
    for ext_path in &opts.extension_paths {
        let id = chromium_unpacked_extension_id(ext_path)?;
        origins.insert(format!("chrome-extension://{id}/"));
    }

    // Auto-detect mmmux unpacked extension directories if present.
    let mut candidate_ext_dirs = vec![config_dir.join("extension")];
    if let Ok(cwd) = std::env::current_dir() {
        candidate_ext_dirs.push(cwd.join("extension"));
    }
    candidate_ext_dirs.push(
        home.join("Documents")
            .join("mmmux")
            .join("mmmux")
            .join("extension"),
    );
    for ext_dir in candidate_ext_dirs {
        if ext_dir.is_dir()
            && manifest_looks_like_mmmux(&ext_dir)
            && let Ok(id) = chromium_unpacked_extension_id(&ext_dir)
        {
            origins.insert(format!("chrome-extension://{id}/"));
        }
    }

    for browser_dir in &browsers {
        for origin in scan_browser_preferences_for_mmmux_origins(browser_dir) {
            origins.insert(origin);
        }
    }

    let native_dir = config_dir.join("native");
    let origins_path = native_dir.join("origins.json");
    if !opts.replace_origins {
        for existing in load_recorded_origins(&origins_path) {
            origins.insert(existing);
        }
    }

    if origins.is_empty() {
        return Err(
            "no mmmux extension origins discovered; pass --extension-id, --origin, or --extension-path"
                .to_owned(),
        );
    }

    fs::create_dir_all(&native_dir)
        .map_err(|e| format!("create native host dir {}: {e}", native_dir.display()))?;
    set_mode_if_unix(&native_dir, 0o700)?;

    let allowed_origins: Vec<String> = origins.into_iter().collect();
    let origins_json = serde_json::to_string_pretty(&NativeOriginsRecord {
        allowed_origins: allowed_origins.clone(),
    })
    .map_err(|e| format!("serialize origins.json: {e}"))?;
    fs::write(&origins_path, format!("{origins_json}\n"))
        .map_err(|e| format!("write {}: {e}", origins_path.display()))?;
    set_mode_if_unix(&origins_path, 0o600)?;

    let mm_bin = resolve_mm_binary_path(home);
    let wrapper_path = native_dir.join("mmmux-extension-host");
    let wrapper_body = format!(
        "#!/bin/sh\n# mmmux rust native host v2\nexport MMMUX_CONFIG_DIR=\"{}\"\nexec \"{}\" extension-host \"$@\"\n",
        config_dir.display(),
        mm_bin.display()
    );
    fs::write(&wrapper_path, wrapper_body)
        .map_err(|e| format!("write wrapper {}: {e}", wrapper_path.display()))?;
    set_mode_if_unix(&wrapper_path, 0o700)?;

    let manifest_payload = serde_json::to_string_pretty(&json!({
        "name": NATIVE_HOST_NAME,
        "description": NATIVE_HOST_DESCRIPTION,
        "path": wrapper_path.display().to_string(),
        "type": "stdio",
        "allowed_origins": allowed_origins,
    }))
    .map_err(|e| format!("serialize native host manifest: {e}"))?;

    let mut installed_manifests = Vec::new();
    for browser_dir in browsers {
        let hosts_dir = browser_dir.join("NativeMessagingHosts");
        fs::create_dir_all(&hosts_dir)
            .map_err(|e| format!("create {}: {e}", hosts_dir.display()))?;
        let manifest_file = hosts_dir.join(format!("{NATIVE_HOST_NAME}.json"));
        fs::write(&manifest_file, format!("{manifest_payload}\n"))
            .map_err(|e| format!("write {}: {e}", manifest_file.display()))?;
        set_mode_if_unix(&manifest_file, 0o644)?;
        installed_manifests.push(manifest_file.display().to_string());
    }

    Ok(NativeHostInstallReport {
        ok: true,
        host_name: NATIVE_HOST_NAME.to_owned(),
        wrapper_path: wrapper_path.display().to_string(),
        origins_path: origins_path.display().to_string(),
        allowed_origins,
        installed_manifests,
    })
}

pub fn status_with_paths(home: &Path, config_dir: &Path) -> NativeHostStatusReport {
    let native_dir = config_dir.join("native");
    let wrapper_path = native_dir.join("mmmux-extension-host");
    let origins_path = native_dir.join("origins.json");
    let allowed_origins = load_recorded_origins(&origins_path);
    let browsers = discover_browser_base_dirs(home, &[])
        .into_iter()
        .map(|browser_dir| {
            let manifest_path = browser_dir
                .join("NativeMessagingHosts")
                .join(format!("{NATIVE_HOST_NAME}.json"));
            BrowserHostStatus {
                browser_dir: browser_dir.display().to_string(),
                installed: manifest_path.is_file(),
                manifest_path: manifest_path.display().to_string(),
            }
        })
        .collect();

    NativeHostStatusReport {
        ok: true,
        host_name: NATIVE_HOST_NAME.to_owned(),
        wrapper_exists: wrapper_path.is_file(),
        wrapper_path: wrapper_path.display().to_string(),
        origins_exists: origins_path.is_file(),
        allowed_origins,
        browsers,
    }
}

pub fn uninstall_with_paths(home: &Path, config_dir: &Path) -> Result<Value, String> {
    let mut removed = Vec::new();
    for browser_dir in discover_browser_base_dirs(home, &[]) {
        let manifest_path = browser_dir
            .join("NativeMessagingHosts")
            .join(format!("{NATIVE_HOST_NAME}.json"));
        if manifest_path.is_file() {
            fs::remove_file(&manifest_path)
                .map_err(|e| format!("remove {}: {e}", manifest_path.display()))?;
            removed.push(manifest_path.display().to_string());
        }
    }
    let native_dir = config_dir.join("native");
    for file_name in ["mmmux-extension-host", "origins.json"] {
        let path = native_dir.join(file_name);
        if path.is_file() {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
            removed.push(path.display().to_string());
        }
    }
    Ok(json!({
        "ok": true,
        "host_name": NATIVE_HOST_NAME,
        "removed": removed,
    }))
}

/// Best-effort refresh invoked at the end of `mm login`.
pub fn auto_refresh_if_browsers_present() {
    let Ok(home) = default_home_dir() else {
        return;
    };
    let config_dir = default_config_dir(&home);
    if discover_browser_base_dirs(&home, &[]).is_empty() {
        return;
    }
    let _ = install_with_paths(&home, &config_dir, &NativeHostInstallOptions::default());
}

pub fn run_native_host_cli(args: &[String]) -> Result<String, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(format!("missing subcommand\nUsage: {NATIVE_HOST_USAGE}"));
    };
    let home = default_home_dir()?;
    let config_dir = default_config_dir(&home);

    match sub {
        "install" => {
            let mut opts = NativeHostInstallOptions::default();
            let rest = &args[1..];
            let mut i = 0;
            while i < rest.len() {
                let flag = rest[i].as_str();
                let next = |idx: usize| -> Result<String, String> {
                    rest.get(idx + 1)
                        .cloned()
                        .ok_or_else(|| format!("missing value for {flag}"))
                };
                match flag {
                    "--extension-id" => {
                        opts.extension_ids.push(next(i)?);
                        i += 2;
                    }
                    "--origin" => {
                        opts.origins.push(next(i)?);
                        i += 2;
                    }
                    "--extension-path" => {
                        opts.extension_paths.push(PathBuf::from(next(i)?));
                        i += 2;
                    }
                    "--user-data-dir" => {
                        opts.user_data_dirs.push(PathBuf::from(next(i)?));
                        i += 2;
                    }
                    "--replace-origins" => {
                        opts.replace_origins = true;
                        i += 1;
                    }
                    "--json" => {
                        opts.json = true;
                        i += 1;
                    }
                    "--help" | "-h" => return Ok(format!("Usage: {NATIVE_HOST_USAGE}")),
                    other => {
                        return Err(format!(
                            "unknown flag '{other}'\nUsage: {NATIVE_HOST_USAGE}"
                        ));
                    }
                }
            }
            let report = install_with_paths(&home, &config_dir, &opts)?;
            if opts.json {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                Ok(format!(
                    "Installed {} ({} origin(s), {} browser manifest(s)):\n  wrapper: {}\n  manifests:\n{}",
                    report.host_name,
                    report.allowed_origins.len(),
                    report.installed_manifests.len(),
                    report.wrapper_path,
                    report
                        .installed_manifests
                        .iter()
                        .map(|m| format!("    - {m}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            }
        }
        "status" => {
            let json_flag = args[1..].iter().any(|a| a == "--json");
            let report = status_with_paths(&home, &config_dir);
            if json_flag {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                let installed_count = report.browsers.iter().filter(|b| b.installed).count();
                Ok(format!(
                    "Native host: {}\n  wrapper: {} ({})\n  origins ({}): {}\n  browsers: {}/{} installed",
                    report.host_name,
                    report.wrapper_path,
                    if report.wrapper_exists {
                        "present"
                    } else {
                        "missing"
                    },
                    report.allowed_origins.len(),
                    if report.allowed_origins.is_empty() {
                        "none".to_owned()
                    } else {
                        report.allowed_origins.join(", ")
                    },
                    installed_count,
                    report.browsers.len()
                ))
            }
        }
        "uninstall" => {
            let json_flag = args[1..].iter().any(|a| a == "--json");
            let report = uninstall_with_paths(&home, &config_dir)?;
            if json_flag {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                Ok(format!("Uninstalled {}", NATIVE_HOST_NAME))
            }
        }
        "--help" | "-h" | "help" => Ok(format!("Usage: {NATIVE_HOST_USAGE}")),
        other => Err(format!(
            "unknown native-host subcommand '{other}'\nUsage: {NATIVE_HOST_USAGE}"
        )),
    }
}
