//! OTA update core (Phase B): manifest fetch, version check, SHA-256 verify,
//! and Windows-safe staged replacement. No GUI/tray wiring.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MANIFEST_ASSET_NAME: &str = "latest.json";
const USER_AGENT: &str = "poe-craft-updater";

/// EE2-shaped update state. Shareable across threads (Clone/Debug/Serialize).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate {
        checked_at: String,
    },
    Available {
        version: String,
        tag: String,
        url: String,
        sha256: String,
        notes_url: String,
        can_auto_install: bool,
        manual_reason: Option<String>,
    },
    Downloading {
        version: String,
    },
    ReadyToRestart {
        version: String,
        new_exe_path: PathBuf,
    },
    Error {
        message: String,
        checked_at: Option<String>,
    },
    Disabled {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub notes_url: String,
    #[serde(default)]
    pub platforms: PlatformMap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PlatformMap {
    #[serde(default, rename = "windows-x86_64")]
    pub windows_x86_64: Option<PlatformAsset>,
    #[serde(default, rename = "linux-x86_64")]
    pub linux_x86_64: Option<PlatformAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformAsset {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Semver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Semver {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches(['v', 'V']);
        // Accept "1.2.3" and "1.2.3-anything" (ignore pre/build suffix).
        let core = s.split(['-', '+']).next().unwrap_or(s);
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }

    pub fn cmp_parts(&self, other: &Self) -> std::cmp::Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
    }
}

/// Returns true when `candidate` is newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (Semver::parse(current), Semver::parse(candidate)) {
        (Some(c), Some(n)) => n.cmp_parts(&c) == std::cmp::Ordering::Greater,
        // If parsing fails, fall back to a conservative string inequality:
        // only treat as newer when normalized strings differ and candidate is non-empty.
        _ => {
            let c = normalize_version_str(current);
            let n = normalize_version_str(candidate);
            !n.is_empty() && n != c
        }
    }
}

fn normalize_version_str(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).to_string()
}

pub fn platform_key() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        "unsupported"
    }
}

pub fn manifest_url(repo_owner: &str, repo_name: &str) -> String {
    format!(
        "https://github.com/{repo_owner}/{repo_name}/releases/latest/download/{MANIFEST_ASSET_NAME}"
    )
}

pub fn fetch_latest_manifest(repo_owner: &str, repo_name: &str) -> Result<Manifest, String> {
    let url = manifest_url(repo_owner, repo_name);
    match fetch_manifest_from_url(&url) {
        Ok(m) => Ok(m),
        Err(e) if e.contains("private/inaccessible") => {
            if let Some(token) = github_token() {
                fetch_manifest_via_api(repo_owner, repo_name, &token)
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

fn fetch_manifest_via_api(repo_owner: &str, repo_name: &str, token: &str) -> Result<Manifest, String> {
    let api = format!("https://api.github.com/repos/{repo_owner}/{repo_name}/releases/latest");
    let resp = ureq::get(&api)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("GitHub API release request failed: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("GitHub API release read failed: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub API release JSON: {e}"))?;
    let assets = v.get("assets").and_then(|a| a.as_array()).ok_or_else(|| "GitHub API release has no assets".to_string())?;
    let asset = assets.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(MANIFEST_ASSET_NAME))
        .ok_or_else(|| format!("No {MANIFEST_ASSET_NAME} asset found in latest release"))?;
    let asset_url = asset.get("url").and_then(|u| u.as_str()).ok_or_else(|| "Manifest asset missing API url".to_string())?;
    let resp = ureq::get(asset_url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/octet-stream")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("Manifest asset download failed: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("Manifest asset read failed: {e}"))?;
    parse_manifest(&body)
}

fn github_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("GH_TOKEN").ok().filter(|s| !s.trim().is_empty()))
}

fn apply_github_auth(req: ureq::Request) -> ureq::Request {
    if let Some(token) = github_token() {
        req.set("Authorization", &format!("Bearer {token}"))
    } else {
        req
    }
}

pub fn fetch_manifest_from_url(url: &str) -> Result<Manifest, String> {
    let req = apply_github_auth(
        ureq::get(url)
            .set("User-Agent", USER_AGENT)
            .set("Accept", "application/json"),
    );
    let resp = req.call().map_err(|e| match e {
        ureq::Error::Status(404, _) => {
            "No published release found yet (or release is private/inaccessible). If this repo is private, set GITHUB_TOKEN/GH_TOKEN for update checks.".to_string()
        }
        other => format!("Update manifest request failed: {other}"),
    })?;
    let body = resp
        .into_string()
        .map_err(|e| format!("Update manifest read failed: {e}"))?;
    parse_manifest(&body)
}

pub fn parse_manifest(json: &str) -> Result<Manifest, String> {
    serde_json::from_str::<Manifest>(json).map_err(|e| format!("Invalid update manifest: {e}"))
}

pub fn select_platform_asset<'a>(manifest: &'a Manifest) -> Option<&'a PlatformAsset> {
    match platform_key() {
        "windows-x86_64" => manifest.platforms.windows_x86_64.as_ref(),
        "linux-x86_64" => manifest.platforms.linux_x86_64.as_ref(),
        _ => None,
    }
}

