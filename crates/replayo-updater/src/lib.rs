//! Finds, downloads and installs new versions of Replayo.
//!
//! Follows the `JavacrafterDevelopment/Launcher` release contract: `update.json` on the `updates`
//! branch names the newest `Replayo-windows-x64.zip` and its SHA-256. A checked download replaces
//! the program's files directly. Replayo is installed in the user's own folders, so this needs no
//! administrator and no Windows Installer.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use replayo_core::settings::{UNINSTALLER_EXE_NAME, app_data_dir, is_msi_install_in_dir};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const GITHUB_OWNER: &str = "JavacrafterDevelopment";
pub const GITHUB_REPO: &str = "Replayo";
pub const UPDATES_BRANCH: &str = "updates";
pub const PORTABLE_ZIP_NAME: &str = "Replayo-windows-x64.zip";

/// Folder of the zip with what only installed copies need. Portable ones leave it out: a copy that
/// has an uninstaller counts as installed.
const INSTALLED_ONLY_DIR: &str = "installed";
const STAGING_DIR: &str = "_update_staging";
/// Added to the name of a file that an update replaced. The program is still running then, and
/// Windows lets a running program be renamed but not deleted.
const REPLACED: &str = "old";

const MAX_DOWNLOAD_BYTES: u64 = 300 * 1024 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Long enough for slow connections.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3_600);
const USER_AGENT: &str = concat!("Replayo-Updater/", env!("CARGO_PKG_VERSION"));

/// Schema for `update.json` hosted on the `updates` branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub schema: u32,
    pub channels: HashMap<String, UpdateChannelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateChannelInfo {
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub asset_name: String,
    #[serde(default)]
    pub asset_url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub msi_name: Option<String>,
    #[serde(default)]
    pub msi_url: Option<String>,
    #[serde(default)]
    pub msi_sha256: Option<String>,
}

/// Launcher bundle manifest bundled inside `Replayo-windows-x64.zip`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherManifest {
    pub version: String,
    pub exe: String,
    #[serde(default)]
    pub files: Vec<LauncherManifestFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Resolved update metadata ready for download & installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub channel: String,
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub published_at: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sha256: String,
    pub api_asset_url: Option<String>,
    pub msi_name: Option<String>,
    pub msi_url: Option<String>,
    pub msi_sha256: Option<String>,
    pub msi_api_asset_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(AvailableUpdate),
    Failed(String),
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    prerelease: bool,
    #[serde(default)]
    body: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    url: String,
    browser_download_url: String,
    /// `sha256:` and the checksum GitHub calculated.
    #[serde(default)]
    digest: Option<String>,
}

impl GitHubAsset {
    fn sha256(&self) -> String {
        self.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).unwrap_or_default().to_owned()
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

fn apply_auth(
    mut req: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    token: Option<&str>,
) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    if let Some(tok) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    req
}

/// Parses Git Smart HTTP `info/refs?service=git-upload-pack` output to extract the
/// commit SHA for `refs/heads/<branch>` without caching delay.
pub fn parse_updates_ref_sha(bytes: &[u8], branch: &str) -> Option<String> {
    let target_ref = format!("refs/heads/{branch}");
    let text = String::from_utf8_lossy(bytes);
    let mut i = 0usize;
    let raw = text.as_bytes();

    // Parse Git pkt-line frames: 4 hex length digits + payload.
    while i + 4 <= raw.len() {
        let Ok(len_str) = std::str::from_utf8(&raw[i..i + 4]) else {
            break;
        };
        if len_str == "0000" {
            i += 4;
            continue;
        }
        let Ok(pkt_len) = usize::from_str_radix(len_str, 16) else {
            // Fall back to line-based search if non-pkt text.
            break;
        };
        if pkt_len < 4 || i + pkt_len > raw.len() {
            break;
        }
        let payload = &text[i + 4..i + pkt_len];
        let payload_clean = payload.split('\0').next().unwrap_or(payload).trim();
        if let Some((sha, ref_name)) = payload_clean.split_once(' ')
            && ref_name.trim() == target_ref
            && sha.len() == 40
            && sha.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(sha.to_owned());
        }
        i += pkt_len;
    }

    // Fallback plain-line scan
    for line in text.lines() {
        let cleaned = line.split('\0').next().unwrap_or(line).trim();
        if let Some((sha, ref_name)) = cleaned.split_once(' ')
            && ref_name.trim() == target_ref
            && sha.len() >= 40
        {
            let tail = &sha[sha.len() - 40..];
            if tail.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(tail.to_owned());
            }
        }
    }
    None
}