pub fn check_for_update(current_version: &str, repo_owner: &str, repo_name: &str) -> UpdateState {
    let checked_at = now_rfc3339_utc();
    let manifest = match fetch_latest_manifest(repo_owner, repo_name) {
        Ok(m) => m,
        Err(message) => {
            return UpdateState::Error {
                message,
                checked_at: Some(checked_at),
            }
        }
    };

    if !is_newer_version(current_version, &manifest.version) {
        return UpdateState::UpToDate { checked_at };
    }

    let Some(asset) = select_platform_asset(&manifest) else {
        return UpdateState::Error {
            message: format!(
                "No update asset for platform '{}' in manifest {}",
                platform_key(),
                manifest.tag
            ),
            checked_at: Some(checked_at),
        };
    };

    let (can_auto_install, manual_reason) = install_support();
    UpdateState::Available {
        version: manifest.version.clone(),
        tag: manifest.tag.clone(),
        url: asset.url.clone(),
        sha256: asset.sha256.clone(),
        notes_url: manifest.notes_url.clone(),
        can_auto_install,
        manual_reason,
    }
}

/// Whether the current platform/install can self-replace the running binary.
pub fn install_support() -> (bool, Option<String>) {
    #[cfg(target_os = "windows")]
    {
        match current_exe_writable() {
            Ok(true) => (true, None),
            Ok(false) => (
                false,
                Some("Current executable is not writable; update manually.".to_string()),
            ),
            Err(e) => (
                false,
                Some(format!(
                    "Could not determine executable writability; update manually: {e}"
                )),
            ),
        }
    }
    #[cfg(target_os = "linux")]
    {
        match current_exe_writable() {
            Ok(true) => (true, None),
            Ok(false) => (
                false,
                Some("Current executable location is not writable; install the new release manually.".to_string()),
            ),
            Err(e) => (false, Some(format!("Cannot determine install writability: {e}"))),
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        (
            false,
            Some("Self-update is not supported on this platform; update manually.".to_string()),
        )
    }
}

#[cfg(target_os = "linux")]
fn current_exe_writable() -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let parent = exe
        .parent()
        .ok_or_else(|| "current_exe has no parent directory".to_string())?;
    let probe = parent.join(format!(".poe-craft-update-probe-{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

#[cfg(target_os = "windows")]
fn current_exe_writable() -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let meta = fs::metadata(&exe).map_err(|e| format!("metadata failed for {}: {e}", exe.display()))?;
    if meta.permissions().readonly() {
        return Ok(false);
    }
    // Best-effort probe: can we create a file in the parent dir? Avoid touching the exe.
    let parent = exe
        .parent()
        .ok_or_else(|| "current_exe has no parent directory".to_string())?;
    let probe = parent.join(format!(".poe-craft-update-probe-{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(true)
        }
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                Ok(false)
            } else {
                // Other errors (e.g. read-only fs) also mean not writable.
                Ok(false)
            }
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256_digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

pub fn verify_sha256_hex(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "SHA-256 mismatch: expected {expected}, got {actual}"
        ))
    }
}