pub fn is_newer_version(current_str: &str, remote_str: &str) -> bool {
    let clean_cur = current_str.trim().trim_start_matches('v');
    let clean_rem = remote_str.trim().trim_start_matches('v');
    match (Version::parse(clean_cur), Version::parse(clean_rem)) {
        (Ok(cur), Ok(rem)) => rem > cur,
        _ => false,
    }
}

/// Parses `update.json` and extracts an update if newer than `current_version`.
pub fn select_update_from_manifest(
    json_str: &str,
    current_version: &str,
    channel: &str,
) -> Result<Option<AvailableUpdate>, String> {
    let manifest: UpdateManifest =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid update.json: {e}"))?;
    let chosen_channel = if manifest.channels.contains_key(channel) {
        channel
    } else if manifest.channels.contains_key("stable") {
        "stable"
    } else {
        return Ok(None);
    };
    let Some(info) = manifest.channels.get(chosen_channel) else {
        return Ok(None);
    };
    if !is_newer_version(current_version, &info.version) {
        return Ok(None);
    }

    Ok(Some(AvailableUpdate {
        channel: chosen_channel.to_owned(),
        version: info.version.clone(),
        tag: info.tag.clone(),
        notes: info.notes.clone(),
        published_at: info.published_at.clone(),
        asset_name: if info.asset_name.is_empty() {
            PORTABLE_ZIP_NAME.to_owned()
        } else {
            info.asset_name.clone()
        },
        asset_url: info.asset_url.clone(),
        sha256: info.sha256.clone(),
        api_asset_url: None,
        msi_name: info.msi_name.clone(),
        msi_url: info.msi_url.clone(),
        msi_sha256: info.msi_sha256.clone(),
        msi_api_asset_url: None,
    }))
}

fn fetch_update_json_uncached(token: Option<&str>) -> Result<String, String> {
    let http = agent(CHECK_TIMEOUT);
    // 1. Instant SHA resolution via Git Smart HTTP (uncached)
    let refs_url = format!(
        "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}.git/info/refs?service=git-upload-pack"
    );
    let refs = apply_auth(http.get(&refs_url), token)
        .call()
        .and_then(|mut resp| resp.body_mut().read_to_vec())
        .map_err(|err| log::warn!("GitHub did not say which release is the newest: {err}"));
    if let Ok(bytes) = refs
        && let Some(sha) = parse_updates_ref_sha(&bytes, UPDATES_BRANCH)
    {
        let raw_url = format!(
            "https://raw.githubusercontent.com/{GITHUB_OWNER}/{GITHUB_REPO}/{sha}/update.json"
        );
        let text = apply_auth(http.get(&raw_url), token)
            .call()
            .and_then(|mut resp| resp.body_mut().read_to_string());
        match text {
            Ok(text) => return Ok(text),
            Err(err) => log::warn!("{raw_url} could not be read: {err}"),
        }
    }

    log::info!("Asking GitHub's API for update.json");
    // 2. Fallback: GitHub REST contents API (supports private repo + token cleanly)
    let api_url = format!(
        "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/contents/update.json?ref={UPDATES_BRANCH}"
    );
    let mut resp = apply_auth(
        http.get(&api_url)
            .header("Accept", "application/vnd.github.raw+json")
            .header("X-GitHub-Api-Version", "2022-11-28"),
        token,
    )
    .call()
    .map_err(|e| format!("Failed checking updates: {e}"))?;

    resp.body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed reading update.json: {e}"))
}