/// Download bytes from `url`. Blocking.
pub fn download_bytes(url: &str) -> Result<Vec<u8>, String> {
    let req = apply_github_auth(ureq::get(url).set("User-Agent", USER_AGENT));
    match req.call() {
        Ok(resp) => {
            let mut bytes = Vec::new();
            resp.into_reader()
                .take(256 * 1024 * 1024)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Download read failed: {e}"))?;
            Ok(bytes)
        }
        Err(ureq::Error::Status(404, _)) => {
            if let Some(token) = github_token() {
                download_bytes_via_github_api(url, &token)
            } else {
                Err("Download failed: 404 (private/inaccessible release asset). Set GITHUB_TOKEN/GH_TOKEN.".to_string())
            }
        }
        Err(e) => Err(format!("Download failed: {e}")),
    }
}

fn download_bytes_via_github_api(url: &str, token: &str) -> Result<Vec<u8>, String> {
    // Expected: https://github.com/{owner}/{repo}/releases/download/{tag}/{name}
    let parts: Vec<&str> = url.trim_end_matches('/').split('/').collect();
    let (owner, repo, tag, name) = if parts.len() >= 8 {
        (parts[3], parts[4], parts[6], parts[7..].join("/"))
    } else {
        return Err(format!("Cannot resolve private asset URL via API: {url}"));
    };
    let api = format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{tag}");
    let resp = ureq::get(&api)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("GitHub API release-tag request failed: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("GitHub API release-tag read failed: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub API release JSON: {e}"))?;
    let assets = v.get("assets").and_then(|a| a.as_array()).ok_or_else(|| "GitHub API release has no assets".to_string())?;
    let asset = assets.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name.as_str()))
        .ok_or_else(|| format!("No asset '{name}' found in release {tag}"))?;
    let asset_api_url = asset.get("url").and_then(|u| u.as_str()).ok_or_else(|| "Asset missing API url".to_string())?;
    let resp = ureq::get(asset_api_url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/octet-stream")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("Asset download failed: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader().take(256 * 1024 * 1024).read_to_end(&mut bytes).map_err(|e| format!("Asset read failed: {e}"))?;
    Ok(bytes)
}

fn temp_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "poe-craft".to_string());
    path.with_file_name(format!("{file_name}.{suffix}.{pid}.{nanos}"))
}

fn old_exe_path(current: &Path) -> PathBuf {
    // Windows: poe-craft.exe -> poe-craft.old.exe (stale .old.exe is cleaned on startup).
    #[cfg(target_os = "windows")]
    {
        return current.with_extension("old.exe");
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut name = current.as_os_str().to_os_string();
        name.push(".old");
        PathBuf::from(name)
    }
}

/// Remove a stale `.old.exe` left by a previous Windows update. No-op off Windows.
pub fn cleanup_stale_old_exe() -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    {
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        let old = old_exe_path(&exe);
        match fs::remove_file(&old) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            // Running/updating edge cases may transiently lock the file; best-effort.
            Err(e) => Err(format!(
                "Failed to remove stale old exe {}: {e}",
                old.display()
            )),
        }
    }
}

const MAX_EXTRACTED_EXE_BYTES: u64 = 256 * 1024 * 1024;
const MIN_EXE_BYTES: usize = 1024;

fn expected_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "poe-craft.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "poe-craft"
    }
}

fn has_platform_exe_magic(bytes: &[u8]) -> bool {
    #[cfg(target_os = "windows")]
    {
        bytes.starts_with(b"MZ")
    }
    #[cfg(not(target_os = "windows"))]
    {
        bytes.starts_with(&[0x7f, b'E', b'L', b'F'])
    }
}