fn fetch_from_github_releases(
    current_version: &str,
    channel: &str,
    token: Option<&str>,
) -> Result<Option<AvailableUpdate>, String> {
    let http = agent(CHECK_TIMEOUT);
    let url = format!(
        "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases?per_page=20"
    );
    let mut resp = apply_auth(
        http.get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28"),
        token,
    )
    .call()
    .map_err(|e| format!("GitHub releases check failed: {e}"))?;

    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Read releases body: {e}"))?;
    let releases: Vec<GitHubRelease> =
        serde_json::from_str(&text).map_err(|e| format!("Parse releases JSON: {e}"))?;

    let allow_pre = channel.eq_ignore_ascii_case("beta");
    let mut best: Option<(Version, AvailableUpdate)> = None;

    for rel in releases {
        if !allow_pre && rel.prerelease {
            continue;
        }
        let ver_str = rel.tag_name.trim_start_matches('v');
        let Ok(ver) = Version::parse(ver_str) else {
            continue;
        };
        if !is_newer_version(current_version, ver_str) {
            continue;
        }
        let zip_asset = rel
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(PORTABLE_ZIP_NAME));
        let msi_asset = rel
            .assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"));
        let Some(zip_a) = zip_asset else {
            continue;
        };

        let candidate = AvailableUpdate {
            channel: channel.to_owned(),
            version: ver_str.to_owned(),
            tag: rel.tag_name.clone(),
            notes: rel.body,
            published_at: rel.published_at,
            asset_name: zip_a.name.clone(),
            asset_url: zip_a.browser_download_url.clone(),
            sha256: zip_a.sha256(),
            api_asset_url: Some(zip_a.url.clone()),
            msi_name: msi_asset.map(|m| m.name.clone()),
            msi_url: msi_asset.map(|m| m.browser_download_url.clone()),
            msi_sha256: None,
            msi_api_asset_url: msi_asset.map(|m| m.url.clone()),
        };

        if best.as_ref().is_none_or(|(b, _)| ver > *b) {
            best = Some((ver, candidate));
        }
    }

    Ok(best.map(|(_, u)| u))
}

fn attach_api_asset_urls(update: &mut AvailableUpdate, token: Option<&str>) {
    if token.map(str::trim).is_none_or(str::is_empty) {
        return;
    }
    let http = agent(CHECK_TIMEOUT);
    let tag_url = format!(
        "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tags/{}",
        update.tag
    );
    if let Ok(mut resp) = apply_auth(
        http.get(&tag_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28"),
        token,
    )
    .call()
        && let Ok(text) = resp.body_mut().read_to_string()
        && let Ok(rel) = serde_json::from_str::<GitHubRelease>(&text)
    {
        if let Some(a) = rel.assets.iter().find(|a| a.name == update.asset_name) {
            update.api_asset_url = Some(a.url.clone());
        }
        if let Some(ref msi_name) = update.msi_name
            && let Some(m) = rel.assets.iter().find(|a| &a.name == msi_name)
        {
            update.msi_api_asset_url = Some(m.url.clone());
        }
    }
}

/// Checks for an update matching `channel` (`"stable"` or `"beta"`).
/// Uses the `Launcher` zero-cache Git SHA -> `raw.githubusercontent.com/<sha>/update.json`
/// flow first, falling back to the GitHub REST API and Releases endpoints.
pub fn check_for_updates(
    current_version: &str,
    channel: &str,
    github_token: Option<&str>,
) -> Result<Option<AvailableUpdate>, String> {
    let started = Instant::now();
    log::info!("Looking for a {channel} version newer than {current_version}");
    let found = find_update(current_version, channel, github_token);
    let took = started.elapsed().as_millis();
    match &found {
        Ok(Some(update)) => log::info!(
            "Version {} is available (published {}, {}), found in {took} ms",
            update.version,
            update.published_at,
            update.asset_url
        ),
        Ok(None) => log::info!("This is the newest version; the check took {took} ms"),
        Err(err) => log::warn!("The update check failed after {took} ms: {err}"),
    }
    found
}

fn find_update(
    current_version: &str,
    channel: &str,
    github_token: Option<&str>,
) -> Result<Option<AvailableUpdate>, String> {
    match fetch_update_json_uncached(github_token) {
        Ok(json) => {
            let mut found = select_update_from_manifest(&json, current_version, channel)?;
            if let Some(ref mut upd) = found {
                attach_api_asset_urls(upd, github_token);
            }
            Ok(found)
        }
        Err(manifest_err) => {
            log::warn!("No update.json ({manifest_err}); looking through the releases");
            match fetch_from_github_releases(current_version, channel, github_token) {
                Ok(found) => Ok(found),
                Err(rel_err) => Err(format!("{manifest_err}; {rel_err}")),
            }
        }
    }
}

fn stream_download_and_hash(
    primary_url: &str,
    api_asset_url: Option<&str>,
    token: Option<&str>,
    dest: &Path,
    on_progress: &impl Fn(u64, Option<u64>),
) -> Result<String, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create download dir: {e}"))?;
    }
    let http = agent(DOWNLOAD_TIMEOUT);
    let has_token = token.map(str::trim).is_some_and(|t| !t.is_empty());

    let resp = if has_token && let Some(api_url) = api_asset_url {
        apply_auth(http.get(api_url).header("Accept", "application/octet-stream"), token)
            .call()
            .or_else(|err| {
                log::warn!("The download through GitHub's API failed: {err}");
                apply_auth(http.get(primary_url), token).call()
            })
    } else {
        apply_auth(http.get(primary_url), token).call()
    }
    .map_err(|e| format!("Download failed: {e}"))?;

    let total = resp
        .headers()
        .get("Content-Length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_body().into_reader();
    let mut file = File::create(dest).map_err(|e| format!("create temp file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut downloaded = 0u64;

    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("read download stream: {e}"))?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err("Downloaded update archive exceeds safety limit".to_owned());
        }
        file.write_all(&buf[..n]).map_err(|e| format!("write download file: {e}"))?;
        hasher.update(&buf[..n]);
        on_progress(downloaded, total);
    }
    file.flush().map_err(|e| format!("flush download file: {e}"))?;
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("open for hash {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("read for hash: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn is_safe_relative_path(path: &Path) -> bool {
    !path.is_absolute()
        && path.components().all(|c| !matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
}

/// Safely extracts a zip archive preventing zip-slip directory traversal.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    if dest_dir.exists() {
        let _ = fs::remove_dir_all(dest_dir);
    }
    fs::create_dir_all(dest_dir).map_err(|e| format!("create staging dir: {e}"))?;

    let file = File::open(zip_path).map_err(|e| format!("open zip: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("invalid zip archive: {e}"))?;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|e| format!("read zip entry: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!("Unsafe zip path entry detected at index {idx}"));
        };
        if !is_safe_relative_path(&rel) {
            return Err(format!("Rejected unsafe path in zip: {}", rel.display()));
        }
        let target = dest_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("create dir: {e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create entry parent: {e}"))?;
            }
            let mut out = File::create(&target).map_err(|e| format!("create extracted file: {e}"))?;
            io::copy(&mut entry, &mut out).map_err(|e| format!("extract file contents: {e}"))?;
        }
    }
    Ok(())
}

/// Verifies `launcher-manifest.json` inside `staging_dir` if present and returns the exe relative path.
pub fn verify_staged_launcher_bundle(staging_dir: &Path) -> Result<String, String> {
    let manifest_path = staging_dir.join("launcher-manifest.json");
    if !manifest_path.exists() {
        let fallback_exe = if staging_dir.join("Replayo.exe").exists() {
            "Replayo.exe"
        } else {
            return Err("Staged update archive does not contain Replayo.exe or launcher-manifest.json".to_owned());
        };
        return Ok(fallback_exe.to_owned());
    }

    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("read launcher-manifest.json: {e}"))?;
    let manifest: LauncherManifest =
        serde_json::from_str(&raw).map_err(|e| format!("parse launcher-manifest.json: {e}"))?;

    for item in &manifest.files {
        let rel = Path::new(&item.path);
        if !is_safe_relative_path(rel) {
            return Err(format!("Unsafe manifest path: {}", item.path));
        }
        let full = staging_dir.join(rel);
        let meta = fs::metadata(&full)
            .map_err(|e| format!("missing manifest file {}: {e}", item.path))?;
        if meta.len() != item.size {
            return Err(format!(
                "size mismatch for {}: expected {}, got {}",
                item.path,
                item.size,
                meta.len()
            ));
        }
        let got_hash = sha256_file(&full)?;
        if !got_hash.eq_ignore_ascii_case(&item.sha256) {
            return Err(format!("SHA-256 mismatch for {}", item.path));
        }
    }

    if !staging_dir.join(&manifest.exe).exists() {
        return Err(format!("Manifest executable missing: {}", manifest.exe));
    }
    Ok(manifest.exe)
}