fn validate_extracted_exe(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Extracted update binary is empty".to_string());
    }
    if bytes.len() < MIN_EXE_BYTES {
        return Err(format!(
            "Extracted update binary is too small ({} bytes); refusing to install",
            bytes.len()
        ));
    }
    if !has_platform_exe_magic(bytes) {
        #[cfg(target_os = "windows")]
        let expected = "MZ (Windows PE)";
        #[cfg(not(target_os = "windows"))]
        let expected = "0x7F 45 4C 46 (ELF)";
        let got = bytes
            .iter()
            .take(4)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(format!(
            "Extracted update binary has invalid magic (expected {expected}, got {got})",
        ));
    }
    Ok(())
}

fn missing_entry_error(expected: &str, found: &[String], kind: &str) -> String {
    if found.is_empty() {
        format!(
            "Update {kind} archive did not contain expected '{expected}' (archive had no regular file entries)"
        )
    } else {
        format!(
            "Update {kind} archive did not contain expected '{expected}'. Found: {}",
            found.join(", ")
        )
    }
}

fn read_archive_entry_bytes<R: std::io::Read>(
    reader: &mut R,
    kind: &str,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    reader
        .take(MAX_EXTRACTED_EXE_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("Failed to read '{name}' from {kind} archive: {e}"))?;
    if out.is_empty() {
        return Err(format!("Extracted '{name}' from {kind} archive is empty"));
    }
    if (out.len() as u64) > MAX_EXTRACTED_EXE_BYTES {
        return Err(format!(
            "Extracted '{name}' from {kind} archive exceeds size limit ({} bytes)",
            MAX_EXTRACTED_EXE_BYTES
        ));
    }
    if out.len() < MIN_EXE_BYTES {
        return Err(format!(
            "Extracted '{name}' from {kind} archive is too small ({} bytes); refusing to install",
            out.len()
        ));
    }
    Ok(out)
}

fn is_accepted_binary_name(name: &str) -> bool {
    name == "poe-craft" || name == "poe-craft.exe"
}

fn extract_from_tar_gz(archive_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed to read tar.gz entries: {e}"))?;
    let expected = expected_binary_name();
    let mut found: Vec<String> = Vec::new();
    let mut candidate: Option<(String, Vec<u8>)> = None;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("Failed to read tar.gz entry: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("Failed to read tar.gz entry path: {e}"))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_file = entry.header().entry_type().is_file();
        if !is_file {
            continue;
        }
        found.push(name.clone());
        if is_accepted_binary_name(&name) {
            let bytes = read_archive_entry_bytes(&mut entry, "tar.gz", &name)?;
            // Prefer the platform-native name.
            if name == expected {
                return Ok(bytes);
            }
            if candidate.is_none() {
                candidate = Some((name, bytes));
            }
        }
    }
    if let Some((_, bytes)) = candidate {
        return Ok(bytes);
    }
    Err(missing_entry_error(expected, &found, "tar.gz"))
}

fn extract_from_zip(archive_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let reader = std::io::Cursor::new(archive_bytes);
    let mut zip =
        zip::ZipArchive::new(reader).map_err(|e| format!("Failed to read zip archive: {e}"))?;
    let expected = expected_binary_name();
    let mut found: Vec<String> = Vec::new();
    let mut candidate: Option<(String, Vec<u8>)> = None;
    for i in 0..zip.len() {
        let mut file = zip
            .by_index(i)
            .map_err(|e| format!("Failed to read zip entry: {e}"))?;
        if !file.is_file() {
            continue;
        }
        let name = std::path::Path::new(file.name())
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        found.push(name.clone());
        if is_accepted_binary_name(&name) {
            let bytes = read_archive_entry_bytes(&mut file, "zip", &name)?;
            if name == expected {
                return Ok(bytes);
            }
            if candidate.is_none() {
                candidate = Some((name, bytes));
            }
        }
    }
    if let Some((_, bytes)) = candidate {
        return Ok(bytes);
    }
    Err(missing_entry_error(expected, &found, "zip"))
}