/// Downloads `update`, checks it and replaces this program's files with it. The new version runs
/// from the next start. If anything fails, everything stays as it was.
pub fn install_update(
    update: &AvailableUpdate,
    github_token: Option<&str>,
    on_progress: impl Fn(u64, Option<u64>),
    on_install: impl FnOnce(),
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let app_dir = exe.parent().ok_or("current_exe has no parent directory")?;
    let expected = update.sha256.trim();
    if expected.is_empty() {
        return Err("The update has no checksum, so it cannot be verified.".to_owned());
    }

    let started = Instant::now();
    let zip_path = app_data_dir().join("updater").join(PORTABLE_ZIP_NAME);
    log::info!("Downloading version {} to {}", update.version, zip_path.display());
    let got = stream_download_and_hash(
        &update.asset_url,
        update.api_asset_url.as_deref(),
        github_token,
        &zip_path,
        &on_progress,
    )?;
    if !got.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(&zip_path);
        return Err(format!("The download is damaged (expected {expected}, got {got})."));
    }

    log::info!(
        "Downloaded {} bytes in {} ms, and the checksum is right",
        fs::metadata(&zip_path).map_or(0, |m| m.len()),
        started.elapsed().as_millis()
    );
    on_install();
    let started = Instant::now();
    let staging = app_dir.join(STAGING_DIR);
    let installed = extract_zip_safely(&zip_path, &staging)
        .and_then(|()| verify_staged_launcher_bundle(&staging))
        .and_then(|_| replace_files(&staging, app_dir));
    let _ = fs::remove_file(&zip_path);
    let _ = fs::remove_dir_all(&staging);
    match &installed {
        Ok(()) => log::info!("Version {} is in place after {} ms", update.version, started.elapsed().as_millis()),
        Err(err) => log::error!("Version {} was not installed: {err}", update.version),
    }
    installed
}

/// Files of the unpacked update and where each belongs in `app_dir`.
fn new_files(staging: &Path, app_dir: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let list = |dir: &Path| -> Result<Vec<PathBuf>, String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        entries.map(|e| e.map(|e| e.path()).map_err(|e| format!("read staging: {e}"))).collect()
    };
    let is_msi = is_msi_install_in_dir(app_dir);
    let is_launcher = !is_msi && app_dir.join("launcher-manifest.json").exists();
    let mut out: Vec<(PathBuf, PathBuf)> = list(staging)?
        .into_iter()
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let name = path.file_name()?.to_owned();
            if name == "launcher-manifest.json" && !is_launcher {
                return None;
            }
            Some((path, app_dir.join(name)))
        })
        .collect();
    let extra = staging.join(INSTALLED_ONLY_DIR);
    if extra.is_dir() {
        let dst_dir = if is_msi {
            Some(app_dir.to_path_buf())
        } else if is_launcher && app_dir.join(INSTALLED_ONLY_DIR).is_dir() {
            Some(app_dir.join(INSTALLED_ONLY_DIR))
        } else {
            None
        };
        if let Some(dst_dir) = dst_dir {
            out.extend(list(&extra)?.into_iter().filter(|p| p.is_file()).filter_map(|p| {
                let name = p.file_name()?.to_owned();
                Some((p, dst_dir.join(name)))
            }));
        }
    }
    Ok(out)
}

fn replaced_name(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(REPLACED);
    PathBuf::from(name)
}