/// Extract the poe-craft executable from a release archive (.tar.gz/.tgz or .zip).
/// Defensive fallback: if bytes already look like a valid executable for the current
/// target, returns them as-is (future-proofing for raw-binary assets).
pub fn extract_binary_from_archive(url_or_name: &str, archive_bytes: &[u8]) -> Result<Vec<u8>, String> {
    if archive_bytes.is_empty() {
        return Err("Update payload is empty".to_string());
    }
    // Defensive fallback: raw executable for current target.
    if has_platform_exe_magic(archive_bytes) {
        return Ok(archive_bytes.to_vec());
    }

    let lname = url_or_name.to_ascii_lowercase();
    let name = lname.split(['?', '#']).next().unwrap_or(&lname);

    let extracted = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_from_tar_gz(archive_bytes)?
    } else if name.ends_with(".zip") {
        extract_from_zip(archive_bytes)?
    } else if archive_bytes.starts_with(&[0x1f, 0x8b]) {
        // Fallback sniff: gzip magic
        extract_from_tar_gz(archive_bytes)?
    } else if archive_bytes.starts_with(b"PK\x03\x04") {
        // Fallback sniff: zip magic
        extract_from_zip(archive_bytes)?
    } else {
        return Err(format!(
            "Unsupported update asset type for '{}': expected .tar.gz, .tgz, .zip, or a raw executable",
            url_or_name
        ));
    };

    validate_extracted_exe(&extracted)?;
    Ok(extracted)
}

/// Download, verify sha256, stage, and replace the running binary.
/// Returns `UpdateState::ReadyToRestart` with the new binary path on success.
pub fn download_and_install(version: &str, url: &str, sha256: &str) -> Result<UpdateState, String> {
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let bytes = download_bytes(url)?;
    // Verify archive hash (manifest semantics unchanged).
    verify_sha256_hex(&bytes, sha256)?;
    let exe_bytes = extract_binary_from_archive(url, &bytes)?;
    install_verified_bytes(&current_exe, &exe_bytes, version)
}

/// Backward-compatible alias.
pub fn download_and_install_windows(version: &str, url: &str, sha256: &str) -> Result<UpdateState, String> {
    download_and_install(version, url, sha256)
}

/// Replace `current_exe` safely by renaming it aside to `.old`/`.old.exe` and
/// placing `new_exe_bytes` at the original path. Returns `ReadyToRestart`.
///
/// This is the core replacement primitive. On Windows it is the install path
/// used by `download_and_install_windows`. It is also testable on Linux.
pub fn install_verified_bytes(
    current_exe: &Path,
    new_exe_bytes: &[u8],
    version: &str,
) -> Result<UpdateState, String> {
    if new_exe_bytes.is_empty() {
        return Err("Refusing to install empty update payload".to_string());
    }
    // Last-guard: catch accidental archive install (the original bug).
    if new_exe_bytes.starts_with(&[0x1f, 0x8b]) || new_exe_bytes.starts_with(b"PK\x03\x04") {
        return Err(
            "Refusing to install archive bytes as executable (extraction missing)".to_string(),
        );
    }
    let parent = current_exe
        .parent()
        .ok_or_else(|| format!("Current exe has no parent: {}", current_exe.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to ensure exe dir {}: {e}", parent.display()))?;

    let staged = temp_sibling_path(current_exe, "new");
    {
        let mut f = fs::File::create(&staged)
            .map_err(|e| format!("Failed to create staged update {}: {e}", staged.display()))?;
        f.write_all(new_exe_bytes)
            .map_err(|e| format!("Failed to write staged update {}: {e}", staged.display()))?;
        f.sync_all()
            .map_err(|e| format!("Failed to sync staged update {}: {e}", staged.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
    }

    let old = old_exe_path(current_exe);
    // Remove any previous stale .old(.exe); ignore missing.
    match fs::remove_file(&old) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            let _ = fs::remove_file(&staged);
            return Err(format!(
                "Failed to remove stale old exe before replace {}: {e}",
                old.display()
            ));
        }
    }

    fs::rename(current_exe, &old).map_err(|e| {
        let _ = fs::remove_file(&staged);
        format!(
            "Failed to move current exe aside {} -> {}: {e}",
            current_exe.display(),
            old.display()
        )
    })?;

    if let Err(e) = fs::rename(&staged, current_exe) {
        // Best-effort rollback: restore old exe.
        let _ = fs::rename(&old, current_exe);
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "Failed to place new exe {} -> {}: {e}",
            staged.display(),
            current_exe.display()
        ));
    }

    Ok(UpdateState::ReadyToRestart {
        version: version.to_string(),
        new_exe_path: current_exe.to_path_buf(),
    })
}