/// Moves the new files into place, or puts back every old one if that fails halfway.
fn replace_files(staging: &Path, app_dir: &Path) -> Result<(), String> {
    let files = new_files(staging, app_dir)?;
    let mut moved_away: Vec<&Path> = Vec::new();
    for (from, to) in &files {
        let old = replaced_name(to);
        let result = (|| -> io::Result<()> {
            if to.exists() {
                if old.exists() {
                    fs::remove_file(&old)?;
                }
                fs::rename(to, &old)?;
                moved_away.push(to);
            }
            fs::rename(from, to)
        })();
        if let Err(err) = result {
            log::error!("{} could not be replaced ({err}); putting the old files back", to.display());
            for path in moved_away {
                let _ = fs::remove_file(path);
                if let Err(err) = fs::rename(replaced_name(path), path) {
                    log::error!("{} could not be put back: {err}", path.display());
                }
            }
            return Err(format!("Could not replace {}: {err}", to.display()));
        }
        log::debug!("Replaced {}", to.display());
    }
    Ok(())
}

/// Removes what an update left behind. Call it once the replaced version has ended.
pub fn cleanup_after_update() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        // Versions up to 0.3.2 named it this way.
        let _ = fs::remove_file(exe.with_extension("exe.old"));
        for name in [
            "Replayo.exe",
            UNINSTALLER_EXE_NAME,
            "launcher-manifest.json",
            "LICENSE-MIT",
            "LICENSE-APACHE",
            "ATTRIBUTION.md",
            "NOTICE",
        ] {
            let _ = fs::remove_file(replaced_name(&dir.join(name)));
        }
        let _ = fs::remove_file(replaced_name(
            &dir.join(INSTALLED_ONLY_DIR).join(UNINSTALLER_EXE_NAME),
        ));
        let _ = fs::remove_dir_all(dir.join(STAGING_DIR));
    }
    let _ = fs::remove_dir_all(app_data_dir().join("updater"));
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    use sha2::{Digest, Sha256};

    use super::{
        extract_zip_safely, hex_lower, replace_files, replaced_name, is_newer_version, parse_updates_ref_sha,
        select_update_from_manifest, verify_staged_launcher_bundle,
    };

    #[test]
    fn parses_git_smart_http_updates_sha() {
        let sha = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
        let payload = format!("{sha} refs/heads/updates\n");
        let pkt = format!("{:04x}{payload}", payload.len() + 4);
        let body = format!("001e# service=git-upload-pack\n0000{pkt}0000");

        let parsed = parse_updates_ref_sha(body.as_bytes(), "updates");
        assert_eq!(parsed.as_deref(), Some(sha));
    }

    #[test]
    fn selects_newer_channel_from_update_json() {
        let json = r#"{
            "schema": 1,
            "channels": {
                "stable": {
                    "version": "0.2.0",
                    "tag": "v0.2.0",
                    "notes": "Hover scrub & separated audio tracks",
                    "published_at": "2026-12-22T00:00:00Z",
                    "asset_name": "Replayo-windows-x64.zip",
                    "asset_url": "https://example.invalid/Replayo-windows-x64.zip",
                    "sha256": "deadbeef"
                }
            }
        }"#;

        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));

        let upd = select_update_from_manifest(json, "0.1.0", "stable")
            .expect("valid manifest")
            .expect("update detected");
        assert_eq!(upd.version, "0.2.0");
        assert_eq!(upd.tag, "v0.2.0");

        let none = select_update_from_manifest(json, "0.2.0", "stable").expect("valid");
        assert!(none.is_none());
    }

    #[test]
    fn extracts_and_verifies_portable_launcher_bundle() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("replayo_upd_test_{unique}"));
        fs::create_dir_all(&root).expect("tmp dir");
        let zip_path = root.join("Replayo-windows-x64.zip");
        let stage_dir = root.join("stage");

        let exe_bytes = b"MZ-replayo-test-binary";
        let exe_hash = hex_lower(&Sha256::digest(exe_bytes));
        let manifest = format!(
            r#"{{
                "version": "0.2.0",
                "exe": "Replayo.exe",
                "files": [
                    {{ "path": "Replayo.exe", "size": {}, "sha256": "{exe_hash}" }}
                ]
            }}"#,
            exe_bytes.len()
        );

        {
            let file = File::create(&zip_path).expect("zip file");
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("Replayo.exe", opts).expect("exe entry");
            zw.write_all(exe_bytes).expect("write exe");
            zw.start_file("launcher-manifest.json", opts)
                .expect("manifest entry");
            zw.write_all(manifest.as_bytes()).expect("write manifest");
            zw.finish().expect("finish zip");
        }

        extract_zip_safely(&zip_path, &stage_dir).expect("extract zip");
        let exe = verify_staged_launcher_bundle(&stage_dir).expect("verify bundle");
        assert_eq!(exe, "Replayo.exe");

        let _ = fs::remove_dir_all(&root);
    }

    fn folder(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("replayo_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    const UPDATE: [(&str, &str); 4] = [
        ("Replayo.exe", "new"),
        ("NOTICE", "new"),
        ("launcher-manifest.json", "{}"),
        ("installed/Replayo-Uninstaller.exe", "new"),
    ];

    #[test]
    fn an_installed_copy_also_gets_the_new_uninstaller() {
        let update = folder("upd_i", &UPDATE);
        let app = folder("app_i", &[
            ("Replayo.exe", "old"),
            ("Replayo-Uninstaller.exe", "old"),
            ("msi-install.marker", ""),
        ]);
        replace_files(&update, &app).unwrap();
        let read = |name: &str| fs::read_to_string(app.join(name)).ok();
        assert_eq!(read("Replayo.exe").as_deref(), Some("new"));
        assert_eq!(read("NOTICE").as_deref(), Some("new"));
        assert_eq!(read("Replayo-Uninstaller.exe").as_deref(), Some("new"));
        assert_eq!(read("Replayo.exe.old").as_deref(), Some("old"));
        assert!(read("launcher-manifest.json").is_none());
        let _ = (fs::remove_dir_all(update), fs::remove_dir_all(app));
    }

    #[test]
    fn a_portable_copy_stays_portable() {
        let update = folder("upd_p", &UPDATE);
        let app = folder("app_p", &[("Replayo.exe", "old")]);
        replace_files(&update, &app).unwrap();
        assert!(!app.join("Replayo-Uninstaller.exe").exists());
        assert!(!app.join("installed").exists());
        let _ = (fs::remove_dir_all(update), fs::remove_dir_all(app));
    }

    #[test]
    fn a_launcher_portable_copy_updates_manifest_and_nested_uninstaller() {
        let update = folder("upd_l", &UPDATE);
        let app = folder("app_l", &[
            ("Replayo.exe", "old"),
            ("NOTICE", "old"),
            ("launcher-manifest.json", "{\"version\":\"0.3.6\"}"),
            ("installed/Replayo-Uninstaller.exe", "old"),
        ]);
        replace_files(&update, &app).unwrap();
        let read = |name: &str| fs::read_to_string(app.join(name)).ok();
        assert_eq!(read("Replayo.exe").as_deref(), Some("new"));
        assert_eq!(read("NOTICE").as_deref(), Some("new"));
        assert_eq!(read("launcher-manifest.json").as_deref(), Some("{}"));
        assert_eq!(read("installed/Replayo-Uninstaller.exe").as_deref(), Some("new"));
        assert!(!app.join("Replayo-Uninstaller.exe").exists());
        assert!(!replayo_core::settings::is_msi_install_in_dir(&app));
        let _ = (fs::remove_dir_all(update), fs::remove_dir_all(app));
    }

    #[test]
    fn a_failed_update_leaves_the_old_version_running() {
        let update = folder("upd_f", &UPDATE);
        let app = folder("app_f", &[("Replayo.exe", "old"), ("NOTICE", "old")]);
        // A folder in the way of one file's old name.
        fs::create_dir_all(replaced_name(&app.join("NOTICE")).join("x")).unwrap();
        replace_files(&update, &app).unwrap_err();
        assert_eq!(fs::read_to_string(app.join("Replayo.exe")).unwrap(), "old");
        assert_eq!(fs::read_to_string(app.join("NOTICE")).unwrap(), "old");
        let _ = (fs::remove_dir_all(update), fs::remove_dir_all(app));
    }
}