/// Minimal RFC3339-ish UTC timestamp without extra deps.
pub fn now_rfc3339_utc() -> String {
    // Use SystemTime; format as unix-seconds timestamp if chrono isn't available.
    // This is stable, dependency-free, and sufficient for "checked_at" metadata.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

// ---------------------------------------------------------------------
// Minimal SHA-256 (FIPS 180-4) implementation to avoid adding dependencies.
// ---------------------------------------------------------------------

fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];

    let mut buffer = Vec::with_capacity(((data.len() / 64) + 2) * 64);
    buffer.extend_from_slice(data);
    buffer.push(0x80);
    while (buffer.len() % 64) != 56 {
        buffer.push(0x00);
    }
    let bit_len: u64 = (data.len() as u64).wrapping_mul(8);
    buffer.extend_from_slice(&bit_len.to_be_bytes());

    let mut i = 0;
    while i < buffer.len() {
        let mut w = [0u32; 64];
        for t in 0..16 {
            let j = i + t * 4;
            w[t] = u32::from_be_bytes([buffer[j], buffer[j + 1], buffer[j + 2], buffer[j + 3]]);
        }
        for t in 16..64 {
            let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
            let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
            w[t] = w[t - 16]
                .wrapping_add(s0)
                .wrapping_add(w[t - 7])
                .wrapping_add(s1);
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];

        for t in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[t])
                .wrapping_add(w[t]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);

        i += 64;
    }

    let mut out = [0u8; 32];
    for (idx, word) in state.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest_json() -> String {
        r#"{
  "version": "0.3.2",
  "tag": "v0.3.2",
  "pub_date": "2026-12-05T00:00:00Z",
  "notes_url": "https://github.com/example/poe-craft/releases/tag/v0.3.2",
  "platforms": {
    "windows-x86_64": {
      "url": "https://github.com/example/poe-craft/releases/download/v0.3.2/poe-craft-windows-x86_64.zip",
      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "name": "poe-craft-windows-x86_64.zip"
    },
    "linux-x86_64": {
      "url": "https://github.com/example/poe-craft/releases/download/v0.3.2/poe-craft-linux-x86_64.tar.gz",
      "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "name": "poe-craft-linux-x86_64.tar.gz"
    }
  }
}"#
        .to_string()
    }

    #[test]
    fn parse_manifest_happy_path() {
        let m = parse_manifest(&sample_manifest_json()).expect("manifest parses");
        assert_eq!(m.version, "0.3.2");
        assert_eq!(m.tag, "v0.3.2");
        assert_eq!(m.notes_url, "https://github.com/example/poe-craft/releases/tag/v0.3.2");
        let win = m.platforms.windows_x86_64.as_ref().expect("windows asset");
        assert_eq!(win.name, "poe-craft-windows-x86_64.zip");
        assert!(win.url.contains("poe-craft-windows-x86_64.zip"));
        let lin = m.platforms.linux_x86_64.as_ref().expect("linux asset");
        assert_eq!(lin.sha256, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    }

    #[test]
    fn parse_manifest_rejects_invalid_json() {
        let err = parse_manifest("not json").unwrap_err();
        assert!(err.contains("Invalid update manifest"));
    }

    #[test]
    fn semver_compare_basic() {
        assert!(is_newer_version("0.3.1", "0.3.2"));
        assert!(is_newer_version("0.3.1", "v0.4.0"));
        assert!(is_newer_version("v1.2.3", "1.2.4"));
        assert!(!is_newer_version("0.3.1", "0.3.1"));
        assert!(!is_newer_version("0.3.1", "0.3.0"));
        assert!(!is_newer_version("1.0.0", "0.9.9"));
    }

    #[test]
    fn semver_parse_rejects_bad_input() {
        assert!(Semver::parse("1.2").is_none());
        assert!(Semver::parse("a.b.c").is_none());
        assert!(Semver::parse("").is_none());
        assert_eq!(Semver::parse("v1.2.3").unwrap(), Semver { major: 1, minor: 2, patch: 3 });
    }

    #[test]
    fn sha256_known_vectors() {
        // NIST / common vectors
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb924\
             27ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223\
             b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a\
             33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn verify_sha256_hex_accepts_and_rejects() {
        let bytes = b"hello poe-craft";
        let hex = sha256_hex(bytes);
        assert!(verify_sha256_hex(bytes, &hex).is_ok());
        assert!(verify_sha256_hex(bytes, &hex.to_uppercase()).is_ok());
        let err = verify_sha256_hex(bytes, "deadbeef").unwrap_err();
        assert!(err.contains("SHA-256 mismatch"));
    }

    #[test]
    fn platform_key_matches_target() {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(platform_key(), "windows-x86_64");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(platform_key(), "linux-x86_64");
    }

    #[test]
    fn select_platform_asset_picks_current_platform() {
        let m = parse_manifest(&sample_manifest_json()).expect("manifest parses");
        let asset = select_platform_asset(&m).expect("platform asset present");
        #[cfg(target_os = "linux")]
        assert!(asset.url.contains("linux-x86_64"));
        #[cfg(target_os = "windows")]
        assert!(asset.url.contains("windows-x86_64"));
    }

    #[test]
    fn manifest_url_points_to_latest_download() {
        let url = manifest_url("Kvan7", "Exiled-Exchange-2");
        assert_eq!(
            url,
            "https://github.com/Kvan7/Exiled-Exchange-2/releases/latest/download/latest.json"
        );
    }

    #[test]
    fn install_verified_bytes_replaces_file_and_keeps_old() {
        let dir = std::env::temp_dir().join(format!(
            "poe-craft-updater-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(if cfg!(windows) { "poe-craft.exe" } else { "poe-craft" });
        fs::write(&exe, b"old-binary").unwrap();

        let state = install_verified_bytes(&exe, b"new-binary", "0.3.2").unwrap();
        match &state {
            UpdateState::ReadyToRestart { version, new_exe_path } => {
                assert_eq!(version, "0.3.2");
                assert_eq!(new_exe_path, &exe);
            }
            other => panic!("unexpected state: {other:?}"),
        }

        let installed = fs::read(&exe).unwrap();
        assert_eq!(installed, b"new-binary");

        let old = old_exe_path(&exe);
        let old_bytes = fs::read(&old).unwrap();
        assert_eq!(old_bytes, b"old-binary");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_stale_old_exe_is_noop_off_windows() {
        // On Windows this would try real current_exe; on Linux it's a no-op.
        #[cfg(not(target_os = "windows"))]
        {
            assert!(cleanup_stale_old_exe().is_ok());
        }
    }

    #[test]
    fn install_support_reports_platform() {
        let (can_auto, reason) = install_support();
        // May be true or false depending on env/writability; but should be coherent.
        if can_auto {
            assert!(reason.is_none());
        } else {
            assert!(reason.is_some());
        }
    }

    fn fake_exe_bytes() -> Vec<u8> {
        let mut b = vec![0u8; 2048];
        #[cfg(target_os = "windows")]
        {
            b[0] = b'M';
            b[1] = b'Z';
        }
        #[cfg(not(target_os = "windows"))]
        {
            b[0] = 0x7f;
            b[1] = b'E';
            b[2] = b'L';
            b[3] = b'F';
        }
        for (i, byte) in b.iter_mut().enumerate().skip(16) {
            *byte = (i % 251) as u8;
        }
        b
    }

    fn make_targz(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let enc = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::fast());
            let mut tar = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_path(name).unwrap();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            tar.append(&header, std::io::Cursor::new(payload)).unwrap();
            let enc = tar.into_inner().unwrap();
            enc.finish().unwrap();
        }
        buf
    }

    fn make_zip(name: &str, payload: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file(name, options).unwrap();
            zw.write_all(payload).unwrap();
            zw.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn tar_gz_containing_poe_craft_extracts_expected_bytes() {
        let payload = fake_exe_bytes();
        // The Linux release archive contains an entry named "poe-craft".
        let archive = make_targz("poe-craft", &payload);
        assert_eq!(&archive[..2], &[0x1f, 0x8b], "fixture should be gzip");

        let out = extract_binary_from_archive(
            "https://github.com/example/poe-craft/releases/download/v0.3.2/poe-craft-linux-x86_64.tar.gz",
            &archive,
        )
        .unwrap();
        assert_eq!(out, payload);
        assert_ne!(&out[..2], &[0x1f, 0x8b], "extracted bytes must not be gzip");
    }

    #[test]
    fn zip_containing_poe_craft_exe_extracts_expected_bytes() {
        let payload = fake_exe_bytes();
        // The Windows release archive contains an entry named "poe-craft.exe".
        let archive = make_zip("poe-craft.exe", &payload);
        assert_eq!(&archive[..4], b"PK\x03\x04", "fixture should be zip");

        let out = extract_binary_from_archive(
            "https://github.com/example/poe-craft/releases/download/v0.3.2/poe-craft-windows-x86_64.zip",
            &archive,
        )
        .unwrap();
        assert_eq!(out, payload);
    }

    #[test]
    fn extract_missing_entry_reports_found_names() {
        let payload = fake_exe_bytes();
        let archive = make_targz("README.txt", &payload);
        let err = extract_binary_from_archive("poe-craft-linux-x86_64.tar.gz", &archive).unwrap_err();
        assert!(err.contains("did not contain expected"), "{err}");
        assert!(err.contains("README.txt"), "{err}");
    }

    #[test]
    fn extract_rejects_wrong_magic_payload() {
        // Archive contains a regular file with the expected name but not a real executable.
        let bad_payload = b"this is not an executable".to_vec();
        // Make it big enough to pass size floor? No - it's tiny; should fail as too small.
        let archive = make_targz("poe-craft", &bad_payload);
        let err = extract_binary_from_archive("poe-craft-linux-x86_64.tar.gz", &archive).unwrap_err();
        assert!(
            err.contains("too small") || err.contains("invalid magic"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn extract_rejects_corrupt_archive() {
        let err = extract_binary_from_archive("poe-craft-linux-x86_64.tar.gz", b"not a gzip archive")
            .unwrap_err();
        assert!(err.contains("tar.gz") || err.contains("Failed"), "unexpected error: {err}");
    }

    #[test]
    fn extract_rejects_empty_payload() {
        let err = extract_binary_from_archive("poe-craft-linux-x86_64.tar.gz", b"").unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn extract_raw_exe_fallback_returns_bytes_as_is() {
        let payload = fake_exe_bytes();
        let out = extract_binary_from_archive("https://example.com/poe-craft", &payload).unwrap();
        assert_eq!(out, payload);
    }

    #[test]
    fn install_verified_bytes_rejects_archive_payload() {
        let dir = std::env::temp_dir().join(format!(
            "poe-craft-updater-guard-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(if cfg!(windows) { "poe-craft.exe" } else { "poe-craft" });
        fs::write(&exe, b"old-binary").unwrap();

        let archive = make_targz("poe-craft", &fake_exe_bytes());
        let err = install_verified_bytes(&exe, &archive, "0.3.2").unwrap_err();
        assert!(err.contains("archive bytes"), "{err}");

        // original exe untouched
        assert_eq!(fs::read(&exe).unwrap(), b"old-binary");
        let _ = fs::remove_dir_all(&dir);
    }
}
